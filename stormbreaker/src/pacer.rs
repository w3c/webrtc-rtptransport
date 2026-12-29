// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Packet-counted pacer with strict priorities and per-datagram expiry.

use crate::num::{div, mul_div};
use crate::{AIRTIME_OVERHEAD_BYTES, SMALL_PACKET_BYTES, WIRE_HEADER_BYTES};

/// Strict send priority. Within a class, order is first-in first-out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    /// Sent before everything else, for example audio.
    High,
    /// Default class.
    Normal,
    /// Sent only when no other class has data, for example parity or padding.
    Low,
}

/// A queued datagram. The payload stays with the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Datagram {
    /// Caller's handle for the payload.
    pub token: u64,
    /// Payload size.
    pub payload_bytes: u64,
    /// Priority class.
    pub priority: Priority,
    /// Enqueue time plus `dropAfterMs`, or `u64::MAX` to never expire.
    pub expires_at_us: u64,
}

/// Fixed pacer configuration.
#[derive(Clone, Copy, Debug)]
pub struct PacerConfig {
    /// Most packets that may leave back to back, whatever their size.
    pub max_burst_packets: u64,
    /// Longest idle time that turns into burst credit.
    pub burst_window_us: u64,
    /// Charge [`crate::AIRTIME_OVERHEAD_BYTES`] per packet as well as wire bytes.
    pub charge_airtime: bool,
}

impl Default for PacerConfig {
    fn default() -> Self {
        Self {
            max_burst_packets: 6,
            burst_window_us: 5_000,
            charge_airtime: true,
        }
    }
}

/// Limits in force for one [`NativePacer::pop`].
#[derive(Clone, Copy, Debug)]
pub struct PacerLimits {
    /// Lower of the application's rate and the breaker's ceiling.
    pub rate_bps: u64,
    /// Ceiling on datagrams below [`crate::SMALL_PACKET_BYTES`] per second.
    pub small_packet_pps: u64,
    /// Ceiling on all datagrams per second.
    pub max_pps: u64,
}

#[derive(Clone, Copy, Debug)]
struct Fifo<const N: usize> {
    items: [Option<Datagram>; N],
    head: usize,
    len: usize,
}

impl<const N: usize> Fifo<N> {
    const EMPTY: Self = Self {
        items: [None; N],
        head: 0,
        len: 0,
    };

    fn at(&self, offset: usize) -> usize {
        self.head.saturating_add(offset).checked_rem(N).unwrap_or(0)
    }

    fn push(&mut self, d: Datagram) -> bool {
        if self.len >= N {
            return false;
        }
        let tail = self.at(self.len);
        if let Some(slot) = self.items.get_mut(tail) {
            *slot = Some(d);
            self.len = self.len.saturating_add(1);
        }
        true
    }

    fn front(&self) -> Option<&Datagram> {
        self.items.get(self.head)?.as_ref()
    }

    fn pop(&mut self) -> Option<Datagram> {
        let d = self.items.get_mut(self.head)?.take()?;
        self.head = self.at(1);
        self.len = self.len.saturating_sub(1);
        Some(d)
    }
}

/// Paces up to `N` queued datagrams per priority class. It never allocates.
///
/// Each packet costs its byte time or its packet-rate time, whichever is longer. Idle time becomes
/// burst credit, limited both in time and in packets, so tiny packets cannot form long bursts.
#[derive(Clone, Debug)]
pub struct NativePacer<const N: usize> {
    config: PacerConfig,
    high: Fifo<N>,
    normal: Fifo<N>,
    low: Fifo<N>,
    /// Time at which all sent packets are paid for.
    paid_us: u64,
    /// Earliest time of the next small packet.
    next_small_us: u64,
    /// Packets sent since the last pause of at least one packet interval.
    burst: u64,
    last_pop_us: u64,
    expired: u64,
}

impl<const N: usize> NativePacer<N> {
    /// Creates an empty pacer.
    #[must_use]
    pub const fn new(config: PacerConfig) -> Self {
        Self {
            config,
            high: Fifo::EMPTY,
            normal: Fifo::EMPTY,
            low: Fifo::EMPTY,
            paid_us: 0,
            next_small_us: 0,
            burst: 0,
            last_pop_us: 0,
            expired: 0,
        }
    }

    /// Queues a datagram. Returns `false` if its class is full.
    pub fn enqueue(&mut self, d: Datagram) -> bool {
        match d.priority {
            Priority::High => self.high.push(d),
            Priority::Normal => self.normal.push(d),
            Priority::Low => self.low.push(d),
        }
    }

    /// Number of queued datagrams.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.high
            .len
            .saturating_add(self.normal.len)
            .saturating_add(self.low.len)
    }

    /// Whether nothing is queued.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Datagrams dropped because they expired before they could be sent.
    #[must_use]
    pub const fn expired(&self) -> u64 {
        self.expired
    }

    /// Time to call [`Self::pop`] again, or `None` when the pacer is empty.
    pub fn next_release_us(&mut self, now_us: u64) -> Option<u64> {
        let head = self.head(now_us)?;
        Some(self.release_time(&head).max(now_us))
    }

    /// Removes and returns the next datagram if the limits allow it now.
    pub fn pop(&mut self, now_us: u64, limits: PacerLimits) -> Option<Datagram> {
        let head = self.head(now_us)?;
        if self.release_time(&head) > now_us {
            return None;
        }
        let mut bytes = head.payload_bytes.saturating_add(WIRE_HEADER_BYTES);
        if self.config.charge_airtime {
            bytes = bytes.saturating_add(AIRTIME_OVERHEAD_BYTES);
        }
        let byte_time = mul_div(bytes, 8_000_000, limits.rate_bps.max(1));
        let packet_time = div(1_000_000, limits.max_pps.max(1));
        let cost = byte_time.max(packet_time).max(1);

        // Unused time older than the burst window is forfeited.
        let floor = now_us.saturating_sub(self.config.burst_window_us);
        self.paid_us = self.paid_us.max(floor).saturating_add(cost);
        let paused = now_us.saturating_sub(self.last_pop_us) >= cost.max(1_000);
        self.burst = if paused {
            1
        } else {
            self.burst.saturating_add(1)
        };
        if self.burst >= self.config.max_burst_packets {
            self.paid_us = self.paid_us.max(now_us.saturating_add(cost).max(1_000));
            self.burst = 0;
        }
        self.last_pop_us = now_us;
        if head.payload_bytes < SMALL_PACKET_BYTES {
            let gap = div(1_000_000, limits.small_packet_pps.max(1));
            self.next_small_us = now_us.saturating_add(gap);
        }
        match head.priority {
            Priority::High => self.high.pop(),
            Priority::Normal => self.normal.pop(),
            Priority::Low => self.low.pop(),
        }
    }

    fn release_time(&self, d: &Datagram) -> u64 {
        if d.payload_bytes < SMALL_PACKET_BYTES {
            self.paid_us.max(self.next_small_us)
        } else {
            self.paid_us
        }
    }

    /// Highest-priority datagram, after dropping the ones that expired.
    fn head(&mut self, now_us: u64) -> Option<Datagram> {
        for q in [&mut self.high, &mut self.normal, &mut self.low] {
            while q.front().is_some_and(|d| d.expires_at_us <= now_us) {
                q.pop();
                self.expired = self.expired.saturating_add(1);
            }
        }
        self.high
            .front()
            .or_else(|| self.normal.front())
            .or_else(|| self.low.front())
            .copied()
    }
}
