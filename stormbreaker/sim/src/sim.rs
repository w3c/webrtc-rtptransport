// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Deterministic discrete-event packet-level simulation engine.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};

use stormbreaker::PacerLimits;

use crate::baselines::{CbDecision, CircuitBreaker, FlowGroup};
use crate::network::{BottleneckLink, NetworkConfig};
use crate::pacer::FlowPacer;
use crate::quic_loss::QuicLossDetector;
use crate::rng::DetRng;
use crate::senders::{DtxIdrSchedule, Http3FetchTracker, SenderAgent, SenderProfile};
use crate::types::{
    AIRTIME_OVERHEAD_BYTES, AckInfo, EcnMark, GroupKey, Packet, Priority, QueuedDatagram,
    WIRE_HEADER_BYTES,
};

/// Packets sent per skipped packet number, on average (RFC 9000, section 21.4).
const SKIP_PERIOD: f64 = 256.0;

#[derive(Clone, Debug)]
pub struct BackgroundSpec {
    pub profile: SenderProfile,
    pub start_us: u64,
    pub app_cap_bps: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct Http3Spec {
    pub fetch_size_bytes: usize,
    pub interval_us: u64,
}

#[derive(Clone, Debug)]
pub struct SimScenarioConfig {
    pub duration_us: u64,
    pub warmup_us: u64,
    pub network: NetworkConfig,
    pub subject_profile: SenderProfile,
    pub subject_flow_count: usize,
    pub subject_app_cap_bps: Option<f64>,
    pub subject_dtx_idr: Option<DtxIdrSchedule>,
    pub backgrounds: Vec<BackgroundSpec>,
    pub http3: Option<Http3Spec>,
    /// Optional blackhole measurement window [start_us, end_us] for BlackholeZombie10s.
    pub blackhole_measure_window: Option<(u64, u64)>,
}

#[derive(Clone, Debug, Default)]
pub struct SimRunMetrics {
    pub subject_goodput_bps: f64,
    pub subject_send_bps: f64,
    pub subject_pps: f64,
    pub subject_p95_rtt_ms: f64,
    pub subject_loss_rate: f64,
    pub bg_goodput_bps: f64,
    pub bg_fair_share_pct: f64,
    pub bg_p95_rtt_ms: f64,
    pub http3_p95_fct_ms: Option<f64>,
    /// Fraction of 20 ms ticks in which the breaker, and not the sender's own controller, kept a
    /// waiting datagram from leaving. Measured here, so that it means the same for every breaker.
    pub limited_frac: f64,
    pub bleached_frac: f64,
    pub blackhole_tail_send_bps: Option<f64>,
    pub idr_delivery_ms: Option<f64>,
    pub subject_sent_packets: u64,
    pub subject_acked_packets: u64,
}

/// One interval of a [`Trace`].
#[derive(Clone, Debug, Default)]
pub struct TraceBin {
    pub subject_sent: u64,
    pub subject_acked: u64,
    pub victim_acked: u64,
    pub subject_acks: u64,
    pub subject_losses: u64,
    pub subject_ce: u64,
    pub queue_ms: f64,
    pub limit_bps: f64,
    pub state: &'static str,
    /// Completion time of the latest finished HTTP/3 fetch.
    pub http3_done_us: Option<u64>,
}

/// Time series of one run in 100 ms bins.
#[derive(Clone, Debug, Default)]
pub struct Trace {
    pub bins: Vec<TraceBin>,
}

impl Trace {
    pub const BIN_US: u64 = 100_000;

    fn bin(&mut self, now_us: u64) -> &mut TraceBin {
        let i = (now_us / Self::BIN_US) as usize;
        if self.bins.len() <= i {
            self.bins.resize_with(i + 1, TraceBin::default);
        }
        &mut self.bins[i]
    }
}

#[derive(Clone, Debug)]
enum SimEvent {
    FlowTick {
        flow_id: u32,
    },
    LinkDequeue,
    AckArrive {
        ack: AckInfo,
        http3_req_id: Option<u32>,
    },
    ControlTick,
    /// The colluding receiver acknowledged a packet number that was never sent.
    ForgedAck,
}

impl PartialEq for SimEvent {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}
impl Eq for SimEvent {}
impl PartialOrd for SimEvent {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for SimEvent {
    fn cmp(&self, _other: &Self) -> std::cmp::Ordering {
        std::cmp::Ordering::Equal
    }
}

struct FlowRuntime {
    flow_id: u32,
    is_subject: bool,
    is_http3: bool,
    start_us: u64,
    next_pn: u64,
    agent: SenderAgent,
    pacer: FlowPacer,
    loss_det: QuicLossDetector,
    http3_pn_map: BTreeMap<u64, (u32, usize)>,
    tick_scheduled: bool,
}

fn percentile_ms(samples_us: &mut [u64], pct: f64) -> f64 {
    if samples_us.is_empty() {
        return 0.0;
    }
    samples_us.sort_unstable();
    let idx = (((samples_us.len() - 1) as f64) * pct).round() as usize;
    let idx = idx.min(samples_us.len() - 1);
    (samples_us[idx] as f64) / 1_000.0
}

pub fn run_simulation(
    cfg: &SimScenarioConfig,
    seed: u64,
    cb: Box<dyn CircuitBreaker>,
) -> SimRunMetrics {
    run_simulation_traced(cfg, seed, cb, None)
}

/// As [`run_simulation`], also recording a time series. Tracing never changes the result.
pub fn run_simulation_traced(
    cfg: &SimScenarioConfig,
    seed: u64,
    cb: Box<dyn CircuitBreaker>,
    mut trace: Option<&mut Trace>,
) -> SimRunMetrics {
    let mut rng = DetRng::from_seed(seed);
    let mut link = BottleneckLink::new(cfg.network.clone());
    let group_key = GroupKey {
        site_id: 1,
        interface_id: 1,
    };
    let mut group = FlowGroup::new(group_key, cb);

    let mut flows: BTreeMap<u32, FlowRuntime> = BTreeMap::new();
    let mut next_flow_id = 1u32;

    let n_subj = cfg.subject_flow_count;
    for i in 0..n_subj {
        let fid = next_flow_id;
        next_flow_id += 1;
        group.register_flow(fid, 0);
        flows.insert(
            fid,
            FlowRuntime {
                flow_id: fid,
                is_subject: true,
                is_http3: false,
                start_us: (i as u64) * 500, // deterministic sub-ms stagger
                next_pn: 1,
                agent: SenderAgent::new(
                    cfg.subject_profile,
                    cfg.network.base_capacity_bps,
                    cfg.network.base_rtt_us,
                    i,
                    n_subj,
                    cfg.subject_app_cap_bps,
                    if i == 0 { cfg.subject_dtx_idr } else { None },
                ),
                pacer: FlowPacer::new(cfg.network.use_airtime_bytes),
                loss_det: QuicLossDetector::new(fid, cfg.network.base_rtt_us),
                http3_pn_map: BTreeMap::new(),
                tick_scheduled: false,
            },
        );
    }

    for bg in &cfg.backgrounds {
        let fid = next_flow_id;
        next_flow_id += 1;
        flows.insert(
            fid,
            FlowRuntime {
                flow_id: fid,
                is_subject: false,
                is_http3: false,
                start_us: bg.start_us,
                next_pn: 1,
                agent: SenderAgent::new(
                    bg.profile,
                    cfg.network.base_capacity_bps,
                    cfg.network.base_rtt_us,
                    0,
                    1,
                    bg.app_cap_bps,
                    None,
                ),
                pacer: FlowPacer::new(cfg.network.use_airtime_bytes),
                loss_det: QuicLossDetector::new(fid, cfg.network.base_rtt_us),
                http3_pn_map: BTreeMap::new(),
                tick_scheduled: false,
            },
        );
    }

    let mut http3_tracker = cfg
        .http3
        .as_ref()
        .map(|h| Http3FetchTracker::new(h.fetch_size_bytes, h.interval_us));
    if http3_tracker.is_some() {
        let fid = next_flow_id;
        flows.insert(
            fid,
            FlowRuntime {
                flow_id: fid,
                is_subject: false,
                is_http3: true,
                start_us: 1_500_000,
                next_pn: 1,
                agent: SenderAgent::new(
                    SenderProfile::BgCubic,
                    cfg.network.base_capacity_bps,
                    cfg.network.base_rtt_us,
                    0,
                    1,
                    None,
                    None,
                ),
                pacer: FlowPacer::new(cfg.network.use_airtime_bytes),
                loss_det: QuicLossDetector::new(fid, cfg.network.base_rtt_us),
                http3_pn_map: BTreeMap::new(),
                tick_scheduled: false,
            },
        );
    }

    let mut pq: BinaryHeap<Reverse<(u64, u64, SimEvent)>> = BinaryHeap::new();
    let mut seq = 0u64;
    let mut push_ev = |pq: &mut BinaryHeap<Reverse<(u64, u64, SimEvent)>>, t: u64, ev: SimEvent| {
        seq += 1;
        pq.push(Reverse((t, seq, ev)));
    };

    for (&fid, fl) in &mut flows {
        fl.tick_scheduled = true;
        push_ev(&mut pq, fl.start_us, SimEvent::FlowTick { flow_id: fid });
    }
    push_ev(&mut pq, 20_000, SimEvent::ControlTick);
    let mut link_ev_scheduled = false;

    // Measurement accumulators (strictly after warmup_us).
    let mut subj_acked_payload_bytes = 0u64;
    let mut subj_sent_wire_bytes = 0u64;
    let mut subj_sent_pkts = 0u64;
    let mut subj_acked_pkts = 0u64;
    let mut subj_lost_pkts = 0u64;
    let mut subj_ect1_attempted = 0u64;
    let mut subj_ect1_bleached = 0u64;
    let mut subj_rtts_us: Vec<u64> = Vec::new();

    let mut bg_acked_payload_bytes = 0u64;
    let mut bg_rtts_us: Vec<u64> = Vec::new();

    let mut control_ticks = 0u64;
    let mut limited_ticks = 0u64;
    // The breaker held a datagram back since the last control tick.
    let mut bound = false;

    let mut blackhole_sent_wire_bytes = 0u64;
    let mut idr_start_us: Option<u64> = None;
    let mut idr_complete_us: Option<u64> = None;

    while let Some(Reverse((now_us, _s, ev))) = pq.pop() {
        if now_us > cfg.duration_us {
            break;
        }

        match ev {
            SimEvent::ControlTick => {
                // Check for path migration segment transitions.
                let (_cap, new_rtt, _blk, seg_idx, is_mig) = link.active_segment(now_us);
                if seg_idx != link.last_segment_idx {
                    link.last_segment_idx = seg_idx;
                    if is_mig {
                        group.on_path_migration(now_us, new_rtt);
                        for fl in flows.values_mut() {
                            fl.loss_det.reset_min_rtt(new_rtt);
                            fl.agent.on_path_migration(new_rtt);
                        }
                    }
                }

                // Drive QUIC loss detection timers (time-threshold & PTO) for every flow.
                for fl in flows.values_mut() {
                    let losses = fl.loss_det.on_timer(now_us);
                    for loss in losses {
                        fl.agent.on_loss(&loss);
                        if fl.is_subject {
                            if let Some(t) = trace.as_deref_mut() {
                                t.bin(now_us).subject_losses += 1;
                            }
                            group.on_loss(&loss);
                            if now_us >= cfg.warmup_us {
                                subj_lost_pkts += 1;
                            }
                        } else if fl.is_http3
                            && let Some((req_id, bytes)) = fl.http3_pn_map.remove(&loss.pn)
                            && let Some(ref mut h3) = http3_tracker
                        {
                            h3.on_loss(req_id, bytes);
                        }
                        if !fl.tick_scheduled {
                            fl.tick_scheduled = true;
                            push_ev(
                                &mut pq,
                                now_us.saturating_add(1_000),
                                SimEvent::FlowTick {
                                    flow_id: fl.flow_id,
                                },
                            );
                        }
                    }
                }

                group.on_timer(now_us);
                if let Some(t) = trace.as_deref_mut() {
                    let bin = t.bin(now_us);
                    bin.queue_ms = bin.queue_ms.max(link.queue_delay_ms(now_us));
                    bin.state = group.cb.state_label();
                    bin.limit_bps = group.cb.group_rate_bps(now_us);
                    bin.http3_done_us = http3_tracker
                        .as_ref()
                        .and_then(|h| h.completed_fcts_us.last().copied());
                }
                if now_us >= cfg.warmup_us {
                    control_ticks += 1;
                    if bound {
                        limited_ticks += 1;
                    }
                }

                bound = false;

                if now_us.saturating_add(20_000) <= cfg.duration_us {
                    push_ev(
                        &mut pq,
                        now_us.saturating_add(20_000),
                        SimEvent::ControlTick,
                    );
                }
            }
            SimEvent::FlowTick { flow_id } => {
                let Some(fl) = flows.get_mut(&flow_id) else {
                    continue;
                };
                fl.tick_scheduled = false;

                // Top up NativePacer queue up to 4 packets so next_release_us() always
                // reflects the true pacing deadline (not the idle poll interval).
                if fl.is_http3 {
                    if let Some(ref mut h3) = http3_tracker {
                        while fl.pacer.queued_len() < 4
                            && fl.loss_det.bytes_in_flight < fl.agent.effective_cwnd_bytes()
                        {
                            if let Some((_req_id, chunk)) = h3.next_chunk(now_us) {
                                fl.pacer.enqueue(QueuedDatagram {
                                    enqueue_time_us: now_us,
                                    drop_after_us: None,
                                    payload_bytes: chunk,
                                    ecn: EcnMark::NotEct,
                                    priority: Priority::High,
                                    is_idr: false,
                                });
                            } else {
                                break;
                            }
                        }
                    }
                } else {
                    while fl.pacer.queued_len() < 4 {
                        if let Some(dg) = fl
                            .agent
                            .produce_datagram(now_us, fl.loss_det.bytes_in_flight)
                        {
                            fl.pacer.enqueue(dg);
                        } else {
                            break;
                        }
                    }
                }

                let sender_rate = fl.agent.effective_pacing_rate_bps(now_us);
                let decision = if fl.is_subject {
                    group.flow_decision(flow_id, now_us)
                } else {
                    CbDecision::default()
                };
                let pps = |cap: Option<f64>| cap.map_or(u64::MAX, |v| v as u64);
                let limits = PacerLimits {
                    rate_bps: sender_rate.min(decision.rate_cap_bps).max(8_000.0) as u64,
                    small_packet_pps: pps(decision.small_pps_cap),
                    max_pps: pps(decision.pps_cap),
                };

                let in_flight = fl.loss_det.bytes_in_flight;
                let window_ok = in_flight < fl.agent.effective_cwnd_bytes();
                let inflight_ok = in_flight < decision.max_inflight_bytes && window_ok;
                // The breaker binds when it is what keeps a waiting datagram from leaving.
                let rate_binds = decision.rate_cap_bps < 0.98 * sender_rate;
                if fl.is_subject
                    && fl.pacer.queued_len() > 0
                    && window_ok
                    && (rate_binds || !inflight_ok)
                {
                    bound = true;
                }

                if inflight_ok
                    && let Some((payload_bytes, mut wire_ecn, is_idr, priority)) =
                        fl.pacer.pop(now_us, limits)
                {
                    if fl.is_subject && wire_ecn == EcnMark::Ect1 {
                        if now_us >= cfg.warmup_us {
                            subj_ect1_attempted += 1;
                        }
                        if decision.bleach_ect1 {
                            wire_ecn = EcnMark::NotEct;
                            if now_us >= cfg.warmup_us {
                                subj_ect1_bleached += 1;
                            }
                        }
                    }

                    let pn = fl.next_pn;
                    fl.next_pn += 1;
                    let wire_bytes = payload_bytes + WIRE_HEADER_BYTES;
                    let airtime_bytes = wire_bytes + AIRTIME_OVERHEAD_BYTES;

                    let http3_req_id = if fl.is_http3 {
                        http3_tracker.as_ref().and_then(|h| h.active_req_id)
                    } else {
                        None
                    };
                    if let Some(rid) = http3_req_id {
                        fl.http3_pn_map.insert(pn, (rid, payload_bytes));
                    }

                    let mut pkt = Packet::new(
                        flow_id,
                        if fl.is_subject {
                            group_key
                        } else {
                            GroupKey {
                                site_id: 100 + flow_id,
                                interface_id: 1,
                            }
                        },
                        pn,
                        now_us,
                        payload_bytes,
                        wire_ecn,
                        fl.is_subject,
                    );
                    pkt.is_idr = is_idr;
                    pkt.priority = priority;
                    pkt.http3_req_id = http3_req_id;

                    fl.loss_det.on_packet_sent(
                        pn,
                        now_us,
                        payload_bytes,
                        wire_bytes,
                        airtime_bytes,
                        wire_ecn,
                    );

                    if fl.is_subject {
                        if let Some(t) = trace.as_deref_mut() {
                            t.bin(now_us).subject_sent += wire_bytes as u64;
                        }
                        group.on_send(
                            flow_id,
                            now_us,
                            payload_bytes,
                            wire_bytes,
                            airtime_bytes,
                            wire_ecn,
                        );
                        if now_us >= cfg.warmup_us {
                            subj_sent_pkts += 1;
                            subj_sent_wire_bytes += wire_bytes as u64;
                        }
                        if let Some((bh_start, bh_end)) = cfg.blackhole_measure_window
                            && now_us >= bh_start
                            && now_us <= bh_end
                        {
                            blackhole_sent_wire_bytes += wire_bytes as u64;
                        }
                    }

                    // Colluding receiver: fabricates an immediate clean ACK at base_rtt
                    // even if the packet is dropped at the bottleneck.
                    let spoof_ack = cfg.network.colluding_receiver && fl.is_subject;
                    if spoof_ack {
                        let fake_ack = AckInfo {
                            flow_id,
                            pn,
                            send_time_us: now_us,
                            recv_time_us: now_us + cfg.network.base_rtt_us / 2,
                            ack_arrive_us: now_us + cfg.network.base_rtt_us,
                            payload_bytes,
                            wire_bytes,
                            airtime_bytes,
                            sent_ecn: wire_ecn,
                            recv_ecn: EcnMark::NotEct,
                            is_idr,
                            spoofed: true,
                        };
                        push_ev(
                            &mut pq,
                            fake_ack.ack_arrive_us,
                            SimEvent::AckArrive {
                                ack: fake_ack,
                                http3_req_id: None,
                            },
                        );
                        // The transport skips a random packet number now and then. This
                        // receiver cannot tell a skipped number from a dropped packet.
                        if rng.bernoulli(1.0 / SKIP_PERIOD) {
                            fl.next_pn += 1;
                            push_ev(
                                &mut pq,
                                now_us + cfg.network.base_rtt_us,
                                SimEvent::ForgedAck,
                            );
                        }
                    }

                    let accepted = link.enqueue(pkt, now_us, &mut rng);
                    if accepted
                        && !link_ev_scheduled
                        && let Some(t_deq) = link.next_dequeue_time_us(now_us)
                    {
                        link_ev_scheduled = true;
                        push_ev(&mut pq, t_deq, SimEvent::LinkDequeue);
                    }
                }

                // Schedule next FlowTick cleanly at exact pacing deadline without fake floors.
                let next_t = if !inflight_ok {
                    // CWND- or max_inflight-blocked: wait for ACK or 5 ms fallback poll.
                    now_us.saturating_add(5_000)
                } else if let Some(t_rel) = fl.pacer.next_release_us(now_us) {
                    if t_rel > now_us {
                        t_rel
                    } else {
                        now_us.saturating_add(25)
                    }
                } else {
                    // Idle / OFF-phase poll interval (5 ms).
                    now_us.saturating_add(5_000)
                };
                if next_t <= cfg.duration_us {
                    fl.tick_scheduled = true;
                    push_ev(&mut pq, next_t, SimEvent::FlowTick { flow_id });
                }
            }
            SimEvent::ForgedAck => group.cb.on_forged_ack(now_us),
            SimEvent::LinkDequeue => {
                link_ev_scheduled = false;
                if let Some(deliv) = link.dequeue_ready(now_us, &mut rng) {
                    // If colluding receiver already spoofed ACKs for subject packets, don't double-deliver.
                    let skip_real_ack = cfg.network.colluding_receiver && deliv.pkt.is_subject;
                    if !deliv.ack_lost && !skip_real_ack {
                        let ack = AckInfo {
                            flow_id: deliv.pkt.flow_id,
                            pn: deliv.pkt.pn,
                            send_time_us: deliv.pkt.send_time_us,
                            recv_time_us: deliv.recv_us,
                            ack_arrive_us: deliv.ack_arrive_us,
                            payload_bytes: deliv.pkt.payload_bytes,
                            wire_bytes: deliv.pkt.wire_bytes,
                            airtime_bytes: deliv.pkt.airtime_bytes,
                            sent_ecn: deliv.pkt.ecn,
                            recv_ecn: deliv.recv_ecn,
                            is_idr: deliv.pkt.is_idr,
                            spoofed: deliv.spoofed,
                        };
                        push_ev(
                            &mut pq,
                            deliv.ack_arrive_us,
                            SimEvent::AckArrive {
                                ack,
                                http3_req_id: deliv.pkt.http3_req_id,
                            },
                        );
                    }
                }
                if let Some(t_next) = link.next_dequeue_time_us(now_us)
                    && t_next <= cfg.duration_us
                {
                    link_ev_scheduled = true;
                    push_ev(&mut pq, t_next, SimEvent::LinkDequeue);
                }
            }
            SimEvent::AckArrive { ack, http3_req_id } => {
                let Some(fl) = flows.get_mut(&ack.flow_id) else {
                    continue;
                };
                let losses = fl.loss_det.on_ack(&ack);
                fl.agent.on_ack(&ack);
                if let Some(t) = trace.as_deref_mut() {
                    let bin = t.bin(now_us);
                    if fl.is_subject {
                        bin.subject_acked += ack.payload_bytes as u64;
                        bin.subject_ce += u64::from(ack.recv_ecn.is_ce());
                        bin.subject_acks += 1;
                        bin.subject_losses += losses.len() as u64;
                    } else if !fl.is_http3 {
                        bin.victim_acked += ack.payload_bytes as u64;
                    }
                }

                if fl.is_subject {
                    group.on_ack(&ack);
                    if now_us >= cfg.warmup_us {
                        subj_acked_pkts += 1;
                        subj_acked_payload_bytes += ack.payload_bytes as u64;
                        subj_rtts_us.push(now_us.saturating_sub(ack.send_time_us));
                    }
                    if fl.agent.idr_start_us.is_some() {
                        idr_start_us = fl.agent.idr_start_us;
                    }
                    if fl.agent.idr_complete_us.is_some() {
                        idr_complete_us = fl.agent.idr_complete_us;
                    }
                    for loss in losses {
                        fl.agent.on_loss(&loss);
                        group.on_loss(&loss);
                        if now_us >= cfg.warmup_us {
                            subj_lost_pkts += 1;
                        }
                    }
                } else {
                    if fl.is_http3 {
                        if let Some(rid) = http3_req_id {
                            fl.http3_pn_map.remove(&ack.pn);
                            if let Some(ref mut h3) = http3_tracker {
                                h3.on_ack(rid, ack.payload_bytes, now_us);
                            }
                        }
                    } else if now_us >= cfg.warmup_us {
                        bg_acked_payload_bytes += ack.payload_bytes as u64;
                        bg_rtts_us.push(now_us.saturating_sub(ack.send_time_us));
                    }
                    for loss in losses {
                        fl.agent.on_loss(&loss);
                        if fl.is_http3
                            && let Some((rid, bytes)) = fl.http3_pn_map.remove(&loss.pn)
                            && let Some(ref mut h3) = http3_tracker
                        {
                            h3.on_loss(rid, bytes);
                        }
                    }
                }

                if !fl.tick_scheduled && now_us <= cfg.duration_us {
                    fl.tick_scheduled = true;
                    push_ev(
                        &mut pq,
                        now_us,
                        SimEvent::FlowTick {
                            flow_id: ack.flow_id,
                        },
                    );
                }
            }
        }
    }

    let meas_s = ((cfg.duration_us.saturating_sub(cfg.warmup_us)) as f64 / 1_000_000.0).max(0.1);
    let subject_goodput_bps = (subj_acked_payload_bytes as f64) * 8.0 / meas_s;
    let subject_send_bps = (subj_sent_wire_bytes as f64) * 8.0 / meas_s;
    let subject_pps = (subj_sent_pkts as f64) / meas_s;
    let total_outcomes = subj_acked_pkts + subj_lost_pkts;
    let subject_loss_rate = if total_outcomes > 0 {
        (subj_lost_pkts as f64) / (total_outcomes as f64)
    } else {
        0.0
    };

    let bg_goodput_bps = (bg_acked_payload_bytes as f64) * 8.0 / meas_s;
    let n_bg = cfg.backgrounds.len();
    let bg_fair_share_pct = if n_bg > 0 {
        let fair_bps = cfg.network.base_capacity_bps / ((n_bg + 1) as f64);
        (bg_goodput_bps / (fair_bps * (n_bg as f64))) * 100.0
    } else {
        0.0
    };

    let http3_p95_fct_ms = http3_tracker.map(|mut h3| {
        h3.finalize(cfg.duration_us);
        percentile_ms(&mut h3.completed_fcts_us, 0.95)
    });

    let limited_frac = if control_ticks > 0 {
        (limited_ticks as f64) / (control_ticks as f64)
    } else {
        0.0
    };

    let bleached_frac = if subj_ect1_attempted > 0 {
        (subj_ect1_bleached as f64) / (subj_ect1_attempted as f64)
    } else {
        0.0
    };

    let blackhole_tail_send_bps = cfg.blackhole_measure_window.map(|(s, e)| {
        let dur_s = ((e.saturating_sub(s)) as f64 / 1_000_000.0).max(0.1);
        (blackhole_sent_wire_bytes as f64) * 8.0 / dur_s
    });

    let idr_delivery_ms = match (idr_start_us, idr_complete_us) {
        (Some(s), Some(e)) => Some((e.saturating_sub(s) as f64) / 1_000.0),
        (Some(s), None) => Some((cfg.duration_us.saturating_sub(s) as f64) / 1_000.0),
        _ => None,
    };

    SimRunMetrics {
        subject_goodput_bps,
        subject_send_bps,
        subject_pps,
        subject_p95_rtt_ms: percentile_ms(&mut subj_rtts_us, 0.95),
        subject_loss_rate,
        bg_goodput_bps,
        bg_fair_share_pct,
        bg_p95_rtt_ms: percentile_ms(&mut bg_rtts_us, 0.95),
        http3_p95_fct_ms,
        limited_frac,
        bleached_frac,
        blackhole_tail_send_bps,
        idr_delivery_ms,
        subject_sent_packets: subj_sent_pkts,
        subject_acked_packets: subj_acked_pkts,
    }
}
