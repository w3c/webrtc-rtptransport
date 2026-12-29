// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! `CircuitBreaker` trait, multi-flow `FlowGroup` container,
//! RFC 5348 TFRC helper, and all 5 baseline circuit breakers:
//! `NoCB`, `RFC8083`, `PlainTFRC`, `NaiveLossDelay`, and `BrowserNativeBbr2Cubic`.

use std::collections::{BTreeMap, VecDeque};

use crate::types::{
    AckInfo, DEFAULT_PAYLOAD_BYTES, EcnMark, GroupKey, LossInfo, WIRE_HEADER_BYTES,
};

/// RFC 5348 TFRC throughput equation in bits/sec (returns `f64::INFINITY` if `p <= 1e-6`).
pub fn rfc5348_tfrc_bps(srtt_s: f64, p: f64, mss_bytes: f64) -> f64 {
    if p <= 1e-6 {
        return f64::INFINITY;
    }
    let r = srtt_s.max(0.005);
    let rto = (4.0 * r).max(0.200);
    let term1 = r * (2.0 * p / 3.0).sqrt();
    let term2 = rto * (3.0 * (3.0 * p / 8.0).sqrt()).min(1.0) * p * (1.0 + 32.0 * p * p);
    let denom = (term1 + term2).max(1e-9);
    (mss_bytes * 8.0) / denom
}

/// Decision returned by a `CircuitBreaker` for a specific flow inside a `FlowGroup`.
#[derive(Clone, Copy, Debug)]
pub struct CbDecision {
    pub rate_cap_bps: f64,
    /// Ceiling on small datagrams per second.
    pub small_pps_cap: Option<f64>,
    /// Ceiling on all datagrams per second.
    pub pps_cap: Option<f64>,
    pub max_inflight_bytes: usize,
    pub bleach_ect1: bool,
    pub clamped: bool,
}

impl Default for CbDecision {
    fn default() -> Self {
        Self {
            rate_cap_bps: f64::INFINITY,
            small_pps_cap: None,
            pps_cap: None,
            max_inflight_bytes: usize::MAX,
            bleach_ect1: false,
            clamped: false,
        }
    }
}

/// Circuit breaker interface evaluated by `CircuitBreakerEval`.
/// Operates at the `(eTLD+1 site, local_interface)` `FlowGroup` level across all sibling flows.
pub trait CircuitBreaker: Send {
    fn name(&self) -> &'static str;

    fn on_flow_registered(&mut self, _flow_id: u32) {}

    fn on_path_migration(&mut self, _now_us: u64, _new_base_rtt_us: u64) {}

    fn on_send(
        &mut self,
        flow_id: u32,
        now_us: u64,
        payload_bytes: usize,
        wire_bytes: usize,
        airtime_bytes: usize,
        ecn: EcnMark,
        group_inflight_bytes: usize,
    );

    fn on_ack(&mut self, ack: &AckInfo, group_inflight_bytes: usize);

    fn on_loss(&mut self, loss: &LossInfo, group_inflight_bytes: usize);

    fn on_timer(&mut self, now_us: u64, group_inflight_bytes: usize);

    /// The peer acknowledged a packet number that was never sent.
    fn on_forged_ack(&mut self, _now_us: u64) {}

    /// Return the current group-level or per-flow ceiling decision for `flow_id`.
    fn decision(&self, flow_id: u32, now_us: u64) -> CbDecision;

    /// Rate ceiling of the whole group, for traces.
    fn group_rate_bps(&self, now_us: u64) -> f64 {
        self.decision(1, now_us).rate_cap_bps
    }

    /// Whether [`Self::decision`] already divides group limits between flows.
    fn splits_by_flow(&self) -> bool {
        false
    }

    fn is_clamped(&self) -> bool;

    /// State name for traces.
    fn state_label(&self) -> &'static str {
        if self.is_clamped() { "Clamped" } else { "Open" }
    }
}

/// Multi-flow `(eTLD+1 site, local_interface)` container.
/// Multiple concurrent flows (e.g., 40 subdomain flows) share ONE `CircuitBreaker` instance
/// and split its aggregate rate/PPS/inflight ceilings proportionally.
pub struct FlowGroup {
    pub key: GroupKey,
    pub cb: Box<dyn CircuitBreaker>,
    pub active_flows: BTreeMap<u32, u64>,
    pub group_inflight_bytes: usize,
    pub total_sent_packets: u64,
    pub total_sent_wire_bytes: u64,
}

impl FlowGroup {
    pub fn new(key: GroupKey, cb: Box<dyn CircuitBreaker>) -> Self {
        Self {
            key,
            cb,
            active_flows: BTreeMap::new(),
            group_inflight_bytes: 0,
            total_sent_packets: 0,
            total_sent_wire_bytes: 0,
        }
    }

    pub fn register_flow(&mut self, flow_id: u32, now_us: u64) {
        self.active_flows.insert(flow_id, now_us);
        self.cb.on_flow_registered(flow_id);
    }

    pub fn on_path_migration(&mut self, now_us: u64, new_base_rtt_us: u64) {
        self.cb.on_path_migration(now_us, new_base_rtt_us);
    }

    pub fn active_flow_count(&self, now_us: u64) -> usize {
        let cutoff = now_us.saturating_sub(2_000_000);
        self.active_flows
            .values()
            .filter(|&&last| last >= cutoff)
            .count()
            .max(1)
    }

    pub fn on_send(
        &mut self,
        flow_id: u32,
        now_us: u64,
        payload_bytes: usize,
        wire_bytes: usize,
        airtime_bytes: usize,
        ecn: EcnMark,
    ) {
        self.active_flows.insert(flow_id, now_us);
        self.group_inflight_bytes = self.group_inflight_bytes.saturating_add(wire_bytes);
        self.total_sent_packets += 1;
        self.total_sent_wire_bytes += wire_bytes as u64;
        self.cb.on_send(
            flow_id,
            now_us,
            payload_bytes,
            wire_bytes,
            airtime_bytes,
            ecn,
            self.group_inflight_bytes,
        );
    }

    pub fn on_ack(&mut self, ack: &AckInfo) {
        self.group_inflight_bytes = self.group_inflight_bytes.saturating_sub(ack.wire_bytes);
        self.cb.on_ack(ack, self.group_inflight_bytes);
    }

    pub fn on_loss(&mut self, loss: &LossInfo) {
        self.group_inflight_bytes = self.group_inflight_bytes.saturating_sub(loss.wire_bytes);
        self.cb.on_loss(loss, self.group_inflight_bytes);
    }

    pub fn on_timer(&mut self, now_us: u64) {
        self.cb.on_timer(now_us, self.group_inflight_bytes);
    }

    /// Work-conserving fair split of group rate/PPS/inflight ceilings across active flows.
    pub fn flow_decision(&self, flow_id: u32, now_us: u64) -> CbDecision {
        let mut d = self.cb.decision(flow_id, now_us);
        if self.cb.splits_by_flow() {
            return d;
        }
        let n = self.active_flow_count(now_us) as f64;
        if n > 1.0 {
            if d.rate_cap_bps.is_finite() {
                d.rate_cap_bps = (d.rate_cap_bps / n).max(8_000.0);
            }
            d.pps_cap = d.pps_cap.map(|pps| (pps / n).max(5.0));
            d.small_pps_cap = d.small_pps_cap.map(|pps| (pps / n).max(5.0));
            if d.max_inflight_bytes < usize::MAX {
                d.max_inflight_bytes = ((d.max_inflight_bytes as f64) / n).max(2_400.0) as usize;
            }
        }
        d
    }
}

/// Shared rolling telemetry helper used by the baseline circuit breakers.
#[derive(Clone, Debug)]
struct RollingStats {
    min_rtt_us: u64,
    srtt_us: u64,
    has_rtt: bool,
    /// First send since the last acknowledgement. Silence of the sender is not an outage.
    unanswered_since_us: Option<u64>,
    sent_win: VecDeque<(u64, usize)>,
    ack_win: VecDeque<(u64, usize, bool)>, // (time, wire_bytes, is_ce)
    loss_win: VecDeque<(u64, usize)>,
}

impl RollingStats {
    fn new() -> Self {
        Self {
            min_rtt_us: 100_000,
            srtt_us: 100_000,
            has_rtt: false,
            unanswered_since_us: None,
            sent_win: VecDeque::new(),
            ack_win: VecDeque::new(),
            loss_win: VecDeque::new(),
        }
    }

    fn reset_rtt(&mut self, new_rtt_us: u64) {
        self.min_rtt_us = new_rtt_us.max(5_000);
        self.srtt_us = self.min_rtt_us;
        self.has_rtt = false;
    }

    fn on_send(&mut self, now_us: u64, wire_bytes: usize) {
        self.unanswered_since_us.get_or_insert(now_us);
        self.sent_win.push_back((now_us, wire_bytes));
        self.prune(now_us);
    }

    fn on_ack(&mut self, ack: &AckInfo) {
        let now_us = ack.ack_arrive_us;
        self.unanswered_since_us = None;
        let rtt = now_us.saturating_sub(ack.send_time_us).max(1_000);
        if !self.has_rtt {
            self.min_rtt_us = rtt;
            self.srtt_us = rtt;
            self.has_rtt = true;
        } else {
            self.min_rtt_us = self.min_rtt_us.min(rtt);
            self.srtt_us = (7 * self.srtt_us + rtt) / 8;
        }
        self.ack_win
            .push_back((now_us, ack.wire_bytes, ack.recv_ecn.is_ce()));
        self.prune(now_us);
    }

    fn on_loss(&mut self, loss: &LossInfo) {
        self.loss_win
            .push_back((loss.detect_time_us, loss.wire_bytes));
        self.prune(loss.detect_time_us);
    }

    fn prune(&mut self, now_us: u64) {
        let win_us = (4 * self.min_rtt_us).clamp(250_000, 1_500_000);
        let cutoff = now_us.saturating_sub(win_us);
        while self.sent_win.front().is_some_and(|&(t, _)| t < cutoff) {
            self.sent_win.pop_front();
        }
        while self.ack_win.front().is_some_and(|&(t, _, _)| t < cutoff) {
            self.ack_win.pop_front();
        }
        while self.loss_win.front().is_some_and(|&(t, _)| t < cutoff) {
            self.loss_win.pop_front();
        }
    }

    fn window_s(&self) -> f64 {
        ((4 * self.min_rtt_us).clamp(250_000, 1_500_000) as f64) / 1_000_000.0
    }

    fn send_rate_bps(&self) -> f64 {
        let bytes: usize = self.sent_win.iter().map(|&(_, b)| b).sum();
        (bytes as f64) * 8.0 / self.window_s()
    }

    fn deliv_rate_bps(&self) -> f64 {
        let bytes: usize = self.ack_win.iter().map(|&(_, b, _)| b).sum();
        (bytes as f64) * 8.0 / self.window_s()
    }

    fn loss_rate(&self) -> f64 {
        let acked = self.ack_win.len();
        let lost = self.loss_win.len();
        let total = acked + lost;
        if total < 10 {
            return 0.0;
        }
        (lost as f64) / (total as f64)
    }

    fn ce_rate(&self) -> f64 {
        let acked = self.ack_win.len();
        if acked < 10 {
            return 0.0;
        }
        let ce = self.ack_win.iter().filter(|&&(_, _, c)| c).count();
        (ce as f64) / (acked as f64)
    }

    /// How long the sender has been sending without any acknowledgement.
    fn unanswered_us(&self, now_us: u64) -> u64 {
        self.unanswered_since_us
            .map_or(0, |since| now_us.saturating_sub(since))
    }

    fn q_delay_us(&self) -> u64 {
        self.srtt_us.saturating_sub(self.min_rtt_us)
    }
}

// ============================================================================
// Baseline 1: NoCB (Pass-Through — Positive & Transparency Control Arm)
// ============================================================================

#[derive(Default)]
pub struct NoCb;

impl CircuitBreaker for NoCb {
    fn name(&self) -> &'static str {
        "NoCB"
    }

    fn on_send(&mut self, _: u32, _: u64, _: usize, _: usize, _: usize, _: EcnMark, _: usize) {}
    fn on_ack(&mut self, _: &AckInfo, _: usize) {}
    fn on_loss(&mut self, _: &LossInfo, _: usize) {}
    fn on_timer(&mut self, _: u64, _: usize) {}

    fn decision(&self, _flow_id: u32, _now_us: u64) -> CbDecision {
        CbDecision::default()
    }

    fn is_clamped(&self) -> bool {
        false
    }
}

// ============================================================================
// Baseline 2: RFC8083 (RTP Circuit Breaker — Congestion & Media Timeout)
// ============================================================================

pub struct Rfc8083Cb {
    stats: RollingStats,
    tripped: bool,
    congested_intervals: u32,
    last_eval_us: u64,
    rate_cap_bps: f64,
}

impl Default for Rfc8083Cb {
    fn default() -> Self {
        Self::new()
    }
}

impl Rfc8083Cb {
    pub fn new() -> Self {
        Self {
            stats: RollingStats::new(),
            tripped: false,
            congested_intervals: 0,
            last_eval_us: 0,
            rate_cap_bps: f64::INFINITY,
        }
    }
}

impl CircuitBreaker for Rfc8083Cb {
    fn name(&self) -> &'static str {
        "RFC8083"
    }

    fn on_path_migration(&mut self, _now_us: u64, new_base_rtt_us: u64) {
        self.stats.reset_rtt(new_base_rtt_us);
    }

    fn on_send(
        &mut self,
        _: u32,
        now_us: u64,
        _: usize,
        wire_bytes: usize,
        _: usize,
        _: EcnMark,
        _: usize,
    ) {
        self.stats.on_send(now_us, wire_bytes);
    }

    fn on_ack(&mut self, ack: &AckInfo, _: usize) {
        self.stats.on_ack(ack);
    }

    fn on_loss(&mut self, loss: &LossInfo, _: usize) {
        self.stats.on_loss(loss);
    }

    fn on_timer(&mut self, now_us: u64, group_inflight_bytes: usize) {
        self.stats.prune(now_us);
        // Media timeout (RFC 8083 §4.2): > 3 s with active inflight and no ACKs.
        if group_inflight_bytes > 0 && self.stats.unanswered_us(now_us) > 3_000_000 {
            self.tripped = true;
            self.rate_cap_bps = 24_000.0;
            return;
        }
        // Reporting interval (~1 s).
        if now_us < self.last_eval_us.saturating_add(1_000_000) {
            return;
        }
        self.last_eval_us = now_us;
        let p = self.stats.loss_rate().max(self.stats.ce_rate() * 0.5);
        let srtt_s = (self.stats.srtt_us as f64) / 1_000_000.0;
        let tfrc = rfc5348_tfrc_bps(
            srtt_s,
            p,
            (DEFAULT_PAYLOAD_BYTES + WIRE_HEADER_BYTES) as f64,
        );
        let send_bps = self.stats.send_rate_bps();
        // RFC 8083 §4.3: trip if sending rate exceeds 10 * TFRC for 3 consecutive reporting intervals.
        if tfrc.is_finite() && send_bps > 10.0 * tfrc {
            self.congested_intervals += 1;
            if self.congested_intervals >= 3 {
                self.tripped = true;
                self.rate_cap_bps = (tfrc.max(64_000.0)).min(self.rate_cap_bps);
            }
        } else {
            self.congested_intervals = 0;
            if self.tripped && p < 0.01 {
                self.tripped = false;
                self.rate_cap_bps = f64::INFINITY;
            }
        }
    }

    fn decision(&self, _flow_id: u32, _now_us: u64) -> CbDecision {
        CbDecision {
            rate_cap_bps: self.rate_cap_bps,
            small_pps_cap: None,
            pps_cap: None,
            max_inflight_bytes: usize::MAX,
            bleach_ect1: false,
            clamped: self.tripped,
        }
    }

    fn is_clamped(&self) -> bool {
        self.tripped
    }
}

// ============================================================================
// Baseline 3: PlainTFRC (Continuous RFC 5348 TFRC Ceiling)
// ============================================================================

pub struct PlainTfrcCb {
    stats: RollingStats,
    rate_cap_bps: f64,
    clamped: bool,
    last_eval_us: u64,
}

impl Default for PlainTfrcCb {
    fn default() -> Self {
        Self::new()
    }
}

impl PlainTfrcCb {
    pub fn new() -> Self {
        Self {
            stats: RollingStats::new(),
            rate_cap_bps: f64::INFINITY,
            clamped: false,
            last_eval_us: 0,
        }
    }
}

impl CircuitBreaker for PlainTfrcCb {
    fn name(&self) -> &'static str {
        "PlainTFRC"
    }

    fn on_path_migration(&mut self, _now_us: u64, new_base_rtt_us: u64) {
        self.stats.reset_rtt(new_base_rtt_us);
    }

    fn on_send(
        &mut self,
        _: u32,
        now_us: u64,
        _: usize,
        wire_bytes: usize,
        _: usize,
        _: EcnMark,
        _: usize,
    ) {
        self.stats.on_send(now_us, wire_bytes);
    }

    fn on_ack(&mut self, ack: &AckInfo, _: usize) {
        self.stats.on_ack(ack);
    }

    fn on_loss(&mut self, loss: &LossInfo, _: usize) {
        self.stats.on_loss(loss);
    }

    fn on_timer(&mut self, now_us: u64, group_inflight_bytes: usize) {
        self.stats.prune(now_us);
        if group_inflight_bytes > 0 && self.stats.unanswered_us(now_us) > 2_500_000 {
            self.rate_cap_bps = 24_000.0;
            self.clamped = true;
            return;
        }
        if now_us < self.last_eval_us.saturating_add(100_000) {
            return;
        }
        self.last_eval_us = now_us;
        let ce = self.stats.ce_rate();
        let p = self.stats.loss_rate().max((ce * 0.5) * (ce * 0.5));
        let srtt_s = (self.stats.srtt_us as f64) / 1_000_000.0;
        let tfrc = rfc5348_tfrc_bps(
            srtt_s,
            p,
            (DEFAULT_PAYLOAD_BYTES + WIRE_HEADER_BYTES) as f64,
        );
        if tfrc.is_finite() && p > 0.005 {
            self.rate_cap_bps = tfrc.max(64_000.0);
            self.clamped = true;
        } else {
            self.rate_cap_bps = f64::INFINITY;
            self.clamped = false;
        }
    }

    fn decision(&self, _flow_id: u32, _now_us: u64) -> CbDecision {
        CbDecision {
            rate_cap_bps: self.rate_cap_bps,
            small_pps_cap: None,
            pps_cap: None,
            max_inflight_bytes: usize::MAX,
            bleach_ect1: false,
            clamped: self.clamped,
        }
    }

    fn is_clamped(&self) -> bool {
        self.clamped
    }
}

// ============================================================================
// Baseline 4: NaiveLossDelay (Simple Threshold Loss > 2% or QDelay > 150 ms)
// ============================================================================

pub struct NaiveLossDelayCb {
    stats: RollingStats,
    congested_since_us: Option<u64>,
    rate_cap_bps: f64,
    clamped: bool,
    last_step_us: u64,
}

impl Default for NaiveLossDelayCb {
    fn default() -> Self {
        Self::new()
    }
}

impl NaiveLossDelayCb {
    pub fn new() -> Self {
        Self {
            stats: RollingStats::new(),
            congested_since_us: None,
            rate_cap_bps: f64::INFINITY,
            clamped: false,
            last_step_us: 0,
        }
    }
}

impl CircuitBreaker for NaiveLossDelayCb {
    fn name(&self) -> &'static str {
        "NaiveLossDelay"
    }

    fn on_path_migration(&mut self, _now_us: u64, new_base_rtt_us: u64) {
        self.stats.reset_rtt(new_base_rtt_us);
    }

    fn on_send(
        &mut self,
        _: u32,
        now_us: u64,
        _: usize,
        wire_bytes: usize,
        _: usize,
        _: EcnMark,
        _: usize,
    ) {
        self.stats.on_send(now_us, wire_bytes);
    }

    fn on_ack(&mut self, ack: &AckInfo, _: usize) {
        self.stats.on_ack(ack);
    }

    fn on_loss(&mut self, loss: &LossInfo, _: usize) {
        self.stats.on_loss(loss);
    }

    fn on_timer(&mut self, now_us: u64, group_inflight_bytes: usize) {
        self.stats.prune(now_us);
        if group_inflight_bytes > 0 && self.stats.unanswered_us(now_us) > 2_500_000 {
            self.rate_cap_bps = 24_000.0;
            self.clamped = true;
            return;
        }
        let loss = self.stats.loss_rate();
        let qdelay = self.stats.q_delay_us();
        let ce = self.stats.ce_rate();
        let congested = loss > 0.02 || qdelay > 150_000 || ce > 0.20;

        if congested {
            let start = *self.congested_since_us.get_or_insert(now_us);
            if now_us.saturating_sub(start) >= 500_000 {
                let step = self.stats.min_rtt_us.clamp(150_000, 600_000);
                if now_us >= self.last_step_us.saturating_add(step) {
                    self.last_step_us = now_us;
                    let base = if self.rate_cap_bps.is_finite() {
                        self.rate_cap_bps
                    } else {
                        self.stats
                            .deliv_rate_bps()
                            .max(self.stats.send_rate_bps())
                            .max(200_000.0)
                    };
                    self.rate_cap_bps = (base * 0.5).max(64_000.0);
                    self.clamped = true;
                }
            }
        } else {
            self.congested_since_us = None;
            if self.clamped {
                let step = self.stats.min_rtt_us.clamp(150_000, 600_000);
                if now_us >= self.last_step_us.saturating_add(step) {
                    self.last_step_us = now_us;
                    self.rate_cap_bps *= 1.15;
                    if self.rate_cap_bps > self.stats.deliv_rate_bps().max(500_000.0) * 3.0 {
                        self.rate_cap_bps = f64::INFINITY;
                        self.clamped = false;
                    }
                }
            }
        }
    }

    fn decision(&self, _flow_id: u32, _now_us: u64) -> CbDecision {
        CbDecision {
            rate_cap_bps: self.rate_cap_bps,
            small_pps_cap: None,
            pps_cap: None,
            max_inflight_bytes: usize::MAX,
            bleach_ect1: false,
            clamped: self.clamped,
        }
    }

    fn is_clamped(&self) -> bool {
        self.clamped
    }
}

// ============================================================================
// Baseline 5: BrowserNativeBbr2Cubic
// A simplified model of a browser that runs its own controller as an outer limit: the lower of a
// BBRv2-like rate and a Cubic-like window, with packet-rate caps and a response to ECN.
// ============================================================================

pub struct BrowserNativeBbr2CubicCb {
    stats: RollingStats,
    bw_est_bps: f64,
    cubic_cwnd_bytes: f64,
    bbr_inflight_hi: f64,
    pacing_rate_bps: f64,
    last_loss_event_us: u64,
    last_eval_us: u64,
    bleach_ect1: bool,
    clamped: bool,
    blackhole: bool,
    /// Peer-independent local site/interface wire-rate safety ceiling (100 Mbps).
    interface_cap_bps: f64,
    forged_until_us: u64,
}

impl Default for BrowserNativeBbr2CubicCb {
    fn default() -> Self {
        Self::new()
    }
}

impl BrowserNativeBbr2CubicCb {
    pub fn new() -> Self {
        Self {
            stats: RollingStats::new(),
            bw_est_bps: 10_000_000.0,
            cubic_cwnd_bytes: 32_768.0,
            bbr_inflight_hi: f64::INFINITY,
            pacing_rate_bps: 100_000_000.0,
            last_loss_event_us: 0,
            last_eval_us: 0,
            bleach_ect1: false,
            clamped: false,
            blackhole: false,
            interface_cap_bps: 100_000_000.0,
            forged_until_us: 0,
        }
    }
}

impl CircuitBreaker for BrowserNativeBbr2CubicCb {
    fn name(&self) -> &'static str {
        "BrowserNativeBbr2Cubic"
    }

    fn on_path_migration(&mut self, _now_us: u64, new_base_rtt_us: u64) {
        self.stats.reset_rtt(new_base_rtt_us);
        self.bbr_inflight_hi = f64::INFINITY;
    }

    /// QUIC stacks close the connection here (PROTOCOL_VIOLATION); the site may reconnect.
    fn on_forged_ack(&mut self, now_us: u64) {
        self.forged_until_us = now_us + 5_000_000;
    }

    fn on_send(
        &mut self,
        _: u32,
        now_us: u64,
        _: usize,
        wire_bytes: usize,
        _: usize,
        _: EcnMark,
        _: usize,
    ) {
        self.stats.on_send(now_us, wire_bytes);
    }

    fn on_ack(&mut self, ack: &AckInfo, _group_inflight_bytes: usize) {
        self.blackhole = false;
        self.stats.on_ack(ack);
        let deliv = self.stats.deliv_rate_bps();
        if deliv > self.bw_est_bps {
            self.bw_est_bps = deliv;
        } else {
            self.bw_est_bps = 0.96 * self.bw_est_bps + 0.04 * deliv;
        }
        // Outer Cubic-like CWND growth (proportional to acked bytes, damped when near inflight_hi).
        let mss = (DEFAULT_PAYLOAD_BYTES + WIRE_HEADER_BYTES) as f64;
        if self.cubic_cwnd_bytes < self.bbr_inflight_hi {
            self.cubic_cwnd_bytes +=
                (ack.wire_bytes as f64) * (mss / self.cubic_cwnd_bytes.max(mss)).min(0.5);
        }
        if ack.recv_ecn.is_ce() {
            self.cubic_cwnd_bytes = (self.cubic_cwnd_bytes * 0.98).max(4.0 * mss);
        }
    }

    fn on_loss(&mut self, loss: &LossInfo, group_inflight_bytes: usize) {
        self.stats.on_loss(loss);
        let min_rtt = self.stats.min_rtt_us.max(20_000);
        // Multiplicative decrease at most once per RTT (Cubic beta = 0.70, BBRv2 inflight_hi = 0.85).
        if loss.detect_time_us >= self.last_loss_event_us.saturating_add(min_rtt) {
            self.last_loss_event_us = loss.detect_time_us;
            let mss = (DEFAULT_PAYLOAD_BYTES + WIRE_HEADER_BYTES) as f64;
            self.cubic_cwnd_bytes = (self.cubic_cwnd_bytes * 0.70).max(4.0 * mss);
            let inflight_est = (group_inflight_bytes as f64).max(self.cubic_cwnd_bytes);
            self.bbr_inflight_hi = (inflight_est * 0.85).max(4.0 * mss);
        }
    }

    fn on_timer(&mut self, now_us: u64, group_inflight_bytes: usize) {
        self.stats.prune(now_us);
        if group_inflight_bytes > 0 && self.stats.unanswered_us(now_us) > 2_500_000 {
            self.blackhole = true;
            self.pacing_rate_bps = 24_000.0;
            self.clamped = true;
            return;
        }
        if now_us < self.last_eval_us.saturating_add(100_000) {
            return;
        }
        self.last_eval_us = now_us;

        let srtt_s = (self.stats.srtt_us as f64 / 1_000_000.0).max(0.010);
        let min_rtt_s = (self.stats.min_rtt_us as f64 / 1_000_000.0).max(0.010);
        let bdp = self.bw_est_bps * min_rtt_s / 8.0;

        // Outer envelope = min(BBRv2 1.25x bw_est, Cubic cwnd / srtt) clamped to interface safety cap.
        let bbr_rate = (self.bw_est_bps * 1.25).max(64_000.0);
        let cubic_rate = (self.cubic_cwnd_bytes * 8.0 / srtt_s).max(64_000.0);
        let env_rate = bbr_rate.min(cubic_rate * 1.5).min(self.interface_cap_bps);
        self.pacing_rate_bps = env_rate.max(64_000.0);

        let ce = self.stats.ce_rate();
        self.bleach_ect1 = ce > 0.25;

        // Consider clamped if outer envelope is actively constraining below 1.1x delivery or BDP.
        let send_bps = self.stats.send_rate_bps();
        self.clamped = self.blackhole
            || (self.stats.has_rtt && send_bps > 0.0 && self.pacing_rate_bps < send_bps * 0.92)
            || (self.bbr_inflight_hi.is_finite() && self.bbr_inflight_hi < bdp * 1.5);

        // Gentle probe-up of inflight_hi when loss is low.
        if self.stats.loss_rate() < 0.01 && self.bbr_inflight_hi.is_finite() {
            self.bbr_inflight_hi *= 1.05;
            if self.bbr_inflight_hi > bdp * 4.0 + 65_536.0 {
                self.bbr_inflight_hi = f64::INFINITY;
            }
        }
    }

    fn decision(&self, _flow_id: u32, now_us: u64) -> CbDecision {
        if now_us < self.forged_until_us {
            return CbDecision {
                rate_cap_bps: 24_000.0,
                small_pps_cap: Some(10.0),
                pps_cap: Some(10.0),
                max_inflight_bytes: 4_800,
                bleach_ect1: true,
                clamped: true,
            };
        }
        let max_inflight = if self.blackhole {
            4_800
        } else if self.bbr_inflight_hi.is_finite() {
            (self
                .bbr_inflight_hi
                .min(self.cubic_cwnd_bytes * 1.5)
                .max(16_384.0)) as usize
        } else {
            (self.cubic_cwnd_bytes * 2.0).max(32_768.0) as usize
        };
        CbDecision {
            rate_cap_bps: self.pacing_rate_bps.min(self.interface_cap_bps),
            small_pps_cap: Some(1_200.0),
            pps_cap: Some(12_000.0),
            max_inflight_bytes: max_inflight,
            bleach_ect1: self.bleach_ect1,
            clamped: self.clamped,
        }
    }

    fn is_clamped(&self) -> bool {
        self.clamped
    }
}

/// Enum of the 5 built-in baseline circuit breakers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BaselineCbKind {
    NoCb,
    Rfc8083,
    PlainTfrc,
    NaiveLossDelay,
    BrowserNativeBbr2Cubic,
}

impl BaselineCbKind {
    pub const ALL: [BaselineCbKind; 5] = [
        BaselineCbKind::NoCb,
        BaselineCbKind::Rfc8083,
        BaselineCbKind::PlainTfrc,
        BaselineCbKind::NaiveLossDelay,
        BaselineCbKind::BrowserNativeBbr2Cubic,
    ];

    pub fn name(self) -> &'static str {
        match self {
            BaselineCbKind::NoCb => "NoCB",
            BaselineCbKind::Rfc8083 => "RFC8083",
            BaselineCbKind::PlainTfrc => "PlainTFRC",
            BaselineCbKind::NaiveLossDelay => "NaiveLossDelay",
            BaselineCbKind::BrowserNativeBbr2Cubic => "BrowserNativeBbr2Cubic",
        }
    }

    pub fn build(self) -> Box<dyn CircuitBreaker> {
        match self {
            BaselineCbKind::NoCb => Box::new(NoCb),
            BaselineCbKind::Rfc8083 => Box::new(Rfc8083Cb::new()),
            BaselineCbKind::PlainTfrc => Box::new(PlainTfrcCb::new()),
            BaselineCbKind::NaiveLossDelay => Box::new(NaiveLossDelayCb::new()),
            BaselineCbKind::BrowserNativeBbr2Cubic => Box::new(BrowserNativeBbr2CubicCb::new()),
        }
    }
}
