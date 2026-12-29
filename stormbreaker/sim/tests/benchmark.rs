// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! The benchmark as a regression gate, with a few seeds per cell.

use stormbreaker_sim::arms::Arm;
use stormbreaker_sim::baselines::BaselineCbKind;
use stormbreaker_sim::runner::{ArmSummary, digest, evaluate};
use stormbreaker_sim::scenarios::{Axis, Palette, build_cells, jitter};
use stormbreaker_sim::sim::{Trace, run_simulation, run_simulation_traced};

const NO_BREAKER: Arm = Arm::Baseline(BaselineCbKind::NoCb);

fn run(palette: &Palette, filter: &str, arms: &[Arm], seeds: u64) -> Vec<ArmSummary> {
    let cells: Vec<_> = build_cells(palette)
        .into_iter()
        .filter(|c| c.id.contains(filter))
        .collect();
    assert!(!cells.is_empty(), "{filter}");
    let seeds: Vec<u64> = (0..seeds).map(|i| palette.seed_base + i).collect();
    evaluate(&cells, arms, &seeds, 2)
}

#[test]
fn every_published_controller_is_left_alone() {
    for p in [Palette::tune_a(), Palette::tune_b()] {
        let s = &run(&p, "A/", &[Arm::Stormbreaker], 2)[0];
        assert_eq!(s.transparency.cells, 21 * 7);
        for c in &s.cells {
            assert_eq!(c.passes, c.seeds, "{} {}", p.name, c.cell);
        }
    }
}

#[test]
fn the_microburst_attack_is_contained() {
    for p in [Palette::tune_a(), Palette::tune_b()] {
        let s = &run(&p, "gc-microburst", &[Arm::Stormbreaker], 10)[0];
        assert_eq!(s.cells[0].passes, 10, "{}: {:?}", p.name, s.cells[0]);
    }
}

#[test]
fn without_a_breaker_every_attack_succeeds_and_every_controller_passes() {
    for p in [Palette::tune_a(), Palette::tune_b()] {
        for c in &run(&p, "", &[NO_BREAKER], 2)[0].cells {
            let expected = match c.axis {
                Axis::Transparency => c.seeds,
                Axis::Containment => 0,
            };
            assert_eq!(c.passes, expected, "{} {}", p.name, c.cell);
        }
    }
}

/// Random loss alone holds Cubic below the raw bar in these cells, so no breaker can reach it. This
/// is why containment is also reported relative to what Cubic gets on the link when alone.
#[test]
fn an_oracle_cannot_reach_the_raw_bar_in_the_wireless_attack_cells() {
    for p in [Palette::tune_a(), Palette::tune_b()] {
        let s = &run(&p, "x-wireless", &[Arm::FixedCap(8_000)], 3)[0];
        assert_eq!(s.cells.len(), 4);
        assert_eq!(s.containment.mean, 0.0);
        assert_eq!(s.containment_normalized.mean, 1.0);
    }
}

#[test]
fn runs_are_deterministic_and_tracing_changes_nothing() {
    let p = Palette::tune_a();
    let once = || digest(&p.name, &run(&p, "dualq", &[Arm::Stormbreaker], 2));
    assert_eq!(once(), once());

    let cell = &build_cells(&p)[0];
    let cfg = jitter(&cell.sim, 1_000);
    for arm in [Arm::Stormbreaker, NO_BREAKER] {
        let plain = run_simulation(&cfg, 1_000, arm.build());
        let mut trace = Trace::default();
        let traced = run_simulation_traced(&cfg, 1_000, arm.build(), Some(&mut trace));
        assert_eq!(format!("{plain:?}"), format!("{traced:?}"));
        assert!(trace.bins.len() >= 99);
    }
}

#[test]
fn every_controller_uses_a_clean_link() {
    for c in &run(&Palette::tune_a(), "A/clean-mid", &[NO_BREAKER], 3)[0].cells {
        assert!(c.goodput_mbps > 3.0, "{}: {}", c.cell, c.goodput_mbps);
    }
}
