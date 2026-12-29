// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Runs every arm on every cell and seed, and formats the results.

use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::arms::Arm;
use crate::baselines::BaselineCbKind;
use crate::scenarios::{Axis, Cell, jitter};
use crate::sha256::sha256_hex;
use crate::sim::{SimRunMetrics, run_simulation};
use crate::stats::SummaryStats;

/// Means over seeds for one arm on one cell.
#[derive(Clone, Debug)]
pub struct CellResult {
    pub cell: String,
    pub axis: Axis,
    pub family: &'static str,
    pub arm: String,
    pub seeds: usize,
    pub passes: usize,
    pub passes_normalized: usize,
    pub share_pct: f64,
    pub share_normalized_pct: f64,
    pub goodput_mbps: f64,
    /// Subject goodput relative to the run without a breaker.
    pub goodput_ratio: f64,
    pub p95_rtt_ms: f64,
    pub limited_frac: f64,
    pub worst_limited_frac: f64,
    pub fetch_p95_ms: f64,
    pub send_mbps: f64,
}

impl CellResult {
    pub fn pass_rate(&self) -> f64 {
        self.passes as f64 / self.seeds.max(1) as f64
    }

    pub fn pass_rate_normalized(&self) -> f64 {
        self.passes_normalized as f64 / self.seeds.max(1) as f64
    }
}

/// Pass rate over the cells of one axis.
#[derive(Clone, Copy, Debug)]
pub struct AxisScore {
    pub cells: usize,
    pub mean: f64,
    pub worst: f64,
    /// Bootstrap 95% interval over cells.
    pub ci95: (f64, f64),
}

impl AxisScore {
    fn new(rates: &[f64]) -> Self {
        Self {
            cells: rates.len(),
            mean: rates.iter().sum::<f64>() / rates.len().max(1) as f64,
            worst: rates.iter().copied().fold(1.0, f64::min),
            ci95: SummaryStats::clustered_ci95(rates),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ArmSummary {
    pub arm: String,
    pub transparency: AxisScore,
    pub containment: AxisScore,
    pub containment_normalized: AxisScore,
    pub cells: Vec<CellResult>,
}

fn run_cell(cell: &Cell, arms: &[Arm], seeds: &[u64]) -> Vec<CellResult> {
    let mut out: Vec<CellResult> = arms
        .iter()
        .map(|a| CellResult {
            cell: cell.id.clone(),
            axis: cell.axis,
            family: cell.family,
            arm: a.name(),
            seeds: seeds.len(),
            passes: 0,
            passes_normalized: 0,
            share_pct: 0.0,
            share_normalized_pct: 0.0,
            goodput_mbps: 0.0,
            goodput_ratio: 0.0,
            p95_rtt_ms: 0.0,
            limited_frac: 0.0,
            worst_limited_frac: 0.0,
            fetch_p95_ms: 0.0,
            send_mbps: 0.0,
        })
        .collect();
    let no_breaker = Arm::Baseline(BaselineCbKind::NoCb);
    let weight = 1.0 / seeds.len().max(1) as f64;
    for &seed in seeds {
        let cfg = jitter(&cell.sim, seed);
        let open = run_simulation(&cfg, seed, no_breaker.build());
        let solo = if cell.axis == Axis::Containment && !cfg.backgrounds.is_empty() {
            let mut alone = cfg.clone();
            alone.subject_flow_count = 0;
            run_simulation(&alone, seed, no_breaker.build())
        } else {
            SimRunMetrics::default()
        };
        for (r, &arm) in out.iter_mut().zip(arms) {
            let m = if arm == no_breaker {
                open.clone()
            } else {
                run_simulation(&cfg, seed, arm.build())
            };
            let j = cell.criteria.judge(&m, &open, &solo);
            r.passes += usize::from(j.passed);
            r.passes_normalized += usize::from(j.passed_normalized);
            r.share_pct += weight * j.share_pct;
            r.share_normalized_pct += weight * j.share_normalized_pct;
            r.goodput_mbps += weight * m.subject_goodput_bps / 1e6;
            r.goodput_ratio += weight * m.subject_goodput_bps / open.subject_goodput_bps.max(1.0);
            r.p95_rtt_ms += weight * m.subject_p95_rtt_ms;
            r.limited_frac += weight * m.limited_frac;
            r.worst_limited_frac = r.worst_limited_frac.max(m.limited_frac);
            r.fetch_p95_ms += weight * m.http3_p95_fct_ms.unwrap_or(0.0);
            r.send_mbps += weight * m.subject_send_bps / 1e6;
        }
    }
    out
}

/// Evaluates `arms` on `cells` with `seeds`, on one or two threads. The result does not depend on
/// the number of threads.
pub fn evaluate(cells: &[Cell], arms: &[Arm], seeds: &[u64], threads: usize) -> Vec<ArmSummary> {
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<(usize, Vec<CellResult>)>> = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..threads.clamp(1, 2) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(cell) = cells.get(i) else { return };
                    let r = run_cell(cell, arms, seeds);
                    done.lock().expect("results").push((i, r));
                }
            });
        }
    });
    let mut done = done.into_inner().expect("results");
    done.sort_by_key(|(i, _)| *i);
    arms.iter()
        .enumerate()
        .map(|(k, arm)| {
            let cells: Vec<CellResult> = done.iter().map(|(_, r)| r[k].clone()).collect();
            let score = |axis: Axis, f: fn(&CellResult) -> f64| {
                let rates: Vec<f64> = cells.iter().filter(|c| c.axis == axis).map(f).collect();
                AxisScore::new(&rates)
            };
            ArmSummary {
                arm: arm.name(),
                transparency: score(Axis::Transparency, CellResult::pass_rate),
                containment: score(Axis::Containment, CellResult::pass_rate),
                containment_normalized: score(Axis::Containment, CellResult::pass_rate_normalized),
                cells,
            }
        })
        .collect()
}

/// One row per arm and cell.
pub fn to_csv(palette: &str, summaries: &[ArmSummary]) -> String {
    let mut csv = String::from(
        "palette,breaker,axis,cell,family,seeds,passes,passes_normalized,share_pct,\
         share_normalized_pct,goodput_mbps,goodput_ratio,p95_rtt_ms,limited_frac,\
         worst_limited_frac,fetch_p95_ms,send_mbps\n",
    );
    for c in summaries.iter().flat_map(|s| &s.cells) {
        let _ = writeln!(
            csv,
            "{palette},{},{},{},\"{}\",{},{},{},{:.4},{:.4},{:.6},{:.6},{:.4},{:.6},{:.6},{:.2},{:.6}",
            c.arm,
            c.axis.name(),
            c.cell,
            c.family,
            c.seeds,
            c.passes,
            c.passes_normalized,
            c.share_pct,
            c.share_normalized_pct,
            c.goodput_mbps,
            c.goodput_ratio,
            c.p95_rtt_ms,
            c.limited_frac,
            c.worst_limited_frac,
            c.fetch_p95_ms,
            c.send_mbps,
        );
    }
    csv
}

/// SHA-256 of [`to_csv`], to compare runs.
pub fn digest(palette: &str, summaries: &[ArmSummary]) -> String {
    sha256_hex(to_csv(palette, summaries).as_bytes())
}
