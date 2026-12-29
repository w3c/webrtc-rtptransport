// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

/**
 * Stormbreaker: normative specification in TypeScript.
 *
 * This file mirrors the Rust crate (`breaker.rs`, `group.rs`, `pacer.rs`, and `num.rs`) one to one:
 * same constants, same state, same order of operations. `conformance.ts` replays traces recorded
 * from the Rust crate and requires identical output. Node.js 22.18 or later runs it directly.
 *
 * All quantities are non-negative integers. Times are microseconds, rates are bits per second.
 * Subtraction saturates at zero. `Infinity` stands for "no bound" (`u64::MAX` in Rust).
 */

// ---------------------------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------------------------

export const WIRE_HEADER_BYTES = 48;
export const AIRTIME_OVERHEAD_BYTES = 64;
export const SMALL_PACKET_BYTES = 300;
export const SMALL_PACKET_PPS = 1_200;
export const MAX_PPS = 12_000;
export const FLOOR_BPS = 64_000;
export const BLACKHOLE_BPS = 24_000;

// Accounting resolution for arrivals and send cohorts.
const SLOT_US = 100_000;
const SLOTS = 24;
const RECORDED_SLOTS = 24;
const COHORTS = 64;
// Period of the evaluation task.
const EVAL_US = 20_000;
// Longest gap between evaluations that is replayed slot by slot.
const MAX_REPLAY_SLOTS = 16;
// The evaluation task stops after this much silence when nothing is limited.
const QUIESCENT_US = 5_000_000;

// Smallest standing queue that counts as congestion.
const QUEUE_MIN_US = 150_000;
// How long a queue may stand while the sender ignores loss: 1 s, or eight base round trips.
const IGNORED_PERSIST_US = 1_000_000;
const IGNORED_PERSIST_RTTS = 8;
// How long it may stand if the sender has answered congestion, or has not lost anything yet. These
// round trips include the queue. Loss-based controllers can need this long to fill a deep buffer.
const PATIENT_PERSIST_RTTS = 30;
// Loss that a sender is expected to notice.
const SOME_LOSS_PPM = 5_000;
// Sending this much more than arrives, although loss was reported, is overload.
const EXCESS_PM = 1_350;
// A queue this deep relative to `minRtt` also counts when the sender loses this much.
const LOSSY_QUEUE_PM = 1_000;
const LOSSY_LOSS_PM = 250;
// The bar for a sender whose rate stays within 3%, or two packets per slot, for a second.
const STEADY_LOSS_PM = 80;
const STEADY_PM = 970;
const STEADY_SLACK_BYTES = 2_496;
const LOSSY_SLOTS = 20;
// Longer paths need more round trips to converge than the evidence window allows.
const LOSSY_MAX_RTT_US = 300_000;
// Data that any window-based sender may keep queued without being suspected.
const MIN_OWN_QUEUE_BYTES = 48_000;
// An answer to congestion is a send-rate cut of 15% that lasts three active slots and ends close to
// the delivery rate, or that halves the rate.
const RESPONSE_PM = 850;
const RESPONSE_DEEP_PM = 500;
// Slots before congestion that give the rate to answer from.
const REF_SLOTS = 10;
const RESPONSE_EXCESS_PM = 1_150;
const RESPONSE_SLOTS = 3;
// A lower rate that is no answer becomes the new reference after this many slots.
const SETTLED_SLOTS = 5;
// Unless their mean is this low, which is an answer however uneven the slots are.
const SETTLED_DEEP_PM = 600;
// Time that an answer needs on top of one and a half round trips: the slots that show it.
const RESPONSE_GRACE_US = 300_000;

// Without a clamp, the ceiling is this multiple of the best recent delivery rate. It is above
// every published startup and probing gain (BBR uses 2.89).
const OPEN_GAIN_PM = 5_000;
// Bytes in flight are bounded by the same multiple of the best delivery per round trip. This much
// is always allowed, and is not paced: it is several times the usual initial window. On a long path
// a flood can therefore not do much harm before the first feedback arrives.
const OPEN_MIN_INFLIGHT = 81_920;
const OPEN_MIN_BPS = 10_000_000;
const OPEN_BURST_BPS = 1_000_000_000;
// Envelope multiple for a sender that keeps pressing against it, which no published controller does.
const PRESSED_GAIN_PM = 1_500;
// Envelope multiple while most `ECT(1)` bytes are marked. A scalable sender cuts by at least 25%
// per round trip at that marking level, so an honest one is soon below this.
const MARKED_GAIN_PM = 600;
const MARKED_MIN_BPS = 10_000_000;
// Delivery is measured over half a round trip, and at least this. Shorter spans mistake a burst for
// a rate, and longer ones lag behind slow start.
const DELIVERY_SPAN_US = 10_000;
// The best delivery rate decays 2% per 100 ms of sending; silence does not decay it.
const PEAK_KEEP_PM = 980;
// Sending above this fraction of the open envelope is pressing against it.
const PRESS_PM = 900;
// First sign of congestion for a sender that presses or runs away: queue above
// `max(25 ms, minRtt / 16)`, or half of its `ECT(1)` bytes marked.
const QUEUE_SIGN_MIN_US = 25_000;
const PRESS_CE_PPM = 500_000;
// Assumed loss when overload is inferred before any loss is reported.
const SUSPECT_LOSS_PM = 750;
// Sending this much faster than delivery while a queue stands is a blind flood. Slow start, the
// steepest legitimate growth, sends at most twice what is delivered.
const RUNAWAY_PM = 2_100;

// A cohort is overloaded above 50% loss while some of its packets still arrive.
const OVERLOAD_LOSS_PM = 500;
// Smallest share of the best recent delivery rate at which the sender can be the cause.
const OVERLOAD_MAJOR_PM = 800;
const OVERLOAD_MIN_LOST_BYTES = 12_500;
const OVERLOAD_TRIP_US = 350_000;
// Evidence decays at 10% of real time, so any duty cycle above 10% accumulates.
const LEAK_PM = 100;

const PROBE_RATE_PM = 400;
const PROBE_MIN_US = 250_000;
const PROBE_MAX_US = 900_000;
const PROBE_MIN_SAMPLES = 12;
const PROBE_MAX_SAMPLES = 256;
const PROBE_TIMEOUT_US = 2_000_000;
// Bottleneck share above which the sender, not cross traffic, owns the queue.
const DOMINANT_PM = 650;
const MAX_INCONCLUSIVE = 3;
const EXEMPT_US = 8_000_000;
// Heavy loss that the sender does not cause is rare, so that verdict is checked again soon.
const EXEMPT_OVERLOAD_US = 1_000_000;
const EXEMPT_MAX_US = 30_000_000;
const EXEMPT_HEADROOM_PM = 1_250;

// A clamp starts at, and never cuts below, this share of proven delivery.
const SHARE_PM = 350;
const CLAMP_STEP_US = 200_000;
const CLAMP_DOWN_PM = 750;
const CLAMP_LOSS_PM = 50;
const CLAMP_LOSS_SLOTS = 10;
// Ceiling growth per step while the path is clean, up to half of proven delivery.
const CLAMP_UP_PM = 1_050;
// Growth above that point. It is slow because a competitor may still be recovering.
const CLAMP_CREEP_PM = 1_003;
// Sending above this fraction of the ceiling means the sender is still pushing against it.
const PEGGED_PM = 930;
const EXIT_HOLD_US = 1_500_000;
const FORGET_US = 30_000_000;
// A clamp is lifted on trial after this time, doubled for every recent clamp. Without a trial, a
// sender that was clamped by mistake could never show that it behaves.
const TRIAL_US = 10_000_000;
const TRIAL_MAX_DOUBLINGS = 5;

const L4S_MIN_ECT1_BYTES = 8_000;
const L4S_MIN_CE_PPM = 100_000;
const L4S_EXCESS = 6;
const L4S_TRIP_US = 350_000;
const BLEACH_US = 5_000_000;
const BLEACH_MAX_US = 60_000_000;

const BLACKHOLE_US = 2_000_000;
const BLACKHOLE_MIN_PACKETS = 8;
// Slots of the last two seconds in which a sender must have sent. One that backs off on its own,
// as every loss recovery does, needs no limit.
const BLACKHOLE_ACTIVE_SLOTS = 10;
// Pacer burst added to the in-flight ceiling while clamped.
const CLAMP_BURST_BYTES = 16_384;

const MSS_BITS = 1_248 * 8;

// ---------------------------------------------------------------------------------------------
// Integer arithmetic
// ---------------------------------------------------------------------------------------------

/** `floor(a * b / d)`; `Infinity` when an operand is unbounded or `d` is zero. */
function mulDiv(a: number, b: number, d: number): number {
  if (d === 0 || a === Infinity || b === Infinity) return Infinity;
  const product = a * b;
  // A quotient of two integers below 2^53 rounds down correctly in binary64.
  if (product <= Number.MAX_SAFE_INTEGER) return Math.floor(product / d);
  return Number((BigInt(a) * BigInt(b)) / BigInt(d));
}

const div = (a: number, d: number): number => (d === 0 ? 0 : Math.floor(a / d));
const sub = (a: number, b: number): number => Math.max(a - b, 0);
const scale = (v: number, perMille: number): number => mulDiv(v, perMille, 1_000);
const rateBps = (bytes: number, us: number): number => (us === 0 ? 0 : mulDiv(bytes, 8_000_000, us));
const clamp = (v: number, lo: number, hi: number): number => Math.min(Math.max(v, lo), hi);

/** `floor(sqrt(v))`. */
function isqrt(v: number): number {
  let r = Math.floor(Math.sqrt(v));
  while (r * r > v) r -= 1;
  while ((r + 1) * (r + 1) <= v) r += 1;
  return r;
}

/** RFC 5348 throughput for a 1248-byte wire packet. `lossPpm` is parts per million. */
export function tfrcBps(srttUs: number, lossPpm: number): number {
  const p = Math.min(lossPpm, 1_000_000);
  if (p === 0) return Infinity;
  const r = Math.max(srttUs, 5_000);
  const rto = Math.max(r * 4, 200_000);
  const term1 = mulDiv(r, isqrt(div(p * 2_000_000, 3)), 1_000_000);
  const timeout = Math.min(isqrt(div(p * 3_000_000, 8)) * 3, 1_000_000);
  const backoff = mulDiv(p, p, 1_000_000) * 32 + 1_000_000;
  const term2 = mulDiv(mulDiv(mulDiv(rto, timeout, 1_000_000), p, 1_000_000), backoff, 1_000_000);
  return mulDiv(MSS_BITS, 1_000_000, Math.max(term1 + term2, 1));
}

/** Scalable (L4S) sender throughput, `2 / (p * RTT)` packets per second. */
export function pragueBps(srttUs: number, cePpm: number): number {
  if (cePpm === 0) return Infinity;
  const packetsX1e6 = mulDiv(2_000_000, 1_000_000, Math.min(cePpm, 1_000_000));
  return mulDiv(MSS_BITS, packetsX1e6, Math.max(srttUs, 5_000));
}

// ---------------------------------------------------------------------------------------------
// Stormbreaker
// ---------------------------------------------------------------------------------------------

export type State = "Open" | "Probing" | "Clamped" | "Bleached" | "Blackhole";
export type Verdict = "Causal" | "External" | "Inconclusive";

export interface Limits {
  rateBps: number;
  /** `null` when unlimited. */
  maxInflightBytes: number | null;
  smallPacketPps: number;
  maxPps: number;
  bleachEct1: boolean;
}

export interface AckedPacket {
  sentAtUs: number;
  wireBytes: number;
  ect1: boolean;
  ce: boolean;
}

export interface ScheduledTask {
  atUs: number;
  id: number;
}

interface Slot {
  index: number;
  sentBytes: number;
  ackedBytes: number;
  ect1Bytes: number;
  ceBytes: number;
  rttMinUs: number;
  /** The window was full when the slot ended. */
  blocked: boolean;
}

interface Cohort {
  index: number;
  sent: number;
  sentBytes: number;
  acked: number;
  lost: number;
  lostBytes: number;
  judged: boolean;
}

interface Clamp {
  ceilingBps: number;
  provenBps: number;
  nextStepUs: number;
  /** Last time the sender pushed against the ceiling. */
  peggedUs: number;
  /** The clamp is lifted on trial at this time. */
  trialUs: number;
}

const emptySlot = (index: number): Slot => ({
  index,
  sentBytes: 0,
  ackedBytes: 0,
  ect1Bytes: 0,
  ceBytes: 0,
  rttMinUs: Infinity,
  blocked: false,
});

const emptyCohort = (index: number, judged: boolean): Cohort => ({
  index,
  sent: 0,
  sentBytes: 0,
  acked: 0,
  lost: 0,
  lostBytes: 0,
  judged,
});

const slotOf = (us: number): number => div(us, SLOT_US);

/** Most of the acknowledged `ECT(1)` bytes carry a congestion mark. */
const isMarked = (s: Slot): boolean =>
  s.ect1Bytes >= L4S_MIN_ECT1_BYTES && mulDiv(s.ceBytes, 1_000_000, s.ect1Bytes) > PRESS_CE_PPM;

/** A diagnostic rate cut. Samples are keyed by send time, so queueing does not blur them. */
class Probe {
  readonly trigger: "Queue" | "Overload";
  readonly capBps: number;
  readonly baseBps: number;
  readonly spanUs: number;
  readonly armedUs: number;
  /** Keep the cut until the verdict, because the sender is probably flooding. */
  readonly hold: boolean;
  startUs: number | null = null;
  released = false;
  sent = 0;
  sentBytes = 0;
  acked = 0;
  lost = 0;
  lateAcked = 0;
  lateLost = 0;
  n = 0;
  sumX = 0;
  sumY = 0;
  sumXX = 0;
  sumXY = 0;
  sumYY = 0;
  lastQueueUs = 0;

  constructor(
    trigger: "Queue" | "Overload",
    baseBps: number,
    minRttUs: number,
    nowUs: number,
    hold: boolean,
  ) {
    this.trigger = trigger;
    this.capBps = Math.max(scale(baseBps, PROBE_RATE_PM), FLOOR_BPS);
    this.baseBps = baseBps;
    this.spanUs = clamp(scale(Math.min(minRttUs, PROBE_MAX_US), 1_500), PROBE_MIN_US, PROBE_MAX_US);
    this.armedUs = nowUs;
    this.hold = hold;
  }

  contains(atUs: number): boolean {
    return this.startUs !== null && atUs >= this.startUs && atUs < this.startUs + this.spanUs;
  }

  isLate(atUs: number): boolean {
    return this.startUs !== null && atUs >= this.startUs + div(this.spanUs, 2);
  }

  onSend(nowUs: number, wireBytes: number): void {
    this.startUs ??= nowUs;
    if (this.contains(nowUs)) {
      this.sent += 1;
      this.sentBytes += wireBytes;
    }
  }

  onLoss(sentAtUs: number): void {
    if (!this.contains(sentAtUs)) return;
    this.lost += 1;
    if (this.isLate(sentAtUs)) this.lateLost += 1;
  }

  onAck(sentAtUs: number, queueUs: number): void {
    if (!this.contains(sentAtUs)) return;
    this.acked += 1;
    if (this.isLate(sentAtUs)) this.lateAcked += 1;
    this.lastQueueUs = queueUs;
    if (this.n >= PROBE_MAX_SAMPLES) return;
    const x = div(sub(sentAtUs, this.startUs ?? 0), 1_000);
    const y = Math.min(div(queueUs, 1_000), 5_000);
    this.n += 1;
    this.sumX += x;
    this.sumY += y;
    this.sumXX += x * x;
    this.sumXY += x * y;
    this.sumYY += y * y;
  }

  verdict(baseLossPm: number, queueTargetUs: number): Verdict {
    return this.trigger === "Queue" ? this.queueVerdict(queueTargetUs) : this.lossVerdict(baseLossPm);
  }

  /** Did cutting our rate remove the loss? Two-sigma binomial interval against 60% of before. */
  private lossVerdict(baseLossPm: number): Verdict {
    const late = this.lateAcked + this.lateLost;
    const [lost, n] =
      late >= PROBE_MIN_SAMPLES ? [this.lateLost, late] : [this.lost, this.acked + this.lost];
    if (n < PROBE_MIN_SAMPLES) return "Inconclusive";
    const p = mulDiv(lost, 1_000, n);
    const margin = isqrt(div(p * sub(1_000, p), n)) * 2;
    const bar = scale(baseLossPm, 600);
    if (p + margin < bar) return "Causal";
    if (p > bar + margin) return "External";
    return "Inconclusive";
  }

  /**
   * How fast did the queue drain? In a saturated FIFO, sending a fraction `f` below our delivery
   * rate drains the queue at `f * share` seconds per second. A least-squares slope gives our
   * share of the bottleneck and its two-sigma interval.
   */
  private queueVerdict(queueTargetUs: number): Verdict {
    const n = this.n;
    if (n < PROBE_MIN_SAMPLES) return "Inconclusive";
    if (this.lastQueueUs < div(queueTargetUs, 4)) return "Causal";
    const sentBps = rateBps(this.sentBytes, this.spanUs);
    const cutPm = sub(1_000, mulDiv(sentBps, 1_000, Math.max(this.baseBps, 1)));
    if (cutPm < 200) return "Inconclusive";
    const sxx = sub(n * this.sumXX, this.sumX * this.sumX);
    const syy = sub(n * this.sumYY, this.sumY * this.sumY);
    const sxy = sub(this.sumX * this.sumY, n * this.sumXY);
    const slopePm = Math.min(mulDiv(sxy, 1_000, Math.max(sxx, 1)), 2_000);
    const explained = mulDiv(slopePm, sxy, 1_000);
    const residual = div(sub(syy, explained), Math.max(sub(n, 2), 1));
    const margin = isqrt(mulDiv(residual, 1_000_000, Math.max(sxx, 1))) * 2;
    const share = mulDiv(slopePm, 1_000, cutPm);
    const spread = mulDiv(margin, 1_000, cutPm);
    if (sub(share, spread) > DOMINANT_PM) return "Causal";
    if (share + spread < DOMINANT_PM) return "External";
    return "Inconclusive";
  }
}

/** Sans-I/O circuit breaker for one congestion domain. */
export class Stormbreaker {
  private slots: Slot[] = Array.from({ length: SLOTS }, () => emptySlot(Infinity));
  private cohorts: Cohort[] = Array.from({ length: COHORTS }, () => emptyCohort(Infinity, true));
  private openSlot = 0;
  private minRtt: number | null = null;
  private srttUs = 0;
  private peakBps = 0;
  /** Best delivery per smoothed round trip, with the same decay as `peakBps`. */
  private windowBytes = 0;
  /** Bytes sent and neither acknowledged nor lost. */
  private inflightBytes = 0;
  /** Bytes acknowledged after the acknowledgement at `freshSinceUs`. */
  private freshAcked = 0;
  private freshSinceUs: number | null = null;

  private queueCreditUs = 0;
  /** Part of `queueCreditUs` in which the sender also ignored loss. */
  private ignoredCreditUs = 0;
  /** The last measured slot had a queue that counts as congestion. */
  private queueStands = false;
  private overloadCreditUs = 0;
  /** Start of the current overload evidence, or `null` when no grace period applies. */
  private overloadSinceUs: number | null = null;
  private overloadLossPm = 0;
  private pressCreditUs = 0;

  /** Highest slot rate since congestion began or was last answered. */
  private refBps = 0;
  /** Rate of the last slot in which anything was sent. */
  private lastActiveBps = 0;
  /** Consecutive active slots well below `refBps`. */
  private cutSlots = 0;
  /** Consecutive active slots below `refBps` for any reason. */
  private slowSlots = 0;
  private slowBytes = 0;
  /** The sender has cut its rate since the current congestion began. */
  private answered = false;
  /** Longest smoothed round trip since the current congestion began. */
  private slowRttUs = 0;

  private probe: Probe | null = null;
  private verdict: Verdict | null = null;
  private inconclusive = 0;
  private exemptUntilUs = 0;
  private exemptBps = 0;
  private exemptLenUs = EXEMPT_US;

  private clamp: Clamp | null = null;
  private clampCount = 0;
  private clampEndedUs = 0;

  private l4sCreditUs = 0;
  private bleachUntilUs: number | null = null;
  private bleachLenUs = BLEACH_US;

  private unackedSinceUs: number | null = null;
  private unackedPackets = 0;
  private lastSendUs = 0;
  private blackhole = false;

  private taskAtUs: number | null = null;
  private taskId = 0;
  private taskPending = false;

  // --- Inputs ---

  onSend(nowUs: number, wireBytes: number): void {
    const index = slotOf(nowUs);
    if (this.taskAtUs === null) {
      this.decay(sub(index, this.openSlot) * SLOT_US);
      this.openSlot = index;
      this.schedule(nowUs);
    }
    this.slotMut(index).sentBytes += wireBytes;
    const c = this.cohortMut(index);
    c.sent += 1;
    c.sentBytes += wireBytes;
    this.inflightBytes += wireBytes;
    this.probe?.onSend(nowUs, wireBytes);
    const resumed = sub(nowUs, this.lastSendUs) > BLACKHOLE_US;
    if (this.unackedSinceUs === null || (resumed && !this.blackhole)) {
      this.unackedSinceUs = nowUs;
      this.unackedPackets = 0;
    }
    this.unackedPackets += 1;
    this.lastSendUs = nowUs;
  }

  onAck(nowUs: number, pkt: AckedPacket): void {
    const rtt = Math.max(sub(nowUs, pkt.sentAtUs), 1);
    const minRtt = Math.min(this.minRtt ?? rtt, rtt);
    this.minRtt = minRtt;
    this.srttUs = this.srttUs === 0 ? rtt : div(this.srttUs * 7 + rtt, 8);
    this.unackedSinceUs = null;
    this.unackedPackets = 0;
    this.blackhole = false;
    this.measureDelivery(nowUs, pkt.wireBytes);
    this.inflightBytes = sub(this.inflightBytes, pkt.wireBytes);

    const s = this.slotMut(slotOf(nowUs));
    s.ackedBytes += pkt.wireBytes;
    s.rttMinUs = Math.min(s.rttMinUs, rtt);
    if (pkt.ect1) {
      s.ect1Bytes += pkt.wireBytes;
      if (pkt.ce) s.ceBytes += pkt.wireBytes;
    }
    const c = this.cohortAt(pkt.sentAtUs);
    if (c) c.acked += 1;
    this.probe?.onAck(pkt.sentAtUs, sub(rtt, minRtt));
  }

  onLoss(sentAtUs: number, wireBytes: number): void {
    this.inflightBytes = sub(this.inflightBytes, wireBytes);
    const c = this.cohortAt(sentAtUs);
    if (c) {
      c.lost += 1;
      c.lostBytes += wireBytes;
    }
    this.probe?.onLoss(sentAtUs);
  }

  onPathChange(nowUs: number): void {
    this.minRtt = null;
    this.srttUs = 0;
    this.peakBps = 0;
    this.windowBytes = 0;
    this.inflightBytes = 0;
    this.freshAcked = 0;
    this.freshSinceUs = null;
    this.clearEvidence();
    this.queueStands = false;
    this.l4sCreditUs = 0;
    this.pressCreditUs = 0;
    this.probe = null;
    this.exemptUntilUs = 0;
    this.unackedSinceUs = null;
    this.unackedPackets = 0;
    this.blackhole = false;
    this.slots = Array.from({ length: SLOTS }, () => emptySlot(Infinity));
    this.cohorts = Array.from({ length: COHORTS }, () => emptyCohort(Infinity, true));
    this.openSlot = slotOf(nowUs);
  }

  onForgedAck(nowUs: number): void {
    this.probe = null;
    this.enterClamp(nowUs, 0);
  }

  // --- Timers ---

  pollTask(): ScheduledTask | null {
    if (!this.taskPending) return null;
    this.taskPending = false;
    return this.taskAtUs === null ? null : { atUs: this.taskAtUs, id: this.taskId };
  }

  runTask(nowUs: number, task: ScheduledTask): void {
    if (this.taskAtUs === null || task.id !== this.taskId || nowUs < task.atUs) return;
    this.evaluate(nowUs);
    const quiescent =
      sub(nowUs, this.lastSendUs) > QUIESCENT_US &&
      this.clamp === null &&
      this.probe === null &&
      this.bleachUntilUs === null;
    if (quiescent) this.taskAtUs = null;
    else this.schedule(nowUs);
  }

  // --- Outputs ---

  state(): State {
    if (this.blackhole) return "Blackhole";
    if (this.clamp) return "Clamped";
    if (this.probe) return "Probing";
    if (this.bleachUntilUs !== null) return "Bleached";
    return "Open";
  }

  lastVerdict(): Verdict | null {
    return this.verdict;
  }

  minRttUs(): number | null {
    return this.minRtt;
  }

  limits(): Limits {
    let rate: number;
    let maxInflightBytes: number | null = null;
    if (this.blackhole) {
      // Probes must get out even while older packets are still unaccounted for.
      rate = BLACKHOLE_BPS;
    } else if (this.clamp) {
      rate = this.clamp.ceilingBps;
      maxInflightBytes = mulDiv(rate, this.srttUs, 4_000_000) + CLAMP_BURST_BYTES;
    } else if (this.probe && !this.probe.released) {
      rate = this.probe.capBps;
      maxInflightBytes = this.envelopeInflight();
    } else {
      const unpaced = this.inflightBytes < OPEN_MIN_INFLIGHT && !this.isMarkedNow();
      rate = unpaced ? OPEN_BURST_BPS : this.envelopeBps();
      maxInflightBytes = this.envelopeInflight();
    }
    return {
      rateBps: rate,
      maxInflightBytes,
      smallPacketPps: SMALL_PACKET_PPS,
      maxPps: MAX_PPS,
      bleachEct1: this.bleachUntilUs !== null,
    };
  }

  /** Whether the rate ceiling is holding the sender back, in any state. */
  isLimiting(): boolean {
    if (this.isRestricted()) return true;
    const last = this.slot(sub(this.openSlot, 1));
    return last !== null && this.presses(last);
  }

  /** Whether a clamp, a diagnostic cut, or a blackhole limits the sender. */
  isRestricted(): boolean {
    return this.blackhole || this.clamp !== null || (this.probe !== null && !this.probe.released);
  }

  // --- Accounting ---

  private schedule(nowUs: number): void {
    this.taskId += 1;
    this.taskAtUs = nowUs + EVAL_US;
    this.taskPending = true;
  }

  private slotMut(index: number): Slot {
    const i = index % SLOTS;
    let s = this.slots[i]!;
    if (s.index !== index) s = this.slots[i] = emptySlot(index);
    return s;
  }

  private slot(index: number): Slot | null {
    const s = this.slots[index % SLOTS]!;
    return s.index === index ? s : null;
  }

  private cohortMut(index: number): Cohort {
    const i = index % COHORTS;
    let c = this.cohorts[i]!;
    if (c.index !== index) c = this.cohorts[i] = emptyCohort(index, false);
    return c;
  }

  private cohortAt(sentAtUs: number): Cohort | null {
    const index = slotOf(sentAtUs);
    const c = this.cohorts[index % COHORTS]!;
    return c.index === index ? c : null;
  }

  /** Sums `f` over the `count` slots that end before slot `end`. */
  private sumSlots(end: number, count: number, f: (s: Slot) => number): number {
    let total = 0;
    for (let back = 1; back <= count && back <= end; back++) {
      const s = this.slot(end - back);
      if (s) total += f(s);
    }
    return total;
  }

  private sendRate(end: number): number {
    return rateBps(this.sumSlots(end, 5, (s) => s.sentBytes), SLOT_US * 5);
  }

  /** Best 300 ms delivery rate in the 2 s before slot `end`. */
  private peakDelivery(end: number): number {
    let best = 0;
    for (let back = 0; back < 18; back++) {
      best = Math.max(best, this.sumSlots(sub(end, back), 3, (s) => s.ackedBytes));
    }
    return rateBps(best, SLOT_US * 3);
  }

  private queueTarget(): number {
    return Math.max((this.minRtt ?? 0) * 2, QUEUE_MIN_US);
  }

  private queueSign(): number {
    return Math.max(div(this.minRtt ?? 0, 16), QUEUE_SIGN_MIN_US);
  }

  /** Whether the queue has stood for longer than a working controller needs. */
  private queuePersists(): boolean {
    const ignored = Math.max((this.minRtt ?? 0) * IGNORED_PERSIST_RTTS, IGNORED_PERSIST_US);
    const patient = Math.max(this.slowRttUs * PATIENT_PERSIST_RTTS, IGNORED_PERSIST_US);
    return this.ignoredCreditUs >= ignored || this.queueCreditUs >= patient;
  }

  private standingQueue(slot: Slot): number {
    return this.minRtt === null ? 0 : sub(slot.rttMinUs, this.minRtt);
  }

  /** Loss over the judged cohorts sent in the last `slots` slots. Outages do not count. */
  private recentLossPpm(slots: number): number {
    let acked = 0;
    let lost = 0;
    for (const h of this.cohorts) {
      if (h.judged && h.acked > 0 && sub(this.openSlot, h.index) <= slots) {
        acked += h.acked;
        lost += h.lost;
      }
    }
    return mulDiv(lost, 1_000_000, Math.max(acked + lost, 1));
  }

  private presses(slot: Slot): boolean {
    return (
      rateBps(slot.sentBytes, SLOT_US) > scale(this.envelopeBps(), PRESS_PM) || this.windowIsFull()
    );
  }

  private openGain(): number {
    return this.pressCreditUs >= OVERLOAD_TRIP_US ? PRESSED_GAIN_PM : OPEN_GAIN_PM;
  }

  private windowIsFull(): boolean {
    return this.inflightBytes > scale(this.envelopeInflight(), PRESS_PM);
  }

  private envelopeInflight(): number {
    return Math.max(scale(this.windowBytes, this.openGain()), OPEN_MIN_INFLIGHT);
  }

  private isMarkedNow(): boolean {
    return [0, 1].every((back) => {
      const s = this.slot(sub(this.openSlot, back));
      return s !== null && isMarked(s);
    });
  }

  /** Rate ceiling of the open state for a sender with a full window. */
  private envelopeBps(): number {
    if (this.isMarkedNow()) return Math.max(scale(this.peakBps, MARKED_GAIN_PM), MARKED_MIN_BPS);
    const floor = Math.max(rateBps(OPEN_MIN_INFLIGHT, Math.max(this.srttUs, 1)), OPEN_MIN_BPS);
    return Math.max(scale(this.peakBps, this.openGain()), floor);
  }

  private clearEvidence(): void {
    this.queueCreditUs = 0;
    this.ignoredCreditUs = 0;
    this.overloadCreditUs = 0;
  }

  private decay(elapsedUs: number): void {
    const leak = scale(elapsedUs, LEAK_PM);
    this.queueCreditUs = sub(this.queueCreditUs, leak);
    this.ignoredCreditUs = sub(this.ignoredCreditUs, leak);
    this.overloadCreditUs = sub(this.overloadCreditUs, leak);
    this.l4sCreditUs = sub(this.l4sCreditUs, leak);
    this.pressCreditUs = sub(this.pressCreditUs, leak);
  }

  // --- Evaluation, every 20 ms ---

  private evaluate(nowUs: number): void {
    const current = slotOf(nowUs);
    const gap = sub(current, this.openSlot);
    if (gap > MAX_REPLAY_SLOTS) {
      this.decay(gap * SLOT_US);
      this.openSlot = current;
    }
    while (this.openSlot < current) {
      const index = this.openSlot;
      this.openSlot += 1;
      if (this.windowIsFull()) this.slotMut(index).blocked = true;
      this.decay(SLOT_US);
      const slot = this.slot(index);
      if (slot) {
        if (slot.sentBytes > 0) {
          this.peakBps = scale(this.peakBps, PEAK_KEEP_PM);
          this.windowBytes = scale(this.windowBytes, PEAK_KEEP_PM);
        }
        this.judgeResponse(slot);
        this.judgePress(slot);
        this.judgeQueue(slot, nowUs);
        this.judgeL4s(slot, nowUs);
      }
    }
    this.raiseWindow(current);
    this.judgeCohorts(current, nowUs);
    this.checkBlackhole(nowUs);
    this.stepProbe(nowUs);
    this.maybeTrip(nowUs);
    this.stepClamp(nowUs);
    this.stepBleach(nowUs);
  }

  /** Delivery rate over half a round trip, measured from acknowledgement to acknowledgement. */
  private measureDelivery(nowUs: number, wireBytes: number): void {
    if (this.freshSinceUs === null) {
      this.freshSinceUs = nowUs;
      this.freshAcked = 0;
      return;
    }
    this.freshAcked += wireBytes;
    const span = sub(nowUs, this.freshSinceUs);
    if (span >= Math.max(div(this.srttUs, 2), DELIVERY_SPAN_US)) {
      this.peakBps = Math.max(this.peakBps, rateBps(this.freshAcked, span));
      this.freshSinceUs = null;
    }
  }

  private raiseWindow(current: number): void {
    // The slots that a round trip touches, as far as they are recorded.
    const count = Math.min(div(this.srttUs, SLOT_US) + 2, RECORDED_SLOTS);
    const acked = this.sumSlots(current + 1, count, (s) => s.ackedBytes);
    this.windowBytes = Math.max(this.windowBytes, acked);
  }

  /**
   * Highest rate that two consecutive active slots both reached, in the second before slot `end`.
   * A single slot proves nothing: when a sender bursts once per slot length, timing jitter now and
   * then puts two bursts into one slot, and every later slot would look like a cut.
   */
  private sustainedPeak(end: number): number {
    let best = 0;
    let last = 0;
    for (let back = REF_SLOTS; back >= 1; back--) {
      const sent = back <= end ? (this.slot(end - back)?.sentBytes ?? 0) : 0;
      if (sent > 0) {
        best = Math.max(best, Math.min(sent, last));
        last = sent;
      }
    }
    return rateBps(best, SLOT_US);
  }

  /** Whether the send rate has not moved for a second. */
  private isSteady(end: number): boolean {
    let low = Infinity;
    let high = 0;
    for (let back = 1; back <= REF_SLOTS; back++) {
      const sent = back <= end ? (this.slot(end - back)?.sentBytes ?? 0) : 0;
      low = Math.min(low, sent);
      high = Math.max(high, sent);
    }
    return low + STEADY_SLACK_BYTES >= scale(high, STEADY_PM);
  }

  /** Whether the sender still sends at about its highest rate since congestion began. */
  private offends(): boolean {
    const sent = this.sumSlots(this.openSlot, 1, (s) => s.sentBytes);
    return rateBps(sent, SLOT_US) >= scale(this.refBps, RESPONSE_PM);
  }

  /**
   * Looks for a lasting rate cut since congestion began. Empty slots say nothing, because the
   * pauses of a pulsed sender are not an answer.
   */
  private judgeResponse(slot: Slot): void {
    if (this.queueCreditUs === 0 && this.overloadCreditUs === 0) {
      // The rate just before congestion is the one to answer from.
      this.refBps = this.sustainedPeak(slot.index);
      this.resetCut();
      this.answered = false;
      this.slowRttUs = 0;
    }
    this.slowRttUs = Math.max(this.slowRttUs, this.srttUs);
    if (slot.sentBytes === 0) return;
    const rate = rateBps(slot.sentBytes, SLOT_US);
    this.refBps = Math.max(this.refBps, Math.min(rate, this.lastActiveBps));
    this.lastActiveBps = rate;
    if (rate >= scale(this.refBps, RESPONSE_PM)) {
      this.resetCut();
      return;
    }
    const sent = this.sumSlots(slot.index + 1, 3, (s) => s.sentBytes);
    const acked = this.sumSlots(slot.index + 1, 3, (s) => s.ackedBytes);
    const deep = rate < scale(this.refBps, RESPONSE_DEEP_PM);
    this.cutSlots = deep || sent <= scale(acked, RESPONSE_EXCESS_PM) ? this.cutSlots + 1 : 0;
    this.slowSlots += 1;
    this.slowBytes += slot.sentBytes;
    const settled = this.slowSlots >= SETTLED_SLOTS;
    const mean = rateBps(this.slowBytes, this.slowSlots * SLOT_US);
    if (
      this.cutSlots >= RESPONSE_SLOTS ||
      (settled && mean < scale(this.refBps, SETTLED_DEEP_PM))
    ) {
      this.answered = true;
      this.refBps = rate;
      this.resetCut();
      this.queueCreditUs = Math.min(this.queueCreditUs, SLOT_US);
      this.ignoredCreditUs = 0;
      this.overloadCreditUs = 0;
      this.l4sCreditUs = 0;
    } else if (settled) {
      // Slower than before, but still sending more than arrives: this is its rate now.
      // Evidence starts again.
      this.refBps = rate;
      this.slowSlots = 0;
      this.slowBytes = 0;
      this.ignoredCreditUs = 0;
      this.overloadCreditUs = 0;
    }
  }

  private resetCut(): void {
    this.cutSlots = 0;
    this.slowSlots = 0;
    this.slowBytes = 0;
  }

  private judgePress(slot: Slot): void {
    if (this.presses(slot)) this.pressCreditUs += SLOT_US;
    const queued = slot.rttMinUs !== Infinity && this.standingQueue(slot) > this.queueSign();
    if (this.pressCreditUs >= OVERLOAD_TRIP_US && (queued || isMarked(slot))) {
      this.pressCreditUs = 0;
      this.overloadCreditUs = Math.max(this.overloadCreditUs, OVERLOAD_TRIP_US);
      this.overloadSinceUs = null;
      this.overloadLossPm = SUSPECT_LOSS_PM;
    }
  }

  private judgeQueue(slot: Slot, nowUs: number): void {
    if (slot.rttMinUs === Infinity) return;
    const end = slot.index + 1;
    const sent = this.sumSlots(end, 3, (s) => s.sentBytes);
    const acked = this.sumSlots(end, 3, (s) => s.ackedBytes);
    const queue = this.standingQueue(slot);
    const target = this.queueTarget();
    if (
      queue > target &&
      sent > scale(acked, RUNAWAY_PM) &&
      slot.sentBytes >= OVERLOAD_MIN_LOST_BYTES
    ) {
      this.addOverload(nowUs, SLOT_US, SUSPECT_LOSS_PM);
      if (!this.answered) this.overloadSinceUs = null;
    }
    const minRtt = this.minRtt ?? 0;
    const lossBar = this.isSteady(end) ? STEADY_LOSS_PM : LOSSY_LOSS_PM;
    const lossy =
      queue > Math.max(scale(minRtt, LOSSY_QUEUE_PM), this.queueSign()) &&
      minRtt <= LOSSY_MAX_RTT_US &&
      this.recentLossPpm(LOSSY_SLOTS) >= lossBar * 1_000;
    const ownBytes = mulDiv(queue, this.peakBps, 8_000_000);
    const bloated = queue > target && ownBytes > MIN_OWN_QUEUE_BYTES;
    this.queueStands = bloated || lossy;
    if (!this.queueStands) {
      this.queueCreditUs = div(this.queueCreditUs, 2);
      this.ignoredCreditUs = div(this.ignoredCreditUs, 2);
      return;
    }
    this.queueCreditUs += SLOT_US;
    if (this.answered || this.recentLossPpm(LOSSY_SLOTS) < SOME_LOSS_PPM) return;
    if (
      sent > scale(acked, EXCESS_PM) &&
      queue > target &&
      rateBps(slot.sentBytes, SLOT_US) >= scale(this.refBps, RESPONSE_PM)
    ) {
      this.addOverload(nowUs, SLOT_US, sub(1_000, mulDiv(acked, 1_000, Math.max(sent, 1))));
      this.overloadSinceUs = null;
    }
    this.ignoredCreditUs += SLOT_US;
  }

  private judgeL4s(slot: Slot, nowUs: number): void {
    const end = slot.index + 1;
    const ect1 = this.sumSlots(end, 5, (s) => s.ect1Bytes);
    if (ect1 < L4S_MIN_ECT1_BYTES) return;
    const cePpm = mulDiv(this.sumSlots(end, 5, (s) => s.ceBytes), 1_000_000, ect1);
    const fair = pragueBps(this.srttUs, cePpm);
    const excessive = cePpm >= L4S_MIN_CE_PPM && this.sendRate(end) > fair * L4S_EXCESS;
    if (!excessive && !(isMarked(slot) && this.presses(slot))) return;
    this.l4sCreditUs += SLOT_US;
    if (this.l4sCreditUs >= L4S_TRIP_US && this.offends()) {
      this.l4sCreditUs = 0;
      this.probe = null;
      this.enterClamp(nowUs, this.peakDelivery(end));
      this.bleachUntilUs = nowUs + this.bleachLenUs;
      this.bleachLenUs = Math.min(this.bleachLenUs * 2, BLEACH_MAX_US);
    }
  }

  private judgeCohorts(current: number, nowUs: number): void {
    // A sender well below the capacity it has seen cannot cause this much loss by itself.
    const major = this.clamp ? 0 : scale(this.peakBps, OVERLOAD_MAJOR_PM);
    let credit = 0;
    let worst = 0;
    for (const c of this.cohorts) {
      const resolved = c.acked + c.lost;
      if (c.judged || c.index >= current || resolved < c.sent) continue;
      c.judged = true;
      const lossPm = mulDiv(c.lost, 1_000, Math.max(resolved, 1));
      if (
        c.acked > 0 &&
        lossPm > OVERLOAD_LOSS_PM &&
        c.lostBytes >= OVERLOAD_MIN_LOST_BYTES &&
        rateBps(c.sentBytes, SLOT_US) >= major
      ) {
        credit += SLOT_US;
        worst = Math.max(worst, lossPm);
      }
    }
    if (credit > 0) this.addOverload(nowUs, credit, worst);
  }

  private addOverload(nowUs: number, creditUs: number, lossPm: number): void {
    if (this.overloadCreditUs === 0) this.overloadSinceUs = nowUs;
    this.overloadCreditUs += creditUs;
    this.overloadLossPm = lossPm;
  }

  private checkBlackhole(nowUs: number): void {
    if (this.unackedSinceUs === null) return;
    const timeout = Math.max(this.srttUs * 4, BLACKHOLE_US);
    if (
      !this.blackhole &&
      this.unackedPackets >= BLACKHOLE_MIN_PACKETS &&
      sub(nowUs, this.unackedSinceUs) > timeout &&
      this.activeSlots() >= BLACKHOLE_ACTIVE_SLOTS
    ) {
      this.blackhole = true;
      this.probe = null;
    }
  }

  private activeSlots(): number {
    return this.sumSlots(this.openSlot + 1, 20, (s) => (s.sentBytes > 0 || s.blocked ? 1 : 0));
  }

  private maybeTrip(nowUs: number): void {
    if (this.probe || this.blackhole) return;
    if (!this.clamp && !this.offends()) return;
    const grace = this.answered
      ? this.slowRttUs * PATIENT_PERSIST_RTTS
      : scale(this.srttUs, 1_500) + RESPONSE_GRACE_US;
    let trigger: "Queue" | "Overload";
    if (
      this.overloadCreditUs >= OVERLOAD_TRIP_US &&
      (this.overloadSinceUs === null || sub(nowUs, this.overloadSinceUs) >= grace)
    ) {
      trigger = "Overload";
    } else if (this.queueStands && this.queuePersists()) {
      trigger = "Queue";
    } else {
      return;
    }
    const end = slotOf(nowUs);
    const baseBps = this.peakDelivery(end);
    if (this.clamp) {
      if (trigger === "Overload") this.enterClamp(nowUs, baseBps);
      this.queueCreditUs = 0;
      this.ignoredCreditUs = 0;
      return;
    }
    if (nowUs < this.exemptUntilUs && this.sendRate(end) <= this.exemptBps) return;
    const hold =
      trigger === "Overload" || this.recentLossPpm(LOSSY_SLOTS) >= LOSSY_LOSS_PM * 1_000;
    this.probe = new Probe(trigger, baseBps, this.minRtt ?? 0, nowUs, hold);
  }

  private stepProbe(nowUs: number): void {
    const p = this.probe;
    if (!p) return;
    const end = p.startUs === null ? null : p.startUs + p.spanUs;
    const ended = end !== null && nowUs >= end;
    p.released = ended && !p.hold;
    const resolved = ended && p.acked + p.lost >= p.sent;
    const deadline = (end ?? p.armedUs) + this.srttUs * 2 + PROBE_TIMEOUT_US;
    if (!resolved && nowUs <= deadline) return;
    this.probe = null;
    this.verdict = p.verdict(this.overloadLossPm, this.queueTarget());
    switch (this.verdict) {
      case "Causal":
        this.enterClamp(nowUs, p.baseBps);
        break;
      case "External":
        if (p.trigger === "Queue") {
          this.exemptUntilUs = nowUs + this.exemptLenUs;
          this.exemptLenUs = Math.min(this.exemptLenUs * 2, EXEMPT_MAX_US);
        } else {
          this.exemptUntilUs = nowUs + EXEMPT_OVERLOAD_US;
        }
        this.exemptBps = scale(
          Math.max(this.sendRate(slotOf(nowUs)), p.baseBps),
          EXEMPT_HEADROOM_PM,
        );
        this.clearEvidence();
        this.inconclusive = 0;
        break;
      case "Inconclusive":
        this.inconclusive += 1;
        if (this.inconclusive >= MAX_INCONCLUSIVE) {
          this.enterClamp(nowUs, p.baseBps);
        } else {
          this.queueCreditUs = div(this.queueCreditUs, 2);
          this.ignoredCreditUs = div(this.ignoredCreditUs, 2);
          this.overloadCreditUs = div(this.overloadCreditUs, 2);
        }
        break;
    }
  }

  private enterClamp(nowUs: number, provenBps: number): void {
    if (!this.clamp) {
      if (sub(nowUs, this.clampEndedUs) > FORGET_US) this.clampCount = 0;
      this.clampCount += 1;
    }
    this.inconclusive = 0;
    this.clearEvidence();
    const doublings = Math.min(sub(this.clampCount, 1), TRIAL_MAX_DOUBLINGS);
    const trialUs = this.clamp?.trialUs ?? nowUs + TRIAL_US * 2 ** doublings;
    this.clamp = {
      ceilingBps: Math.max(scale(provenBps, SHARE_PM), FLOOR_BPS),
      provenBps,
      nextStepUs: nowUs + CLAMP_STEP_US + this.srttUs,
      peggedUs: nowUs,
      trialUs,
    };
  }

  /** A clamp never cuts below a TCP-friendly rate or a fixed share of proven delivery. */
  private clampFloor(c: Clamp): number {
    const friendly = Math.min(tfrcBps(this.srttUs, this.recentLossPpm(40)), div(c.provenBps, 2));
    return Math.max(scale(c.provenBps, SHARE_PM), friendly, FLOOR_BPS);
  }

  private stepClamp(nowUs: number): void {
    const c = this.clamp;
    if (!c) return;
    const last = this.slot(sub(this.openSlot, 1)) ?? emptySlot(Infinity);
    if (rateBps(last.sentBytes, SLOT_US) > scale(c.ceilingBps, PEGGED_PM)) c.peggedUs = nowUs;
    const hold = EXIT_HOLD_US * clamp(this.clampCount, 1, 6);
    if (sub(nowUs, c.peggedUs) > hold || nowUs >= c.trialUs) {
      this.clamp = null;
      this.clampEndedUs = nowUs;
      this.clearEvidence();
      return;
    }
    if (nowUs < c.nextStepUs || last.rttMinUs === Infinity) return;
    const queue = this.standingQueue(last);
    const target = this.queueTarget();
    const lossy =
      queue > this.queueSign() && this.recentLossPpm(CLAMP_LOSS_SLOTS) >= CLAMP_LOSS_PM * 1_000;
    if (queue > target || lossy) {
      const floor = Math.min(this.clampFloor(c), c.ceilingBps);
      c.ceilingBps = Math.max(scale(c.ceilingBps, CLAMP_DOWN_PM), floor);
    } else if (queue < div(target, 2)) {
      const growth = c.ceilingBps < div(c.provenBps, 2) ? CLAMP_UP_PM : CLAMP_CREEP_PM;
      c.ceilingBps = scale(c.ceilingBps, growth);
    }
    c.nextStepUs = nowUs + CLAMP_STEP_US;
  }

  private stepBleach(nowUs: number): void {
    if (this.bleachUntilUs !== null && nowUs >= this.bleachUntilUs && !this.clamp && !this.probe) {
      this.bleachUntilUs = null;
    }
  }
}

// ---------------------------------------------------------------------------------------------
// StormbreakerGroup
// ---------------------------------------------------------------------------------------------

const DEMAND_WINDOW_US = 500_000;
const ACTIVE_US = 2_000_000;
const FLOW_FLOOR_BPS = 8_000;
const FLOW_FLOOR_INFLIGHT = 2_400;
const FLOW_FLOOR_PPS = 5;

interface Flow {
  lastSendUs: number;
  windowStartUs: number;
  windowBytes: number;
  demandBps: number | null;
}

/** One breaker shared by every transport of a `(site, interface)` pair. */
export class StormbreakerGroup {
  readonly breaker = new Stormbreaker();
  private readonly capacity: number;
  private readonly flows = new Map<number, Flow>();

  constructor(capacity: number) {
    this.capacity = capacity;
  }

  /** Returns `false` when the group is full and the transport must be refused. */
  addFlow(id: number, nowUs: number): boolean {
    if (this.flows.has(id)) return true;
    if (this.flows.size >= this.capacity) return false;
    this.flows.set(id, { lastSendUs: nowUs, windowStartUs: nowUs, windowBytes: 0, demandBps: null });
    return true;
  }

  /** Congestion state stays with the group, so reconnecting does not clear it. */
  removeFlow(id: number): void {
    this.flows.delete(id);
  }

  onSend(id: number, nowUs: number, wireBytes: number): void {
    const f = this.flows.get(id);
    if (f) {
      const span = sub(nowUs, f.windowStartUs);
      if (sub(nowUs, f.lastSendUs) > DEMAND_WINDOW_US) {
        // A resuming flow has no recent demand to go by.
        f.demandBps = null;
        f.windowStartUs = nowUs;
        f.windowBytes = 0;
      } else if (span >= DEMAND_WINDOW_US) {
        f.demandBps = rateBps(f.windowBytes, span);
        f.windowStartUs = nowUs;
        f.windowBytes = 0;
      }
      f.lastSendUs = nowUs;
      f.windowBytes += wireBytes;
    }
    this.breaker.onSend(nowUs, wireBytes);
  }

  /** Limits for one flow: its max-min share of the aggregate. */
  flowLimits(id: number, nowUs: number): Limits {
    const total = this.breaker.limits();
    const own = this.flows.get(id);
    const active = [...this.flows.values()].filter(
      (f) => f === own || sub(nowUs, f.lastSendUs) <= ACTIVE_US,
    );
    const count = Math.max(active.length, 1);

    // Demand limits apply only while the group is limited. Otherwise a flow may take whatever the
    // others leave unused.
    const strict = this.breaker.isRestricted();
    const wantOf = (f: Flow): number =>
      strict || f !== own ? StormbreakerGroup.want(f, nowUs) : Infinity;

    let level = div(total.rateBps, count);
    for (let round = 0; round < 8; round++) {
      const wants = active.map(wantOf);
      const used = wants.filter((w) => w < level).reduce((a, b) => a + b, 0);
      const hungry = wants.filter((w) => w >= level).length;
      const next = div(sub(total.rateBps, used), hungry);
      if (next <= level) break;
      level = next;
    }
    const want = own ? wantOf(own) : Infinity;
    const rate = Math.max(Math.min(level, want), FLOW_FLOOR_BPS);
    return {
      rateBps: rate,
      maxInflightBytes:
        total.maxInflightBytes === null
          ? null
          : Math.max(
              mulDiv(total.maxInflightBytes, rate, Math.max(total.rateBps, 1)),
              FLOW_FLOOR_INFLIGHT,
            ),
      smallPacketPps: Math.max(div(total.smallPacketPps, count), FLOW_FLOOR_PPS),
      maxPps: Math.max(div(total.maxPps, count), FLOW_FLOOR_PPS),
      bleachEct1: total.bleachEct1,
    };
  }

  /** Twice the recent demand; everything for a new or resuming flow. */
  private static want(f: Flow, nowUs: number): number {
    if (f.demandBps === null || sub(nowUs, f.lastSendUs) > ACTIVE_US) return Infinity;
    return Math.max(f.demandBps * 2, FLOW_FLOOR_BPS);
  }
}

// ---------------------------------------------------------------------------------------------
// NativePacer
// ---------------------------------------------------------------------------------------------

export type Priority = "High" | "Normal" | "Low";
const PRIORITIES: readonly Priority[] = ["High", "Normal", "Low"];

export interface Datagram {
  token: number;
  payloadBytes: number;
  priority: Priority;
  /** Enqueue time plus `dropAfterMs`, or `Infinity`. */
  expiresAtUs: number;
}

export interface PacerConfig {
  maxBurstPackets: number;
  burstWindowUs: number;
  chargeAirtime: boolean;
}

export const DEFAULT_PACER: PacerConfig = {
  maxBurstPackets: 6,
  burstWindowUs: 5_000,
  chargeAirtime: true,
};

/** Packet-counted pacer with strict priorities and per-datagram expiry. */
export class NativePacer {
  private readonly config: PacerConfig;
  private readonly capacity: number;
  private readonly queues: Record<Priority, Datagram[]> = { High: [], Normal: [], Low: [] };
  private paidUs = 0;
  private nextSmallUs = 0;
  private burst = 0;
  private lastPopUs = 0;
  expired = 0;

  constructor(capacity: number, config: PacerConfig = DEFAULT_PACER) {
    this.capacity = capacity;
    this.config = config;
  }

  enqueue(d: Datagram): boolean {
    const q = this.queues[d.priority];
    if (q.length >= this.capacity) return false;
    q.push(d);
    return true;
  }

  nextReleaseUs(nowUs: number): number | null {
    const head = this.head(nowUs);
    return head ? Math.max(this.releaseTime(head), nowUs) : null;
  }

  pop(
    nowUs: number,
    limits: { rateBps: number; smallPacketPps: number; maxPps: number },
  ): Datagram | null {
    const head = this.head(nowUs);
    if (!head || this.releaseTime(head) > nowUs) return null;
    const bytes =
      head.payloadBytes +
      WIRE_HEADER_BYTES +
      (this.config.chargeAirtime ? AIRTIME_OVERHEAD_BYTES : 0);
    const byteTime = mulDiv(bytes, 8_000_000, Math.max(limits.rateBps, 1));
    const cost = Math.max(byteTime, div(1_000_000, Math.max(limits.maxPps, 1)), 1);

    this.paidUs = Math.max(this.paidUs, sub(nowUs, this.config.burstWindowUs)) + cost;
    const paused = sub(nowUs, this.lastPopUs) >= Math.max(cost, 1_000);
    this.burst = paused ? 1 : this.burst + 1;
    if (this.burst >= this.config.maxBurstPackets) {
      this.paidUs = Math.max(this.paidUs, nowUs + cost, 1_000);
      this.burst = 0;
    }
    this.lastPopUs = nowUs;
    if (head.payloadBytes < SMALL_PACKET_BYTES) {
      this.nextSmallUs = nowUs + div(1_000_000, Math.max(limits.smallPacketPps, 1));
    }
    return this.queues[head.priority].shift() ?? null;
  }

  private releaseTime(d: Datagram): number {
    return d.payloadBytes < SMALL_PACKET_BYTES
      ? Math.max(this.paidUs, this.nextSmallUs)
      : this.paidUs;
  }

  private head(nowUs: number): Datagram | null {
    for (const p of PRIORITIES) {
      const q = this.queues[p];
      while (q[0] && q[0].expiresAtUs <= nowUs) {
        q.shift();
        this.expired += 1;
      }
    }
    for (const p of PRIORITIES) {
      const first = this.queues[p][0];
      if (first) return first;
    }
    return null;
  }
}
