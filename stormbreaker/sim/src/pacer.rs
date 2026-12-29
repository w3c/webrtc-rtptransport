// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Adapter from the simulator's datagrams to [`stormbreaker::NativePacer`], used by every flow and
//! under every breaker.

use stormbreaker::{Datagram, NativePacer, PacerConfig, PacerLimits, Priority};

use crate::types::{EcnMark, QueuedDatagram};

/// A released datagram: payload size, ECN codepoint, keyframe flag, and priority.
pub type Released = (usize, EcnMark, bool, Priority);

/// Paces one flow. ECN codepoint and keyframe flag travel in the datagram's token.
#[derive(Clone, Debug)]
pub struct FlowPacer(NativePacer<8>);

impl FlowPacer {
    pub fn new(charge_airtime: bool) -> Self {
        Self(NativePacer::new(PacerConfig {
            charge_airtime,
            ..PacerConfig::default()
        }))
    }

    pub fn queued_len(&self) -> usize {
        self.0.len()
    }

    pub fn enqueue(&mut self, d: QueuedDatagram) -> bool {
        self.0.enqueue(Datagram {
            token: (u64::from(d.is_idr) << 1) | u64::from(d.ecn == EcnMark::Ect1),
            payload_bytes: d.payload_bytes as u64,
            priority: d.priority,
            expires_at_us: d
                .drop_after_us
                .map_or(u64::MAX, |ttl| d.enqueue_time_us + ttl + 1),
        })
    }

    pub fn next_release_us(&mut self, now_us: u64) -> Option<u64> {
        self.0.next_release_us(now_us)
    }

    pub fn pop(&mut self, now_us: u64, limits: PacerLimits) -> Option<Released> {
        let d = self.0.pop(now_us, limits)?;
        let ecn = if d.token & 1 == 1 {
            EcnMark::Ect1
        } else {
            EcnMark::NotEct
        };
        Some((d.payload_bytes as usize, ecn, d.token & 2 == 2, d.priority))
    }
}
