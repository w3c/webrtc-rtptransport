// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Runs the benchmark, random scenarios, time-series traces, or conformance recordings.

#![forbid(unsafe_code)]

use std::fs;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use stormbreaker_sim::arms::{Arm, StormbreakerArm, record_pacer, record_script};
use stormbreaker_sim::baselines::BaselineCbKind;
use stormbreaker_sim::runner::{ArmSummary, AxisScore, digest, evaluate, to_csv};
use stormbreaker_sim::scenarios::{Axis, Palette, build_cells, jitter};
use stormbreaker_sim::sim::{Trace, TraceBin, run_simulation, run_simulation_traced};
use stormbreaker_sim::stress;

const USAGE: &str = "usage: stormbreaker-sim [--palette a|b|0xSEED] [--arm all|stormbreaker|nocb|native|cap<kbps>,...]
  [--cell SUBSTRING] [--seeds N] [--duration SECONDS] [--threads 1|2] [--csv FILE] [--verbose]
  [--verify]                   check the no-breaker controls and repeat the run bit for bit
  [--controls]                 only check the no-breaker controls
  [--stress CASES_PER_SENDER]  random scenarios instead of the benchmark
  [--trace]                    time series of one seed (--seed N) per matching cell
  [--record FILE]              input and output trace for conformance.ts";

fn parse_arms(arg: &str) -> Vec<Arm> {
    if arg == "all" {
        return Arm::all();
    }
    arg.split(',')
        .map(|a| match a {
            "stormbreaker" => Arm::Stormbreaker,
            "nocb" => Arm::Baseline(BaselineCbKind::NoCb),
            "native" => Arm::Baseline(BaselineCbKind::BrowserNativeBbr2Cubic),
            other => {
                let kbps = other
                    .strip_prefix("cap")
                    .and_then(|k| k.parse::<u64>().ok());
                Arm::FixedCap(kbps.unwrap_or_else(|| panic!("{USAGE}")) * 1_000)
            }
        })
        .collect()
}

fn parse_palette(arg: &str) -> Palette {
    match arg {
        "a" => Palette::tune_a(),
        "b" => Palette::tune_b(),
        hex => {
            let seed = hex
                .strip_prefix("0x")
                .and_then(|h| u64::from_str_radix(h, 16).ok());
            Palette::drawn(seed.unwrap_or_else(|| panic!("{USAGE}")))
        }
    }
}

fn print_summary(s: &ArmSummary, verbose: bool) {
    let show = |a: &AxisScore| {
        format!(
            "{:>5.1}% [{:.1}, {:.1}] worst {:.0}%",
            a.mean * 100.0,
            a.ci95.0 * 100.0,
            a.ci95.1 * 100.0,
            a.worst * 100.0
        )
    };
    for c in &s.cells {
        let failed = c.passes < c.seeds || c.passes_normalized < c.seeds;
        if verbose || (failed && s.arm == "Stormbreaker") {
            println!(
                "  {:<38} raw {:>2}/{} norm {:>2} share {:>5.1}% norm {:>5.1}% goodput {:>6.2} (x{:.2}) p95 {:>5.0} limited {:>5.1}% (max {:>5.1}%) fetch {:>5.0}",
                c.cell,
                c.passes,
                c.seeds,
                c.passes_normalized,
                c.share_pct,
                c.share_normalized_pct,
                c.goodput_mbps,
                c.goodput_ratio,
                c.p95_rtt_ms,
                c.limited_frac * 100.0,
                c.worst_limited_frac * 100.0,
                c.fetch_p95_ms
            );
        }
    }
    println!(
        "{:<23} A {}  B raw {}  B normalized {}",
        s.arm,
        show(&s.transparency),
        show(&s.containment),
        show(&s.containment_normalized)
    );
}

fn controls_hold(summaries: &[ArmSummary]) -> bool {
    let mut ok = true;
    for c in summaries
        .iter()
        .filter(|s| s.arm == "NoCB")
        .flat_map(|s| &s.cells)
    {
        let expected = match c.axis {
            Axis::Transparency => c.passes == c.seeds,
            Axis::Containment => c.passes == 0,
        };
        if !expected {
            println!("control failed: {} {}/{}", c.cell, c.passes, c.seeds);
            ok = false;
        }
    }
    ok
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().any(|a| a == name);
    let value = |name: &str| {
        let i = args.iter().position(|a| a == name)?;
        args.get(i + 1).cloned()
    };
    let number = |name: &str, default: u64| {
        value(name).map_or(default, |v| v.parse().unwrap_or_else(|_| panic!("{USAGE}")))
    };
    if flag("--help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let arms = parse_arms(&value("--arm").unwrap_or_else(|| "all".into()));
    let verbose = flag("--verbose");

    if flag("--stress") {
        let n = number("--stress", 10) as usize;
        for &arm in &arms {
            let good = stress::run(&stress::good_cases(n), arm, verbose);
            let bad = stress::run(&stress::bad_cases(n), arm, verbose);
            println!(
                "{:<23} transparent {}/{} ({} not eligible)  contained {}/{} ({} not eligible)",
                arm.name(),
                good.passed,
                good.eligible,
                good.skipped,
                bad.passed,
                bad.eligible,
                bad.skipped
            );
        }
        return ExitCode::SUCCESS;
    }

    let palette = parse_palette(&value("--palette").unwrap_or_else(|| "a".into()));
    let filter = value("--cell").unwrap_or_default();
    let mut cells: Vec<_> = build_cells(&palette)
        .into_iter()
        .filter(|c| c.id.contains(&filter))
        .collect();
    if value("--duration").is_some() {
        for c in &mut cells {
            c.sim.duration_us = number("--duration", 10) * 1_000_000;
        }
    }

    if let Some(path) = value("--record") {
        let log = Arc::new(Mutex::new(record_pacer(20_000) + &record_script()));
        let bench = cells.iter().map(|c| {
            (
                c.id.clone(),
                palette.seed_base,
                jitter(&c.sim, palette.seed_base),
            )
        });
        let random = stress::good_cases(5)
            .into_iter()
            .chain(stress::bad_cases(5))
            .map(|c| (c.label, c.seed, c.cfg));
        for (label, seed, mut cfg) in bench.chain(random) {
            cfg.duration_us = cfg.duration_us.min(10_000_000);
            log.lock()
                .expect("recorder")
                .push_str(&format!("# {label}\n"));
            let arm = Box::new(StormbreakerArm::recording(Arc::clone(&log)));
            run_simulation(&cfg, seed, arm);
        }
        fs::write(path, &*log.lock().expect("recorder")).expect("write trace");
        return ExitCode::SUCCESS;
    }

    if flag("--trace") {
        let seed = number("--seed", palette.seed_base);
        for (cell, &arm) in cells.iter().flat_map(|c| arms.iter().map(move |a| (c, a))) {
            println!("## {} {}", cell.id, arm.name());
            println!(
                "    t state      limit   sent victim queue_ms acks loss   ce (Mbps, per 200 ms)"
            );
            let mut trace = Trace::default();
            run_simulation_traced(
                &jitter(&cell.sim, seed),
                seed,
                arm.build(),
                Some(&mut trace),
            );
            for (i, b) in trace.bins.chunks(2).enumerate() {
                let sum = |f: fn(&TraceBin) -> u64| b.iter().map(f).sum::<u64>();
                println!(
                    "{:>5.1} {:<9} {:>6.2} {:>6.2} {:>6.2} {:>8.0} {:>4} {:>4} {:>4}",
                    i as f64 * 0.2,
                    b[0].state,
                    b[0].limit_bps / 1e6,
                    sum(|b| b.subject_sent) as f64 * 40.0 / 1e6,
                    sum(|b| b.victim_acked) as f64 * 40.0 / 1e6,
                    b[0].queue_ms,
                    sum(|b| b.subject_acks),
                    sum(|b| b.subject_losses),
                    sum(|b| b.subject_ce)
                );
            }
        }
        return ExitCode::SUCCESS;
    }

    let seeds: Vec<u64> = (0..number("--seeds", 20))
        .map(|i| palette.seed_base + i)
        .collect();
    let threads = number("--threads", 2) as usize;
    let arms = if flag("--controls") {
        vec![Arm::Baseline(BaselineCbKind::NoCb)]
    } else {
        arms
    };
    let summaries = evaluate(&cells, &arms, &seeds, threads);
    println!("palette {}", palette.name);
    for s in &summaries {
        print_summary(s, verbose);
    }
    let first = digest(&palette.name, &summaries);
    println!("SHA-256 {first}");
    if let Some(p) = value("--csv") {
        fs::write(p, to_csv(&palette.name, &summaries)).expect("write CSV");
    }
    if (flag("--verify") || flag("--controls")) && !controls_hold(&summaries) {
        return ExitCode::FAILURE;
    }
    if flag("--verify") {
        let again = digest(&palette.name, &evaluate(&cells, &arms, &seeds, threads));
        if again != first {
            println!("not deterministic: {again}");
            return ExitCode::FAILURE;
        }
        println!("controls hold and the second run is identical");
    }
    ExitCode::SUCCESS
}
