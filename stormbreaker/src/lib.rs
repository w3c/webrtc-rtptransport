// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! `stormbreaker`: a sender-side congestion circuit breaker for transports whose congestion
//! controller is supplied by untrusted application code, such as WebTransport and RtcTransport.
//!
//! The crate is sans-I/O: it owns no sockets, threads, or clocks. The caller reports sends,
//! acknowledgements, and losses with explicit microsecond timestamps, runs scheduled tasks when
//! they fall due, and applies the returned [`Limits`].
//!
//! ```
//! use stormbreaker::{Stormbreaker, State};
//!
//! let mut breaker = Stormbreaker::new();
//! breaker.on_send(0, 1248);
//! if let Some(task) = breaker.poll_task() {
//!     // The caller waits until `task.at_us`, then hands the task back.
//!     breaker.run_task(task.at_us, task);
//! }
//! assert_eq!(breaker.state(), State::Open);
//! assert!(!breaker.is_limiting());
//! ```

#![no_std]
#![forbid(unsafe_code, missing_docs)]

mod breaker;
mod group;
mod num;
mod pacer;

pub use breaker::{AckedPacket, Limits, ScheduledTask, State, Stormbreaker, Verdict};
pub use group::{GroupError, GroupKey, StormbreakerGroup};
pub use num::{prague_bps, tfrc_bps};
pub use pacer::{Datagram, NativePacer, PacerConfig, PacerLimits, Priority};

/// IP, UDP, and QUIC short-header bytes charged to every datagram.
pub const WIRE_HEADER_BYTES: u64 = 48;
/// MAC preamble and inter-frame-space byte equivalent charged to every datagram as airtime.
pub const AIRTIME_OVERHEAD_BYTES: u64 = 64;
/// Datagrams with a payload below this size use the small-packet rate ceiling.
pub const SMALL_PACKET_BYTES: u64 = 300;
/// Local, peer-independent ceiling on small packets per second for one group.
pub const SMALL_PACKET_PPS: u64 = 1_200;
/// Local, peer-independent ceiling on all packets per second for one group.
pub const MAX_PPS: u64 = 12_000;
/// Rate that a clamp never goes below, shared by the whole group.
pub const FLOOR_BPS: u64 = 64_000;
/// Rate allowed for path probing while nothing is acknowledged.
pub const BLACKHOLE_BPS: u64 = 24_000;
