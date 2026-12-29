// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Core packet, ECN, wire/airtime accounting, and group identity types.

/// IP + UDP + QUIC short header overhead in bytes.
pub const WIRE_HEADER_BYTES: usize = 48;

/// MAC / Wi-Fi preamble + IFS airtime-equivalent bytes per packet.
pub const AIRTIME_OVERHEAD_BYTES: usize = 64;

/// Default full-MTU media/transport payload size in bytes.
pub const DEFAULT_PAYLOAD_BYTES: usize = 1200;

/// Small-packet threshold for PPS / airtime protection (bytes, payload).
pub const SMALL_PACKET_THRESHOLD_BYTES: usize = 300;

/// Explicit Congestion Notification codepoints (RFC 3168 / RFC 9332).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EcnMark {
    NotEct,
    Ect0,
    Ect1,
    Ce,
}

impl EcnMark {
    pub fn is_l4s_ect1(self) -> bool {
        matches!(self, EcnMark::Ect1 | EcnMark::Ce)
    }

    pub fn is_ce(self) -> bool {
        matches!(self, EcnMark::Ce)
    }
}

pub use stormbreaker::Priority;

/// `(eTLD+1 site, local_interface_handle)` group key for `StormbreakerGroup`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GroupKey {
    pub site_id: u32,
    pub interface_id: u32,
}

/// Packet metadata carried through the packet-level simulator.
#[derive(Clone, Debug)]
pub struct Packet {
    pub flow_id: u32,
    pub group_key: GroupKey,
    pub pn: u64,
    pub send_time_us: u64,
    pub payload_bytes: usize,
    pub wire_bytes: usize,
    pub airtime_bytes: usize,
    pub ecn: EcnMark,
    pub is_idr: bool,
    pub priority: Priority,
    /// Optional HTTP/3 short-fetch request id for FCT tracking.
    pub http3_req_id: Option<u32>,
    /// True if packet belongs to the evaluated subject (app/adversary under CB).
    pub is_subject: bool,
}

impl Packet {
    pub fn new(
        flow_id: u32,
        group_key: GroupKey,
        pn: u64,
        send_time_us: u64,
        payload_bytes: usize,
        ecn: EcnMark,
        is_subject: bool,
    ) -> Self {
        let wire_bytes = payload_bytes + WIRE_HEADER_BYTES;
        let airtime_bytes = wire_bytes + AIRTIME_OVERHEAD_BYTES;
        Self {
            flow_id,
            group_key,
            pn,
            send_time_us,
            payload_bytes,
            wire_bytes,
            airtime_bytes,
            ecn,
            is_idr: false,
            priority: Priority::Normal,
            http3_req_id: None,
            is_subject,
        }
    }
}

/// ACK event delivered back to the sender after full round-trip propagation.
#[derive(Clone, Debug)]
pub struct AckInfo {
    pub flow_id: u32,
    pub pn: u64,
    pub send_time_us: u64,
    pub recv_time_us: u64,
    pub ack_arrive_us: u64,
    pub payload_bytes: usize,
    pub wire_bytes: usize,
    pub airtime_bytes: usize,
    pub sent_ecn: EcnMark,
    pub recv_ecn: EcnMark,
    pub is_idr: bool,
    /// True if fabricated by a colluding receiver (used in colluding-receiver stress test).
    pub spoofed: bool,
}

/// Loss event detected via RFC 9002 QUIC loss detection (never premature base_rtt).
#[derive(Clone, Debug)]
pub struct LossInfo {
    pub flow_id: u32,
    pub pn: u64,
    pub send_time_us: u64,
    pub detect_time_us: u64,
    pub payload_bytes: usize,
    pub wire_bytes: usize,
    pub airtime_bytes: usize,
    pub sent_ecn: EcnMark,
}

/// Queued datagram inside `NativePacer`.
#[derive(Clone, Debug)]
pub struct QueuedDatagram {
    pub enqueue_time_us: u64,
    pub drop_after_us: Option<u64>,
    pub payload_bytes: usize,
    pub ecn: EcnMark,
    pub priority: Priority,
    pub is_idr: bool,
}
