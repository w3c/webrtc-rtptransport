// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! C ABI for `stormbreaker`, for native engines and for `wasm32-unknown-unknown`.
//!
//! `include/stormbreaker.h` declares and documents these functions. The core crate forbids unsafe
//! code, and exporting a symbol counts as unsafe, so the exports live here. Pointers are taken as
//! `Option<&mut T>` and `Option<Box<T>>`, which have the layout of nullable C pointers. No function
//! body contains unsafe code, and only [`stormbreaker_group_new`] allocates.

#![deny(unsafe_op_in_unsafe_fn, missing_docs)]

use stormbreaker::{AckedPacket, GroupKey, Limits, ScheduledTask, State, StormbreakerGroup};

/// Flows that one group accepts.
pub const STORMBREAKER_MAX_FLOWS: usize = 64;

/// Limits for one flow. `max_inflight_bytes` is `UINT64_MAX` when there is none.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StormbreakerLimits {
    /// Wire-rate ceiling in bits per second.
    pub rate_bps: u64,
    /// Bytes-in-flight ceiling.
    pub max_inflight_bytes: u64,
    /// Ceiling on datagrams with a payload below 300 bytes per second.
    pub small_packet_pps: u64,
    /// Ceiling on all datagrams per second.
    pub max_pps: u64,
    /// Send `Not-ECT` instead of `ECT(1)`.
    pub bleach_ect1: bool,
}

impl From<Limits> for StormbreakerLimits {
    fn from(l: Limits) -> Self {
        Self {
            rate_bps: l.rate_bps,
            max_inflight_bytes: l.max_inflight_bytes.unwrap_or(u64::MAX),
            small_packet_pps: l.small_packet_pps,
            max_pps: l.max_pps,
            bleach_ect1: l.bleach_ect1,
        }
    }
}

/// Opaque handle: one breaker shared by the transports of a site and interface.
pub struct Group {
    inner: StormbreakerGroup<STORMBREAKER_MAX_FLOWS>,
    task: Option<ScheduledTask>,
    limits: StormbreakerLimits,
}

impl Group {
    fn sync(&mut self) {
        if let Some(task) = self.inner.poll_task() {
            self.task = Some(task);
        }
    }
}

/// Creates a group.
#[unsafe(no_mangle)]
pub extern "C" fn stormbreaker_group_new(site: u64, interface: u64) -> Box<Group> {
    let inner = StormbreakerGroup::new(GroupKey { site, interface });
    let limits = inner.aggregate_limits().into();
    Box::new(Group {
        inner,
        task: None,
        limits,
    })
}

/// Destroys a group. Null is ignored.
#[unsafe(no_mangle)]
pub extern "C" fn stormbreaker_group_free(group: Option<Box<Group>>) {
    drop(group);
}

/// Adds a flow. Returns false if the group is full or null.
#[unsafe(no_mangle)]
pub extern "C" fn stormbreaker_group_add_flow(
    group: Option<&mut Group>,
    flow: u64,
    now_us: u64,
) -> bool {
    group.is_some_and(|g| g.inner.add_flow(flow, now_us).is_ok())
}

/// Removes a flow. Congestion state stays with the group.
#[unsafe(no_mangle)]
pub extern "C" fn stormbreaker_group_remove_flow(group: Option<&mut Group>, flow: u64) {
    if let Some(g) = group {
        g.inner.remove_flow(flow);
    }
}

/// Reports a datagram handed to the network.
#[unsafe(no_mangle)]
pub extern "C" fn stormbreaker_group_on_send(
    group: Option<&mut Group>,
    flow: u64,
    now_us: u64,
    wire_bytes: u64,
) {
    if let Some(g) = group {
        g.inner.on_send(flow, now_us, wire_bytes);
        g.sync();
    }
}

/// Reports an acknowledged datagram.
#[unsafe(no_mangle)]
pub extern "C" fn stormbreaker_group_on_ack(
    group: Option<&mut Group>,
    now_us: u64,
    sent_at_us: u64,
    wire_bytes: u64,
    ect1: bool,
    ce: bool,
) {
    if let Some(g) = group {
        g.inner.on_ack(
            now_us,
            AckedPacket {
                sent_at_us,
                wire_bytes,
                ect1,
                ce,
            },
        );
        g.sync();
    }
}

/// Reports a datagram that the transport's loss detection declared lost.
#[unsafe(no_mangle)]
pub extern "C" fn stormbreaker_group_on_loss(
    group: Option<&mut Group>,
    sent_at_us: u64,
    wire_bytes: u64,
) {
    if let Some(g) = group {
        g.inner.on_loss(sent_at_us, wire_bytes);
        g.sync();
    }
}

/// Reports a move to a different network path.
#[unsafe(no_mangle)]
pub extern "C" fn stormbreaker_group_on_path_change(group: Option<&mut Group>, now_us: u64) {
    if let Some(g) = group {
        g.inner.on_path_change(now_us);
        g.sync();
    }
}

/// Reports an acknowledgement of a packet number that was never sent.
#[unsafe(no_mangle)]
pub extern "C" fn stormbreaker_group_on_forged_ack(group: Option<&mut Group>, now_us: u64) {
    if let Some(g) = group {
        g.inner.on_forged_ack(now_us);
        g.sync();
    }
}

/// Time at which to call [`stormbreaker_group_run_task`] next, or `UINT64_MAX` for never.
#[unsafe(no_mangle)]
pub extern "C" fn stormbreaker_group_next_task_us(group: Option<&Group>) -> u64 {
    group.and_then(|g| g.task).map_or(u64::MAX, |t| t.at_us)
}

/// Runs the scheduled task if it is due. Returns whether it ran.
#[unsafe(no_mangle)]
pub extern "C" fn stormbreaker_group_run_task(group: Option<&mut Group>, now_us: u64) -> bool {
    let Some(g) = group else { return false };
    let Some(task) = g.task.take_if(|t| t.at_us <= now_us) else {
        return false;
    };
    g.inner.run_task(now_us, task);
    g.sync();
    true
}

/// Limits for one flow. The pointer stays valid until the next call with this group.
#[unsafe(no_mangle)]
pub extern "C" fn stormbreaker_group_flow_limits(
    group: Option<&mut Group>,
    flow: u64,
    now_us: u64,
) -> Option<&StormbreakerLimits> {
    let g = group?;
    g.limits = g.inner.flow_limits(flow, now_us).into();
    Some(&g.limits)
}

/// Current state: 0 open, 1 probing, 2 clamped, 3 bleached, 4 blackhole.
#[unsafe(no_mangle)]
pub extern "C" fn stormbreaker_group_state(group: Option<&Group>) -> u32 {
    match group.map(|g| g.inner.breaker().state()) {
        None | Some(State::Open) => 0,
        Some(State::Probing) => 1,
        Some(State::Clamped) => 2,
        Some(State::Bleached) => 3,
        Some(State::Blackhole) => 4,
    }
}

/// Whether the breaker is holding the sender back.
#[unsafe(no_mangle)]
pub extern "C" fn stormbreaker_group_is_limiting(group: Option<&Group>) -> bool {
    group.is_some_and(|g| g.inner.breaker().is_limiting())
}
