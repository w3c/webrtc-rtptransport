// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! The TypeScript reference and the Rust crate must define the same constants.
//!
//! Behaviour is compared separately, by replaying recorded traces with `conformance.ts`.

use std::collections::BTreeMap;

/// Collects `const NAME[: type] = expression;` items, with digit separators removed.
fn constants(source: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in source.lines() {
        let item = line
            .trim_start_matches("pub ")
            .trim_start_matches("export ")
            .strip_prefix("const ");
        let Some((left, right)) = item.and_then(|i| i.split_once(" = ")) else {
            continue;
        };
        let name = left.split(':').next().unwrap_or(left).trim();
        if name.chars().any(|c| c.is_ascii_lowercase()) {
            continue;
        }
        let value = right.trim_end_matches(';').replace('_', "");
        out.insert(name.to_string(), value);
    }
    out
}

#[test]
fn rust_and_typescript_constants_are_identical() {
    let rust = constants(concat!(
        include_str!("../../src/lib.rs"),
        include_str!("../../src/num.rs"),
        include_str!("../../src/breaker.rs"),
        include_str!("../../src/group.rs"),
    ));
    let mut ts = constants(include_str!("../../stormbreaker.ts"));
    // Structures that Rust expresses as `Default` and enum order.
    ts.retain(|name, _| name != "DEFAULT_PACER" && name != "PRIORITIES");
    assert!(rust.len() > 70, "{}", rust.len());
    assert_eq!(rust, ts);
}
