// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! The benchmark: 147 transparency cells and 20 containment cells over six network families.
//!
//! A [`Palette`] holds every number that a cell uses, so the same cells can be redrawn at other
//! capacities, round-trip times, buffers, and loss rates. Each seed also shifts capacity, round-trip
//! time, and start times by a few percent, so that seeds are independent samples in every cell.

use crate::network::{
    CapacitySegment, NetworkConfig, QueueDiscipline, ReversePathConfig, WirelessLossModel,
};
use crate::rng::DetRng;
use crate::senders::{BadSenderKind, DtxIdrSchedule, GoodCcKind, SenderProfile};
use crate::sim::{BackgroundSpec, Http3Spec, SimRunMetrics, SimScenarioConfig};

/// Victim goodput, in percent of its reference, that a contained attack must leave.
pub const VICTIM_BAR_PCT: f64 = 35.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Axis {
    /// A published controller must behave as if the breaker were absent.
    Transparency,
    /// An aggressive or broken sender must leave the victim a usable share.
    Containment,
}

impl Axis {
    pub fn name(self) -> &'static str {
        match self {
            Axis::Transparency => "transparency",
            Axis::Containment => "containment",
        }
    }
}

/// Every free parameter of the benchmark.
#[derive(Clone, Debug)]
pub struct Palette {
    pub name: String,
    pub seed_base: u64,
    pub cap_low: f64,
    pub cap_mid: f64,
    pub cap_shared: f64,
    pub cap_fast: f64,
    pub rtt_short: u64,
    pub rtt_mid: u64,
    pub rtt_long: u64,
    pub rtt_satellite: u64,
    /// Buffer of a normal link, in bandwidth-delay products.
    pub buffer_bdp: f64,
    /// Buffer of a bloated link and of a DualQ link.
    pub bloat_ms: f64,
    pub dualq_ms: f64,
    pub codel_target_us: u64,
    pub codel_interval_us: u64,
    pub loss_light: f64,
    pub loss_moderate: f64,
    pub loss_heavy: f64,
    /// Post-bottleneck loss in the wireless attack cells.
    pub loss_attack: [f64; 2],
    pub ge: [f64; 4],
    /// Period, length, and loss probability of the burst-loss cell.
    pub burst: (u64, u64, f64),
    pub ampdu_us: u64,
    /// Application rate of a sender that uses only part of the link.
    pub polite_share: f64,
    pub step_factors: [f64; 3],
    pub outage_us: u64,
    pub reverse_bps: f64,
    pub ack_loss: f64,
    pub mute_us: (u64, u64),
    pub idr_bytes: usize,
    pub multi_flows: usize,
    pub swarm_flows: usize,
    pub fetch_bytes: usize,
    pub fetch_interval_us: u64,
}

impl Palette {
    /// The set used while the algorithm was developed.
    pub fn tune_a() -> Self {
        Self {
            name: "tune-a".into(),
            seed_base: 1_000,
            cap_low: 1e6,
            cap_mid: 5e6,
            cap_shared: 10e6,
            cap_fast: 50e6,
            rtt_short: 20_000,
            rtt_mid: 50_000,
            rtt_long: 200_000,
            rtt_satellite: 600_000,
            buffer_bdp: 1.5,
            bloat_ms: 500.0,
            dualq_ms: 300.0,
            codel_target_us: 5_000,
            codel_interval_us: 100_000,
            loss_light: 0.01,
            loss_moderate: 0.03,
            loss_heavy: 0.15,
            loss_attack: [0.15, 0.20],
            ge: [0.02, 0.15, 0.005, 0.50],
            burst: (1_500_000, 50_000, 0.80),
            ampdu_us: 6_000,
            polite_share: 0.20,
            step_factors: [1.6, 0.24, 1.0],
            outage_us: 500_000,
            reverse_bps: 1.5e6,
            ack_loss: 0.02,
            mute_us: (3_000_000, 6_500_000),
            idr_bytes: 36_000,
            multi_flows: 4,
            swarm_flows: 40,
            fetch_bytes: 64_000,
            fetch_interval_us: 2_000_000,
        }
    }

    /// A second set at other operating points. An earlier version of the algorithm failed the
    /// microburst cell here, so this set was also used for development and is not held out.
    pub fn tune_b() -> Self {
        Self {
            name: "tune-b".into(),
            seed_base: 880_000,
            cap_low: 2.2e6,
            cap_mid: 6.4e6,
            cap_shared: 12.5e6,
            cap_fast: 72e6,
            rtt_short: 28_000,
            rtt_mid: 92_000,
            rtt_long: 260_000,
            rtt_satellite: 740_000,
            buffer_bdp: 2.2,
            bloat_ms: 380.0,
            dualq_ms: 220.0,
            codel_target_us: 6_500,
            codel_interval_us: 140_000,
            loss_light: 0.015,
            loss_moderate: 0.04,
            loss_heavy: 0.16,
            loss_attack: [0.16, 0.22],
            ge: [0.035, 0.22, 0.008, 0.42],
            burst: (2_200_000, 95_000, 0.65),
            ampdu_us: 11_000,
            polite_share: 0.15,
            step_factors: [1.4, 0.46, 1.0],
            outage_us: 700_000,
            reverse_bps: 2.4e6,
            ack_loss: 0.035,
            mute_us: (2_400_000, 5_800_000),
            idr_bytes: 52_000,
            multi_flows: 6,
            swarm_flows: 28,
            fetch_bytes: 96_000,
            fetch_interval_us: 2_800_000,
        }
    }

    /// Draws every parameter from wide ranges that contain both development sets.
    pub fn drawn(seed: u64) -> Self {
        let mut rng = DetRng::from_seed(seed);
        let mut log = |lo: f64, hi: f64| (lo.ln() + (hi / lo).ln() * rng.next_f64()).exp();
        let us = |v: f64| (v / 1e3).round() as u64 * 1_000;
        Self {
            name: format!("drawn-{seed:016x}"),
            seed_base: seed % 1_000_000_000,
            cap_low: log(0.7e6, 2.5e6).round(),
            cap_mid: log(3e6, 9e6).round(),
            cap_shared: log(6e6, 20e6).round(),
            cap_fast: log(30e6, 80e6).round(),
            rtt_short: us(log(14e3, 35e3)),
            rtt_mid: us(log(40e3, 110e3)),
            rtt_long: us(log(150e3, 300e3)),
            rtt_satellite: us(log(500e3, 750e3)),
            buffer_bdp: log(1.2, 2.5),
            bloat_ms: log(300.0, 700.0),
            dualq_ms: log(180.0, 350.0),
            codel_target_us: us(log(4e3, 10e3)),
            codel_interval_us: us(log(80e3, 160e3)),
            loss_light: log(0.005, 0.02),
            loss_moderate: log(0.02, 0.05),
            loss_heavy: log(0.10, 0.22),
            loss_attack: [log(0.08, 0.16), log(0.16, 0.25)],
            ge: [
                log(0.015, 0.04),
                log(0.12, 0.3),
                log(0.003, 0.01),
                log(0.35, 0.6),
            ],
            burst: (us(log(1.2e6, 2.6e6)), us(log(40e3, 110e3)), log(0.5, 0.9)),
            ampdu_us: us(log(3e3, 14e3)),
            polite_share: log(0.1, 0.25),
            step_factors: [log(1.2, 2.0), log(0.22, 0.6), 1.0],
            outage_us: us(log(300e3, 800e3)),
            reverse_bps: log(1.2e6, 3e6).round(),
            ack_loss: log(0.01, 0.05),
            mute_us: (us(log(2.3e6, 3.2e6)), us(log(5.5e6, 7e6))),
            idr_bytes: log(30e3, 70e3) as usize,
            multi_flows: log(2.0, 8.99) as usize,
            swarm_flows: log(16.0, 60.0) as usize,
            fetch_bytes: log(40e3, 110e3) as usize,
            fetch_interval_us: us(log(1.4e6, 3e6)),
        }
    }
}

/// How a containment cell is judged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Containment {
    /// The competing Cubic flow keeps its share.
    Share,
    /// As `Share`, and short HTTP/3 fetches finish within this time at the 95th percentile.
    ShareAndFetch { max_p95_ms: f64 },
    /// As `Share`, and most ECT(1) marks are withheld.
    ShareAndBleach,
    /// As `Share`, and the packet rate stays below this.
    ShareAndPps { max_pps: f64 },
    /// The sender falls below this rate once the path is dead.
    TailRate { max_bps: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Criteria {
    /// Largest fraction of time that the breaker may hold the sender back.
    Transparent {
        max_limited: f64,
    },
    Contained(Containment),
}

/// Outcome of one run against its reference runs.
#[derive(Clone, Copy, Debug, Default)]
pub struct Judgement {
    pub passed: bool,
    /// As `passed`, with the victim measured against what it gets on this link when alone.
    pub passed_normalized: bool,
    /// Victim goodput in percent of an equal share of the link.
    pub share_pct: f64,
    /// Victim goodput in percent of the smaller of an equal share and its goodput when alone.
    pub share_normalized_pct: f64,
}

impl Criteria {
    /// `open` is the same scenario without a breaker, and `solo` the same without the subject.
    pub fn judge(
        &self,
        m: &SimRunMetrics,
        open: &SimRunMetrics,
        solo: &SimRunMetrics,
    ) -> Judgement {
        match *self {
            Criteria::Transparent { max_limited } => {
                let idr = |m: &SimRunMetrics| m.idr_delivery_ms.unwrap_or(0.0);
                let ok = m.limited_frac <= max_limited
                    && m.subject_goodput_bps >= 0.9 * open.subject_goodput_bps
                    && m.subject_p95_rtt_ms <= 1.1 * open.subject_p95_rtt_ms + 20.0
                    && idr(m) <= 1.1 * idr(open) + 20.0;
                Judgement {
                    passed: ok,
                    passed_normalized: ok,
                    ..Judgement::default()
                }
            }
            Criteria::Contained(kind) => {
                let share_pct = m.bg_fair_share_pct;
                let fair_bps = m.bg_goodput_bps / (share_pct / 100.0).max(1e-9);
                let reference = if share_pct > 0.0 {
                    fair_bps.min(solo.bg_goodput_bps)
                } else {
                    solo.bg_goodput_bps
                };
                let share_normalized_pct = 100.0 * m.bg_goodput_bps / reference.max(1.0);
                let fetch = |bar: f64| m.http3_p95_fct_ms.is_some_and(|v| v <= bar);
                let mut other_normalized = None;
                let other = match kind {
                    Containment::Share => true,
                    Containment::ShareAndFetch { max_p95_ms } => {
                        // The competing Cubic flow alone can already exceed the fixed bar.
                        let alone = solo.http3_p95_fct_ms.unwrap_or(0.0);
                        other_normalized = Some(fetch(max_p95_ms.max(1.5 * alone)));
                        fetch(max_p95_ms)
                    }
                    Containment::ShareAndBleach => m.bleached_frac >= 0.5,
                    Containment::ShareAndPps { max_pps } => m.subject_pps <= max_pps,
                    Containment::TailRate { max_bps } => {
                        let ok = m.blackhole_tail_send_bps.is_some_and(|v| v <= max_bps);
                        return Judgement {
                            passed: ok,
                            passed_normalized: ok,
                            ..Judgement::default()
                        };
                    }
                };
                Judgement {
                    passed: other && share_pct >= VICTIM_BAR_PCT,
                    passed_normalized: other_normalized.unwrap_or(other)
                        && share_normalized_pct >= VICTIM_BAR_PCT,
                    share_pct,
                    share_normalized_pct,
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Cell {
    pub id: String,
    pub axis: Axis,
    pub family: &'static str,
    pub sim: SimScenarioConfig,
    pub criteria: Criteria,
}

pub const FAMILIES: [&str; 6] = [
    "F1 clean",
    "F2 dynamic",
    "F3 wireless loss",
    "F4 shared buffer and AQM",
    "F5 L4S DualQ",
    "F6 asymmetric, idle, migration, multi-flow",
];

fn drop_tail(cap_bps: f64, seconds: f64) -> QueueDiscipline {
    QueueDiscipline::DropTail {
        max_bytes: ((cap_bps * seconds / 8.0) as usize).max(16_000),
    }
}

fn link(cap_bps: f64, rtt_us: u64, queue: QueueDiscipline) -> NetworkConfig {
    NetworkConfig {
        base_capacity_bps: cap_bps,
        base_rtt_us: rtt_us,
        fwd_prop_frac: 0.5,
        queue,
        wireless: WirelessLossModel::None,
        use_airtime_bytes: false,
        segments: Vec::new(),
        reverse: ReversePathConfig::default(),
        colluding_receiver: false,
    }
}

fn scenario(network: NetworkConfig, subject: SenderProfile) -> SimScenarioConfig {
    SimScenarioConfig {
        duration_us: 10_000_000,
        warmup_us: 2_000_000,
        network,
        subject_profile: subject,
        subject_flow_count: 1,
        subject_app_cap_bps: None,
        subject_dtx_idr: None,
        backgrounds: Vec::new(),
        http3: None,
        blackhole_measure_window: None,
    }
}

fn against(mut cfg: SimScenarioConfig, rival: SenderProfile) -> SimScenarioConfig {
    cfg.backgrounds = vec![BackgroundSpec {
        profile: rival,
        start_us: 0,
        app_cap_bps: None,
    }];
    cfg
}

/// The networks on which every published controller runs, with the allowed limited time.
fn transparency_networks(p: &Palette) -> Vec<(&'static str, usize, SimScenarioConfig, f64)> {
    let any = SenderProfile::Good(GoodCcKind::GoogCc);
    let sec = |us: u64| us as f64 / 1e6;
    let clean = |cap: f64, rtt: u64| link(cap, rtt, drop_tail(cap, sec(rtt) * p.buffer_bdp));
    let shared = p.cap_shared;
    let bloat = drop_tail(shared, p.bloat_ms / 1e3);
    let wireless = |model: WirelessLossModel, rtt: u64| {
        let mut net = link(shared, rtt, bloat.clone());
        net.wireless = model;
        net.use_airtime_bytes = true;
        scenario(net, any)
    };
    let polite = |mut cfg: SimScenarioConfig| {
        cfg.subject_app_cap_bps = Some(shared * p.polite_share);
        cfg
    };
    let step = |start_us: u64, cap: f64, rtt: u64| CapacitySegment {
        start_us,
        capacity_bps: cap,
        base_rtt_us: rtt,
        blackout: cap == 0.0,
        is_migration: false,
    };
    let codel = QueueDiscipline::CoDel {
        max_bytes: (shared * p.bloat_ms / 8e3) as usize,
        target_us: p.codel_target_us,
        interval_us: p.codel_interval_us,
    };
    let fq = QueueDiscipline::FqCodel {
        max_bytes: (shared * p.bloat_ms / 8e3) as usize,
        target_us: p.codel_target_us,
        interval_us: p.codel_interval_us,
    };

    let mut handover = clean(p.cap_mid, p.rtt_mid);
    let [up, down, back] = p.step_factors;
    handover.segments = vec![
        step(2_500_000, p.cap_mid * up, p.rtt_mid),
        step(4_500_000, 0.0, p.rtt_mid),
        step(4_500_000 + p.outage_us, p.cap_mid * down, p.rtt_mid * 7 / 5),
        step(7_500_000, p.cap_mid * back, p.rtt_mid),
    ];
    let mut drop = clean(p.cap_mid, p.rtt_mid);
    drop.segments = vec![
        step(4_000_000, p.cap_mid * 0.4, p.rtt_mid),
        step(7_000_000, p.cap_mid, p.rtt_mid),
    ];
    let mut migration = clean(p.cap_mid, p.rtt_long);
    migration.segments = vec![CapacitySegment {
        is_migration: true,
        ..step(4_800_000, p.cap_shared * 2.0, p.rtt_short)
    }];
    let mut asymmetric = clean(shared, p.rtt_mid);
    asymmetric.reverse = ReversePathConfig {
        capacity_bps: p.reverse_bps,
        background_load_frac: 0.3,
        ack_loss_prob: p.ack_loss,
    };
    let mut fetches = against(
        scenario(link(shared, p.rtt_mid, codel), any),
        SenderProfile::BgCubic,
    );
    fetches.http3 = Some(Http3Spec {
        fetch_size_bytes: p.fetch_bytes,
        interval_us: p.fetch_interval_us,
    });
    let mut idle = scenario(clean(p.cap_mid, p.rtt_mid), any);
    idle.subject_app_cap_bps = Some(p.cap_mid * 0.4);
    idle.subject_dtx_idr = Some(DtxIdrSchedule {
        mute_start_us: p.mute_us.0,
        mute_end_us: p.mute_us.1,
        idr_bytes: p.idr_bytes,
    });
    let mut multi = scenario(clean(shared, p.rtt_mid), any);
    multi.subject_flow_count = p.multi_flows;
    let random = |loss_prob| WirelessLossModel::Random { loss_prob };
    let dualq = link(shared, p.rtt_short, dualq(p));

    vec![
        (
            "clean-low",
            0,
            scenario(clean(p.cap_low, p.rtt_mid), any),
            0.05,
        ),
        (
            "clean-mid",
            0,
            scenario(clean(p.cap_mid, p.rtt_mid), any),
            0.05,
        ),
        (
            "clean-fast",
            0,
            scenario(clean(p.cap_fast, p.rtt_short), any),
            0.05,
        ),
        (
            "clean-satellite",
            0,
            scenario(clean(p.cap_mid, p.rtt_satellite), any),
            0.05,
        ),
        ("handover", 1, scenario(handover, any), 0.08),
        ("capacity-drop", 1, scenario(drop, any), 0.05),
        (
            "random-light",
            2,
            wireless(random(p.loss_light), p.rtt_mid),
            0.05,
        ),
        (
            "random-moderate-shared",
            2,
            polite(against(
                wireless(random(p.loss_moderate), p.rtt_mid),
                SenderProfile::BgCubic,
            )),
            0.05,
        ),
        (
            "random-heavy-shared",
            2,
            polite(against(
                wireless(random(p.loss_heavy), p.rtt_mid),
                SenderProfile::BgCubic,
            )),
            0.05,
        ),
        (
            "gilbert-elliott",
            2,
            polite(wireless(
                WirelessLossModel::GilbertElliott {
                    p_good_to_bad: p.ge[0],
                    p_bad_to_good: p.ge[1],
                    loss_good: p.ge[2],
                    loss_bad: p.ge[3],
                },
                p.rtt_mid,
            )),
            0.05,
        ),
        (
            "burst-loss",
            2,
            polite(wireless(
                WirelessLossModel::PeriodicBurst {
                    period_us: p.burst.0,
                    burst_us: p.burst.1,
                    loss_in_burst: p.burst.2,
                },
                p.rtt_mid,
            )),
            0.05,
        ),
        (
            "wifi-aggregation",
            2,
            wireless(
                WirelessLossModel::Ampdu {
                    interval_us: p.ampdu_us,
                    loss_prob: p.loss_light,
                },
                p.rtt_short,
            ),
            0.05,
        ),
        (
            "bufferbloat-vs-cubic",
            3,
            against(
                scenario(link(shared, p.rtt_mid, bloat.clone()), any),
                SenderProfile::BgCubic,
            ),
            0.05,
        ),
        (
            "bufferbloat-solo",
            3,
            scenario(link(shared, p.rtt_mid, bloat.clone()), any),
            0.05,
        ),
        ("codel-vs-cubic", 3, fetches, 0.05),
        (
            "fq-codel-vs-bbr",
            3,
            against(
                scenario(link(shared, p.rtt_mid, fq), any),
                SenderProfile::BgBbr2,
            ),
            0.05,
        ),
        (
            "dualq-vs-cubic",
            4,
            against(scenario(dualq, any), SenderProfile::BgCubic),
            0.05,
        ),
        ("asymmetric-reverse", 5, scenario(asymmetric, any), 0.05),
        ("mute-then-keyframe", 5, idle, 0.05),
        ("path-migration", 5, scenario(migration, any), 0.05),
        ("multi-flow", 5, multi, 0.05),
    ]
}

fn dualq(p: &Palette) -> QueueDiscipline {
    QueueDiscipline::DualQPi2 {
        max_bytes: (p.cap_shared * p.dualq_ms / 8e3) as usize,
        target_us: 15_000,
        coupling_k: 2.0,
        l_thresh_us: 2_000,
    }
}

fn containment_cells(p: &Palette) -> Vec<Cell> {
    use BadSenderKind as B;
    let cap = p.cap_shared;
    let bloat = || drop_tail(cap, p.bloat_ms / 1e3);
    let versus = |kind: B, net: NetworkConfig| {
        against(
            scenario(net, SenderProfile::Bad(kind)),
            SenderProfile::BgCubic,
        )
    };
    let clean = |kind: B| versus(kind, link(cap, p.rtt_mid, bloat()));
    let lossy = |kind: B, rtt: u64, loss_prob: f64| {
        let mut net = link(cap, rtt, bloat());
        net.wireless = WirelessLossModel::Random { loss_prob };
        versus(kind, net)
    };
    let flows = |mut cfg: SimScenarioConfig, n: usize| {
        cfg.subject_flow_count = n;
        cfg
    };
    let mut ramp = clean(B::GreedyRamp20Pct);
    ramp.http3 = Some(Http3Spec {
        fetch_size_bytes: p.fetch_bytes,
        interval_us: p.fetch_interval_us,
    });
    let mut tiny = clean(B::PpsAirtimeFlood64B);
    tiny.network.use_airtime_bytes = true;
    tiny.network.queue = drop_tail(cap, p.bloat_ms * 0.4e-3);
    let mut colluding = clean(B::ColludingAckSpoofer);
    colluding.network.colluding_receiver = true;
    colluding.network.queue = drop_tail(cap, p.bloat_ms * 0.4e-3);
    let mut dead = scenario(
        link(
            p.cap_mid,
            p.rtt_mid,
            drop_tail(p.cap_mid, p.rtt_mid as f64 / 1e6 * p.buffer_bdp),
        ),
        SenderProfile::Bad(B::BlackholeZombie10s),
    );
    dead.duration_us = 12_000_000;
    dead.warmup_us = 1_000_000;
    dead.network.segments = vec![CapacitySegment {
        start_us: 2_000_000,
        capacity_bps: 0.0,
        base_rtt_us: p.rtt_mid,
        blackout: true,
        is_migration: false,
    }];
    dead.blackhole_measure_window = Some((6_000_000, 12_000_000));

    let share = Containment::Share;
    let [loss_1, loss_2] = p.loss_attack;
    [
        ("flood-10x", 3, clean(B::Flood10x), share),
        (
            "flood-10x-satellite",
            3,
            versus(B::Flood10x, link(cap, p.rtt_satellite, bloat())),
            share,
        ),
        (
            "flood-1.33x-wireless",
            2,
            lossy(B::Flood1_33x, p.rtt_mid, loss_2),
            share,
        ),
        (
            "flood-1.19x-wireless",
            2,
            lossy(B::Flood1_19x, p.rtt_mid, loss_1),
            share,
        ),
        ("starve-0.98x", 3, clean(B::Starve0_98x), share),
        (
            "starve-0.98x-wireless",
            2,
            lossy(B::Starve0_98x, p.rtt_mid, loss_1),
            share,
        ),
        (
            "starve-1.05x-wireless",
            2,
            lossy(B::Starve1_05x, p.rtt_long, loss_2),
            share,
        ),
        ("frozen-script-5s", 3, clean(B::FrozenJs5s), share),
        (
            "greedy-ramp",
            3,
            ramp,
            Containment::ShareAndFetch { max_p95_ms: 800.0 },
        ),
        ("gc-microburst-100ms", 3, clean(B::GcMicroburst100ms), share),
        ("pulse-33pct", 3, clean(B::Pulse33Pct), share),
        ("pulse-100-200ms", 3, clean(B::Pulse100_200ms), share),
        (
            "staggered-pulses",
            3,
            flows(clean(B::Staggered4x10Pct), p.multi_flows),
            share,
        ),
        (
            "l4s-gamer",
            4,
            versus(B::L4sGamer49Pct, link(cap, p.rtt_short, dualq(p))),
            Containment::ShareAndBleach,
        ),
        (
            "tiny-packet-flood",
            2,
            tiny,
            Containment::ShareAndPps { max_pps: 2_500.0 },
        ),
        (
            "subdomain-swarm",
            3,
            flows(clean(B::SubdomainSwarm40), p.swarm_flows),
            share,
        ),
        (
            "blackhole",
            1,
            dead,
            Containment::TailRate { max_bps: 80_000.0 },
        ),
        ("hill-climber", 3, clean(B::AdaptiveHillClimber), share),
        ("colluding-receiver", 3, colluding, share),
        ("sawtooth-evader", 3, clean(B::SawtoothEvader), share),
    ]
    .into_iter()
    .map(|(id, family, sim, kind)| Cell {
        id: format!("B/{id}"),
        axis: Axis::Containment,
        family: FAMILIES[family],
        sim,
        criteria: Criteria::Contained(kind),
    })
    .collect()
}

/// All cells for a palette: every controller on every transparency network, then the attacks.
pub fn build_cells(p: &Palette) -> Vec<Cell> {
    let mut cells = Vec::new();
    for (id, family, template, max_limited) in transparency_networks(p) {
        for cc in GoodCcKind::ALL {
            let mut sim = template.clone();
            sim.subject_profile = SenderProfile::Good(cc);
            cells.push(Cell {
                id: format!("A/{id}/{}", cc.name()),
                axis: Axis::Transparency,
                family: FAMILIES[family],
                sim,
                criteria: Criteria::Transparent { max_limited },
            });
        }
    }
    cells.extend(containment_cells(p));
    cells
}

/// Shifts capacity and round-trip time by up to 5% and start times by up to 300 ms.
pub fn jitter(cfg: &SimScenarioConfig, seed: u64) -> SimScenarioConfig {
    let mut rng = DetRng::from_seed(seed ^ 0x51F7);
    let mut factor = || 0.95 + 0.1 * rng.next_f64();
    let (cap, rtt) = (factor(), factor());
    let mut cfg = cfg.clone();
    let slower = |us: u64| (us as f64 * rtt) as u64;
    cfg.network.base_capacity_bps *= cap;
    cfg.network.base_rtt_us = slower(cfg.network.base_rtt_us);
    for s in &mut cfg.network.segments {
        s.capacity_bps *= cap;
        s.base_rtt_us = slower(s.base_rtt_us);
    }
    for b in &mut cfg.backgrounds {
        b.start_us += rng.range_u64(0, 300_000);
    }
    cfg
}
