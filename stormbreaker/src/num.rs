// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! Saturating integer helpers. Every quantity is an unsigned integer so that Rust, WebAssembly,
//! and the TypeScript reference produce identical results.

const MSS_BITS: u64 = 1_248 * 8;

/// `a * b / d` rounded down, computed in 128 bits. Returns `u64::MAX` on overflow or `d == 0`.
pub(crate) fn mul_div(a: u64, b: u64, d: u64) -> u64 {
    u128::from(a)
        .saturating_mul(u128::from(b))
        .checked_div(u128::from(d))
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(u64::MAX)
}

/// `a / d` rounded down, or 0 when `d == 0`.
pub(crate) fn div(a: u64, d: u64) -> u64 {
    a.checked_div(d).unwrap_or(0)
}

/// `v * per_mille / 1000`.
pub(crate) fn scale(v: u64, per_mille: u64) -> u64 {
    mul_div(v, per_mille, 1_000)
}

/// Throughput in bits per second of `bytes` over `us` microseconds, or 0 when `us == 0`.
pub(crate) fn rate_bps(bytes: u64, us: u64) -> u64 {
    if us == 0 {
        0
    } else {
        mul_div(bytes, 8_000_000, us)
    }
}

/// Integer square root, rounded down.
pub(crate) const fn isqrt(v: u64) -> u64 {
    v.isqrt()
}

/// RFC 5348 throughput in bits per second for a 1248-byte wire packet.
///
/// `loss_ppm` is the loss event rate in parts per million. Zero loss returns `u64::MAX`.
#[must_use]
pub fn tfrc_bps(srtt_us: u64, loss_ppm: u64) -> u64 {
    let p = loss_ppm.min(1_000_000);
    if p == 0 {
        return u64::MAX;
    }
    let r = srtt_us.max(5_000);
    let rto = r.saturating_mul(4).max(200_000);
    // sqrt(x ppm) in ppm is isqrt(x * 1e6).
    let term1 = mul_div(r, isqrt(div(p.saturating_mul(2_000_000), 3)), 1_000_000);
    let timeout = isqrt(div(p.saturating_mul(3_000_000), 8))
        .saturating_mul(3)
        .min(1_000_000);
    let p2 = mul_div(p, p, 1_000_000);
    let backoff = p2.saturating_mul(32).saturating_add(1_000_000);
    let term2 = mul_div(
        mul_div(mul_div(rto, timeout, 1_000_000), p, 1_000_000),
        backoff,
        1_000_000,
    );
    mul_div(MSS_BITS, 1_000_000, term1.saturating_add(term2).max(1))
}

/// Throughput in bits per second of a scalable (L4S) sender, `2 / (p * RTT)` packets per second,
/// at a CE marking fraction of `ce_ppm` parts per million. No marking returns `u64::MAX`.
#[must_use]
pub fn prague_bps(srtt_us: u64, ce_ppm: u64) -> u64 {
    if ce_ppm == 0 {
        return u64::MAX;
    }
    let pkts_x1e6 = mul_div(2_000_000, 1_000_000, ce_ppm.min(1_000_000));
    mul_div(MSS_BITS, pkts_x1e6, srtt_us.max(5_000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tfrc_matches_rfc5348_reference_points() {
        // s = 1248 B, R = 100 ms, p = 1%, t_RTO = 400 ms.
        let v = tfrc_bps(100_000, 10_000);
        assert!((1_050_000..1_180_000).contains(&v), "{v}");
        assert_eq!(tfrc_bps(100_000, 0), u64::MAX);
        assert!(tfrc_bps(100_000, 200_000) < tfrc_bps(100_000, 20_000));
        assert!(tfrc_bps(600_000, 10_000) < tfrc_bps(100_000, 10_000));
    }

    #[test]
    fn mul_div_saturates_instead_of_wrapping() {
        assert_eq!(mul_div(u64::MAX, u64::MAX, 1), u64::MAX);
        assert_eq!(mul_div(1, 1, 0), u64::MAX);
        assert_eq!(mul_div(u64::MAX, 3, 3), u64::MAX);
    }
}
