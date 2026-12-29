// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Every arm of the benchmark: five baselines, Stormbreaker, and a fixed-ceiling oracle.

use std::fmt::Write;
use std::sync::{Arc, Mutex};

use stormbreaker::{AckedPacket, GroupKey, ScheduledTask, State, StormbreakerGroup};

use crate::baselines::{BaselineCbKind, CbDecision, CircuitBreaker};
use crate::types::{AckInfo, EcnMark, LossInfo};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arm {
    Baseline(BaselineCbKind),
    Stormbreaker,
    /// Caps the subject at a constant rate from the start. This is not a circuit breaker: it
    /// shows what any circuit breaker could achieve in a cell.
    FixedCap(u64),
}

impl Arm {
    pub fn all() -> Vec<Arm> {
        let mut v = BaselineCbKind::ALL.map(Arm::Baseline).to_vec();
        v.push(Arm::Stormbreaker);
        v
    }

    pub fn name(self) -> String {
        match self {
            Arm::Baseline(b) => b.name().to_string(),
            Arm::Stormbreaker => "Stormbreaker".to_string(),
            Arm::FixedCap(bps) => format!("FixedCap{}k", bps / 1_000),
        }
    }

    pub fn build(self) -> Box<dyn CircuitBreaker> {
        match self {
            Arm::Baseline(b) => b.build(),
            Arm::Stormbreaker => Box::new(StormbreakerArm::new()),
            Arm::FixedCap(bps) => Box::new(FixedCapCb(bps)),
        }
    }
}

struct FixedCapCb(u64);

impl CircuitBreaker for FixedCapCb {
    fn name(&self) -> &'static str {
        "FixedCap"
    }
    fn on_send(&mut self, _: u32, _: u64, _: usize, _: usize, _: usize, _: EcnMark, _: usize) {}
    fn on_ack(&mut self, _: &AckInfo, _: usize) {}
    fn on_loss(&mut self, _: &LossInfo, _: usize) {}
    fn on_timer(&mut self, _: u64, _: usize) {}
    fn decision(&self, _: u32, _: u64) -> CbDecision {
        CbDecision {
            rate_cap_bps: self.0 as f64,
            small_pps_cap: Some(1_200.0),
            pps_cap: Some(1_200.0),
            max_inflight_bytes: usize::MAX,
            bleach_ect1: true,
            clamped: true,
        }
    }
    fn is_clamped(&self) -> bool {
        true
    }
}

/// Drives a [`StormbreakerGroup`] through the [`CircuitBreaker`] trait.
pub struct StormbreakerArm {
    group: StormbreakerGroup<64>,
    task: Option<ScheduledTask>,
    /// Every input and the resulting limits, for replay by `conformance.ts`.
    record: Option<Arc<Mutex<String>>>,
}

impl Default for StormbreakerArm {
    fn default() -> Self {
        Self::new()
    }
}

impl StormbreakerArm {
    pub fn new() -> Self {
        Self {
            group: StormbreakerGroup::new(GroupKey {
                site: 1,
                interface: 1,
            }),
            task: None,
            record: None,
        }
    }

    pub fn recording(log: Arc<Mutex<String>>) -> Self {
        Self {
            record: Some(log),
            ..Self::new()
        }
    }

    fn log(&self, line: std::fmt::Arguments<'_>) {
        if let Some(r) = &self.record {
            let _ = writeln!(r.lock().expect("recorder"), "{line}");
        }
    }

    fn log_limits(&self, now_us: u64) {
        if self.record.is_none() {
            return;
        }
        let show = |v: Option<u64>| v.map_or("-".to_string(), |v| v.to_string());
        let g = self.group.breaker();
        let l = g.limits();
        let own = self.group.flow_limits(1, now_us);
        self.log(format_args!(
            "= {now_us} {:?} {} {} {} {} {} {} {} {} {} {}",
            g.state(),
            g.last_verdict()
                .map_or("-".to_string(), |v| format!("{v:?}")),
            show(g.min_rtt_us()),
            l.rate_bps,
            show(l.max_inflight_bytes),
            u8::from(l.bleach_ect1),
            u8::from(g.is_limiting()),
            own.rate_bps,
            show(own.max_inflight_bytes),
            own.small_packet_pps,
            own.max_pps
        ));
    }

    pub fn group(&self) -> &StormbreakerGroup<64> {
        &self.group
    }

    fn poll(&mut self) {
        if let Some(t) = self.group.poll_task() {
            self.task = Some(t);
        }
    }
}

impl CircuitBreaker for StormbreakerArm {
    fn name(&self) -> &'static str {
        "Stormbreaker"
    }

    fn on_flow_registered(&mut self, flow_id: u32) {
        self.log(format_args!("N {flow_id} 0"));
        self.group
            .add_flow(u64::from(flow_id), 0)
            .expect("scenario exceeds the group's flow table");
    }

    fn on_path_migration(&mut self, now_us: u64, _new_base_rtt_us: u64) {
        self.log(format_args!("P {now_us}"));
        self.group.on_path_change(now_us);
        self.poll();
    }

    fn on_forged_ack(&mut self, now_us: u64) {
        self.log(format_args!("F {now_us}"));
        self.group.on_forged_ack(now_us);
        self.poll();
    }

    fn on_send(
        &mut self,
        flow_id: u32,
        now_us: u64,
        _payload_bytes: usize,
        wire_bytes: usize,
        _airtime_bytes: usize,
        _ecn: EcnMark,
        _group_inflight_bytes: usize,
    ) {
        self.log(format_args!("S {flow_id} {now_us} {wire_bytes}"));
        self.group
            .on_send(u64::from(flow_id), now_us, wire_bytes as u64);
        self.poll();
    }

    fn on_ack(&mut self, ack: &AckInfo, _: usize) {
        let pkt = AckedPacket {
            sent_at_us: ack.send_time_us,
            wire_bytes: ack.wire_bytes as u64,
            ect1: ack.sent_ecn == EcnMark::Ect1,
            ce: ack.recv_ecn.is_ce(),
        };
        self.log(format_args!(
            "A {} {} {} {} {}",
            ack.ack_arrive_us,
            pkt.sent_at_us,
            pkt.wire_bytes,
            u8::from(pkt.ect1),
            u8::from(pkt.ce)
        ));
        self.group.on_ack(ack.ack_arrive_us, pkt);
        self.poll();
    }

    fn on_loss(&mut self, loss: &LossInfo, _: usize) {
        self.group
            .on_loss(loss.send_time_us, loss.wire_bytes as u64);
        self.log(format_args!("L {} {}", loss.send_time_us, loss.wire_bytes));
        self.poll();
    }

    fn on_timer(&mut self, now_us: u64, _: usize) {
        if let Some(t) = self.task.filter(|t| t.at_us <= now_us) {
            self.task = None;
            self.log(format_args!("T {now_us}"));
            self.group.run_task(now_us, t);
            self.poll();
            self.log_limits(now_us);
        }
    }

    fn group_rate_bps(&self, _now_us: u64) -> f64 {
        self.group.aggregate_limits().rate_bps as f64
    }

    fn splits_by_flow(&self) -> bool {
        true
    }

    fn decision(&self, flow_id: u32, now_us: u64) -> CbDecision {
        let l = self.group.flow_limits(u64::from(flow_id), now_us);
        CbDecision {
            rate_cap_bps: l.rate_bps as f64,
            small_pps_cap: Some(l.small_packet_pps as f64),
            pps_cap: Some(l.max_pps as f64),
            max_inflight_bytes: l.max_inflight_bytes.map_or(usize::MAX, |b| b as usize),
            bleach_ect1: l.bleach_ect1,
            clamped: self.is_clamped(),
        }
    }

    fn state_label(&self) -> &'static str {
        match self.group.breaker().state() {
            State::Open => "Open",
            State::Probing => "Probing",
            State::Clamped => "Clamped",
            State::Bleached => "Bleached",
            State::Blackhole => "Blackhole",
        }
    }

    /// Counts every tick on which Stormbreaker holds the sender back, including the diagnostic cut
    /// and a binding startup envelope.
    fn is_clamped(&self) -> bool {
        self.group.breaker().is_limiting()
    }
}

/// Drives a `NativePacer` with a fixed mix of sizes, priorities, lifetimes, and limits.
pub fn record_pacer(steps: u64) -> String {
    use stormbreaker::{Datagram, NativePacer, PacerConfig, PacerLimits, Priority};
    let mut rng = crate::rng::DetRng::from_seed(0x9ACE);
    let mut pacer = NativePacer::<8>::new(PacerConfig::default());
    let mut out = String::from("# NativePacer\n");
    let mut now = 0u64;
    for token in 0..steps {
        now += [0, 50, 200, 900, 7_000][rng.next_usize(5)];
        let (name, priority) = [
            ("High", Priority::High),
            ("Normal", Priority::Normal),
            ("Low", Priority::Low),
        ][rng.next_usize(3)];
        let d = Datagram {
            token,
            payload_bytes: [40, 64, 299, 300, 1_200][rng.next_usize(5)],
            priority,
            expires_at_us: now + [1, 3_000, 40_000, 1_000_000][rng.next_usize(4)],
        };
        let ok = pacer.enqueue(d);
        let _ = writeln!(
            out,
            "E {token} {} {name} {} {}",
            d.payload_bytes,
            d.expires_at_us,
            u8::from(ok)
        );
        let l = PacerLimits {
            rate_bps: [24_000, 64_000, 3_500_000, 80_000_000][rng.next_usize(4)],
            small_packet_pps: [5, 1_200][rng.next_usize(2)],
            max_pps: [300, 12_000][rng.next_usize(2)],
        };
        for _ in 0..rng.next_usize(3) {
            let popped = pacer
                .pop(now, l)
                .map_or("-".to_string(), |d| d.token.to_string());
            let next = pacer
                .next_release_us(now)
                .map_or("-".to_string(), |t| t.to_string());
            let _ = writeln!(
                out,
                "D {now} {} {} {} {popped} {next} {}",
                l.rate_bps,
                l.small_packet_pps,
                l.max_pps,
                pacer.expired()
            );
        }
    }
    out
}

/// One phase of [`record_script`].
struct Phase {
    ms: u64,
    app_bps: u64,
    rtt_us: u64,
    /// Queueing delay at the start of the phase, and its change per second.
    queue_us: u64,
    queue_slope_us: i64,
    /// Percent of packets lost and marked.
    loss_pct: u64,
    ce_pct: u64,
}

/// Records scripted conditions that the simulator rarely produces: bleaching without a clamp, long
/// idle periods, path changes, forged acknowledgements, slow and fast queue drains, and low rates.
pub fn record_script() -> String {
    let log = Arc::new(Mutex::new(String::new()));
    let phase = |ms, app_bps, queue_us, queue_slope_us, loss_pct, ce_pct| Phase {
        ms,
        app_bps,
        rtt_us: 20_000,
        queue_us,
        queue_slope_us,
        loss_pct,
        ce_pct,
    };
    let mut scripts = vec![
        vec![
            phase(1_000, 15_000_000, 0, 0, 0, 100),
            phase(12_000, 500_000, 0, 0, 0, 0),
            phase(1_000, 15_000_000, 0, 0, 0, 100),
            phase(70_000, 500_000, 0, 0, 0, 5),
        ],
        vec![
            phase(2_000, 3_000_000, 0, 0, 0, 0),
            phase(40_000, 3_000_000, 400_000, 0, 0, 0),
            phase(7_000, 0, 0, 0, 0, 0),
            phase(3_000, 60_000, 0, 0, 0, 0),
        ],
        vec![
            phase(1_000, 40_000_000, 0, 0, 0, 0),
            phase(3_000, 40_000_000, 0, 0, 70, 0),
            phase(3_000, 1_000_000, 0, 0, 0, 0),
            phase(3_000, 100_000, 0, 0, 100, 0),
            phase(2_000, 100_000, 0, 0, 0, 0),
        ],
    ];
    // Vary drain speed, loss, marking, rate, and round-trip time around the decision thresholds.
    let mut rng = crate::rng::DetRng::from_seed(0x5C21);
    for _ in 0..200 {
        let rtt_us = [20_000, 60_000, 280_000, 330_000, 700_000][rng.next_usize(5)];
        let phases = 3 + rng.next_usize(4);
        scripts.push(
            (0..phases)
                .map(|_| Phase {
                    ms: rng.range_u64(300, 9_000),
                    app_bps: [90_000, 700_000, 2_000_000, 9_000_000, 30_000_000][rng.next_usize(5)],
                    rtt_us,
                    queue_us: [0, 24_000, 29_000, 160_000, 450_000, 1_500_000][rng.next_usize(6)],
                    queue_slope_us: [0, 0, -60_000, -270_000, -330_000, 50_000][rng.next_usize(6)],
                    loss_pct: [0, 0, 4, 6, 11, 40, 55, 80, 100][rng.next_usize(9)],
                    ce_pct: [0, 0, 11, 30, 55, 100][rng.next_usize(6)],
                })
                .collect(),
        );
    }

    for (i, script) in scripts.iter().enumerate() {
        let mut cb = StormbreakerArm::recording(Arc::clone(&log));
        cb.log(format_args!("# script {i}"));
        cb.on_flow_registered(1);
        cb.on_flow_registered(2);
        let mut events: std::collections::BTreeMap<(u64, u64), (u64, bool, EcnMark)> =
            std::collections::BTreeMap::new();
        let (mut now, mut next_send, mut pn) = (0u64, 0u64, 0u64);
        for (k, p) in script.iter().enumerate() {
            let start = now;
            if i > 2 && k > 0 {
                match rng.next_usize(12) {
                    0 => cb.on_path_migration(now, p.rtt_us),
                    1 => cb.on_forged_ack(now),
                    _ => {}
                }
            }
            while now < start + p.ms * 1_000 {
                while let Some((&key, &(sent, ok, recv))) = events.first_key_value() {
                    if key.0 > now {
                        break;
                    }
                    events.remove(&key);
                    let sent_ecn = if recv == EcnMark::NotEct {
                        EcnMark::NotEct
                    } else {
                        EcnMark::Ect1
                    };
                    if ok {
                        cb.on_ack(
                            &AckInfo {
                                flow_id: 1,
                                pn: key.1,
                                send_time_us: sent,
                                recv_time_us: now,
                                ack_arrive_us: now,
                                payload_bytes: 1_200,
                                wire_bytes: 1_248,
                                airtime_bytes: 1_312,
                                sent_ecn,
                                recv_ecn: recv,
                                is_idr: false,
                                spoofed: false,
                            },
                            0,
                        );
                    } else {
                        cb.on_loss(
                            &LossInfo {
                                flow_id: 1,
                                pn: key.1,
                                send_time_us: sent,
                                detect_time_us: now,
                                payload_bytes: 1_200,
                                wire_bytes: 1_248,
                                airtime_bytes: 1_312,
                                sent_ecn,
                            },
                            0,
                        );
                    }
                }
                let limits = cb.group.aggregate_limits();
                next_send = next_send.max(now.saturating_sub(10_000));
                while p.app_bps > 0 && next_send <= now {
                    let drift = p.queue_slope_us * (now - start) as i64 / 1_000_000;
                    let queue = p.queue_us.saturating_add_signed(drift).min(2_000_000);
                    let ok = rng.next_usize(100) as u64 >= p.loss_pct;
                    let recv = if limits.bleach_ect1 {
                        EcnMark::NotEct
                    } else if (rng.next_usize(100) as u64) < p.ce_pct {
                        EcnMark::Ce
                    } else {
                        EcnMark::Ect1
                    };
                    pn += 1;
                    cb.on_send(1 + (pn % 5 == 0) as u32, now, 1_200, 1_248, 1_312, recv, 0);
                    events.insert((now + p.rtt_us + queue, pn), (now, ok, recv));
                    next_send += 1_248 * 8_000_000 / limits.rate_bps.min(p.app_bps);
                }
                cb.on_timer(now, 0);
                now += 1_000;
            }
        }
    }
    Arc::try_unwrap(log)
        .expect("recorder is still shared")
        .into_inner()
        .expect("recorder")
}
