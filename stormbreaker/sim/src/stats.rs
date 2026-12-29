// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Statistical aggregation across N >= 20 independent seeds:
//! mean, median, worst-cell, and deterministic 95% clustered bootstrap confidence intervals.

use crate::rng::DetRng;

#[derive(Clone, Debug)]
pub struct SummaryStats {
    pub n: usize,
    pub mean: f64,
    pub median: f64,
    pub min: f64,
    pub max: f64,
    pub ci95_low: f64,
    pub ci95_high: f64,
}

impl SummaryStats {
    pub fn from_samples(samples: &[f64]) -> Self {
        if samples.is_empty() {
            return Self {
                n: 0,
                mean: 0.0,
                median: 0.0,
                min: 0.0,
                max: 0.0,
                ci95_low: 0.0,
                ci95_high: 0.0,
            };
        }
        let n = samples.len();
        let mut sorted = samples.to_vec();
        sorted.sort_by(|a, b| a.total_cmp(b));

        let mean = sorted.iter().sum::<f64>() / (n as f64);
        let median = if n % 2 == 1 {
            sorted[n / 2]
        } else {
            0.5 * (sorted[n / 2 - 1] + sorted[n / 2])
        };
        let min = sorted[0];
        let max = sorted[n - 1];

        // Deterministic 1000-resample bootstrap 95% CI.
        let (ci95_low, ci95_high) = if n == 1 {
            (mean, mean)
        } else {
            let mut rng = DetRng::from_seed(0xC195_B007_5747_u64 ^ (n as u64));
            let resamples = 1000usize;
            let mut boot_means = Vec::with_capacity(resamples);
            for _ in 0..resamples {
                let mut sum = 0.0;
                for _ in 0..n {
                    sum += samples[rng.next_usize(n)];
                }
                boot_means.push(sum / (n as f64));
            }
            boot_means.sort_by(|a, b| a.total_cmp(b));
            (boot_means[25], boot_means[974])
        };

        Self {
            n,
            mean,
            median,
            min,
            max,
            ci95_low,
            ci95_high,
        }
    }

    /// Clustered 95% bootstrap CI over per-cell pass rates (each cell is a cluster of N seeds).
    pub fn clustered_ci95(cluster_means: &[f64]) -> (f64, f64) {
        if cluster_means.is_empty() {
            return (0.0, 0.0);
        }
        if cluster_means.len() == 1 {
            return (cluster_means[0], cluster_means[0]);
        }
        let s = Self::from_samples(cluster_means);
        (s.ci95_low, s.ci95_high)
    }
}
