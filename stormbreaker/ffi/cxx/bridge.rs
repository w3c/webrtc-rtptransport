// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! `cxx` bridge for C++ engines that already build Rust with `cxx`.
//!
//! This file is a template and not part of the workspace, which has no external dependencies. Copy
//! it into a crate that depends on `cxx` and `stormbreaker`. It exposes `stormbreaker::Breaker` to
//! C++ as an opaque type in a `rust::Box`.

use stormbreaker::{AckedPacket, GroupKey, ScheduledTask, StormbreakerGroup};

#[cxx::bridge(namespace = "stormbreaker")]
mod ffi {
    /// Limits for one flow. `max_inflight_bytes` is `UINT64_MAX` when there is none.
    struct FlowLimits {
        rate_bps: u64,
        max_inflight_bytes: u64,
        small_packet_pps: u64,
        max_pps: u64,
        bleach_ect1: bool,
    }

    extern "Rust" {
        type Breaker;

        fn new_breaker(site: u64, interface: u64) -> Box<Breaker>;
        fn add_flow(self: &mut Breaker, flow: u64, now_us: u64) -> bool;
        fn remove_flow(self: &mut Breaker, flow: u64);
        fn on_send(self: &mut Breaker, flow: u64, now_us: u64, wire_bytes: u64);
        fn on_ack(
            self: &mut Breaker,
            now_us: u64,
            sent_at_us: u64,
            wire_bytes: u64,
            ect1: bool,
            ce: bool,
        );
        fn on_loss(self: &mut Breaker, sent_at_us: u64, wire_bytes: u64);
        fn on_path_change(self: &mut Breaker, now_us: u64);
        fn on_forged_ack(self: &mut Breaker, now_us: u64);
        fn next_task_us(self: &Breaker) -> u64;
        fn run_task(self: &mut Breaker, now_us: u64) -> bool;
        fn flow_limits(self: &Breaker, flow: u64, now_us: u64) -> FlowLimits;
    }
}

pub struct Breaker {
    group: StormbreakerGroup<64>,
    task: Option<ScheduledTask>,
}

fn new_breaker(site: u64, interface: u64) -> Box<Breaker> {
    Box::new(Breaker {
        group: StormbreakerGroup::new(GroupKey { site, interface }),
        task: None,
    })
}

impl Breaker {
    fn sync(&mut self) {
        if let Some(task) = self.group.poll_task() {
            self.task = Some(task);
        }
    }

    fn add_flow(&mut self, flow: u64, now_us: u64) -> bool {
        self.group.add_flow(flow, now_us).is_ok()
    }

    fn remove_flow(&mut self, flow: u64) {
        self.group.remove_flow(flow);
    }

    fn on_send(&mut self, flow: u64, now_us: u64, wire_bytes: u64) {
        self.group.on_send(flow, now_us, wire_bytes);
        self.sync();
    }

    fn on_ack(&mut self, now_us: u64, sent_at_us: u64, wire_bytes: u64, ect1: bool, ce: bool) {
        let packet = AckedPacket {
            sent_at_us,
            wire_bytes,
            ect1,
            ce,
        };
        self.group.on_ack(now_us, packet);
        self.sync();
    }

    fn on_loss(&mut self, sent_at_us: u64, wire_bytes: u64) {
        self.group.on_loss(sent_at_us, wire_bytes);
        self.sync();
    }

    fn on_path_change(&mut self, now_us: u64) {
        self.group.on_path_change(now_us);
        self.sync();
    }

    fn on_forged_ack(&mut self, now_us: u64) {
        self.group.on_forged_ack(now_us);
        self.sync();
    }

    fn next_task_us(&self) -> u64 {
        self.task.map_or(u64::MAX, |t| t.at_us)
    }

    fn run_task(&mut self, now_us: u64) -> bool {
        let Some(task) = self.task.take_if(|t| t.at_us <= now_us) else {
            return false;
        };
        self.group.run_task(now_us, task);
        self.sync();
        true
    }

    fn flow_limits(&self, flow: u64, now_us: u64) -> ffi::FlowLimits {
        let l = self.group.flow_limits(flow, now_us);
        ffi::FlowLimits {
            rate_bps: l.rate_bps,
            max_inflight_bytes: l.max_inflight_bytes.unwrap_or(u64::MAX),
            small_packet_pps: l.small_packet_pps,
            max_pps: l.max_pps,
            bleach_ect1: l.bleach_ect1,
        }
    }
}
