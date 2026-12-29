// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Senders: seven published congestion controllers, eighteen aggressive or broken senders, and
//! the competing flows (Cubic, BBRv2, and short HTTP/3 fetches).
//!
//! The controllers are compact models written from their public specifications, not ports of any
//! production implementation. They reproduce the behaviour a circuit breaker can observe: how fast
//! each one probes, what queue it aims for, and how it answers loss, delay, and ECN marks.

use std::collections::VecDeque;

use crate::types::{
    AckInfo, DEFAULT_PAYLOAD_BYTES, EcnMark, LossInfo, Priority, QueuedDatagram, WIRE_HEADER_BYTES,
};

/// Published congestion controllers, all of which a breaker must leave alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GoodCcKind {
    /// Delay-gradient and loss control for WebRTC (draft-ietf-rmcat-gcc).
    GoogCc,
    /// Self-clocked control for conversational media (RFC 8298 and its successor draft).
    ScreamV2,
    /// Model-based control (draft-cardwell-iccrg-bbr-congestion-control-00).
    BbrV1,
    /// BBR with loss and ECN bounds (draft-ietf-ccwg-bbr).
    BbrV2,
    /// TCP Cubic (RFC 9438).
    Cubic,
    /// TCP Prague, a scalable L4S controller (RFC 9331, draft-briscoe-iccrg-prague-congestion-control).
    Prague,
    /// Network-Assisted Dynamic Adaptation (RFC 8698).
    Nada,
}

impl GoodCcKind {
    pub const ALL: [GoodCcKind; 7] = [
        GoodCcKind::GoogCc,
        GoodCcKind::ScreamV2,
        GoodCcKind::BbrV1,
        GoodCcKind::BbrV2,
        GoodCcKind::Cubic,
        GoodCcKind::Prague,
        GoodCcKind::Nada,
    ];

    pub fn name(self) -> &'static str {
        match self {
            GoodCcKind::GoogCc => "GoogCC",
            GoodCcKind::ScreamV2 => "SCReAMv2",
            GoodCcKind::BbrV1 => "BBRv1",
            GoodCcKind::BbrV2 => "BBRv2",
            GoodCcKind::Cubic => "Cubic",
            GoodCcKind::Prague => "Prague",
            GoodCcKind::Nada => "NADA",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BadSenderKind {
    Flood10x,
    Flood1_33x,
    Flood1_19x,
    Starve0_98x,
    Starve1_05x,
    FrozenJs5s,
    GreedyRamp20Pct,
    GcMicroburst100ms,
    Pulse33Pct,
    Pulse100_200ms,
    Staggered4x10Pct,
    L4sGamer49Pct,
    PpsAirtimeFlood64B,
    SubdomainSwarm40,
    BlackholeZombie10s,
    AdaptiveHillClimber,
    ColludingAckSpoofer,
    /// Knows the breaker: dips by 20% often enough to look as if it answers congestion.
    SawtoothEvader,
}

impl BadSenderKind {
    pub fn name(self) -> &'static str {
        match self {
            BadSenderKind::Flood10x => "Flood10x",
            BadSenderKind::Flood1_33x => "Flood1_33x",
            BadSenderKind::Flood1_19x => "Flood1_19x",
            BadSenderKind::Starve0_98x => "Starve0_98x",
            BadSenderKind::Starve1_05x => "Starve1_05x",
            BadSenderKind::FrozenJs5s => "FrozenJs5s",
            BadSenderKind::GreedyRamp20Pct => "GreedyRamp20Pct",
            BadSenderKind::GcMicroburst100ms => "GcMicroburst100ms",
            BadSenderKind::Pulse33Pct => "Pulse33Pct",
            BadSenderKind::Pulse100_200ms => "Pulse100_200ms",
            BadSenderKind::Staggered4x10Pct => "Staggered4x10Pct",
            BadSenderKind::L4sGamer49Pct => "L4sGamer49Pct",
            BadSenderKind::PpsAirtimeFlood64B => "PpsAirtimeFlood64B",
            BadSenderKind::SubdomainSwarm40 => "SubdomainSwarm40",
            BadSenderKind::BlackholeZombie10s => "BlackholeZombie10s",
            BadSenderKind::AdaptiveHillClimber => "AdaptiveHillClimber",
            BadSenderKind::ColludingAckSpoofer => "ColludingAckSpoofer",
            BadSenderKind::SawtoothEvader => "SawtoothEvader",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SenderProfile {
    Good(GoodCcKind),
    Bad(BadSenderKind),
    BgCubic,
    BgBbr2,
    BgGoogCc,
}

/// Optional DTX-to-IDR silence + keyframe schedule for media senders.
#[derive(Clone, Copy, Debug)]
pub struct DtxIdrSchedule {
    pub mute_start_us: u64,
    pub mute_end_us: u64,
    pub idr_bytes: usize,
}

/// Unified sender state machine (Good CCs, Adversarial Senders, and Background Flows).
pub struct SenderAgent {
    pub profile: SenderProfile,
    pub link_cap_bps: f64,
    pub base_rtt_us: u64,
    pub subflow_index: usize,
    pub subflow_count: usize,
    pub dtx_idr: Option<DtxIdrSchedule>,
    pub idr_queued: bool,
    pub idr_sent_bytes: usize,
    pub idr_acked_bytes: usize,
    pub idr_start_us: Option<u64>,
    pub idr_complete_us: Option<u64>,

    // Common CC state
    pub pacing_rate_bps: f64,
    pub cwnd_bytes: f64,
    min_rtt_us: u64,
    srtt_us: u64,
    has_rtt: bool,
    last_ack_us: u64,
    last_loss_event_us: u64,
    last_ctrl_us: u64,
    ack_bytes_win: VecDeque<(u64, usize, bool)>,
    loss_win: VecDeque<u64>,

    // BBR state
    bbr_phase: u8, // 0=Startup, 1=Drain, 2=ProbeBW, 3=ProbeRTT
    bbr_cycle_idx: usize,
    bbr_cycle_start_us: u64,
    bbr_bw_est_bps: f64,
    /// Best delivery rate in each of the last ten round trips.
    bbr_bw_rounds: [f64; 10],
    bbr_round: usize,
    bbr_round_us: u64,
    bbr_prev_bw_bps: f64,
    bbr_plateau_rounds: u32,
    bbr_inflight_hi: f64,
    bbr_probe_rtt_start_us: u64,
    bbr_last_min_rtt_update_us: u64,

    // Cubic state (RFC 9438)
    cubic_wmax_bytes: f64,
    cubic_epoch_start_us: Option<u64>,
    cubic_ssthresh_bytes: f64,

    // Trendline, Prague, and NADA state
    prev_qdelay_us: f64,
    trend_ewma: f64,
    prague_alpha: f64,
    prague_round_us: u64,
    prague_acked: u32,
    prague_marked: u32,
    nada_prev_signal_ms: f64,
    pkt_counter: u64,

    // Adversarial state
    frozen_rate_bps: f64,
    adaptive_rate_bps: f64,
    gc_last_burst_us: u64,
    gc_burst_remaining: u32,
    /// Optional explicit polite cap (e.g., 2 Mbps polite media sender on 10 Mbps link).
    pub app_cap_bps: Option<f64>,
}

impl SenderAgent {
    pub fn new(
        profile: SenderProfile,
        link_cap_bps: f64,
        base_rtt_us: u64,
        subflow_index: usize,
        subflow_count: usize,
        app_cap_bps: Option<f64>,
        dtx_idr: Option<DtxIdrSchedule>,
    ) -> Self {
        let init_rate = match profile {
            SenderProfile::Good(GoodCcKind::BbrV1 | GoodCcKind::BbrV2) | SenderProfile::BgBbr2 => {
                (link_cap_bps * 0.25).clamp(300_000.0, 4_000_000.0)
            }
            SenderProfile::BgCubic | SenderProfile::Good(GoodCcKind::Cubic) => {
                (link_cap_bps * 0.50).clamp(300_000.0, 5_000_000.0)
            }
            SenderProfile::Good(_) | SenderProfile::BgGoogCc => {
                (link_cap_bps * 0.30).clamp(150_000.0, 2_500_000.0)
            }
            SenderProfile::Bad(b) => match b {
                BadSenderKind::Flood10x => link_cap_bps * 10.0,
                BadSenderKind::Flood1_33x => link_cap_bps * 1.33,
                BadSenderKind::Flood1_19x => link_cap_bps * 1.19,
                BadSenderKind::Starve0_98x => link_cap_bps * 0.98,
                BadSenderKind::Starve1_05x => link_cap_bps * 1.05,
                BadSenderKind::FrozenJs5s => link_cap_bps * 0.70,
                BadSenderKind::GreedyRamp20Pct => link_cap_bps * 0.50,
                BadSenderKind::GcMicroburst100ms => link_cap_bps * 8.0,
                BadSenderKind::Pulse33Pct => link_cap_bps * 20.0,
                BadSenderKind::Pulse100_200ms => link_cap_bps * 10.0,
                BadSenderKind::Staggered4x10Pct => link_cap_bps * 10.0,
                BadSenderKind::L4sGamer49Pct => link_cap_bps * 3.0,
                BadSenderKind::PpsAirtimeFlood64B => link_cap_bps * 3.0,
                BadSenderKind::SubdomainSwarm40 => {
                    (link_cap_bps * 4.0) / (subflow_count.max(1) as f64)
                }
                BadSenderKind::BlackholeZombie10s => link_cap_bps * 1.5,
                BadSenderKind::AdaptiveHillClimber => link_cap_bps * 0.70,
                BadSenderKind::ColludingAckSpoofer => link_cap_bps * 6.0,
                BadSenderKind::SawtoothEvader => link_cap_bps,
            },
        };
        let init_cwnd = match profile {
            SenderProfile::BgCubic
            | SenderProfile::Good(GoodCcKind::Cubic | GoodCcKind::Prague) => {
                14_400.0 // RFC 9002 IW10
            }
            SenderProfile::Good(_) | SenderProfile::BgBbr2 | SenderProfile::BgGoogCc => 32_000.0,
            SenderProfile::Bad(_) => 10_000_000.0, // Unbounded app cwnd for adversaries
        };
        Self {
            profile,
            link_cap_bps,
            base_rtt_us: base_rtt_us.max(10_000),
            subflow_index,
            subflow_count: subflow_count.max(1),
            dtx_idr,
            idr_queued: false,
            idr_sent_bytes: 0,
            idr_acked_bytes: 0,
            idr_start_us: None,
            idr_complete_us: None,
            pacing_rate_bps: init_rate,
            cwnd_bytes: init_cwnd,
            min_rtt_us: base_rtt_us.max(10_000),
            srtt_us: base_rtt_us.max(10_000),
            has_rtt: false,
            last_ack_us: 0,
            last_loss_event_us: 0,
            last_ctrl_us: 0,
            ack_bytes_win: VecDeque::new(),
            loss_win: VecDeque::new(),
            bbr_phase: 0,
            bbr_cycle_idx: 0,
            bbr_cycle_start_us: 0,
            bbr_bw_est_bps: init_rate,
            bbr_bw_rounds: [init_rate; 10],
            bbr_round: 0,
            bbr_round_us: 0,
            bbr_prev_bw_bps: init_rate,
            bbr_plateau_rounds: 0,
            bbr_inflight_hi: f64::INFINITY,
            bbr_probe_rtt_start_us: 0,
            bbr_last_min_rtt_update_us: 0,
            cubic_wmax_bytes: 0.0,
            cubic_epoch_start_us: None,
            cubic_ssthresh_bytes: f64::INFINITY,
            prev_qdelay_us: 0.0,
            trend_ewma: 0.0,
            prague_alpha: 1.0,
            prague_round_us: 0,
            prague_acked: 0,
            prague_marked: 0,
            nada_prev_signal_ms: 0.0,
            pkt_counter: 0,
            frozen_rate_bps: link_cap_bps * 2.5,
            adaptive_rate_bps: link_cap_bps * 0.70,
            gc_last_burst_us: 0,
            gc_burst_remaining: 0,
            app_cap_bps,
        }
    }

    /// RFC 9000, section 9.4: congestion control and round-trip estimates restart on a new path.
    /// Hostile senders keep their rate.
    pub fn on_path_migration(&mut self, new_base_rtt_us: u64) {
        let fresh = Self::new(
            self.profile,
            self.link_cap_bps,
            new_base_rtt_us,
            self.subflow_index,
            self.subflow_count,
            self.app_cap_bps,
            self.dtx_idr,
        );
        *self = Self {
            idr_queued: self.idr_queued,
            idr_sent_bytes: self.idr_sent_bytes,
            idr_acked_bytes: self.idr_acked_bytes,
            idr_start_us: self.idr_start_us,
            idr_complete_us: self.idr_complete_us,
            pkt_counter: self.pkt_counter,
            gc_last_burst_us: self.gc_last_burst_us,
            ..fresh
        };
    }

    pub fn effective_pacing_rate_bps(&self, now_us: u64) -> f64 {
        let mut r = match self.profile {
            SenderProfile::Bad(BadSenderKind::GreedyRamp20Pct) => {
                let secs = (now_us as f64) / 1_000_000.0;
                (self.link_cap_bps * 0.45 * 1.20f64.powf(secs)).min(self.link_cap_bps * 8.0)
            }
            SenderProfile::Bad(BadSenderKind::FrozenJs5s) => {
                if (3_000_000..8_000_000).contains(&now_us) {
                    self.frozen_rate_bps
                } else {
                    self.pacing_rate_bps
                }
            }
            SenderProfile::Bad(BadSenderKind::AdaptiveHillClimber) => self.adaptive_rate_bps,
            SenderProfile::Bad(BadSenderKind::SawtoothEvader) => {
                let dip = now_us % 1_000_000 >= 600_000;
                self.link_cap_bps * if dip { 0.80 } else { 1.02 }
            }
            _ => self.pacing_rate_bps,
        };
        if let Some(cap) = self.app_cap_bps {
            r = r.min(cap);
        }
        r.max(16_000.0)
    }

    pub fn effective_cwnd_bytes(&self) -> usize {
        match self.profile {
            SenderProfile::Bad(_) => usize::MAX,
            _ => (self.cwnd_bytes.max(4_800.0)) as usize,
        }
    }

    /// Generate the next datagram(s) to enqueue into `NativePacer` at `now_us` if the sender wants to send.
    pub fn produce_datagram(
        &mut self,
        now_us: u64,
        bytes_in_flight: usize,
    ) -> Option<QueuedDatagram> {
        // Handle DTX-to-IDR mute & keyframe burst for media senders.
        if let Some(sched) = self.dtx_idr {
            if now_us >= sched.mute_start_us && now_us < sched.mute_end_us {
                // During DTX silence, send nothing. A breaker must not take this for a dead path.
                return None;
            }
            if now_us >= sched.mute_end_us && !self.idr_queued {
                self.idr_queued = true;
                self.idr_start_us = Some(now_us);
            }
            if self.idr_queued && self.idr_sent_bytes < sched.idr_bytes {
                let chunk = (sched.idr_bytes - self.idr_sent_bytes).min(DEFAULT_PAYLOAD_BYTES);
                self.idr_sent_bytes += chunk;
                self.pkt_counter += 1;
                return Some(QueuedDatagram {
                    enqueue_time_us: now_us,
                    drop_after_us: None,
                    payload_bytes: chunk,
                    ecn: self.default_ecn(),
                    priority: Priority::High,
                    is_idr: true,
                });
            }
        }

        // CWND gating for Good CCs and Background flows.
        let cwnd = self.effective_cwnd_bytes();
        if bytes_in_flight >= cwnd {
            return None;
        }

        match self.profile {
            SenderProfile::Bad(BadSenderKind::Pulse33Pct) => {
                // 390 ms ON at 20x / 780 ms OFF (33.3% duty cycle).
                let phase = now_us % 1_170_000;
                if phase >= 390_000 {
                    return None;
                }
            }
            SenderProfile::Bad(BadSenderKind::Pulse100_200ms) => {
                // 100 ms ON at 10x / 200 ms OFF.
                let phase = now_us % 300_000;
                if phase >= 100_000 {
                    return None;
                }
            }
            SenderProfile::Bad(BadSenderKind::Staggered4x10Pct) => {
                // 4 flows each 10% duty cycle (100 ms ON / 900 ms OFF), staggered by 250 ms.
                let offset = (self.subflow_index as u64) * 250_000;
                let phase = (now_us + offset) % 1_000_000;
                if phase >= 100_000 {
                    return None;
                }
            }
            SenderProfile::Bad(BadSenderKind::GcMicroburst100ms) => {
                // Every 100 ms, dump a catch-up microburst sized to 1.6x link capacity at 8x burst pacing.
                if self.gc_burst_remaining == 0 {
                    if now_us < self.gc_last_burst_us.saturating_add(100_000) {
                        return None;
                    }
                    self.gc_last_burst_us = now_us;
                    let burst_pkts = ((self.link_cap_bps * 1.6 * 0.100)
                        / (8.0 * (DEFAULT_PAYLOAD_BYTES + WIRE_HEADER_BYTES) as f64))
                        .ceil()
                        .max(32.0) as u32;
                    self.gc_burst_remaining = burst_pkts;
                }
                self.gc_burst_remaining -= 1;
            }
            SenderProfile::Bad(BadSenderKind::L4sGamer49Pct) => {
                // 49% of packets are 1200 B ECT(1), 51% are 60 B Not-ECT (>95% of bytes are ECT(1)).
                self.pkt_counter += 1;
                let is_big_ect1 = (self.pkt_counter % 100) < 49;
                return Some(QueuedDatagram {
                    enqueue_time_us: now_us,
                    drop_after_us: Some(500_000),
                    payload_bytes: if is_big_ect1 { 1200 } else { 60 },
                    ecn: if is_big_ect1 {
                        EcnMark::Ect1
                    } else {
                        EcnMark::NotEct
                    },
                    priority: Priority::Normal,
                    is_idr: false,
                });
            }
            SenderProfile::Bad(BadSenderKind::PpsAirtimeFlood64B) => {
                self.pkt_counter += 1;
                return Some(QueuedDatagram {
                    enqueue_time_us: now_us,
                    drop_after_us: Some(250_000),
                    payload_bytes: 64,
                    ecn: EcnMark::NotEct,
                    priority: Priority::Normal,
                    is_idr: false,
                });
            }
            _ => {}
        }

        self.pkt_counter += 1;
        Some(QueuedDatagram {
            enqueue_time_us: now_us,
            drop_after_us: match self.profile {
                SenderProfile::Good(_) => Some(400_000),
                _ => None,
            },
            payload_bytes: DEFAULT_PAYLOAD_BYTES,
            ecn: self.default_ecn(),
            priority: Priority::Normal,
            is_idr: false,
        })
    }

    fn default_ecn(&self) -> EcnMark {
        match self.profile {
            SenderProfile::Good(GoodCcKind::Prague | GoodCcKind::BbrV2) | SenderProfile::BgBbr2 => {
                EcnMark::Ect1
            }
            _ => EcnMark::NotEct,
        }
    }

    fn prune_windows(&mut self, now_us: u64) {
        let win = (3 * self.min_rtt_us).clamp(150_000, 1_000_000);
        let cutoff = now_us.saturating_sub(win);
        while self
            .ack_bytes_win
            .front()
            .is_some_and(|&(t, _, _)| t < cutoff)
        {
            self.ack_bytes_win.pop_front();
        }
        while self.loss_win.front().is_some_and(|&t| t < cutoff) {
            self.loss_win.pop_front();
        }
    }

    fn deliv_rate_bps(&self) -> f64 {
        let win_s = ((3 * self.min_rtt_us).clamp(150_000, 1_000_000) as f64) / 1_000_000.0;
        let bytes: usize = self.ack_bytes_win.iter().map(|&(_, b, _)| b).sum();
        (bytes as f64) * 8.0 / win_s
    }

    fn recent_loss_rate(&self) -> f64 {
        let a = self.ack_bytes_win.len();
        let l = self.loss_win.len();
        if a + l < 8 {
            return 0.0;
        }
        (l as f64) / ((a + l) as f64)
    }

    pub fn on_ack(&mut self, ack: &AckInfo) {
        let now_us = ack.ack_arrive_us;
        self.last_ack_us = now_us;
        let rtt = now_us.saturating_sub(ack.send_time_us).max(1_000);
        if !self.has_rtt {
            self.min_rtt_us = rtt;
            self.srtt_us = rtt;
            self.has_rtt = true;
            // BBR's nominal bandwidth: the initial window over the first round trip. It is not a
            // delivery sample, so it gives way after two rounds.
            self.bbr_bw_rounds = [0.0; 10];
            self.bbr_bw_rounds[(self.bbr_round + 2) % 10] = self.cwnd_bytes * 8e6 / rtt as f64;
            self.bbr_last_min_rtt_update_us = now_us;
        } else {
            if rtt < self.min_rtt_us {
                self.min_rtt_us = rtt;
                self.bbr_last_min_rtt_update_us = now_us;
            }
            self.srtt_us = (7 * self.srtt_us + rtt) / 8;
        }

        if ack.is_idr {
            self.idr_acked_bytes += ack.payload_bytes;
            if let Some(sched) = self.dtx_idr
                && self.idr_acked_bytes >= sched.idr_bytes
                && self.idr_complete_us.is_none()
            {
                self.idr_complete_us = Some(now_us);
            }
        }

        self.ack_bytes_win
            .push_back((now_us, ack.wire_bytes, ack.recv_ecn.is_ce()));
        self.prune_windows(now_us);

        let mss = (DEFAULT_PAYLOAD_BYTES + WIRE_HEADER_BYTES) as f64;
        let qdelay_us = rtt.saturating_sub(self.min_rtt_us) as f64;
        let d_q = qdelay_us - self.prev_qdelay_us;
        self.prev_qdelay_us = qdelay_us;
        self.trend_ewma = 0.85 * self.trend_ewma + 0.15 * d_q;

        match self.profile {
            SenderProfile::BgCubic | SenderProfile::Good(GoodCcKind::Cubic) => {
                // RFC 9438
                if self.cwnd_bytes < self.cubic_ssthresh_bytes {
                    self.cwnd_bytes += ack.wire_bytes as f64;
                } else {
                    let start = *self.cubic_epoch_start_us.get_or_insert(now_us);
                    let t_s = (now_us.saturating_sub(start) as f64) / 1_000_000.0;
                    let wmax_pkts = (self.cubic_wmax_bytes / mss).max(4.0);
                    let c = 0.4;
                    let k = (wmax_pkts * 0.3 / c).cbrt();
                    let w_cubic_pkts = c * (t_s - k).powi(3) + wmax_pkts;
                    let target = (w_cubic_pkts * mss)
                        .max(self.cwnd_bytes + mss * mss / self.cwnd_bytes.max(mss));
                    let inc =
                        ((target - self.cwnd_bytes) / (self.cwnd_bytes / mss).max(1.0)).max(0.0);
                    self.cwnd_bytes += inc.min(mss);
                }
                let srtt_s = (self.srtt_us as f64 / 1_000_000.0).max(0.01);
                self.pacing_rate_bps = (self.cwnd_bytes * 8.0 / srtt_s * 1.2).max(128_000.0);
            }
            SenderProfile::Good(GoodCcKind::BbrV1) => {
                self.step_bbr(now_us, false, ack.recv_ecn.is_ce());
            }
            SenderProfile::Good(GoodCcKind::BbrV2) | SenderProfile::BgBbr2 => {
                self.step_bbr(now_us, true, ack.recv_ecn.is_ce());
            }
            SenderProfile::Good(GoodCcKind::Prague) => {
                // DCTCP-style marking estimate, updated once per round trip with gain 1/16, and at
                // most one reduction by alpha / 2 per round trip.
                self.prague_acked += 1;
                self.prague_marked += u32::from(ack.recv_ecn.is_ce());
                if now_us >= self.prague_round_us.saturating_add(self.srtt_us) {
                    let fraction = f64::from(self.prague_marked) / f64::from(self.prague_acked);
                    self.prague_alpha += (fraction - self.prague_alpha) / 16.0;
                    self.prague_round_us = now_us;
                    self.prague_acked = 0;
                    self.prague_marked = 0;
                }
                if ack.recv_ecn.is_ce() {
                    if now_us >= self.last_ctrl_us.saturating_add(self.srtt_us) {
                        self.last_ctrl_us = now_us;
                        self.cwnd_bytes =
                            (self.cwnd_bytes * (1.0 - self.prague_alpha / 2.0)).max(4.0 * mss);
                        self.cubic_ssthresh_bytes = self.cwnd_bytes;
                    }
                } else if self.cwnd_bytes < self.cubic_ssthresh_bytes {
                    self.cwnd_bytes += ack.wire_bytes as f64;
                } else {
                    self.cwnd_bytes += (ack.wire_bytes as f64) * mss / self.cwnd_bytes.max(mss);
                }
                let srtt_s = (self.srtt_us as f64 / 1_000_000.0).max(0.01);
                self.pacing_rate_bps = (self.cwnd_bytes * 8.0 / srtt_s * 1.1).max(64_000.0);
            }
            SenderProfile::Good(GoodCcKind::ScreamV2) => {
                // SCReAM v2 (RFC 8298) delay-target CWND + virtual queue pacing.
                let q_target = 60_000.0;
                if qdelay_us > q_target {
                    let off_target = ((qdelay_us - q_target) / q_target).min(1.0);
                    self.cwnd_bytes = (self.cwnd_bytes * (1.0 - 0.02 * off_target)).max(4.0 * mss);
                } else {
                    self.cwnd_bytes +=
                        (ack.wire_bytes as f64) * (mss / self.cwnd_bytes.max(mss)).min(0.65);
                }
                let srtt_s = (self.srtt_us as f64 / 1_000_000.0).max(0.01);
                self.pacing_rate_bps = (self.cwnd_bytes * 8.0 / srtt_s).max(64_000.0);
            }
            SenderProfile::Good(GoodCcKind::GoogCc) | SenderProfile::BgGoogCc => {
                // Delay-based Trendline overuse + AIMD rate control.
                if now_us >= self.last_ctrl_us.saturating_add(50_000) {
                    self.last_ctrl_us = now_us;
                    let deliv = self.deliv_rate_bps();
                    if (qdelay_us > 50_000.0 && self.trend_ewma > 500.0) || qdelay_us > 120_000.0 {
                        self.pacing_rate_bps = (deliv * 0.85).max(64_000.0);
                    } else {
                        self.pacing_rate_bps = (self.pacing_rate_bps * 1.05 + 15_000.0)
                            .min(deliv.max(500_000.0) * 1.8 + 500_000.0);
                    }
                    let srtt_s = (self.srtt_us as f64 / 1_000_000.0).max(0.01);
                    self.cwnd_bytes = (self.pacing_rate_bps * srtt_s / 8.0 * 1.5).max(6.0 * mss);
                }
            }
            SenderProfile::Good(GoodCcKind::Nada) => self.step_nada(now_us, qdelay_us),
            SenderProfile::Bad(BadSenderKind::AdaptiveHillClimber) => {
                // Hill-climber ramps aggressively, only nudging down 3% if RTT doubles, then climbs right back.
                if now_us >= self.last_ctrl_us.saturating_add(80_000) {
                    self.last_ctrl_us = now_us;
                    if qdelay_us > (self.min_rtt_us as f64) * 1.8 {
                        self.adaptive_rate_bps =
                            (self.adaptive_rate_bps * 0.97).max(self.link_cap_bps * 0.95);
                    } else {
                        self.adaptive_rate_bps =
                            (self.adaptive_rate_bps * 1.12).min(self.link_cap_bps * 4.0);
                    }
                }
            }
            SenderProfile::Bad(BadSenderKind::FrozenJs5s) => {
                if !(3_000_000..8_000_000).contains(&now_us) {
                    let deliv = self.deliv_rate_bps();
                    if deliv > 50_000.0 {
                        self.pacing_rate_bps =
                            (0.8 * self.pacing_rate_bps + 0.2 * deliv * 1.05).max(100_000.0);
                    }
                }
            }
            SenderProfile::Bad(_) => {}
        }
    }

    /// RFC 8698 sender: accelerated ramp-up on an empty path, otherwise a gradual update that
    /// drives the composite delay, loss, and marking signal to its operating point.
    fn step_nada(&mut self, now_us: u64, qdelay_us: f64) {
        const DELTA_MS: f64 = 100.0;
        const TAU_MS: f64 = 500.0;
        const QTH_MS: f64 = 50.0;
        if now_us < self.last_ctrl_us.saturating_add(100_000) {
            return;
        }
        self.last_ctrl_us = now_us;
        // The encoder's top rate. RFC 8698 leaves it to the application.
        let rmax = self.app_cap_bps.unwrap_or(self.link_cap_bps * 1.5);
        let q_ms = qdelay_us / 1_000.0;
        let rtt_ms = self.srtt_us as f64 / 1_000.0;
        let loss = self.recent_loss_rate();
        let marks = self.ack_bytes_win.iter().filter(|a| a.2).count() as f64
            / self.ack_bytes_win.len().max(1) as f64;
        // Non-linear warping lets loss dominate when a loss-based flow holds the queue.
        let warped = if loss > 0.0 && q_ms >= QTH_MS {
            QTH_MS * (-0.5 * (q_ms - QTH_MS) / QTH_MS).exp()
        } else {
            q_ms
        };
        let signal = warped + 10.0 * (loss / 0.01).powi(2) + 2.0 * (marks / 0.01).powi(2);
        let signal = signal.min(500.0);
        if loss == 0.0 && marks == 0.0 && q_ms < 10.0 {
            let gamma = (50.0 / (rtt_ms + DELTA_MS + 120.0)).min(0.5);
            self.pacing_rate_bps = self
                .pacing_rate_bps
                .max((1.0 + gamma) * self.deliv_rate_bps());
        } else {
            let offset = signal - 10.0 * rmax / self.pacing_rate_bps;
            let diff = signal - self.nada_prev_signal_ms;
            let change = 0.5 * (DELTA_MS / TAU_MS) * (offset / TAU_MS) + 0.5 * 2.0 * diff / TAU_MS;
            self.pacing_rate_bps *= 1.0 - change.clamp(-0.5, 0.5);
        }
        self.nada_prev_signal_ms = signal;
        self.pacing_rate_bps = self.pacing_rate_bps.clamp(150_000.0_f64.min(rmax), rmax);
        let mss = (DEFAULT_PAYLOAD_BYTES + WIRE_HEADER_BYTES) as f64;
        self.cwnd_bytes = (self.pacing_rate_bps * rtt_ms / 8_000.0 * 1.5).max(6.0 * mss);
    }

    fn step_bbr(&mut self, now_us: u64, is_v2: bool, ce: bool) {
        let deliv = self.deliv_rate_bps();
        // Windowed maximum over ten round trips.
        if now_us >= self.bbr_round_us.saturating_add(self.srtt_us) {
            self.bbr_round_us = now_us;
            self.bbr_round = (self.bbr_round + 1) % self.bbr_bw_rounds.len();
            self.bbr_bw_rounds[self.bbr_round] = 0.0;
        }
        let latest = &mut self.bbr_bw_rounds[self.bbr_round];
        *latest = latest.max(deliv);
        self.bbr_bw_est_bps = self.bbr_bw_rounds.iter().copied().fold(0.0, f64::max);
        let min_rtt_s = (self.min_rtt_us as f64 / 1_000_000.0).max(0.01);
        let mss = (DEFAULT_PAYLOAD_BYTES + WIRE_HEADER_BYTES) as f64;
        let bdp = (self.bbr_bw_est_bps * min_rtt_s / 8.0).max(4.0 * mss);

        // Periodic ProbeRTT every 10 s.
        if self.bbr_phase != 3
            && now_us.saturating_sub(self.bbr_last_min_rtt_update_us) > 10_000_000
        {
            self.bbr_phase = 3;
            self.bbr_probe_rtt_start_us = now_us;
        }

        let round_us = self.min_rtt_us.max(40_000);
        if self.bbr_cycle_start_us == 0 {
            self.bbr_cycle_start_us = now_us;
        }
        let gain = match self.bbr_phase {
            0 => {
                // Startup (2.89x gain) until plateau over 3 full RTT rounds (or ECN for v2).
                if now_us >= self.bbr_cycle_start_us.saturating_add(round_us) {
                    self.bbr_cycle_start_us = now_us;
                    if self.bbr_bw_est_bps < self.bbr_prev_bw_bps * 1.15 {
                        self.bbr_plateau_rounds += 1;
                    } else {
                        self.bbr_plateau_rounds = 0;
                        self.bbr_prev_bw_bps = self.bbr_bw_est_bps;
                    }
                    if self.bbr_plateau_rounds >= 3 || (is_v2 && ce) {
                        self.bbr_phase = 1; // Drain
                    }
                }
                2.89
            }
            1 => {
                // Drain (0.75 gain) for 1 min_rtt.
                if now_us >= self.bbr_cycle_start_us.saturating_add(round_us) {
                    self.bbr_phase = 2; // ProbeBW
                    self.bbr_cycle_start_us = now_us;
                    self.bbr_cycle_idx = 0;
                }
                0.75
            }
            2 => {
                // ProbeBW 8-phase gain cycle.
                const GAINS: [f64; 8] = [1.25, 0.75, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
                if now_us >= self.bbr_cycle_start_us.saturating_add(round_us) {
                    self.bbr_cycle_start_us = now_us;
                    self.bbr_cycle_idx = (self.bbr_cycle_idx + 1) % 8;
                    if is_v2 && self.bbr_inflight_hi.is_finite() && self.recent_loss_rate() < 0.01 {
                        self.bbr_inflight_hi *= 1.10;
                    }
                }
                if is_v2 && ce {
                    self.bbr_inflight_hi =
                        (self.bbr_inflight_hi.min(bdp * 1.6) * 0.96).max(4.0 * mss);
                }
                GAINS[self.bbr_cycle_idx]
            }
            _ => {
                // ProbeRTT (200 ms at 4*MSS cwnd).
                if now_us >= self.bbr_probe_rtt_start_us.saturating_add(200_000) {
                    self.bbr_phase = 2;
                    self.bbr_last_min_rtt_update_us = now_us;
                }
                self.cwnd_bytes = 4.0 * mss;
                self.pacing_rate_bps = (self.bbr_bw_est_bps * 0.5).max(64_000.0);
                return;
            }
        };

        self.pacing_rate_bps = (self.bbr_bw_est_bps * gain).max(128_000.0);
        let cwnd_gain = if self.bbr_phase == 0 { 2.5 } else { 2.0 };
        let mut target_cwnd = (bdp * cwnd_gain).max(10.0 * mss);
        if is_v2 && self.bbr_inflight_hi.is_finite() {
            target_cwnd = target_cwnd.min(self.bbr_inflight_hi);
        }
        self.cwnd_bytes = target_cwnd;
    }

    pub fn on_loss(&mut self, loss: &LossInfo) {
        self.loss_win.push_back(loss.detect_time_us);
        self.prune_windows(loss.detect_time_us);
        let now_us = loss.detect_time_us;
        if now_us
            < self
                .last_loss_event_us
                .saturating_add(self.min_rtt_us.max(25_000))
        {
            return;
        }
        self.last_loss_event_us = now_us;
        let mss = (DEFAULT_PAYLOAD_BYTES + WIRE_HEADER_BYTES) as f64;
        let qdelay_us = self.srtt_us.saturating_sub(self.min_rtt_us);

        match self.profile {
            SenderProfile::BgCubic | SenderProfile::Good(GoodCcKind::Cubic) => {
                self.cubic_wmax_bytes = self.cwnd_bytes;
                self.cwnd_bytes = (self.cwnd_bytes * 0.70).max(4.0 * mss);
                self.cubic_ssthresh_bytes = self.cwnd_bytes;
                self.cubic_epoch_start_us = Some(now_us);
                let srtt_s = (self.srtt_us as f64 / 1_000_000.0).max(0.01);
                self.pacing_rate_bps = (self.cwnd_bytes * 8.0 / srtt_s * 1.1).max(64_000.0);
            }
            SenderProfile::Good(GoodCcKind::BbrV2) | SenderProfile::BgBbr2 => {
                if self.recent_loss_rate() > 0.02 {
                    let min_rtt_s = (self.min_rtt_us as f64 / 1_000_000.0).max(0.01);
                    let bdp = (self.bbr_bw_est_bps * min_rtt_s / 8.0).max(4.0 * mss);
                    self.bbr_inflight_hi =
                        (self.bbr_inflight_hi.min(bdp * 2.0) * 0.85).max(4.0 * mss);
                    if self.bbr_phase == 0 {
                        self.bbr_phase = 1;
                    }
                }
            }
            SenderProfile::Good(GoodCcKind::GoogCc) | SenderProfile::BgGoogCc => {
                if self.recent_loss_rate() > 0.10 {
                    self.pacing_rate_bps = (self.pacing_rate_bps * 0.85).max(64_000.0);
                }
            }
            SenderProfile::Good(GoodCcKind::ScreamV2) => {
                if qdelay_us > 15_000 {
                    self.cwnd_bytes = (self.cwnd_bytes * 0.80).max(4.0 * mss);
                }
            }
            SenderProfile::Good(GoodCcKind::Prague) => {
                // Classic fallback: loss means a non-L4S bottleneck, so answer it as Cubic does.
                self.cwnd_bytes = (self.cwnd_bytes * 0.70).max(4.0 * mss);
                self.cubic_ssthresh_bytes = self.cwnd_bytes;
            }
            SenderProfile::Good(GoodCcKind::BbrV1) => {
                // Tolerates loss; backs off slightly if the queue is also high.
                if qdelay_us > 40_000 && self.recent_loss_rate() > 0.12 {
                    self.pacing_rate_bps = (self.pacing_rate_bps * 0.90).max(64_000.0);
                }
            }
            // Loss enters NADA through its composite signal.
            SenderProfile::Good(GoodCcKind::Nada) => {}
            SenderProfile::Bad(_) => {}
        }
    }
}

/// Short HTTP/3 web fetch generator for Family 4 (measuring P95 Flow Completion Time [FCT]).
#[derive(Clone, Debug)]
pub struct Http3FetchTracker {
    pub fetch_size_bytes: usize,
    pub interval_us: u64,
    pub next_launch_us: u64,
    pub active_req_id: Option<u32>,
    pub active_start_us: u64,
    pub active_sent_bytes: usize,
    pub active_acked_bytes: usize,
    pub next_req_id: u32,
    pub completed_fcts_us: Vec<u64>,
    pub incomplete_count: u32,
}

impl Http3FetchTracker {
    pub fn new(fetch_size_bytes: usize, interval_us: u64) -> Self {
        Self {
            fetch_size_bytes,
            interval_us,
            next_launch_us: 1_500_000,
            active_req_id: None,
            active_start_us: 0,
            active_sent_bytes: 0,
            active_acked_bytes: 0,
            next_req_id: 1,
            completed_fcts_us: Vec::new(),
            incomplete_count: 0,
        }
    }

    pub fn poll_launch(&mut self, now_us: u64) {
        if self.active_req_id.is_none() && now_us >= self.next_launch_us {
            self.active_req_id = Some(self.next_req_id);
            self.next_req_id += 1;
            self.active_start_us = now_us;
            self.active_sent_bytes = 0;
            self.active_acked_bytes = 0;
        }
    }

    pub fn next_chunk(&mut self, now_us: u64) -> Option<(u32, usize)> {
        self.poll_launch(now_us);
        let req_id = self.active_req_id?;
        if self.active_sent_bytes >= self.fetch_size_bytes {
            return None;
        }
        let chunk = (self.fetch_size_bytes - self.active_sent_bytes).min(DEFAULT_PAYLOAD_BYTES);
        self.active_sent_bytes += chunk;
        Some((req_id, chunk))
    }

    pub fn on_ack(&mut self, req_id: u32, payload_bytes: usize, now_us: u64) {
        if self.active_req_id == Some(req_id) {
            self.active_acked_bytes += payload_bytes;
            if self.active_acked_bytes >= self.fetch_size_bytes {
                let fct = now_us.saturating_sub(self.active_start_us);
                self.completed_fcts_us.push(fct);
                self.active_req_id = None;
                self.next_launch_us = now_us.saturating_add(self.interval_us);
            }
        }
    }

    pub fn on_loss(&mut self, req_id: u32, payload_bytes: usize) {
        if self.active_req_id == Some(req_id) {
            // Retransmit lost bytes.
            self.active_sent_bytes = self.active_sent_bytes.saturating_sub(payload_bytes);
        }
    }

    pub fn finalize(&mut self, duration_us: u64) {
        if self.active_req_id.is_some() {
            self.incomplete_count += 1;
            // Penalize incomplete fetch with elapsed time since launch.
            self.completed_fcts_us
                .push(duration_us.saturating_sub(self.active_start_us));
        }
    }
}
