// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Packet-level simulator and benchmark for circuit breakers beneath untrusted congestion control.
//!
//! - [`network`], [`quic_loss`], [`pacer`], [`sim`]: a deterministic discrete-event bottleneck with
//!   RFC 9002 loss detection, several queue disciplines, and wireless loss models.
//! - [`senders`]: seven published congestion controllers and eighteen broken or hostile senders.
//! - [`baselines`], [`arms`]: five reference breakers and Stormbreaker behind one trait.
//! - [`scenarios`], [`runner`]: the benchmark cells, their criteria, and scoring.
//! - [`stress`]: random scenarios.

#![forbid(unsafe_code)]
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod arms;
pub mod baselines;
pub mod network;
pub mod pacer;
pub mod quic_loss;
pub mod rng;
pub mod runner;
pub mod scenarios;
pub mod senders;
pub mod sha256;
pub mod sim;
pub mod stats;
pub mod stress;
pub mod types;
