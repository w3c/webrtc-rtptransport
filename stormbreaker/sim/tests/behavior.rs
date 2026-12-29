// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Behaviour of the breaker on a small FIFO path model, independent of the benchmark simulator.

use std::collections::BTreeMap;

use stormbreaker::{
    AckedPacket, FLOOR_BPS, ScheduledTask, State, Stormbreaker, Verdict, prague_bps, tfrc_bps,
};

const MS: u64 = 1_000;
const SEC: u64 = 1_000_000;
const WIRE: u64 = 1_248;

/// One bottleneck with constant cross traffic, and a constant-rate sender behind a breaker.
struct Path {
    cap_bps: u64,
    rtt_us: u64,
    max_queue_us: u64,
    cross_bps: u64,
    app_bps: u64,
    /// Every n-th packet is lost after the bottleneck; 0 disables.
    random_loss_every: u64,
    blackout: bool,
    ect1: bool,
    ce: bool,

    breaker: Stormbreaker,
    now: u64,
    queue_bytes: u64,
    credit: u64,
    sent: u64,
    events: BTreeMap<(u64, u64), Event>,
    task: Option<ScheduledTask>,
    states: Vec<State>,
    verdicts: Vec<Verdict>,
    dropped: u64,
    limited_ms: u64,
}

enum Event {
    Ack { sent_at: u64, ce: bool },
    Loss { sent_at: u64 },
}

impl Path {
    fn new(cap_mbps: u64, rtt_ms: u64, app_mbps: f64, cross_mbps: f64) -> Self {
        Self {
            cap_bps: cap_mbps * 1_000_000,
            rtt_us: rtt_ms * MS,
            max_queue_us: 500 * MS,
            cross_bps: (cross_mbps * 1e6) as u64,
            app_bps: (app_mbps * 1e6) as u64,
            random_loss_every: 0,
            blackout: false,
            ect1: false,
            ce: false,
            breaker: Stormbreaker::new(),
            now: 0,
            queue_bytes: 0,
            credit: 0,
            sent: 0,
            events: BTreeMap::new(),
            task: None,
            states: vec![State::Open],
            verdicts: Vec::new(),
            dropped: 0,
            limited_ms: 0,
        }
    }

    fn run(&mut self, duration_us: u64) -> &mut Self {
        let end = self.now + duration_us;
        while self.now < end {
            self.now += MS;
            self.queue_bytes += self.cross_bps / 8_000;
            self.queue_bytes = self.queue_bytes.saturating_sub(self.cap_bps / 8_000);
            let max_bytes = self.cap_bps / 8 * self.max_queue_us / SEC;
            self.queue_bytes = self.queue_bytes.min(max_bytes);

            while let Some((&key, _)) = self.events.first_key_value() {
                if key.0 > self.now {
                    break;
                }
                match self.events.remove(&key).unwrap() {
                    Event::Ack { sent_at, ce } => {
                        self.breaker.on_ack(
                            self.now,
                            AckedPacket {
                                sent_at_us: sent_at,
                                wire_bytes: WIRE,
                                ect1: self.ect1,
                                ce,
                            },
                        );
                    }
                    Event::Loss { sent_at } => self.breaker.on_loss(sent_at, WIRE),
                }
            }

            let limits = self.breaker.limits();
            let rate = self.app_bps.min(limits.rate_bps);
            self.credit = (self.credit + rate / 1_000).min(12 * WIRE * 8);
            while self.credit >= WIRE * 8
                && limits
                    .max_inflight_bytes
                    .is_none_or(|max| self.in_flight() < max)
            {
                self.credit -= WIRE * 8;
                self.send(max_bytes);
            }

            if let Some(t) = self.breaker.poll_task() {
                self.task = Some(t);
            }
            if let Some(t) = self.task.filter(|t| t.at_us <= self.now) {
                self.task = None;
                self.breaker.run_task(self.now, t);
                self.task = self.breaker.poll_task();
            }
            let state = self.breaker.state();
            if *self.states.last().unwrap() != state {
                if self.states.last() == Some(&State::Probing) {
                    self.verdicts.extend(self.breaker.last_verdict());
                }
                self.states.push(state);
            }
            self.limited_ms += u64::from(self.breaker.is_limiting());
        }
        self
    }

    fn in_flight(&self) -> u64 {
        self.events.len() as u64 * WIRE
    }

    fn send(&mut self, max_bytes: u64) {
        self.breaker.on_send(self.now, WIRE);
        self.sent += 1;
        let queued_us = self.queue_bytes * 8 * SEC / self.cap_bps;
        let key = (self.now + self.rtt_us + queued_us, self.sent);
        let random = self.random_loss_every > 0 && self.sent.is_multiple_of(self.random_loss_every);
        if self.blackout {
            self.events.insert(
                (self.now + 2 * self.rtt_us, self.sent),
                Event::Loss { sent_at: self.now },
            );
        } else if self.queue_bytes + WIRE > max_bytes {
            self.dropped += 1;
            self.events.insert(key, Event::Loss { sent_at: self.now });
        } else {
            self.queue_bytes += WIRE;
            let event = if random {
                Event::Loss { sent_at: self.now }
            } else {
                Event::Ack {
                    sent_at: self.now,
                    ce: self.ce && self.ect1 && !self.breaker.limits().bleach_ect1,
                }
            };
            self.events.insert(key, event);
        }
    }

    fn visited(&self, state: State) -> bool {
        self.states.contains(&state)
    }
}

#[test]
fn a_flood_is_cut_within_a_second_but_keeps_a_usable_share() {
    let mut p = Path::new(10, 50, 100.0, 0.0);
    p.run(SEC);
    assert!(p.breaker.limits().rate_bps < 5_000_000, "{:?}", p.states);
    p.run(SEC);
    assert_eq!(p.breaker.state(), State::Clamped, "{:?}", p.states);
    p.run(8 * SEC);
    let ceiling = p.breaker.limits().rate_bps;
    assert!((3_000_000..8_000_000).contains(&ceiling), "{ceiling}");
}

#[test]
fn a_flood_at_600_ms_rtt_is_cut_before_the_queue_overflows() {
    let mut p = Path::new(10, 600, 100.0, 0.0);
    while !p.visited(State::Probing) {
        p.run(20 * MS);
        assert!(p.now < 5 * SEC, "{:?}", p.states);
        assert_eq!(p.dropped, 0, "queue overflowed at {} us", p.now);
    }
    p.run(4 * SEC);
    assert_eq!(p.breaker.state(), State::Clamped, "{:?}", p.states);
}

#[test]
fn the_probe_blames_a_starver_and_clears_a_bystander() {
    // Both see the same standing 500 ms queue. Only the sender's share of the link differs.
    let mut starver = Path::new(10, 50, 9.5, 0.7);
    starver.run(40 * SEC);
    assert_eq!(starver.verdicts.first(), Some(&Verdict::Causal));
    assert!(starver.visited(State::Clamped));

    let mut bystander = Path::new(10, 50, 2.0, 8.2);
    bystander.run(40 * SEC);
    assert_eq!(bystander.verdicts.first(), Some(&Verdict::External));
    assert!(!bystander.visited(State::Clamped), "{:?}", bystander.states);
    assert!(bystander.limited_ms <= 1_500, "{}", bystander.limited_ms);
}

#[test]
fn random_loss_without_a_queue_never_limits() {
    for every in [100, 33, 14, 7, 5, 3] {
        let mut p = Path::new(10, 50, 2.0, 0.0);
        p.random_loss_every = every;
        p.run(30 * SEC);
        assert_eq!(p.states, [State::Open], "1 loss in {every}");
        assert_eq!(p.limited_ms, 0, "1 loss in {every}");
    }
}

#[test]
fn a_clamped_sender_that_backs_off_returns_to_open() {
    let mut p = Path::new(10, 50, 60.0, 0.0);
    p.run(4 * SEC);
    assert_eq!(p.breaker.state(), State::Clamped);
    p.app_bps = 1_000_000;
    p.run(4 * SEC);
    assert_eq!(p.breaker.state(), State::Open, "{:?}", p.states);
}

#[test]
fn short_pulses_accumulate_evidence_across_idle_time() {
    let mut p = Path::new(10, 50, 0.0, 0.0);
    for _ in 0..20 {
        p.app_bps = 100_000_000;
        p.run(100 * MS);
        p.app_bps = 0;
        p.run(200 * MS);
    }
    assert!(p.visited(State::Clamped), "{:?}", p.states);
}

#[test]
fn blackhole_needs_active_sending_and_ends_with_the_first_ack() {
    let mut p = Path::new(10, 50, 2.0, 0.0);
    p.run(SEC);
    p.app_bps = 0;
    p.run(10 * SEC);
    assert_eq!(p.states, [State::Open], "silence is not a blackhole");

    p.app_bps = 2_000_000;
    p.blackout = true;
    p.run(500 * MS);
    p.blackout = false;
    p.run(SEC);
    assert_eq!(p.states, [State::Open], "a 500 ms handover is tolerated");

    p.blackout = true;
    p.run(3 * SEC);
    assert_eq!(p.breaker.state(), State::Blackhole);
    assert_eq!(p.breaker.limits().rate_bps, stormbreaker::BLACKHOLE_BPS);
    p.blackout = false;
    p.run(2 * SEC);
    assert_eq!(p.breaker.state(), State::Open);
}

#[test]
fn ignoring_ce_bleaches_and_bleaching_is_reversible() {
    let mut p = Path::new(20, 20, 15.0, 0.0);
    p.ect1 = true;
    p.ce = true;
    p.run(SEC);
    assert!(p.breaker.limits().bleach_ect1);
    assert_eq!(p.breaker.state(), State::Clamped);
    p.app_bps = 500_000;
    p.ce = false;
    p.run(10 * SEC);
    assert!(!p.breaker.limits().bleach_ect1, "{:?}", p.states);
    assert_eq!(p.breaker.state(), State::Open);
}

#[test]
fn moderate_marking_at_a_scalable_rate_is_not_bleached() {
    // 20% marking at 25 ms allows a scalable sender 10 packets per round trip, about 4 Mbps.
    let mut g = Stormbreaker::new();
    let mut task = None;
    for i in 0..10_000u64 {
        let now = i * 2_500;
        g.on_send(now, WIRE);
        if i >= 10 {
            g.on_ack(
                now,
                AckedPacket {
                    sent_at_us: now - 25_000,
                    wire_bytes: WIRE,
                    ect1: true,
                    ce: i % 5 == 0,
                },
            );
        }
        task = g.poll_task().or(task);
        if let Some(t) = task.filter(|t| t.at_us <= now) {
            g.run_task(now, t);
            task = None;
        }
        assert_eq!(g.state(), State::Open);
    }
    assert!(prague_bps(25_000, 200_000) > 3_900_000);
}

#[test]
fn a_path_change_does_not_lift_a_clamp() {
    let mut p = Path::new(10, 50, 100.0, 0.0);
    p.run(2 * SEC);
    assert_eq!(p.breaker.state(), State::Clamped);
    p.breaker.on_path_change(p.now);
    assert_eq!(p.breaker.state(), State::Clamped);
    assert_eq!(p.breaker.min_rtt_us(), None);
}

#[test]
fn a_forged_ack_drops_the_sender_to_the_floor() {
    let mut p = Path::new(10, 50, 8.0, 0.0);
    p.run(SEC);
    p.breaker.on_forged_ack(p.now);
    assert_eq!(p.breaker.limits().rate_bps, FLOOR_BPS);
}

#[test]
fn stale_and_early_tasks_are_ignored_and_timers_stop_when_idle() {
    let mut g = Stormbreaker::new();
    assert_eq!(g.poll_task(), None);
    g.on_send(0, WIRE);
    let first = g.poll_task().unwrap();
    assert_eq!(g.poll_task(), None, "one request per task");
    g.run_task(first.at_us - 1, first);
    assert_eq!(g.poll_task(), None, "early");
    g.run_task(first.at_us, first);
    let mut task = g.poll_task().unwrap();
    g.run_task(task.at_us, first);
    assert_eq!(g.poll_task(), None, "stale");
    let mut runs = 0;
    loop {
        g.run_task(task.at_us, task);
        runs += 1;
        match g.poll_task() {
            Some(t) => task = t,
            None => break,
        }
    }
    assert!((200..300).contains(&runs), "{runs}");
    g.on_send(60 * SEC, WIRE);
    assert!(g.poll_task().is_some(), "sending restarts the timer");
}

#[test]
fn hostile_timestamps_and_sizes_saturate() {
    let extremes = [0, 1, 99_999, 100_000, u64::MAX / 2, u64::MAX - 1, u64::MAX];
    for a in extremes {
        for b in extremes {
            for size in extremes {
                let mut g = Stormbreaker::new();
                g.on_send(a, size);
                g.on_ack(
                    b,
                    AckedPacket {
                        sent_at_us: a,
                        wire_bytes: size,
                        ect1: true,
                        ce: true,
                    },
                );
                g.on_loss(b, size);
                if let Some(t) = g.poll_task() {
                    g.run_task(b.max(t.at_us), t);
                }
                g.on_path_change(b);
                g.on_forged_ack(a);
                assert!(g.limits().rate_bps >= FLOOR_BPS);
                let _ = tfrc_bps(a, b).min(prague_bps(a, b));
            }
        }
    }
}

/// One burst per 100 ms, which is also the slot length, into a full 400 ms queue. One early burst
/// shares a slot with its predecessor, which doubles the rate seen there.
#[test]
fn bursts_that_beat_against_the_slot_length_do_not_pass_for_rate_cuts() {
    let mut p = Path::new(12, 90, 0.0, 0.0);
    p.max_queue_us = 400 * MS;
    for burst in 0..60u64 {
        // 1.6 times the capacity on average.
        p.app_bps = 60_000_000;
        p.run(32 * MS);
        p.app_bps = 0;
        p.run(match burst {
            10 => 36 * MS,
            11 => 100 * MS,
            _ => 68 * MS,
        });
        if p.visited(State::Clamped) {
            break;
        }
    }
    assert!(p.visited(State::Clamped), "{:?}", p.states);
    assert!(p.now < 4 * SEC, "clamped only after {} us", p.now);
}

#[test]
fn a_sender_that_halves_its_rate_on_congestion_is_left_alone() {
    // Three times the capacity until the queue overflows, then a cut to 80% of the capacity.
    let mut p = Path::new(10, 50, 30.0, 0.0);
    while p.dropped == 0 {
        p.run(10 * MS);
        assert!(p.now < 2 * SEC);
    }
    p.run(100 * MS);
    p.app_bps = 8_000_000;
    p.run(20 * SEC);
    assert!(!p.visited(State::Clamped), "{:?}", p.states);
}

#[test]
fn a_clamp_is_lifted_on_trial_and_a_repeat_offender_waits_longer() {
    let mut p = Path::new(10, 50, 60.0, 0.0);
    let mut clamps = Vec::new();
    let mut since = None;
    while clamps.len() < 2 && p.now < 60 * SEC {
        p.run(20 * MS);
        match (since, p.breaker.state() == State::Clamped) {
            (None, true) => since = Some(p.now),
            (Some(at), false) => {
                clamps.push(p.now - at);
                since = None;
            }
            _ => {}
        }
    }
    let [first, second] = clamps[..] else {
        panic!("{clamps:?}")
    };
    assert!((9 * SEC..11 * SEC).contains(&first), "{first}");
    assert!((18 * SEC..22 * SEC).contains(&second), "{second}");
}

#[test]
fn a_sender_that_backs_off_on_a_dead_path_is_not_a_blackhole() {
    let mut b = Stormbreaker::new();
    let mut task = None;
    let (mut now, mut gap) = (0u64, 100 * MS);
    let mut next = 0u64;
    while now < 30 * SEC {
        if now >= next {
            for _ in 0..4 {
                b.on_send(now, WIRE);
            }
            gap *= 2;
            next = now + gap;
        }
        task = b.poll_task().or(task);
        if let Some(t) = task.filter(|t| t.at_us <= now) {
            task = None;
            b.run_task(now, t);
        }
        assert_eq!(b.state(), State::Open, "at {now} us");
        now += 5 * MS;
    }
}
