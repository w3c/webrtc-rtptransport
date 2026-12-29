<!--
SPDX-License-Identifier: BSD-3-Clause
Copyright 2026 The Stormbreaker Authors
-->

# Stormbreaker

A browser safety net for application-supplied congestion control

W3C & IETF Discussion Draft · BSD-3-Clause

---

## Custom congestion control needs a safety net

- **New web APIs** (WebTransport, RTP Transport) let web apps bring their own congestion control — for better media, games, and innovation.
- **The risk:** One frozen script or greedy web page can now flood and starve every other app on the user's Wi-Fi.
- **Two goals:**
  1. **Invisible to good controllers** — never interfere with working CC.
  2. **Stop bad senders fast** — protect other flows on the same link.

---

## Why simple thresholds don't work

- **High packet loss?** Good senders on noisy Wi-Fi regularly see 20%+ loss.
- **Full queue?** Normal TCP Cubic fills deep buffers on purpose.
- **High send rate?** A normal app alone on a link legitimately uses 100% of it.

**Looking at network stats alone cannot tell good senders from bad ones.**

---

## Existing approaches fail one goal or the other

![Transparency against containment for six breakers. RFC 8083 is transparent (89%) but stops few attacks (15%). Running a native BBRv2+Cubic envelope stops 95% of attacks but overrides good controllers 81% of the time. Stormbreaker reaches 99.8% transparency and 93% containment.](figures/pareto.svg)

---

## The key insight: ask two behavioral questions

1. **Did this sender back off?**
   Working controllers (BBR, Cubic, GoogCC, SCReAM…) slow down when congestion shows up. Broken or selfish senders keep blasting.
2. **Did *this* sender actually cause the congestion?**
   Before punishing anyone, run a **< 1 second test** to be sure.

---

## How Stormbreaker works: Watch → Test → Clamp

![Stormbreaker 3-step loop: Open (normal) moves to Probing (< 1 s test at 40% delivery) when congestion appears without back-off. If the queue or loss drops, the sender caused it and is Clamped; otherwise it returns to Open. Two edge-case states handle dead paths (Blackhole) and ignored ECN marks (Bleached).](figures/states.svg)

---

## In action: stopping a bursty page in ~2 seconds

![A buggy page bursts to 1.6x link capacity every 100 ms. Without Stormbreaker, a normal Cubic flow is starved near zero. With Stormbreaker, the page is tested and clamped around 2 seconds and Cubic recovers.](figures/microburst.svg)

---

## Benchmark results (held-out networks)

| Circuit breaker | Good senders left alone | Attacks contained* |
|---|---:|---:|
| None | 100% | 6% |
| RFC 8083 | 89% | 15% |
| TCP-friendly ceiling | 37% | 34% |
| Loss & delay threshold | 49% | 55% |
| Native BBRv2 + Cubic envelope | 19% | 95% |
| **Stormbreaker** | **99.8%** | **93%** |

*Held-out simulation: 7 controllers × 21 networks, 20 attacks, 20 seeds. Containment is normalized to what Cubic achieves alone on the same link (70% raw, where ~80% is the ceiling due to wireless loss).

---

## Small enough to ship — and honest about its limits

**Ready to embed:**
- **8.5 kB** of state for 64 flows — zero heap allocs, zero deps, zero `unsafe`, no clock.
- Shared per **site + network interface** (cannot be bypassed by opening extra connections or subdomains).
- Rust crate + C ABI + WebAssembly + normative TypeScript spec (**390,293** bit-exact checks).

**Known open limits:**
- **Shallow buffers:** near-capacity senders are harder to spot (62% vs. native 97%).
- **Rule-aware evaders:** a sawtooth sender built to game our timers slips through (<= 20% over 60 s).
- **Simulation only so far:** real browser and real network testing is next.

---

## Try it live & questions for the room

- **Interactive playground:** open `playground.html` in any browser (runs the real Rust/WASM Stormbreaker + simulator locally, 17 presets, no server needed).

**Questions for W3C / IETF:**
1. Should *"invisible to good controllers"* be requirement #1?
2. Should we standardize requirements + a shared benchmark, and let each browser pick its breaker?
3. What (if anything) should the web page be told when clamped?
4. Which controllers, networks, or attacks should we add?

