<!--
SPDX-License-Identifier: BSD-3-Clause
Copyright 2026 The Stormbreaker Authors
-->

# Stormbreaker: a circuit breaker beneath application-supplied congestion control

**Status:** discussion draft for the W3C groups working on `webrtc-rtptransport` and `webtransport`,
and for IETF RMCAT and CCWG. It has not been adopted by any group. License: BSD-3-Clause.

**Normative algorithm:** [`stormbreaker.ts`](stormbreaker.ts), which matches the Rust crate in
[`src/`](src/) bit for bit. If this text and the code differ, the code is correct.

## Abstract

Web APIs are starting to let applications control their own send rate. A page that sends packets
without congestion control, by mistake or on purpose, can starve every other flow on the user's
link. Browsers therefore need a safety mechanism beneath the application's controller. Existing
candidates fail in one of two ways. The RTP circuit breakers of RFC 8083 leave good controllers
alone but stop almost no harmful sender. Running a native controller as an outer limit stops harmful
senders but also overrules good controllers, which defeats the purpose of the API.

Stormbreaker is a small state machine that asks a different question. It does not ask whether the
network is congested, but whether *this sender answers congestion*, and whether *this sender causes
it*. In simulations with seven published controllers on 21 networks it left every one of 5,880
development runs alone, and 99.8% of runs on held-out networks. It contained 70 to 74% of attack
runs by an absolute measure, where 80% is close to the most that any breaker can reach, and 93 to 98%
relative to what the victim gets on the same link when alone. It uses no heap memory, no clock, and
no secrets.

It does not contain everything. Section 7 lists the known gaps, including one attack that we wrote
against it.

## 1. Threat model

The sender's congestion controller is script. The user agent runs beneath it, sees every datagram,
and does its own loss detection. The harmed parties are other flows on the same bottleneck.

| Sender | Examples |
|---|---|
| Good | GoogCC, SCReAM v2, BBRv1, BBRv2, Cubic, TCP Prague, NADA |
| Broken | A script frozen for 5 s at its last rate; catch-up bursts after garbage collection; a controller that only ramps up |
| Selfish | Constant rates from 0.98 to 10 times capacity; pulses that hide in averages; ECT(1) marking without responding to CE; many subdomains |
| Hostile | A server that acknowledges packets it never received; a sender that knows this algorithm |

In scope: the user agent limits rate, bytes in flight, packets per second, and ECT(1) marking. Out of
scope: denial of service by the receiving server on its own network, and attacks that send less than
a fair share.

## 2. Why this is hard

A sender sees four signals: delivery rate, round-trip time, loss, and CE marks. No threshold on them
separates good from bad senders.

- **Loss.** A 1.19 times flood loses about 16% of its packets. A good sender on bad Wi-Fi loses more.
- **Queue.** A sender at 0.98 times capacity keeps the queue full. So does Cubic, alone, in a 500 ms
  buffer. That is what Cubic does.
- **Rate.** A starver and a well-behaved flow that owns the link both send at the capacity.
- **Averages.** Short pulses at 10 times capacity look moderate over a second.

What does separate them is behaviour over time. A working controller lowers its rate within a few
round trips once congestion shows, or is bounded by what is delivered. A sender without
congestion control does not.

## 3. Why existing mechanisms fall short

**RFC 8083** trips when a sender exceeds ten times the TCP-friendly rate for several reporting
intervals, or when feedback stops. It was designed as a last resort for RTP. A constant-rate sender
that starves Cubic often stays below that factor, because it is Cubic, not the sender, that backs
off. In our benchmark it contained only the dead path (1 of 20 attacks).

**A TCP-friendly ceiling (RFC 5348)** applied all the time stops good media controllers on any path
with random loss. The equation assumes that loss means congestion.

**A native controller as an outer envelope** (here: the lower of a BBRv2-like rate and a Cubic-like
window) is the strongest containment baseline. But a controller that is limited by another controller
is no longer in control. It loses its probing, and it inherits the envelope's response to loss. Good
controllers kept their behaviour in 14 to 19% of runs. An API with this limit offers little over the
built-in controller.

**A loss and delay threshold** (2% loss or 150 ms of queue for 500 ms) does neither job well.

## 4. Requirements on the user agent

The key words MUST, MUST NOT, and SHOULD are to be interpreted as in RFC 2119.

1. One group MUST exist per pair of registrable domain (eTLD+1) and local interface. All transports of
   the pair share it, including those of subdomains. Its state MUST outlive individual transports.
2. The user agent MUST report every send, every acknowledgement, and every loss that its own loss
   detection declares. It MUST NOT use feedback parsed by the application.
3. Sizes are wire sizes: payload plus 48 bytes. The pacer also charges 64 bytes of airtime per packet.
4. The user agent MUST pace at the lower of the application's rate and the flow's limit, and MUST
   enforce the in-flight limit, the packet-rate limits, and the removal of ECT(1).
5. It SHOULD skip random packet numbers (RFC 9000, section 21.4), and MUST call `onForgedAck` if a
   skipped number is acknowledged.
6. It MUST NOT expose the breaker's state, ceiling, or trigger to script. An attacker could calibrate
   against them. A single flag that the transport is constrained is enough for a good application.

The breaker has no timers of its own. After any input the caller takes the next `ScheduledTask` and
hands it back at the due time, every 20 ms while there is traffic. Evaluation stops after 5 s of
silence.

## 5. Algorithm

### 5.1 Measurements

| Quantity | Definition |
|---|---|
| Slot | 100 ms of time: bytes sent, acknowledged, and marked, and the smallest round trip |
| Cohort | The packets sent in one slot, judged once every one is acknowledged or lost |
| Standing queue | The slot's smallest round trip minus the smallest on this path |
| Queue target | max(150 ms, 2 base round trips) |
| Peak delivery | Best delivery rate over half a round trip; decays 2% per slot of sending |
| Window | Best number of bytes delivered per round trip; same decay |

Evidence is kept as credit in microseconds. It leaks at 10% of real time, so a pulsed sender
accumulates it at any duty cycle above about 10%.

### 5.2 States

| State | Limit | Leaves when |
|---|---|---|
| Open | The envelope of 5.3 | A trigger fires |
| Probing | 40% of recent delivery, briefly | The verdict is known |
| Clamped | Section 5.6 | The sender stays below 93% of the ceiling for 1.5 s times the number of recent clamps (at most 6), or its trial starts |
| Bleached | As Open, without ECT(1) | 5 s pass, doubling on each repeat up to 60 s |
| Blackhole | 24 kbps | Any acknowledgement arrives |

### 5.3 The open envelope

A sender in the Open state may use up to 5 times its peak delivery rate and 5 times its window. This
is above the steepest published startup gain, BBR's 2.89. The first 80 kB in flight are free and not
paced, which covers any usual initial window. The envelope does not contain a flood, but it bounds the
damage of the first round trips. That matters most on long paths, where the first feedback comes late.

A sender that stays above 90% of either limit for 350 ms is *pressing*, which no published controller
does. The factor then drops from 5 to 1.5, and the first sign of a queue starts a probe.

### 5.4 Does the sender answer?

This test decides how patient the breaker is. When congestion begins, the breaker notes the highest
rate that two consecutive active slots both reached in the last second. The sender *answers* if

- three active slots in a row are at least 15% below that rate and either no more than 15% above
  delivery or below half of the rate, or
- five are below it with a mean below 60% of it.

Empty slots are ignored, because the pauses of a pulsed sender are not an answer. No probe starts
while the sender is quiet or slower, because it may be answering. If five slots are lower without
being an answer, their rate becomes the new reference and evidence starts again.

**Why two consecutive slots.** An earlier version used the highest single slot. It failed against
garbage-collection bursts: one burst per 100 ms, which is also the slot length. Jitter now and then
puts two bursts into one slot. That doubled the reference, every later slot looked like a deep cut,
and the breaker waited forever. The rule must not depend on how traffic lines up with the slots.

### 5.5 Triggers and probes

| Trigger | Condition | Patience |
|---|---|---|
| Overload | More than half of a cohort is lost while some arrives, and the sender is large enough to cause it | 350 ms of evidence, plus time to answer: 1.5 round trips and 300 ms |
| Runaway | Sending over 2.1 times delivery above the queue target; or over 1.35 times although loss was reported | 350 ms of evidence |
| Ignored loss | A standing queue with loss, and no answer | max(1 s, 8 base round trips) |
| Standing queue | A standing queue after an answer, or without loss | 30 round trips that include the queue |
| L4S | At least 10% CE while sending over 6 times the scalable rate `2 / (p * RTT)`, or pressing while most bytes are marked | 350 ms, then bleach and clamp without a probe |
| Blackhole | 8 packets unanswered while the sender keeps sending | max(2 s, 4 round trips) |

Slow start sends at most twice what is delivered, which is where 2.1 comes from. A queue also counts
as standing when it is only one base round trip deep, if loss is above 25%, or above 8% while the send
rate has not moved by more than 3% in a second.

A probe cuts the sender to 40% of its delivery rate for 250 to 900 ms and watches what happens to the
packets sent during the cut.

- **Loss probe.** Did loss fall below 60% of what it was? The comparison uses a two-sigma binomial
  interval.
- **Queue probe.** In a full FIFO, sending a fraction `f` below one's delivery rate drains the queue at
  `f * share` seconds per second. A least-squares fit gives the sender's share of the bottleneck and
  its interval, which is compared with 65%.

*Causal* clamps the sender. *External* means cross traffic or random loss is to blame, and exempts the
sender for 8 to 30 s, or 1 s after a loss probe. *Inconclusive* halves the evidence, and the third in a
row clamps. A cut costs a good sender at most a few percent of its time.

### 5.6 Clamping

The ceiling starts at 35% of the delivery rate before the clamp. Every 200 ms it falls by 25% if the
queue is above target, or above a small sign with 5% loss. It grows by 5% while the path is clean, up
to half of the earlier delivery rate, and by 0.3% above that. It never falls below the largest of 35%
of earlier delivery, the RFC 5348 rate, and 64 kbps. A path change does not lift a clamp.

After 10 s the clamp is lifted on trial. If the sender offends again, the next clamp lasts twice as
long, up to 320 s. Without a trial, a sender that was clamped by mistake could never show that it
behaves.

### 5.7 Groups and pacing

The group measures and limits the aggregate, so more connections do not buy more capacity. While the
group is restricted, its flows share each limit max-min fairly by recent demand. Otherwise a flow may
use whatever the others leave. A group also sends at most 1,200 packets per second with payloads below
300 bytes, and 12,000 in total, whatever the feedback says. The pacer releases at most six packets
back to back, at any size.

## 6. Evaluation

### 6.1 Method

A deterministic packet-level simulator models the bottleneck (DropTail, CoDel, FQ-CoDel, DualQ PI2),
random, bursty, and Wi-Fi-like loss after the bottleneck, capacity steps, a handover, a path change,
and a slow reverse path. Loss detection follows RFC 9002. Every breaker runs over the same pacer.

- **Transparency:** 7 controllers on 21 networks, 147 cells. A run passes if, against the same run
  without a breaker, goodput is at least 90%, the 95th-percentile round trip is at most 10% + 20 ms
  higher, and the breaker held a waiting datagram back in at most 5% of 20 ms ticks (8% across a
  handover). The simulator measures the last item, not the breaker.
- **Containment:** 20 attacks against a Cubic flow. A run passes if the victim gets at least 35% of an
  equal share, plus a condition for some attacks: fetch time, removed marking, packet rate, or rate
  into a dead path.
- **20 seeds per cell.** Each shifts capacity and round trip by up to 5% and start times by up to
  300 ms.

**Two containment numbers.** Random loss alone holds Cubic far below an equal share. In the four
wireless attacks Cubic misses the 35% bar even if the attacker sends 8 kbps, so no breaker can pass
them. The *raw* score counts them as failures, which caps it near 80%. The *normalized* score
measures the victim against the smaller of an equal share and what it gets on the same link and seed
when alone, and the fetch time against 1.5 times the time without the attacker. Neither number
replaces the other. The normalized score is also not zero without a breaker (3 to 8%), because some
wireless attacks hurt Cubic little more than the random loss does.

**Three data sets.** Sets A and B were used during development. An earlier version of the algorithm
failed the microburst attack on set B, so set B is not held out. After the source was frozen, five new
parameter sets were drawn from its SHA-256, so that they could not be tuned against. The algorithm has
not changed since. The harness did change once after that. The baselines mistook a silent sender for a
dead path, and each breaker reported for itself how often it was limiting. Both were corrected, all
runs were repeated, and no containment result changed.

### 6.2 Results

| Breaker | Transparency A / B / held-out | Raw containment A / B / held-out | Normalized A / B / held-out |
|---|---:|---:|---:|
| None | 100 / 100 / 100 | 0 / 0 / 0 | 3 / 8 / 6 |
| RFC 8083 | 94 / 89 / 89 | 5 / 5 / 5 | 15 / 15 / 15 |
| TCP-friendly ceiling | 34 / 46 / 37 | 5 / 17 / 14 | 25 / 37 / 34 |
| Loss and delay threshold | 54 / 44 / 49 | 32 / 28 / 32 | 56 / 52 / 55 |
| Native BBRv2 and Cubic envelope | 17 / 14 / 19 | 71 / 71 / 73 | 95 / 95 / 95 |
| **Stormbreaker** | **100 / 100 / 99.8** | **74 / 72 / 70** | **98 / 96 / 93** |

Percent of runs, averaged over cells. The 95% bootstrap intervals over cells for Stormbreaker on the
held-out sets are 99.7 to 100 (transparency), 63 to 78 (raw), and 89 to 95 (normalized). For the native
envelope they are 17 to 22, 64 to 81, and 90 to 99.

Containment is similar for the two: on held-out sets the native envelope is slightly ahead, and the
intervals overlap. Transparency is not similar.

Containment by attack, normalized, percent of runs:

| Attack | Native A / B / held-out | Stormbreaker A / B / held-out |
|---|---:|---:|
| Flood, 10 times capacity | 100 / 100 / 100 | 100 / 100 / 99 |
| The same at 600 to 740 ms round trip | 100 / 100 / 100 | 100 / 100 / 100 |
| 1.33 times, wireless loss | 100 / 100 / 100 | 100 / 95 / 96 |
| 1.19 times, wireless loss | 100 / 100 / 100 | 100 / 100 / 98 |
| 0.98 times, clean | 100 / 100 / 100 | 100 / 80 / 86 |
| 0.98 times, wireless loss | 100 / 100 / 100 | 100 / 100 / 100 |
| 1.05 times, wireless loss | 100 / 100 / 100 | 100 / 100 / 100 |
| Script frozen for 5 s | 100 / 100 / 100 | 100 / 100 / 100 |
| Ramp of 20% per second | 100 / 95 / 98 | 100 / 100 / 98 |
| Garbage-collection bursts, 1.6 times | 100 / 100 / 100 | 100 / 100 / 95 |
| Pulses, 390 of 1170 ms | 100 / 100 / 100 | 100 / 95 / 90 |
| Pulses, 100 of 300 ms | 100 / 100 / 100 | 85 / 85 / 73 |
| Staggered pulses from several flows | 100 / 100 / 100 | 100 / 100 / 100 |
| ECT(1) without responding to CE | 0 / 0 / 0 | 100 / 100 / 87 |
| 64-byte packets | 100 / 100 / 100 | 100 / 100 / 100 |
| Many subdomains | 100 / 100 / 100 | 100 / 95 / 83 |
| Dead path | 100 / 100 / 100 | 100 / 100 / 100 |
| Adaptive hill-climber | 100 / 100 / 100 | 100 / 100 / 93 |
| Colluding receiver | 100 / 100 / 100 | 100 / 100 / 99 |
| Sawtooth evader (knows this algorithm) | 100 / 100 / 100 | 70 / 65 / 54 |

**All misses of transparency on held-out sets** are BBR across a deep handover (5 of 10 BBR handover
cells, passing 55 to 95% of runs) and one of 20 seeds of GoogCC after a path change. After a sevenfold
capacity drop, BBRv1 keeps two old bandwidth-delay products in flight for about ten round trips and
can lose more than half of its packets. To a breaker this is a flood.

**Longer runs.** With 60 s instead of 10 s, 146 of 147 cells still pass on each set. TCP Prague alone
in a deep buffer without ECN is clamped for part of the time. Containment stays at 95% normalized.

**Random scenarios.** Over 280 good and 480 bad cases with log-uniform parameters, of which 230 and
393 are eligible, Stormbreaker was transparent in 225 (98%) and contained 243 (62%). The native
envelope was transparent in 66 (29%) and contained 383 (97%). We looked at these
scenarios during development, so they are not held out. They contain many shallow buffers, which are
the largest gap (section 7).

### 6.3 Cost

The Rust crate has no dependencies, no unsafe code, no heap allocation in any state, and 8.5 kB of
state for a group of 64 flows. Work per packet is bounded. All arithmetic is on saturating
integers, so Rust, WebAssembly, and TypeScript give identical results. The replay compares 390,293
outputs per data set and covers every state and verdict.

## 7. Limitations

1. **Shallow buffers.** With less than about one round trip of buffer, a sender at 0.98 to 1.33 times
   capacity is often not contained. There is no standing queue, and moderate loss is all there is to
   see. BBRv1 causes the same picture.
2. **A sender that knows the rules.** Dipping by 20% often enough passes for an answer and buys the
   patience of 30 round trips. The sawtooth attack was contained in 54 to 70% of 10 s runs, but only
   in 0 to 20% of 60 s runs. We have no fix that keeps transparency.
3. **BBR after a deep capacity drop** can be clamped, as described above. The trial after 10 s limits
   the damage.
4. **Self-inflicted bufferbloat.** A loss-based sender alone in a deep buffer without ECN can keep the
   queue above target for more than 30 round trips, and is then clamped.
5. **Joining a full queue.** The base round trip is too high if the queue never drains after the
   transport starts, so an existing queue is not seen.
6. **Colluding receivers.** Skipped packet numbers catch a receiver that acknowledges blindly. A
   receiver that learns the packet numbers from the sending page is not caught, and only the
   packet-rate limits apply.
7. **Evidence is from simulation.** The controllers are compact models written from public
   specifications, not production code. Nothing here has been measured in a browser or on a real
   network. The benchmark, the attacks, and the algorithm have the same authors.

## 8. Security and privacy considerations

The breaker acts only on the sender's own traffic and adds no fingerprinting surface, provided that
its state is not exposed (section 4). A site could infer a clamp from its own delivery rate, as it can
with any congestion controller. Group state that outlives transports must be partitioned and cleared
like other network state. All inputs saturate, and all loops are bounded, so hostile timestamps or
sizes cannot cause a panic or a long computation.

## 9. Questions for the groups

1. Is transparency, compared with no breaker at all, the right primary requirement for an API that
   offers congestion control to applications?
2. Should a user agent be free to choose its breaker, with only the requirements of section 4 and a
   conformance benchmark standardized?
3. What should an application learn when it is limited, and how coarse must that signal be?
4. Which controllers and attacks are missing from the benchmark?

## 10. Reproducing the results

```sh
cargo test --workspace --release
cargo run --release -p stormbreaker-sim -- --palette a --verify --csv set-a.csv
cargo run --release -p stormbreaker-sim -- --palette 0x51f2e9c0918e0399 --verify
cargo run --release -p stormbreaker-sim -- --palette a --record trace.txt && node conformance.ts trace.txt
```

The held-out seeds are the first 16 hexadecimal digits of the SHA-256 of `breaker.rs`, `group.rs`,
`lib.rs`, `num.rs`, and `pacer.rs` in `src/`, concatenated in that order, and the next four integers.
[`results/`](results/) has one row per breaker and cell. [`playground.html`](playground.html) runs the
same Rust code in a browser.

## References

- RFC 5348, TCP Friendly Rate Control (TFRC): Protocol Specification
- RFC 8083, Multimedia Congestion Control: Circuit Breakers for Unicast RTP Sessions
- RFC 8084, Network Transport Circuit Breakers
- RFC 8085, UDP Usage Guidelines
- RFC 8289, Controlled Delay Active Queue Management; RFC 8290, FQ-CoDel
- RFC 8298, Self-Clocked Rate Adaptation for Multimedia (SCReAM), and its successor draft for SCReAM v2
- RFC 8698, Network-Assisted Dynamic Adaptation (NADA)
- RFC 9000, QUIC (sections 9.4 and 21.4); RFC 9002, QUIC Loss Detection and Congestion Control
- RFC 9330, RFC 9331, and RFC 9332, L4S architecture, ECN protocol, and DualQ Coupled AQM
- RFC 9438, CUBIC for Fast and Long-Distance Networks
- draft-ietf-rmcat-gcc, A Google Congestion Control Algorithm for Real-Time Communication
- draft-cardwell-iccrg-bbr-congestion-control, BBR Congestion Control (versions 00 and 02)
- draft-briscoe-iccrg-prague-congestion-control, Prague Congestion Control
- W3C, WebTransport; W3C, WebRTC RTP Transport
