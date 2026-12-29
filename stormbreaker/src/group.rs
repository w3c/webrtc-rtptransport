// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Aggregate budget for every transport of one `(site, interface)` pair.

use crate::breaker::{AckedPacket, Limits, ScheduledTask, Stormbreaker};
use crate::num::{div, mul_div, rate_bps};

const DEMAND_WINDOW_US: u64 = 500_000;
const ACTIVE_US: u64 = 2_000_000;
const FLOW_FLOOR_BPS: u64 = 8_000;
const FLOW_FLOOR_INFLIGHT: u64 = 2_400;
const FLOW_FLOOR_PPS: u64 = 5;

/// Identity of a group: registrable site plus local interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GroupKey {
    /// Handle for the registrable domain (eTLD+1), so subdomains share one budget.
    pub site: u64,
    /// Handle for the local network interface.
    pub interface: u64,
}

/// Error returned when a group cannot accept a flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupError {
    /// The flow table is full. The caller must refuse the new transport.
    Full,
}

#[derive(Clone, Copy, Debug)]
struct Flow {
    id: u64,
    last_send_us: u64,
    window_start_us: u64,
    window_bytes: u64,
    /// Send rate over the last full window, or `None` before the first one.
    demand_bps: Option<u64>,
}

/// One [`Stormbreaker`] shared by up to `N` flows.
///
/// The group measures and limits the aggregate, so opening more connections or subdomains does not
/// buy more capacity. When a limit applies, it is divided max-min fairly by recent demand: a quiet
/// flow keeps its full rate, and only flows that ask for more than an equal share are cut.
#[derive(Clone, Debug)]
pub struct StormbreakerGroup<const N: usize> {
    key: GroupKey,
    breaker: Stormbreaker,
    flows: [Option<Flow>; N],
}

impl<const N: usize> StormbreakerGroup<N> {
    /// Creates an empty group.
    #[must_use]
    pub const fn new(key: GroupKey) -> Self {
        Self {
            key,
            breaker: Stormbreaker::new(),
            flows: [None; N],
        }
    }

    /// Identity of this group.
    #[must_use]
    pub const fn key(&self) -> GroupKey {
        self.key
    }

    /// The shared breaker, for its state and aggregate limits.
    #[must_use]
    pub const fn breaker(&self) -> &Stormbreaker {
        &self.breaker
    }

    /// Adds a flow. Adding a flow that is already present has no effect.
    ///
    /// # Errors
    ///
    /// Returns [`GroupError::Full`] when all `N` slots are taken.
    pub fn add_flow(&mut self, id: u64, now_us: u64) -> Result<(), GroupError> {
        if self.flows.iter().flatten().any(|f| f.id == id) {
            return Ok(());
        }
        let slot = self
            .flows
            .iter_mut()
            .find(|f| f.is_none())
            .ok_or(GroupError::Full)?;
        *slot = Some(Flow {
            id,
            last_send_us: now_us,
            window_start_us: now_us,
            window_bytes: 0,
            demand_bps: None,
        });
        Ok(())
    }

    /// Removes a flow. Congestion state stays with the group, so reconnecting does not clear it.
    pub fn remove_flow(&mut self, id: u64) {
        for slot in &mut self.flows {
            if slot.is_some_and(|f| f.id == id) {
                *slot = None;
            }
        }
    }

    /// Reports a datagram of `wire_bytes` handed to the network by flow `id`.
    pub fn on_send(&mut self, id: u64, now_us: u64, wire_bytes: u64) {
        if let Some(f) = self.flows.iter_mut().flatten().find(|f| f.id == id) {
            let span = now_us.saturating_sub(f.window_start_us);
            if now_us.saturating_sub(f.last_send_us) > DEMAND_WINDOW_US {
                // A resuming flow has no recent demand to go by.
                f.demand_bps = None;
                f.window_start_us = now_us;
                f.window_bytes = 0;
            } else if span >= DEMAND_WINDOW_US {
                f.demand_bps = Some(rate_bps(f.window_bytes, span));
                f.window_start_us = now_us;
                f.window_bytes = 0;
            }
            f.last_send_us = now_us;
            f.window_bytes = f.window_bytes.saturating_add(wire_bytes);
        }
        self.breaker.on_send(now_us, wire_bytes);
    }

    /// Reports an acknowledged datagram.
    pub fn on_ack(&mut self, now_us: u64, pkt: AckedPacket) {
        self.breaker.on_ack(now_us, pkt);
    }

    /// Reports a lost datagram. See [`Stormbreaker::on_loss`].
    pub fn on_loss(&mut self, sent_at_us: u64, wire_bytes: u64) {
        self.breaker.on_loss(sent_at_us, wire_bytes);
    }

    /// Reports a move to a different network path. See [`Stormbreaker::on_path_change`].
    pub fn on_path_change(&mut self, now_us: u64) {
        self.breaker.on_path_change(now_us);
    }

    /// Reports an acknowledgement of a skipped packet number. See [`Stormbreaker::on_forged_ack`].
    pub fn on_forged_ack(&mut self, now_us: u64) {
        self.breaker.on_forged_ack(now_us);
    }

    /// Next task to schedule, if a new one is needed. See [`Stormbreaker::poll_task`].
    pub fn poll_task(&mut self) -> Option<ScheduledTask> {
        self.breaker.poll_task()
    }

    /// Runs a task that has fallen due.
    pub fn run_task(&mut self, now_us: u64, task: ScheduledTask) {
        self.breaker.run_task(now_us, task);
    }

    /// Limits for the whole group.
    #[must_use]
    pub fn aggregate_limits(&self) -> Limits {
        self.breaker.limits()
    }

    /// Limits for one flow: its max-min share of the aggregate.
    #[must_use]
    pub fn flow_limits(&self, id: u64, now_us: u64) -> Limits {
        let total = self.breaker.limits();
        let active = self
            .active(id, now_us)
            .fold(0u64, |n, _| n.saturating_add(1))
            .max(1);
        // Demand limits apply only while the group is limited. Otherwise a flow may take whatever
        // the others leave unused.
        let strict = self.breaker.is_restricted();
        let rate_bps = self.fair_rate(total.rate_bps, id, now_us, active, strict);
        let max_inflight_bytes = total
            .max_inflight_bytes
            .map(|b| mul_div(b, rate_bps, total.rate_bps.max(1)).max(FLOW_FLOOR_INFLIGHT));
        Limits {
            rate_bps,
            max_inflight_bytes,
            small_packet_pps: div(total.small_packet_pps, active).max(FLOW_FLOOR_PPS),
            max_pps: div(total.max_pps, active).max(FLOW_FLOOR_PPS),
            bleach_ect1: total.bleach_ect1,
        }
    }

    /// Flows that sent recently, plus flow `id` itself.
    fn active(&self, id: u64, now_us: u64) -> impl Iterator<Item = &Flow> {
        self.flows
            .iter()
            .flatten()
            .filter(move |f| f.id == id || now_us.saturating_sub(f.last_send_us) <= ACTIVE_US)
    }

    /// Rate a flow could use soon: twice its recent demand, so that it can always grow. A new or
    /// resuming flow has no recent demand and counts as wanting everything.
    fn want(f: &Flow, now_us: u64) -> u64 {
        match f.demand_bps {
            Some(d) if now_us.saturating_sub(f.last_send_us) <= ACTIVE_US => {
                d.saturating_mul(2).max(FLOW_FLOOR_BPS)
            }
            _ => u64::MAX,
        }
    }

    /// Water-filling: finds the level `L` with `sum(min(want, L)) == total`. When `strict`, a flow
    /// gets `min(want, L)`, so that per-flow limits never add up to more than the aggregate, apart
    /// from the per-flow floor. Otherwise flow `id` counts as wanting everything.
    fn fair_rate(&self, total: u64, id: u64, now_us: u64, active: u64, strict: bool) -> u64 {
        let want_of = |f: &Flow| {
            if strict || f.id != id {
                Self::want(f, now_us)
            } else {
                u64::MAX
            }
        };
        let mut level = div(total, active);
        for _ in 0..8 {
            let (mut used, mut hungry) = (0u64, 0u64);
            for f in self.active(id, now_us) {
                let want = want_of(f);
                if want < level {
                    used = used.saturating_add(want);
                } else {
                    hungry = hungry.saturating_add(1);
                }
            }
            let next = div(total.saturating_sub(used), hungry);
            if next <= level {
                break;
            }
            level = next;
        }
        let want = self
            .flows
            .iter()
            .flatten()
            .find(|f| f.id == id)
            .map_or(u64::MAX, want_of);
        level.min(want).max(FLOW_FLOOR_BPS)
    }
}
