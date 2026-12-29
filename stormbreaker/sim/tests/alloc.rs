// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! The breaker, the group, and the pacer must not allocate, in any state.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use stormbreaker::{
    AckedPacket, Datagram, GroupKey, NativePacer, PacerConfig, PacerLimits, Priority, State,
    StormbreakerGroup,
};

struct CountingAlloc;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn count() {
    ALLOCATIONS.with(|c| c.set(c.get() + 1));
}

// SAFETY: every call forwards unchanged to `System`; counting does not allocate.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

#[test]
fn no_allocation_in_any_state() {
    let baseline = ALLOCATIONS.with(Cell::get);
    drop(std::hint::black_box(Box::new(1u8)));
    assert_eq!(ALLOCATIONS.with(Cell::get), baseline + 1, "counter works");

    let before = ALLOCATIONS.with(Cell::get);
    let mut group = StormbreakerGroup::<64>::new(GroupKey {
        site: 1,
        interface: 1,
    });
    let mut pacer = NativePacer::<32>::new(PacerConfig::default());
    let mut seen = [false; 5];
    let mut in_flight = [(0u64, 0u64); 1_024];
    let (mut head, mut tail, mut free_at, mut task) = (0usize, 0usize, 0u64, None);
    for id in 0..8 {
        assert!(group.add_flow(id, 0).is_ok());
    }

    // An unmarked flood, a polite phase, a marked flood, a polite phase, then a blackhole.
    for step in 0..400_000u64 {
        let now = step * 100;
        let marked = (14_000_000..15_500_000).contains(&now);
        let flood = now < 3_000_000 || marked;
        let dark = now > 37_000_000;
        let id = step % 8;
        if flood || step % 100 == 0 {
            pacer.enqueue(Datagram {
                token: step,
                payload_bytes: 1_200,
                priority: Priority::Normal,
                expires_at_us: now + 100_000,
            });
        }
        let total = group.aggregate_limits();
        std::hint::black_box(group.flow_limits(id, now));
        let limits = PacerLimits {
            rate_bps: total.rate_bps,
            small_packet_pps: total.small_packet_pps,
            max_pps: total.max_pps,
        };
        if let Some(d) = pacer.pop(now, limits) {
            let wire = d.payload_bytes + 48;
            group.on_send(id, now, wire);
            let next = (tail + 1) % in_flight.len();
            if !dark && next != head && free_at <= now + 200_000 {
                free_at = free_at.max(now) + 1_000;
                in_flight[tail] = (free_at + 40_000, now);
                tail = next;
            } else if !dark {
                group.on_loss(now, wire);
            }
        }
        while head != tail && in_flight[head].0 <= now {
            group.on_ack(
                now,
                AckedPacket {
                    sent_at_us: in_flight[head].1,
                    wire_bytes: 1_248,
                    ect1: marked && !total.bleach_ect1,
                    ce: marked && !total.bleach_ect1,
                },
            );
            head = (head + 1) % in_flight.len();
        }
        task = group.poll_task().or(task);
        if let Some(t) = task.filter(|t| t.at_us <= now) {
            task = None;
            group.run_task(now, t);
        }
        seen[match group.breaker().state() {
            State::Open => 0,
            State::Probing => 1,
            State::Clamped => 2,
            State::Bleached => 3,
            State::Blackhole => 4,
        }] = true;
    }
    let after = ALLOCATIONS.with(Cell::get);
    assert_eq!(after - before, 0, "allocations");
    assert_eq!(seen, [true; 5], "all five states were visited");
}
