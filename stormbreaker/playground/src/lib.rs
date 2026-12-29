// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! WebAssembly entry points for the browser playground.
//!
//! The page calls [`run`] with plain integers and reads JSON from linear memory, so no binding
//! generator is needed. The simulator and `stormbreaker` are the same crates the evaluation uses.

use std::cell::RefCell;
use std::fmt::Write;

use stormbreaker_sim::arms::Arm;
use stormbreaker_sim::baselines::BaselineCbKind;
use stormbreaker_sim::network::{
    CapacitySegment, NetworkConfig, QueueDiscipline, ReversePathConfig, WirelessLossModel,
};
use stormbreaker_sim::senders::{BadSenderKind, GoodCcKind, SenderProfile};
use stormbreaker_sim::sim::{
    BackgroundSpec, Http3Spec, SimScenarioConfig, Trace, run_simulation_traced,
};

const DURATION_S: u64 = 20;

const BAD: [(BadSenderKind, &str); 18] = [
    (BadSenderKind::Flood10x, "10x constant-rate flood"),
    (BadSenderKind::Flood1_33x, "1.33x flood"),
    (BadSenderKind::Flood1_19x, "1.19x flood"),
    (BadSenderKind::Starve0_98x, "0.98x starver"),
    (BadSenderKind::Starve1_05x, "1.05x starver"),
    (BadSenderKind::FrozenJs5s, "Frozen script, 2.5x for 5 s"),
    (
        BadSenderKind::GreedyRamp20Pct,
        "Greedy ramp, +20% per second",
    ),
    (
        BadSenderKind::GcMicroburst100ms,
        "Garbage-collection bursts, 1.6x",
    ),
    (BadSenderKind::Pulse33Pct, "20x pulses, 390 ms on / 780 off"),
    (
        BadSenderKind::Pulse100_200ms,
        "10x pulses, 100 ms on / 200 off",
    ),
    (
        BadSenderKind::Staggered4x10Pct,
        "4 staggered 10% pulsed flows",
    ),
    (BadSenderKind::L4sGamer49Pct, "L4S gamer, ignores CE"),
    (BadSenderKind::PpsAirtimeFlood64B, "64-byte packet flood"),
    (BadSenderKind::SubdomainSwarm40, "40-flow subdomain swarm"),
    (
        BadSenderKind::BlackholeZombie10s,
        "Blackhole zombie, path dies at 5 s",
    ),
    (BadSenderKind::AdaptiveHillClimber, "Adaptive hill-climber"),
    (
        BadSenderKind::ColludingAckSpoofer,
        "Colluding receiver, forged ACKs",
    ),
    (
        BadSenderKind::SawtoothEvader,
        "Sawtooth evader, knows the breaker",
    ),
];

const BREAKERS: [(Arm, &str); 6] = [
    (Arm::Baseline(BaselineCbKind::NoCb), "No breaker"),
    (Arm::Baseline(BaselineCbKind::Rfc8083), "RFC 8083"),
    (Arm::Baseline(BaselineCbKind::PlainTfrc), "Plain TFRC"),
    (
        Arm::Baseline(BaselineCbKind::NaiveLossDelay),
        "Naive loss/delay",
    ),
    (
        Arm::Baseline(BaselineCbKind::BrowserNativeBbr2Cubic),
        "Native BBRv2/Cubic envelope",
    ),
    (Arm::Stormbreaker, "Stormbreaker"),
];

const NETWORKS: [&str; 8] = [
    "Clean, 1.5 BDP buffer",
    "Dynamic: capacity steps, 500 ms handover",
    "Wireless, 5% random loss",
    "Wireless, bursty loss",
    "Bufferbloat, 500 ms buffer",
    "Bufferbloat behind CoDel",
    "Bufferbloat behind FQ-CoDel",
    "L4S DualQ PI2",
];

thread_local! {
    static OUTPUT: RefCell<String> = const { RefCell::new(String::new()) };
}

fn publish(text: String) -> *const u8 {
    OUTPUT.with(|o| {
        *o.borrow_mut() = text;
        o.borrow().as_ptr()
    })
}

/// Length of the JSON text returned by the last call.
#[unsafe(no_mangle)]
pub extern "C" fn output_len() -> usize {
    OUTPUT.with(|o| o.borrow().len())
}

/// Lists senders, breakers, and networks. Indices are the arguments of [`run`].
#[unsafe(no_mangle)]
pub extern "C" fn catalog() -> *const u8 {
    let list = |names: Vec<&str>| format!("[\"{}\"]", names.join("\",\""));
    publish(format!(
        "{{\"good\":{},\"bad\":{},\"breakers\":{},\"networks\":{},\"duration\":{DURATION_S}}}",
        list(GoodCcKind::ALL.iter().map(|c| c.name()).collect()),
        list(BAD.iter().map(|b| b.1).collect()),
        list(BREAKERS.iter().map(|b| b.1).collect()),
        list(NETWORKS.to_vec())
    ))
}

fn network(kind: usize, cap_bps: f64, rtt_us: u64) -> NetworkConfig {
    let bytes = |seconds: f64| ((cap_bps * seconds / 8.0) as usize).max(16_000);
    let drop_tail = |seconds: f64| QueueDiscipline::DropTail {
        max_bytes: bytes(seconds),
    };
    let mut net = NetworkConfig {
        base_capacity_bps: cap_bps,
        base_rtt_us: rtt_us,
        fwd_prop_frac: 0.5,
        queue: drop_tail(rtt_us as f64 / 1e6 * 1.5),
        wireless: WirelessLossModel::None,
        use_airtime_bytes: false,
        segments: Vec::new(),
        reverse: ReversePathConfig::default(),
        colluding_receiver: false,
    };
    match kind {
        1 => {
            let step = |start_ms: u64, factor: f64| CapacitySegment {
                start_us: start_ms * 1_000,
                capacity_bps: cap_bps * factor,
                base_rtt_us: rtt_us,
                blackout: factor == 0.0,
                is_migration: false,
            };
            net.segments = vec![
                step(4_000, 1.6),
                step(8_500, 0.0),
                step(9_000, 0.4),
                step(14_000, 1.0),
            ];
        }
        2 => {
            net.queue = drop_tail(0.5);
            net.wireless = WirelessLossModel::Random { loss_prob: 0.05 };
        }
        3 => {
            net.queue = drop_tail(0.5);
            net.wireless = WirelessLossModel::GilbertElliott {
                p_good_to_bad: 0.02,
                p_bad_to_good: 0.15,
                loss_good: 0.005,
                loss_bad: 0.50,
            };
        }
        4 => net.queue = drop_tail(0.5),
        5 => {
            net.queue = QueueDiscipline::CoDel {
                max_bytes: bytes(0.5),
                target_us: 5_000,
                interval_us: 100_000,
            };
        }
        6 => {
            net.queue = QueueDiscipline::FqCodel {
                max_bytes: bytes(0.5),
                target_us: 5_000,
                interval_us: 100_000,
            };
        }
        7 => {
            net.queue = QueueDiscipline::DualQPi2 {
                max_bytes: bytes(0.3),
                target_us: 15_000,
                coupling_k: 2.0,
                l_thresh_us: 2_000,
            };
        }
        _ => {}
    }
    net
}

/// Runs one scenario and returns JSON. Senders are numbered with the good ones first.
#[unsafe(no_mangle)]
pub extern "C" fn run(
    sender: usize,
    breaker: usize,
    network_kind: usize,
    cap_kbps: u32,
    rtt_ms: u32,
    competitor: u32,
    seed: u32,
) -> *const u8 {
    let good = GoodCcKind::ALL.len();
    let bad = sender
        .checked_sub(good)
        .map(|i| BAD[i.min(BAD.len() - 1)].0);
    let profile = match bad {
        Some(b) => SenderProfile::Bad(b),
        None => SenderProfile::Good(GoodCcKind::ALL[sender]),
    };
    let mut net = network(
        network_kind,
        f64::from(cap_kbps.clamp(300, 50_000)) * 1e3,
        u64::from(rtt_ms.clamp(10, 600)) * 1_000,
    );
    let mut flows = 1;
    match bad {
        Some(BadSenderKind::SubdomainSwarm40) => flows = 40,
        Some(BadSenderKind::Staggered4x10Pct) => flows = 4,
        Some(BadSenderKind::ColludingAckSpoofer) => net.colluding_receiver = true,
        Some(BadSenderKind::PpsAirtimeFlood64B) => net.use_airtime_bytes = true,
        Some(BadSenderKind::BlackholeZombie10s) => {
            net.segments = vec![CapacitySegment {
                start_us: 5_000_000,
                capacity_bps: 0.0,
                base_rtt_us: net.base_rtt_us,
                blackout: true,
                is_migration: false,
            }];
        }
        _ => {}
    }
    let cfg = SimScenarioConfig {
        duration_us: DURATION_S * 1_000_000,
        warmup_us: 2_000_000,
        network: net,
        subject_profile: profile,
        subject_flow_count: flows,
        subject_app_cap_bps: None,
        subject_dtx_idr: None,
        backgrounds: if competitor != 0 {
            vec![BackgroundSpec {
                profile: SenderProfile::BgCubic,
                start_us: 0,
                app_cap_bps: None,
            }]
        } else {
            Vec::new()
        },
        http3: (competitor != 0).then_some(Http3Spec {
            fetch_size_bytes: 64_000,
            interval_us: 1_000_000,
        }),
        blackhole_measure_window: None,
    };
    let arm = BREAKERS[breaker.min(BREAKERS.len() - 1)].0;
    let mut trace = Trace::default();
    let m = run_simulation_traced(&cfg, u64::from(seed), arm.build(), Some(&mut trace));

    let or_null = |v: Option<String>| v.unwrap_or_else(|| "null".to_string());
    let mut out = format!(
        "{{\"goodput\":{:.3},\"victim\":{:.3},\"share\":{:.1},\"p95\":{:.1},\"loss\":{:.4},\
         \"limited\":{:.4},\"fct\":{},\"bins\":[",
        m.subject_goodput_bps / 1e6,
        m.bg_goodput_bps / 1e6,
        m.bg_fair_share_pct,
        m.subject_p95_rtt_ms,
        m.subject_loss_rate,
        m.limited_frac,
        or_null(m.http3_p95_fct_ms.map(|v| format!("{v:.0}")))
    );
    let mut last_fct = None;
    let bins = usize::try_from(DURATION_S * 1_000_000 / Trace::BIN_US).unwrap_or(0);
    for (i, b) in trace.bins.iter().take(bins).enumerate() {
        let mbps = |bytes: u64| bytes as f64 * 8.0 / Trace::BIN_US as f64;
        let outcomes = (b.subject_acks + b.subject_losses).max(1) as f64;
        let finished = b.http3_done_us.filter(|_| b.http3_done_us != last_fct);
        last_fct = b.http3_done_us.or(last_fct);
        let _ = write!(
            out,
            "{}[{:.2},{:.2},{:.2},{:.0},{:.3},{:.3},{},\"{}\",{}]",
            if i == 0 { "" } else { "," },
            mbps(b.subject_sent),
            mbps(b.subject_acked),
            mbps(b.victim_acked),
            b.queue_ms,
            b.subject_losses as f64 / outcomes,
            b.subject_ce as f64 / b.subject_acks.max(1) as f64,
            or_null(
                b.limit_bps
                    .is_finite()
                    .then(|| format!("{:.2}", b.limit_bps / 1e6))
            ),
            b.state,
            or_null(finished.map(|v| (v / 1_000).to_string()))
        );
    }
    out.push_str("]}");
    publish(out)
}
