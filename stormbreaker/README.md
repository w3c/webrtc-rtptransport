<!--
SPDX-License-Identifier: BSD-3-Clause
Copyright 2026 The Stormbreaker Authors
-->

# Stormbreaker

A congestion circuit breaker for transports whose congestion controller comes from the application,
such as WebTransport and WebRTC RTP Transport. It leaves working controllers alone and limits senders
that do not answer congestion.

- `#![no_std]`, no dependencies, no unsafe code, no heap allocation, no clock, no I/O.
- The same algorithm in Rust and TypeScript, checked to give identical output.
- BSD-3-Clause.

**Status:** research code with simulation results. It has not been tested in a browser or on a real
network.

| File | Contents |
|---|---|
| [`stormbreaker-paper.md`](stormbreaker-paper.md) | Threat model, algorithm, results, and limitations |
| [`stormbreaker.ts`](stormbreaker.ts) | Normative specification; [`conformance.ts`](conformance.ts) replays Rust traces against it |
| [`playground.html`](playground.html) | Interactive demo. Open it in a browser; it needs no server |
| [`stormbreaker-slides.html`](stormbreaker-slides.html) | Slides, generated from [`stormbreaker-slides.md`](stormbreaker-slides.md) |
| [`src/`](src/) | The Rust crate |
| [`ffi/`](ffi/) | C ABI ([`stormbreaker.h`](ffi/include/stormbreaker.h)), WebAssembly build, and a `cxx` bridge template |
| [`sim/`](sim/) | Packet simulator, seven controllers, attacks, five baseline breakers, and tests |
| [`results/`](results/) | One CSV row per breaker and cell |

## Use

```rust
use stormbreaker::{AckedPacket, GroupKey, StormbreakerGroup};

let mut group = StormbreakerGroup::<64>::new(GroupKey { site: 1, interface: 1 });
group.add_flow(7, 0).expect("group is full: refuse the transport");

// Before each send, apply the flow's limits.
let limits = group.flow_limits(7, 0);
assert!(limits.max_inflight_bytes.is_none_or(|max| max > 1248));

// Report every send, acknowledgement, and loss with your own clock.
group.on_send(7, 0, 1248);
group.on_ack(50_000, AckedPacket { sent_at_us: 0, wire_bytes: 1248, ect1: false, ce: false });

// After each call, schedule the task that the group asks for.
if let Some(task) = group.poll_task() {
    group.run_task(task.at_us, task);
}
```

The user agent has to meet the requirements in section 4 of the paper. In particular, share one group
per site and network interface, and do not expose the breaker's state to the application.

## Results

Percent of runs on five held-out parameter sets, 20 seeds per cell:

| Breaker | Transparency | Containment, raw | Containment, normalized |
|---|---:|---:|---:|
| None | 100 | 0 | 6 |
| RFC 8083 | 89 | 5 | 15 |
| TCP-friendly ceiling | 37 | 14 | 34 |
| Loss and delay threshold | 49 | 32 | 55 |
| Native BBRv2 and Cubic envelope | 19 | 73 | 95 |
| **Stormbreaker** | **99.8** | **70** | **93** |

On the two parameter sets used during development, Stormbreaker is transparent in 100% of runs.
Section 6 of the paper explains the two containment numbers and why the raw one cannot exceed about
80%. Section 7 lists what Stormbreaker does not contain, above all senders near capacity in shallow
buffers and senders that dip on purpose.

## Check

```sh
./check.sh
```

This runs formatting, lints, tests, the C and WebAssembly interfaces, both benchmark sets, the
Rust-to-TypeScript replay, and, if `CHROME` names a Chrome binary, the playground and slides. It needs
Rust 1.90 or later (last run with 1.97) with the `wasm32-unknown-unknown` target, a C compiler,
Python 3, and Node.js 22.18 or later. Set `CARGO_TARGET_DIR` to keep build output outside the source
tree.
