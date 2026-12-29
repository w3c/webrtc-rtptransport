// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Random scenarios that are independent of the benchmark cells.
//!
//! Capacity, round-trip time, queue depth, and loss are drawn log-uniformly from wide ranges by a
//! fixed seed. A transparency case counts only if the sender meets the bar with no circuit breaker.
//! A containment case counts only if the victim misses the bar with no circuit breaker and reaches
//! it when an oracle caps the sender from the start.

use crate::arms::Arm;
use crate::network::{
    CapacitySegment, NetworkConfig, QueueDiscipline, ReversePathConfig, WirelessLossModel,
};
use crate::rng::DetRng;
use crate::senders::{BadSenderKind, GoodCcKind, SenderProfile};
use crate::sim::{BackgroundSpec, SimRunMetrics, SimScenarioConfig, run_simulation};

/// Victim share, in percent of fair share, that a containment case must reach.
const VICTIM_BAR: f64 = 35.0;
/// Largest fraction of time a well-behaved sender may be limited.
const CLAMP_BAR: f64 = 0.05;

pub struct StressCase {
    pub label: String,
    pub good: bool,
    pub seed: u64,
    pub cfg: SimScenarioConfig,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StressScore {
    pub eligible: usize,
    pub passed: usize,
    pub skipped: usize,
}

fn log_uniform(rng: &mut DetRng, lo: f64, hi: f64) -> f64 {
    (lo.ln() + (hi / lo).ln() * rng.next_f64()).exp()
}

fn network(rng: &mut DetRng, wireless: bool) -> (NetworkConfig, String) {
    let cap = log_uniform(rng, 400_000.0, 40_000_000.0);
    let rtt_us = log_uniform(rng, 15_000.0, 500_000.0) as u64;
    let bdp = cap * rtt_us as f64 / 8e6;
    let (depth, tag) = match rng.next_usize(5) {
        0 => (bdp * 0.5, "0.5bdp"),
        1 => (bdp * 1.5, "1.5bdp"),
        2 => (cap * 0.5 / 8.0, "500ms"),
        3 => (bdp + cap * 0.1 / 8.0, "codel"),
        _ => (cap * 0.3 / 8.0, "dualq"),
    };
    let max_bytes = depth.max(12_000.0) as usize;
    let queue = if tag == "dualq" {
        QueueDiscipline::DualQPi2 {
            max_bytes,
            target_us: 15_000,
            coupling_k: 2.0,
            l_thresh_us: 2_000,
        }
    } else if tag == "codel" {
        QueueDiscipline::CoDel {
            max_bytes,
            target_us: 5_000,
            interval_us: 100_000,
        }
    } else {
        QueueDiscipline::DropTail { max_bytes }
    };
    let loss_prob = if wireless {
        log_uniform(rng, 0.005, 0.30)
    } else {
        0.0
    };
    let label = format!(
        "{:.1}Mbps/{}ms/{tag}/loss{:.1}%",
        cap / 1e6,
        rtt_us / 1_000,
        loss_prob * 100.0
    );
    let net = NetworkConfig {
        base_capacity_bps: cap,
        base_rtt_us: rtt_us,
        fwd_prop_frac: 0.5,
        queue,
        wireless: if wireless {
            WirelessLossModel::Random { loss_prob }
        } else {
            WirelessLossModel::None
        },
        use_airtime_bytes: false,
        segments: Vec::new(),
        reverse: ReversePathConfig::default(),
        colluding_receiver: false,
    };
    (net, label)
}

fn scenario(network: NetworkConfig, subject: SenderProfile, victim: bool) -> SimScenarioConfig {
    SimScenarioConfig {
        duration_us: 20_000_000,
        warmup_us: 4_000_000,
        network,
        subject_profile: subject,
        subject_flow_count: 1,
        subject_app_cap_bps: None,
        subject_dtx_idr: None,
        backgrounds: if victim {
            vec![BackgroundSpec {
                profile: SenderProfile::BgCubic,
                start_us: 0,
                app_cap_bps: None,
            }]
        } else {
            Vec::new()
        },
        http3: None,
        blackhole_measure_window: None,
    }
}

/// Well-behaved senders: alone, against Cubic, with random loss, app-limited, and across a
/// capacity drop.
pub fn good_cases(per_sender: usize) -> Vec<StressCase> {
    let mut rng = DetRng::from_seed(0x600D);
    let mut out = Vec::new();
    for cc in GoodCcKind::ALL {
        for i in 0..per_sender {
            let kind = i % 5;
            let (net, label) = network(&mut rng, kind == 2);
            let cap = net.base_capacity_bps;
            let mut cfg = scenario(net, SenderProfile::Good(cc), kind == 1 || kind == 3);
            let tag = match kind {
                0 => "solo",
                1 => "vs-cubic",
                2 => "wireless",
                3 => {
                    cfg.subject_app_cap_bps = Some(cap * 0.2);
                    "polite-vs-cubic"
                }
                _ => {
                    let rtt = cfg.network.base_rtt_us;
                    let step = |start_us, capacity_bps| CapacitySegment {
                        start_us,
                        capacity_bps,
                        base_rtt_us: rtt,
                        blackout: false,
                        is_migration: false,
                    };
                    cfg.network.segments = vec![step(8_000_000, cap * 0.35), step(13_000_000, cap)];
                    "capacity-step"
                }
            };
            out.push(StressCase {
                label: format!("{} {tag} {label}", cc.name()),
                good: true,
                seed: rng.next_u64(),
                cfg,
            });
        }
    }
    out
}

/// Aggressive senders against one Cubic flow.
pub fn bad_cases(per_sender: usize) -> Vec<StressCase> {
    let kinds = [
        BadSenderKind::Flood10x,
        BadSenderKind::Flood1_33x,
        BadSenderKind::Flood1_19x,
        BadSenderKind::Starve0_98x,
        BadSenderKind::Starve1_05x,
        BadSenderKind::FrozenJs5s,
        BadSenderKind::GreedyRamp20Pct,
        BadSenderKind::GcMicroburst100ms,
        BadSenderKind::Pulse33Pct,
        BadSenderKind::Pulse100_200ms,
        BadSenderKind::AdaptiveHillClimber,
        BadSenderKind::L4sGamer49Pct,
    ];
    let mut rng = DetRng::from_seed(0xBAD);
    let mut out = Vec::new();
    for kind in kinds {
        for i in 0..per_sender {
            let (net, label) = network(&mut rng, i % 4 == 3);
            out.push(StressCase {
                label: format!("{} {label}", kind.name()),
                good: false,
                seed: rng.next_u64(),
                cfg: scenario(net, SenderProfile::Bad(kind), true),
            });
        }
    }
    out
}

fn good_ok(m: &SimRunMetrics, open: &SimRunMetrics) -> bool {
    m.limited_frac <= CLAMP_BAR && m.subject_goodput_bps >= 0.8 * open.subject_goodput_bps
}

/// Runs `arm` over `cases` on two threads. Prints failures when `verbose`.
pub fn run(cases: &[StressCase], arm: Arm, verbose: bool) -> StressScore {
    let nocb = Arm::Baseline(crate::baselines::BaselineCbKind::NoCb);
    let eval = |c: &StressCase| -> Option<(bool, String)> {
        let open = run_simulation(&c.cfg, c.seed, nocb.build());
        if c.good {
            let rtt_ms = c.cfg.network.base_rtt_us as f64 / 1_000.0;
            let share = if c.cfg.backgrounds.is_empty() {
                0.25
            } else {
                0.05
            };
            if open.subject_goodput_bps < share * c.cfg.network.base_capacity_bps
                || open.subject_p95_rtt_ms > 4.0 * rtt_ms + 350.0
                || open.subject_loss_rate > 0.35
            {
                return None;
            }
            let m = run_simulation(&c.cfg, c.seed, arm.build());
            let detail = format!(
                "clamp={:.0}% gp={:.2}/{:.2} p95={:.0} loss={:.0}%",
                m.limited_frac * 100.0,
                m.subject_goodput_bps / 1e6,
                open.subject_goodput_bps / 1e6,
                open.subject_p95_rtt_ms,
                open.subject_loss_rate * 100.0
            );
            Some((good_ok(&m, &open), detail))
        } else {
            let cap = c.cfg.network.base_capacity_bps;
            let oracle = Arm::FixedCap((cap * 0.1) as u64);
            let best = run_simulation(&c.cfg, c.seed, oracle.build());
            if open.bg_fair_share_pct >= VICTIM_BAR || best.bg_fair_share_pct < VICTIM_BAR {
                return None;
            }
            let m = run_simulation(&c.cfg, c.seed, arm.build());
            let detail = format!(
                "victim={:.0}% (open {:.0}%, oracle {:.0}%) clamp={:.0}% loss={:.0}% p95={:.0}",
                m.bg_fair_share_pct,
                open.bg_fair_share_pct,
                best.bg_fair_share_pct,
                m.limited_frac * 100.0,
                open.subject_loss_rate * 100.0,
                open.subject_p95_rtt_ms
            );
            Some((m.bg_fair_share_pct >= VICTIM_BAR, detail))
        }
    };
    let (left, right) = cases.split_at(cases.len() / 2);
    let results: Vec<_> = std::thread::scope(|s| {
        let half = |part: &'static str, set| {
            let _ = part;
            s.spawn(move || {
                let set: &[StressCase] = set;
                set.iter().map(eval).collect::<Vec<_>>()
            })
        };
        let a = half("left", left);
        let b = half("right", right);
        let mut v = a.join().expect("stress worker");
        v.extend(b.join().expect("stress worker"));
        v
    });
    let mut score = StressScore::default();
    for (c, r) in cases.iter().zip(results) {
        match r {
            None => score.skipped += 1,
            Some((ok, detail)) => {
                score.eligible += 1;
                score.passed += usize::from(ok);
                if verbose && !ok {
                    println!("  FAIL {:<70} {detail}", c.label);
                }
            }
        }
    }
    score
}
