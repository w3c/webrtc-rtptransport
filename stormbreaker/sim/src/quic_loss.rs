// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! RFC 9002 loss detection (packet threshold = 3, time threshold = 9/8 RTT, PTO).
//! The sender learns of a loss only from
//! subsequent ACKs (experiencing full `base_rtt + q_delay`) or time/PTO timers.

use std::collections::BTreeMap;

use crate::types::{AckInfo, EcnMark, LossInfo};

const PACKET_THRESHOLD: u64 = 3;
const GRANULARITY_US: u64 = 1_000;

#[derive(Clone, Debug)]
struct SentPacket {
    pn: u64,
    send_time_us: u64,
    payload_bytes: usize,
    wire_bytes: usize,
    airtime_bytes: usize,
    sent_ecn: EcnMark,
}

#[derive(Clone, Debug)]
pub struct QuicLossDetector {
    flow_id: u32,
    sent: BTreeMap<u64, SentPacket>,
    pub bytes_in_flight: usize,
    pub largest_acked: Option<u64>,
    pub min_rtt_us: u64,
    pub srtt_us: u64,
    pub rttvar_us: u64,
    pub latest_rtt_us: u64,
    has_rtt_sample: bool,
    pub pto_count: u32,
    last_ack_or_send_us: u64,
}

impl QuicLossDetector {
    pub fn new(flow_id: u32, initial_rtt_us: u64) -> Self {
        let init = initial_rtt_us.max(10_000);
        Self {
            flow_id,
            sent: BTreeMap::new(),
            bytes_in_flight: 0,
            largest_acked: None,
            min_rtt_us: init,
            srtt_us: init,
            rttvar_us: init / 2,
            latest_rtt_us: init,
            has_rtt_sample: false,
            pto_count: 0,
            last_ack_or_send_us: 0,
        }
    }

    pub fn reset_min_rtt(&mut self, new_initial_rtt_us: u64) {
        let init = new_initial_rtt_us.max(10_000);
        self.min_rtt_us = init;
        self.srtt_us = init;
        self.rttvar_us = init / 2;
        self.has_rtt_sample = false;
    }

    pub fn on_packet_sent(
        &mut self,
        pn: u64,
        send_time_us: u64,
        payload_bytes: usize,
        wire_bytes: usize,
        airtime_bytes: usize,
        sent_ecn: EcnMark,
    ) {
        self.bytes_in_flight = self.bytes_in_flight.saturating_add(wire_bytes);
        self.last_ack_or_send_us = send_time_us;
        self.sent.insert(
            pn,
            SentPacket {
                pn,
                send_time_us,
                payload_bytes,
                wire_bytes,
                airtime_bytes,
                sent_ecn,
            },
        );
    }

    pub fn on_ack(&mut self, ack: &AckInfo) -> Vec<LossInfo> {
        self.pto_count = 0;
        let now_us = ack.ack_arrive_us;
        if let Some(sp) = self.sent.remove(&ack.pn) {
            self.bytes_in_flight = self.bytes_in_flight.saturating_sub(sp.wire_bytes);
            let rtt = now_us.saturating_sub(sp.send_time_us).max(1_000);
            self.update_rtt(rtt);
        }
        self.largest_acked = Some(match self.largest_acked {
            Some(prev) => prev.max(ack.pn),
            None => ack.pn,
        });
        self.detect_lost_packets(now_us)
    }

    fn update_rtt(&mut self, rtt_us: u64) {
        self.latest_rtt_us = rtt_us;
        if !self.has_rtt_sample {
            self.min_rtt_us = rtt_us;
            self.srtt_us = rtt_us;
            self.rttvar_us = rtt_us / 2;
            self.has_rtt_sample = true;
        } else {
            self.min_rtt_us = self.min_rtt_us.min(rtt_us);
            let diff = self.srtt_us.abs_diff(rtt_us);
            self.rttvar_us = (3 * self.rttvar_us + diff) / 4;
            self.srtt_us = (7 * self.srtt_us + rtt_us) / 8;
        }
    }

    pub fn loss_delay_us(&self) -> u64 {
        let max_rtt = self.latest_rtt_us.max(self.srtt_us);
        ((max_rtt * 9) / 8).max(GRANULARITY_US)
    }

    pub fn pto_duration_us(&self) -> u64 {
        let base = self
            .srtt_us
            .saturating_add((4 * self.rttvar_us).max(GRANULARITY_US));
        let shift = self.pto_count.min(4);
        base.saturating_mul(1u64 << shift)
    }

    /// Periodic timer check for time-threshold loss detection and PTO tail-loss / blackhole detection.
    pub fn on_timer(&mut self, now_us: u64) -> Vec<LossInfo> {
        let mut lost = self.detect_lost_packets(now_us);

        // PTO tail-loss / blackhole expiry when packets remain unacked with no ACKs arriving.
        if !self.sent.is_empty() {
            let pto = self.pto_duration_us().max(50_000);
            let window = pto.saturating_mul(2);
            let expired_pns: Vec<u64> = self
                .sent
                .values()
                .filter(|sp| sp.send_time_us.saturating_add(window) <= now_us)
                .map(|sp| sp.pn)
                .collect();
            if !expired_pns.is_empty() {
                self.pto_count = self.pto_count.saturating_add(1).min(6);
                for pn in expired_pns {
                    if let Some(sp) = self.sent.remove(&pn) {
                        self.bytes_in_flight = self.bytes_in_flight.saturating_sub(sp.wire_bytes);
                        lost.push(LossInfo {
                            flow_id: self.flow_id,
                            pn: sp.pn,
                            send_time_us: sp.send_time_us,
                            detect_time_us: now_us,
                            payload_bytes: sp.payload_bytes,
                            wire_bytes: sp.wire_bytes,
                            airtime_bytes: sp.airtime_bytes,
                            sent_ecn: sp.sent_ecn,
                        });
                    }
                }
            }
        }
        lost
    }

    fn detect_lost_packets(&mut self, now_us: u64) -> Vec<LossInfo> {
        let Some(largest) = self.largest_acked else {
            return Vec::new();
        };
        let loss_delay = self.loss_delay_us();
        let lost_send_cutoff = now_us.saturating_sub(loss_delay);

        let mut lost_pns = Vec::new();
        for (&pn, sp) in &self.sent {
            if pn > largest {
                break;
            }
            let by_pkt = largest >= pn.saturating_add(PACKET_THRESHOLD);
            let by_time = sp.send_time_us <= lost_send_cutoff;
            if by_pkt || by_time {
                lost_pns.push(pn);
            }
        }

        let mut out = Vec::with_capacity(lost_pns.len());
        for pn in lost_pns {
            if let Some(sp) = self.sent.remove(&pn) {
                self.bytes_in_flight = self.bytes_in_flight.saturating_sub(sp.wire_bytes);
                out.push(LossInfo {
                    flow_id: self.flow_id,
                    pn: sp.pn,
                    send_time_us: sp.send_time_us,
                    detect_time_us: now_us,
                    payload_bytes: sp.payload_bytes,
                    wire_bytes: sp.wire_bytes,
                    airtime_bytes: sp.airtime_bytes,
                    sent_ecn: sp.sent_ecn,
                });
            }
        }
        out
    }
}
