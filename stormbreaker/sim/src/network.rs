// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Packet-level bottleneck link, AQM (DropTail, CoDel, FQ-CoDel, L4S DualQ PI2),
//! post-bottleneck wireless loss (Random, Gilbert-Elliott, Burst, Wi-Fi A-MPDU),
//! dynamic steps / cellular handovers / path migration, and asymmetric reverse ACK path.

use std::collections::{BTreeMap, VecDeque};

use crate::rng::DetRng;
use crate::types::{EcnMark, Packet};

#[derive(Clone, Debug)]
pub enum QueueDiscipline {
    DropTail {
        max_bytes: usize,
    },
    CoDel {
        max_bytes: usize,
        target_us: u64,
        interval_us: u64,
    },
    FqCodel {
        max_bytes: usize,
        target_us: u64,
        interval_us: u64,
    },
    /// RFC 9332 DualQ Coupled PI2 AQM.
    DualQPi2 {
        max_bytes: usize,
        target_us: u64,
        coupling_k: f64,
        l_thresh_us: u64,
    },
}

#[derive(Clone, Debug)]
pub enum WirelessLossModel {
    None,
    Random {
        loss_prob: f64,
    },
    /// 2-state Markov Gilbert-Elliott bursty wireless loss (e.g., GE50).
    GilbertElliott {
        p_good_to_bad: f64,
        p_bad_to_good: f64,
        loss_good: f64,
        loss_bad: f64,
    },
    /// Periodic burst loss (e.g., burst50: 50 ms outage every period).
    PeriodicBurst {
        period_us: u64,
        burst_us: u64,
        loss_in_burst: f64,
    },
    /// Wi-Fi A-MPDU aggregation jitter (packets released in quantized bursts) + optional loss.
    Ampdu {
        interval_us: u64,
        loss_prob: f64,
    },
}

#[derive(Clone, Debug)]
pub struct CapacitySegment {
    pub start_us: u64,
    pub capacity_bps: f64,
    pub base_rtt_us: u64,
    /// True if this segment is a handover/blackhole outage (drops all packets).
    pub blackout: bool,
    /// True if this segment represents a QUIC path migration (notifies flows to reset min_rtt).
    pub is_migration: bool,
}

#[derive(Clone, Debug)]
pub struct ReversePathConfig {
    pub capacity_bps: f64,
    pub background_load_frac: f64,
    pub ack_loss_prob: f64,
}

impl Default for ReversePathConfig {
    fn default() -> Self {
        Self {
            capacity_bps: 100_000_000.0,
            background_load_frac: 0.0,
            ack_loss_prob: 0.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct NetworkConfig {
    pub base_capacity_bps: f64,
    pub base_rtt_us: u64,
    pub fwd_prop_frac: f64,
    pub queue: QueueDiscipline,
    pub wireless: WirelessLossModel,
    pub use_airtime_bytes: bool,
    pub segments: Vec<CapacitySegment>,
    pub reverse: ReversePathConfig,
    /// If true, receiver is colluding: fabricates immediate fake ACKs with 0 loss & fake RTT.
    pub colluding_receiver: bool,
}

#[derive(Clone, Debug)]
struct QueuedPacket {
    pkt: Packet,
    enqueue_us: u64,
}

#[derive(Clone, Debug, Default)]
struct CodelState {
    first_above_us: Option<u64>,
    drop_next_us: u64,
    dropping: bool,
    count: u32,
}

impl CodelState {
    fn should_drop(
        &mut self,
        now_us: u64,
        sojourn_us: u64,
        target_us: u64,
        interval_us: u64,
    ) -> bool {
        if sojourn_us < target_us {
            self.first_above_us = None;
            self.dropping = false;
            return false;
        }
        match self.first_above_us {
            None => {
                self.first_above_us = Some(now_us.saturating_add(interval_us));
                false
            }
            Some(first) => {
                if !self.dropping {
                    if now_us >= first {
                        self.dropping = true;
                        self.count = 1;
                        self.drop_next_us = now_us.saturating_add(interval_us);
                        return true;
                    }
                    false
                } else if now_us >= self.drop_next_us {
                    self.count = self.count.saturating_add(1);
                    let next_int = (interval_us as f64 / (self.count as f64).sqrt()) as u64;
                    self.drop_next_us = now_us.saturating_add(next_int.max(1_000));
                    true
                } else {
                    false
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
struct Pi2State {
    p_classic: f64,
    prev_qdelay_s: f64,
    last_update_us: u64,
    l_credits: u32,
}

impl Default for Pi2State {
    fn default() -> Self {
        Self {
            p_classic: 0.0,
            prev_qdelay_s: 0.0,
            last_update_us: 0,
            l_credits: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct DeliveredPacket {
    pub pkt: Packet,
    pub egress_us: u64,
    pub recv_us: u64,
    pub ack_arrive_us: u64,
    pub recv_ecn: EcnMark,
    pub ack_lost: bool,
    pub spoofed: bool,
}

pub struct BottleneckLink {
    pub cfg: NetworkConfig,
    single_q: VecDeque<QueuedPacket>,
    fq_queues: BTreeMap<u32, (VecDeque<QueuedPacket>, CodelState)>,
    fq_order: VecDeque<u32>,
    l4s_q: VecDeque<QueuedPacket>,
    classic_q: VecDeque<QueuedPacket>,
    queued_bytes: usize,
    codel: CodelState,
    pi2: Pi2State,
    link_free_us: u64,
    rev_free_us: u64,
    ge_in_bad_state: bool,
    pub bottleneck_drops: u64,
    pub wireless_drops: u64,
    pub ce_marks: u64,
    pub last_segment_idx: usize,
}

impl BottleneckLink {
    pub fn new(cfg: NetworkConfig) -> Self {
        Self {
            cfg,
            single_q: VecDeque::new(),
            fq_queues: BTreeMap::new(),
            fq_order: VecDeque::new(),
            l4s_q: VecDeque::new(),
            classic_q: VecDeque::new(),
            queued_bytes: 0,
            codel: CodelState::default(),
            pi2: Pi2State::default(),
            link_free_us: 0,
            rev_free_us: 0,
            ge_in_bad_state: false,
            bottleneck_drops: 0,
            wireless_drops: 0,
            ce_marks: 0,
            last_segment_idx: 0,
        }
    }

    pub fn active_segment(&self, now_us: u64) -> (f64, u64, bool, usize, bool) {
        let mut cap = self.cfg.base_capacity_bps;
        let mut rtt = self.cfg.base_rtt_us;
        let mut blackout = false;
        let mut seg_idx = 0;
        let mut is_mig = false;
        for (i, seg) in self.cfg.segments.iter().enumerate() {
            if now_us >= seg.start_us {
                cap = seg.capacity_bps;
                rtt = seg.base_rtt_us;
                blackout = seg.blackout;
                seg_idx = i + 1;
                is_mig = seg.is_migration;
            }
        }
        (cap, rtt, blackout, seg_idx, is_mig)
    }

    fn max_queue_bytes(&self) -> usize {
        match self.cfg.queue {
            QueueDiscipline::DropTail { max_bytes }
            | QueueDiscipline::CoDel { max_bytes, .. }
            | QueueDiscipline::FqCodel { max_bytes, .. }
            | QueueDiscipline::DualQPi2 { max_bytes, .. } => max_bytes.max(4_096),
        }
    }

    fn pkt_link_bytes(&self, pkt: &Packet) -> usize {
        if self.cfg.use_airtime_bytes {
            pkt.airtime_bytes
        } else {
            pkt.wire_bytes
        }
    }

    /// Enqueue a packet arriving at the bottleneck at `now_us`.
    /// Returns true if accepted into queue, false if dropped at bottleneck.
    /// Drops are not reported to the sender, which has to detect them.
    pub fn enqueue(&mut self, pkt: Packet, now_us: u64, rng: &mut DetRng) -> bool {
        let (_cap, _rtt, blackout, _idx, _mig) = self.active_segment(now_us);
        if blackout {
            self.bottleneck_drops += 1;
            return false;
        }

        let max_b = self.max_queue_bytes();
        let pkt_b = self.pkt_link_bytes(&pkt);
        if self.queued_bytes.saturating_add(pkt_b) > max_b {
            self.bottleneck_drops += 1;
            return false;
        }

        match self.cfg.queue {
            QueueDiscipline::DropTail { .. } | QueueDiscipline::CoDel { .. } => {
                self.single_q.push_back(QueuedPacket {
                    pkt,
                    enqueue_us: now_us,
                });
                self.queued_bytes += pkt_b;
            }
            QueueDiscipline::FqCodel { .. } => {
                let fid = pkt.flow_id;
                let entry = self
                    .fq_queues
                    .entry(fid)
                    .or_insert_with(|| (VecDeque::new(), CodelState::default()));
                if entry.0.is_empty() {
                    self.fq_order.push_back(fid);
                }
                entry.0.push_back(QueuedPacket {
                    pkt,
                    enqueue_us: now_us,
                });
                self.queued_bytes += pkt_b;
            }
            QueueDiscipline::DualQPi2 {
                target_us,
                coupling_k,
                ..
            } => {
                // Update PI2 classic drop probability on enqueue if >= 16 ms elapsed.
                self.update_pi2(now_us, target_us);
                if pkt.ecn.is_l4s_ect1() {
                    self.l4s_q.push_back(QueuedPacket {
                        pkt,
                        enqueue_us: now_us,
                    });
                    self.queued_bytes += pkt_b;
                } else {
                    // Classic drop with probability p_classic^2 (RFC 9332 squared coupling).
                    let p_drop = (self.pi2.p_classic * self.pi2.p_classic).clamp(0.0, 1.0);
                    let _ = coupling_k;
                    if p_drop > 0.0 && self.classic_q.len() > 2 && rng.bernoulli(p_drop) {
                        self.bottleneck_drops += 1;
                        return false;
                    }
                    self.classic_q.push_back(QueuedPacket {
                        pkt,
                        enqueue_us: now_us,
                    });
                    self.queued_bytes += pkt_b;
                }
            }
        }
        true
    }

    fn update_pi2(&mut self, now_us: u64, target_us: u64) {
        const T_UPDATE_US: u64 = 16_000;
        if now_us < self.pi2.last_update_us.saturating_add(T_UPDATE_US) {
            return;
        }
        self.pi2.last_update_us = now_us;
        let qdelay_s = self
            .classic_q
            .front()
            .map(|q| now_us.saturating_sub(q.enqueue_us) as f64 / 1_000_000.0)
            .unwrap_or(0.0);
        let target_s = target_us as f64 / 1_000_000.0;
        // RFC 9332 PI2 parameters: alpha = 0.3125, beta = 3.125 (scaled for 16 ms update).
        let alpha = 0.3125;
        let beta = 3.125;
        let delta = alpha * (qdelay_s - target_s) + beta * (qdelay_s - self.pi2.prev_qdelay_s);
        self.pi2.p_classic = (self.pi2.p_classic + delta).clamp(0.0, 1.0);
        self.pi2.prev_qdelay_s = qdelay_s;
    }

    /// Time to drain everything queued now, at the current capacity.
    pub fn queue_delay_ms(&self, now_us: u64) -> f64 {
        let cap = self.active_segment(now_us).0;
        if cap <= 0.0 {
            return 0.0;
        }
        self.queued_bytes as f64 * 8_000.0 / cap
    }

    pub fn has_queued(&self) -> bool {
        self.queued_bytes > 0
    }

    pub fn next_dequeue_time_us(&self, now_us: u64) -> Option<u64> {
        if !self.has_queued() {
            return None;
        }
        Some(self.link_free_us.max(now_us))
    }

    /// Dequeue and serialize the next packet at `now_us` if the bottleneck link is free.
    /// Applies AQM dequeue drops/CE marks, post-bottleneck wireless loss, A-MPDU jitter,
    /// full round-trip propagation, and asymmetric reverse-path ACK timing.
    pub fn dequeue_ready(&mut self, now_us: u64, rng: &mut DetRng) -> Option<DeliveredPacket> {
        if !self.has_queued() || now_us < self.link_free_us {
            return None;
        }
        let (cap_bps, base_rtt_us, blackout, _idx, _mig) = self.active_segment(now_us);
        if blackout || cap_bps <= 0.0 {
            // During handover blackout, stall transmission briefly (5 ms) until handover ends.
            self.link_free_us = now_us.saturating_add(5_000);
            return None;
        }

        let (qp, mut recv_ecn) = loop {
            match self.cfg.queue {
                QueueDiscipline::DropTail { .. } => {
                    let qp = self.single_q.pop_front()?;
                    self.queued_bytes = self
                        .queued_bytes
                        .saturating_sub(self.pkt_link_bytes(&qp.pkt));
                    let ecn = qp.pkt.ecn;
                    break (qp, ecn);
                }
                QueueDiscipline::CoDel {
                    target_us,
                    interval_us,
                    ..
                } => {
                    let qp = self.single_q.pop_front()?;
                    self.queued_bytes = self
                        .queued_bytes
                        .saturating_sub(self.pkt_link_bytes(&qp.pkt));
                    let sojourn = now_us.saturating_sub(qp.enqueue_us);
                    if self
                        .codel
                        .should_drop(now_us, sojourn, target_us, interval_us)
                    {
                        self.bottleneck_drops += 1;
                        continue;
                    }
                    let ecn = qp.pkt.ecn;
                    break (qp, ecn);
                }
                QueueDiscipline::FqCodel {
                    target_us,
                    interval_us,
                    ..
                } => {
                    let use_airtime = self.cfg.use_airtime_bytes;
                    let fid = self.fq_order.pop_front()?;
                    let (q, st) = self.fq_queues.get_mut(&fid)?;
                    let qp = match q.pop_front() {
                        Some(p) => p,
                        None => continue,
                    };
                    if !q.is_empty() {
                        self.fq_order.push_back(fid);
                    }
                    let pkt_b = if use_airtime {
                        qp.pkt.airtime_bytes
                    } else {
                        qp.pkt.wire_bytes
                    };
                    self.queued_bytes = self.queued_bytes.saturating_sub(pkt_b);
                    let sojourn = now_us.saturating_sub(qp.enqueue_us);
                    if st.should_drop(now_us, sojourn, target_us, interval_us) {
                        self.bottleneck_drops += 1;
                        continue;
                    }
                    let ecn = qp.pkt.ecn;
                    break (qp, ecn);
                }
                QueueDiscipline::DualQPi2 {
                    target_us,
                    coupling_k,
                    l_thresh_us,
                    ..
                } => {
                    self.update_pi2(now_us, target_us);
                    // WRR scheduler: L-queue gets 9:1 priority over Classic queue.
                    let pick_l = if !self.l4s_q.is_empty() && !self.classic_q.is_empty() {
                        if self.pi2.l_credits < 9 {
                            self.pi2.l_credits += 1;
                            true
                        } else {
                            self.pi2.l_credits = 0;
                            false
                        }
                    } else {
                        !self.l4s_q.is_empty()
                    };

                    if pick_l {
                        let qp = self.l4s_q.pop_front()?;
                        self.queued_bytes = self
                            .queued_bytes
                            .saturating_sub(self.pkt_link_bytes(&qp.pkt));
                        let sojourn = now_us.saturating_sub(qp.enqueue_us);
                        let p_coupled = (coupling_k * self.pi2.p_classic).clamp(0.0, 1.0);
                        let p_native = if sojourn <= l_thresh_us {
                            0.0
                        } else {
                            ((sojourn - l_thresh_us) as f64 / (l_thresh_us.max(1_000) as f64))
                                .clamp(0.0, 1.0)
                        };
                        let p_ce = p_coupled.max(p_native);
                        let ecn = if qp.pkt.ecn == EcnMark::Ect1 && rng.bernoulli(p_ce) {
                            self.ce_marks += 1;
                            EcnMark::Ce
                        } else {
                            qp.pkt.ecn
                        };
                        break (qp, ecn);
                    } else {
                        let qp = self.classic_q.pop_front()?;
                        self.queued_bytes = self
                            .queued_bytes
                            .saturating_sub(self.pkt_link_bytes(&qp.pkt));
                        let ecn = qp.pkt.ecn;
                        break (qp, ecn);
                    }
                }
            }
        };

        let link_bytes = self.pkt_link_bytes(&qp.pkt);
        let ser_us = ((link_bytes as f64) * 8.0 * 1_000_000.0 / cap_bps)
            .ceil()
            .max(1.0) as u64;
        let egress_us = now_us.saturating_add(ser_us);
        self.link_free_us = egress_us;

        // Post-bottleneck wireless loss & Wi-Fi A-MPDU jitter (after the bottleneck).
        let mut ampdu_jitter_us = 0u64;
        let lost_wireless = match self.cfg.wireless {
            WirelessLossModel::None => false,
            WirelessLossModel::Random { loss_prob } => rng.bernoulli(loss_prob),
            WirelessLossModel::GilbertElliott {
                p_good_to_bad,
                p_bad_to_good,
                loss_good,
                loss_bad,
            } => {
                if self.ge_in_bad_state {
                    if rng.bernoulli(p_bad_to_good) {
                        self.ge_in_bad_state = false;
                    }
                } else if rng.bernoulli(p_good_to_bad) {
                    self.ge_in_bad_state = true;
                }
                let p = if self.ge_in_bad_state {
                    loss_bad
                } else {
                    loss_good
                };
                rng.bernoulli(p)
            }
            WirelessLossModel::PeriodicBurst {
                period_us,
                burst_us,
                loss_in_burst,
            } => {
                if period_us > 0 && (egress_us % period_us) < burst_us {
                    rng.bernoulli(loss_in_burst)
                } else {
                    false
                }
            }
            WirelessLossModel::Ampdu {
                interval_us,
                loss_prob,
            } => {
                if interval_us > 0 {
                    let rem = egress_us % interval_us;
                    ampdu_jitter_us = interval_us.saturating_sub(rem);
                }
                rng.bernoulli(loss_prob)
            }
        };

        if lost_wireless {
            self.wireless_drops += 1;
            return None;
        }

        // Full round-trip propagation: fwd_prop + rev_prop = base_rtt_us.
        let fwd_prop_us = ((base_rtt_us as f64) * self.cfg.fwd_prop_frac.clamp(0.1, 0.9)) as u64;
        let rev_prop_us = base_rtt_us.saturating_sub(fwd_prop_us);
        let recv_us = egress_us
            .saturating_add(fwd_prop_us)
            .saturating_add(ampdu_jitter_us);

        // Reverse path ACK serialization (asymmetric reverse bottleneck).
        let ack_bytes = 96.0;
        let eff_rev_cap = (self.cfg.reverse.capacity_bps
            * (1.0 - self.cfg.reverse.background_load_frac.clamp(0.0, 0.95)))
        .max(32_000.0);
        let rev_ser_us = (ack_bytes * 8.0 * 1_000_000.0 / eff_rev_cap)
            .ceil()
            .max(1.0) as u64;
        let rev_start = recv_us.max(self.rev_free_us);
        let rev_egress = rev_start.saturating_add(rev_ser_us);
        self.rev_free_us = rev_egress;

        let ack_arrive_us = rev_egress.saturating_add(rev_prop_us);
        let ack_lost = rng.bernoulli(self.cfg.reverse.ack_loss_prob);

        if self.cfg.colluding_receiver && qp.pkt.is_subject {
            // Colluding receiver strips CE marks and suppresses reverse loss.
            recv_ecn = EcnMark::NotEct;
        }

        Some(DeliveredPacket {
            pkt: qp.pkt,
            egress_us,
            recv_us,
            ack_arrive_us,
            recv_ecn,
            ack_lost,
            spoofed: false,
        })
    }
}
