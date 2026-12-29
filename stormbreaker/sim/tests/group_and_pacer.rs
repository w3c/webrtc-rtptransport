// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! `StormbreakerGroup` fairness and `NativePacer` limits.

use stormbreaker::{
    AckedPacket, Datagram, GroupError, GroupKey, NativePacer, PacerConfig, PacerLimits, Priority,
    SMALL_PACKET_PPS, State, StormbreakerGroup,
};

const WIRE: u64 = 1_248;
const KEY: GroupKey = GroupKey {
    site: 7,
    interface: 1,
};

/// Runs `flows` flows, each paced at its own limit, over a 10 Mbps, 50 ms link with 500 ms of
/// buffer, until the group has been clamped for a while. Flow 0 wants 100 kbps, the rest 5 Mbps.
fn clamped_group(flows: u64) -> (StormbreakerGroup<64>, u64) {
    let mut g = StormbreakerGroup::<64>::new(KEY);
    for id in 0..flows {
        g.add_flow(id, 0).unwrap();
    }
    let mut next = vec![0u64; flows as usize];
    let mut acks = std::collections::VecDeque::new();
    let (mut free_at, mut task) = (0u64, None);
    for i in 0..60_000u64 {
        let now = i * 100;
        for id in 0..flows {
            if next[id as usize] > now {
                continue;
            }
            let app = if id == 0 { 100_000 } else { 5_000_000 };
            let rate = g.flow_limits(id, now).rate_bps.min(app);
            next[id as usize] = now + WIRE * 8_000_000 / rate;
            g.on_send(id, now, WIRE);
            if free_at < now + 500_000 {
                free_at = free_at.max(now) + 1_000;
                acks.push_back((free_at + 50_000, now));
            } else {
                g.on_loss(now, WIRE);
            }
        }
        while let Some((at, sent_at_us)) = acks.front().copied().filter(|a| a.0 <= now) {
            acks.pop_front();
            g.on_ack(
                at,
                AckedPacket {
                    sent_at_us,
                    wire_bytes: WIRE,
                    ect1: false,
                    ce: false,
                },
            );
        }
        task = g.poll_task().or(task);
        if let Some(t) = task.filter(|t| t.at_us <= now) {
            task = None;
            g.run_task(now, t);
        }
        if g.breaker().state() == State::Clamped && now > 5_000_000 {
            return (g, now);
        }
    }
    panic!("the group was never clamped: {:?}", g.breaker().state());
}

#[test]
fn a_swarm_shares_one_budget() {
    let (g, now) = clamped_group(41);
    let total = g.aggregate_limits().rate_bps;
    let sum: u64 = (0..41).map(|id| g.flow_limits(id, now).rate_bps).sum();
    assert!(sum <= total, "{sum} > {total}");
    assert!(sum >= total / 2, "{sum} << {total}");
}

#[test]
fn a_quiet_sibling_keeps_its_rate_while_loud_flows_are_cut() {
    let (g, now) = clamped_group(9);
    let quiet = g.flow_limits(0, now).rate_bps;
    assert!((150_000..300_000).contains(&quiet), "{quiet}");
    let total = g.aggregate_limits().rate_bps;
    for id in 1..9 {
        let loud = g.flow_limits(id, now).rate_bps;
        assert!(loud > total / 9 && loud < total / 7, "{loud} of {total}");
    }
}

#[test]
fn reconnecting_does_not_clear_a_clamp() {
    let (mut g, now) = clamped_group(41);
    let before = g.aggregate_limits();
    for id in 0..41 {
        g.remove_flow(id);
    }
    g.add_flow(1_000, now).unwrap();
    assert_eq!(g.aggregate_limits(), before);
    assert_eq!(g.flow_limits(1_000, now).rate_bps, before.rate_bps);
}

#[test]
fn a_full_group_refuses_new_flows() {
    let mut g = StormbreakerGroup::<2>::new(KEY);
    assert_eq!(g.add_flow(1, 0), Ok(()));
    assert_eq!(g.add_flow(1, 0), Ok(()));
    assert_eq!(g.add_flow(2, 0), Ok(()));
    assert_eq!(g.add_flow(3, 0), Err(GroupError::Full));
    g.remove_flow(1);
    assert_eq!(g.add_flow(3, 0), Ok(()));
}

const FAST: PacerLimits = PacerLimits {
    rate_bps: 1_000_000_000,
    small_packet_pps: SMALL_PACKET_PPS,
    max_pps: 12_000,
};

fn datagram(token: u64, payload_bytes: u64, priority: Priority) -> Datagram {
    Datagram {
        token,
        payload_bytes,
        priority,
        expires_at_us: u64::MAX,
    }
}

/// Keeps the pacer full and returns the send times during `duration_us`.
fn drain(payload: u64, limits: PacerLimits, duration_us: u64) -> Vec<u64> {
    let mut p = NativePacer::<32>::new(PacerConfig::default());
    let (mut now, mut times) = (1_000_000u64, Vec::new());
    let end = now + duration_us;
    while now < end {
        while p.enqueue(datagram(0, payload, Priority::Normal)) {}
        while p.pop(now, limits).is_some() {
            times.push(now);
            while p.enqueue(datagram(0, payload, Priority::Normal)) {}
        }
        now = p.next_release_us(now).unwrap();
    }
    times
}

#[test]
fn bursts_are_counted_in_packets_at_every_size() {
    for payload in [64, 300, 1_200] {
        let times = drain(payload, FAST, 200_000);
        let longest = times
            .chunk_by(|a, b| a == b)
            .map(<[u64]>::len)
            .max()
            .unwrap();
        assert!(longest <= 6, "{payload} B: {longest}");
    }
}

#[test]
fn small_packets_have_their_own_rate_ceiling() {
    let small = drain(64, FAST, 1_000_000).len() as u64;
    assert!((1_100..=SMALL_PACKET_PPS + 1).contains(&small), "{small}");
    let large = drain(1_200, FAST, 1_000_000).len();
    assert!((11_000..=12_100).contains(&large), "{large}");
}

#[test]
fn the_byte_rate_includes_airtime() {
    let limits = PacerLimits {
        rate_bps: 10_000_000,
        ..FAST
    };
    let packets = drain(1_200, limits, 1_000_000).len() as u64;
    let bps = packets * (1_200 + 48 + 64) * 8;
    assert!((9_500_000..=10_200_000).contains(&bps), "{bps}");
}

#[test]
fn priority_order_and_expiry() {
    let mut p = NativePacer::<4>::new(PacerConfig::default());
    p.enqueue(datagram(1, 1_200, Priority::Low));
    p.enqueue(datagram(2, 1_200, Priority::Normal));
    p.enqueue(datagram(3, 1_200, Priority::High));
    p.enqueue(Datagram {
        expires_at_us: 500,
        ..datagram(4, 1_200, Priority::High)
    });
    let mut order = Vec::new();
    let mut now = 1_000;
    while let Some(at) = p.next_release_us(now) {
        now = at;
        order.extend(p.pop(now, FAST).map(|d| d.token));
    }
    assert_eq!(order, [3, 2, 1]);
    assert_eq!(p.expired(), 1);
    assert!(p.is_empty());
}

#[test]
fn a_full_class_refuses_datagrams() {
    let mut p = NativePacer::<2>::new(PacerConfig::default());
    assert!(p.enqueue(datagram(1, 100, Priority::Low)));
    assert!(p.enqueue(datagram(2, 100, Priority::Low)));
    assert!(!p.enqueue(datagram(3, 100, Priority::Low)));
    assert!(p.enqueue(datagram(4, 100, Priority::High)));
    assert_eq!(p.len(), 3);
}

#[test]
fn an_open_group_does_not_throttle_a_resuming_or_growing_flow() {
    let mut g = StormbreakerGroup::<4>::new(KEY);
    g.add_flow(1, 0).unwrap();
    g.add_flow(2, 0).unwrap();
    let mut now = 0;
    // Flow 1 sends 100 kbps and flow 2 is idle.
    while now < 3_000_000 {
        g.on_send(1, now, WIRE);
        g.on_ack(
            now + 1,
            AckedPacket {
                sent_at_us: now.saturating_sub(40_000),
                wire_bytes: WIRE,
                ect1: false,
                ce: false,
            },
        );
        now += 100_000;
    }
    let total = g.aggregate_limits().rate_bps;
    assert!(g.flow_limits(1, now).rate_bps > total / 2);
    // After a silence of 3 s, the old demand must not cap a keyframe.
    now += 3_000_000;
    g.on_send(1, now, WIRE);
    assert!(g.flow_limits(1, now).rate_bps > total / 2);
}
