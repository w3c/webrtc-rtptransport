// SPDX-License-Identifier: BSD-3-Clause
// Copyright 2026 The Stormbreaker Authors

//! The circuit breaker state machine for one congestion domain.

use crate::num::{div, isqrt, mul_div, prague_bps, rate_bps, scale, tfrc_bps};
use crate::{BLACKHOLE_BPS, FLOOR_BPS, MAX_PPS, SMALL_PACKET_PPS};

/// Accounting resolution for arrivals and send cohorts.
const SLOT_US: u64 = 100_000;
const SLOTS: usize = 24;
const RECORDED_SLOTS: u64 = 24;
const COHORTS: usize = 64;
/// Period of the evaluation task.
const EVAL_US: u64 = 20_000;
/// Longest gap between evaluations that is replayed slot by slot.
const MAX_REPLAY_SLOTS: u64 = 16;
/// The evaluation task stops after this much silence when nothing is limited.
const QUIESCENT_US: u64 = 5_000_000;

/// Smallest standing queue that counts as congestion.
const QUEUE_MIN_US: u64 = 150_000;
/// How long a queue may stand while the sender ignores loss: 1 s, or eight base round trips.
const IGNORED_PERSIST_US: u64 = 1_000_000;
const IGNORED_PERSIST_RTTS: u64 = 8;
/// How long it may stand if the sender has answered congestion, or has not lost anything yet. These
/// round trips include the queue. Loss-based controllers can need this long to fill a deep buffer.
const PATIENT_PERSIST_RTTS: u64 = 30;
/// Loss that a sender is expected to notice.
const SOME_LOSS_PPM: u64 = 5_000;
/// Sending this much more than arrives, although loss was reported, is overload.
const EXCESS_PM: u64 = 1_350;
/// A queue this deep relative to `min_rtt` also counts when the sender loses this much.
const LOSSY_QUEUE_PM: u64 = 1_000;
const LOSSY_LOSS_PM: u64 = 250;
/// The bar for a sender whose rate stays within 3%, or two packets per slot, for a second.
const STEADY_LOSS_PM: u64 = 80;
const STEADY_PM: u64 = 970;
const STEADY_SLACK_BYTES: u64 = 2_496;
const LOSSY_SLOTS: u64 = 20;
/// Longer paths need more round trips to converge than the evidence window allows.
const LOSSY_MAX_RTT_US: u64 = 300_000;
/// Data that any window-based sender may keep queued without being suspected.
const MIN_OWN_QUEUE_BYTES: u64 = 48_000;
/// An answer to congestion is a send-rate cut of 15% that lasts three active slots and ends close to
/// the delivery rate, or that halves the rate.
const RESPONSE_PM: u64 = 850;
const RESPONSE_DEEP_PM: u64 = 500;
/// Slots before congestion that give the rate to answer from.
const REF_SLOTS: u64 = 10;
const RESPONSE_EXCESS_PM: u64 = 1_150;
const RESPONSE_SLOTS: u64 = 3;
/// A lower rate that is no answer becomes the new reference after this many slots.
const SETTLED_SLOTS: u64 = 5;
/// Unless their mean is this low, which is an answer however uneven the slots are.
const SETTLED_DEEP_PM: u64 = 600;
/// Time that an answer needs on top of one and a half round trips: the slots that show it.
const RESPONSE_GRACE_US: u64 = 300_000;

/// Without a clamp, the ceiling is this multiple of the best recent delivery rate. It is above
/// every published startup and probing gain (BBR uses 2.89).
const OPEN_GAIN_PM: u64 = 5_000;
/// Bytes in flight are bounded by the same multiple of the best delivery per round trip. This much
/// is always allowed, and is not paced: it is several times the usual initial window. On a long path
/// a flood can therefore not do much harm before the first feedback arrives.
const OPEN_MIN_INFLIGHT: u64 = 81_920;
const OPEN_MIN_BPS: u64 = 10_000_000;
const OPEN_BURST_BPS: u64 = 1_000_000_000;
/// Envelope multiple for a sender that keeps pressing against it, which no published controller does.
const PRESSED_GAIN_PM: u64 = 1_500;
/// Envelope multiple while most `ECT(1)` bytes are marked. A scalable sender cuts by at least 25%
/// per round trip at that marking level, so an honest one is soon below this.
const MARKED_GAIN_PM: u64 = 600;
const MARKED_MIN_BPS: u64 = 10_000_000;
/// Delivery is measured over half a round trip, and at least this. Shorter spans mistake a burst for
/// a rate, and longer ones lag behind slow start.
const DELIVERY_SPAN_US: u64 = 10_000;
/// The best delivery rate decays 2% per 100 ms of sending; silence does not decay it.
const PEAK_KEEP_PM: u64 = 980;
/// Sending above this fraction of the open envelope is pressing against it.
const PRESS_PM: u64 = 900;
/// First sign of congestion for a sender that presses or runs away: queue above
/// `max(25 ms, min_rtt / 16)`, or half of its `ECT(1)` bytes marked.
const QUEUE_SIGN_MIN_US: u64 = 25_000;
const PRESS_CE_PPM: u64 = 500_000;
/// Assumed loss when overload is inferred before any loss is reported.
const SUSPECT_LOSS_PM: u64 = 750;
/// Sending this much faster than delivery while a queue stands is a blind flood. Slow start, the
/// steepest legitimate growth, sends at most twice what is delivered.
const RUNAWAY_PM: u64 = 2_100;

/// A cohort is overloaded above 50% loss while some of its packets still arrive.
const OVERLOAD_LOSS_PM: u64 = 500;
/// Smallest share of the best recent delivery rate at which the sender can be the cause.
const OVERLOAD_MAJOR_PM: u64 = 800;
const OVERLOAD_MIN_LOST_BYTES: u64 = 12_500;
const OVERLOAD_TRIP_US: u64 = 350_000;
/// Evidence decays at 10% of real time, so any duty cycle above 10% accumulates.
const LEAK_PM: u64 = 100;

const PROBE_RATE_PM: u64 = 400;
const PROBE_MIN_US: u64 = 250_000;
const PROBE_MAX_US: u64 = 900_000;
const PROBE_MIN_SAMPLES: u64 = 12;
const PROBE_MAX_SAMPLES: u64 = 256;
const PROBE_TIMEOUT_US: u64 = 2_000_000;
/// Bottleneck share above which the sender, not cross traffic, owns the queue.
const DOMINANT_PM: u64 = 650;
const MAX_INCONCLUSIVE: u32 = 3;
const EXEMPT_US: u64 = 8_000_000;
/// Heavy loss that the sender does not cause is rare, so that verdict is checked again soon.
const EXEMPT_OVERLOAD_US: u64 = 1_000_000;
const EXEMPT_MAX_US: u64 = 30_000_000;
const EXEMPT_HEADROOM_PM: u64 = 1_250;

/// A clamp starts at, and never cuts below, this share of proven delivery.
const SHARE_PM: u64 = 350;
const CLAMP_STEP_US: u64 = 200_000;
const CLAMP_DOWN_PM: u64 = 750;
const CLAMP_LOSS_PM: u64 = 50;
const CLAMP_LOSS_SLOTS: u64 = 10;
/// Ceiling growth per step while the path is clean, up to half of proven delivery.
const CLAMP_UP_PM: u64 = 1_050;
/// Growth above that point. It is slow because a competitor may still be recovering.
const CLAMP_CREEP_PM: u64 = 1_003;
/// Sending above this fraction of the ceiling means the sender is still pushing against it.
const PEGGED_PM: u64 = 930;
const EXIT_HOLD_US: u64 = 1_500_000;
const FORGET_US: u64 = 30_000_000;
/// A clamp is lifted on trial after this time, doubled for every recent clamp. Without a trial, a
/// sender that was clamped by mistake could never show that it behaves.
const TRIAL_US: u64 = 10_000_000;
const TRIAL_MAX_DOUBLINGS: u32 = 5;

const L4S_MIN_ECT1_BYTES: u64 = 8_000;
const L4S_MIN_CE_PPM: u64 = 100_000;
const L4S_EXCESS: u64 = 6;
const L4S_TRIP_US: u64 = 350_000;
const BLEACH_US: u64 = 5_000_000;
const BLEACH_MAX_US: u64 = 60_000_000;

const BLACKHOLE_US: u64 = 2_000_000;
const BLACKHOLE_MIN_PACKETS: u64 = 8;
/// Slots of the last two seconds in which a sender must have sent. One that backs off on its own,
/// as every loss recovery does, needs no limit.
const BLACKHOLE_ACTIVE_SLOTS: u64 = 10;
/// Pacer burst added to the in-flight ceiling while clamped.
const CLAMP_BURST_BYTES: u64 = 16_384;

/// State of the breaker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    /// Only the startup envelope and the local packet-rate ceilings apply.
    Open,
    /// A short diagnostic rate cut is running or its result is pending.
    Probing,
    /// The sender was found to cause persistent congestion and is rate limited.
    Clamped,
    /// Only `ECT(1)` marking is withheld; the rate is not limited.
    Bleached,
    /// Nothing is being acknowledged; only path-probing traffic is allowed.
    Blackhole,
}

/// Outcome of a diagnostic probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Verdict {
    /// The cut relieved the congestion, so this sender causes it.
    Causal,
    /// The cut changed nothing, so cross traffic or random loss causes it.
    External,
    /// The confidence interval does not separate the two.
    Inconclusive,
}

/// Limits the transport must enforce.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Wire-rate ceiling.
    pub rate_bps: u64,
    /// Bytes-in-flight ceiling, or `None` when unlimited.
    pub max_inflight_bytes: Option<u64>,
    /// Ceiling on datagrams below [`crate::SMALL_PACKET_BYTES`] per second.
    pub small_packet_pps: u64,
    /// Ceiling on all datagrams per second.
    pub max_pps: u64,
    /// Send `Not-ECT` instead of `ECT(1)`.
    pub bleach_ect1: bool,
}

/// An acknowledged datagram.
#[derive(Clone, Copy, Debug)]
pub struct AckedPacket {
    /// Time the datagram was reported to [`Stormbreaker::on_send`].
    pub sent_at_us: u64,
    /// Payload plus [`crate::WIRE_HEADER_BYTES`].
    pub wire_bytes: u64,
    /// The datagram left with an `ECT(1)` mark.
    pub ect1: bool,
    /// The receiver reported Congestion Experienced.
    pub ce: bool,
}

/// A request to call [`Stormbreaker::run_task`] with this value at `at_us`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScheduledTask {
    /// Monotonic due time.
    pub at_us: u64,
    /// Identifies the request, so that a superseded task is ignored.
    pub id: u64,
}

/// Traffic counters for one 100 ms slot of wall time.
#[derive(Clone, Copy, Debug)]
struct Slot {
    index: u64,
    sent_bytes: u64,
    acked_bytes: u64,
    ect1_bytes: u64,
    ce_bytes: u64,
    /// Smallest round-trip time seen in the slot, or `u64::MAX`.
    rtt_min_us: u64,
    /// The window was full when the slot ended.
    blocked: bool,
}

impl Slot {
    const EMPTY: Self = Self {
        index: u64::MAX,
        sent_bytes: 0,
        acked_bytes: 0,
        ect1_bytes: 0,
        ce_bytes: 0,
        rtt_min_us: u64::MAX,
        blocked: false,
    };

    /// Most of the acknowledged `ECT(1)` bytes carry a congestion mark.
    fn is_marked(&self) -> bool {
        self.ect1_bytes >= L4S_MIN_ECT1_BYTES
            && mul_div(self.ce_bytes, 1_000_000, self.ect1_bytes) > PRESS_CE_PPM
    }
}

/// Fate of the packets sent in one 100 ms slot.
#[derive(Clone, Copy, Debug)]
struct Cohort {
    index: u64,
    sent: u64,
    sent_bytes: u64,
    acked: u64,
    lost: u64,
    lost_bytes: u64,
    judged: bool,
}

impl Cohort {
    const EMPTY: Self = Self {
        index: u64::MAX,
        sent: 0,
        sent_bytes: 0,
        acked: 0,
        lost: 0,
        lost_bytes: 0,
        judged: true,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trigger {
    Queue,
    Overload,
}

/// Running diagnostic cut. Samples are keyed by send time, so queueing does not blur them.
#[derive(Clone, Copy, Debug)]
struct Probe {
    trigger: Trigger,
    cap_bps: u64,
    /// Delivery rate before the cut.
    base_bps: u64,
    span_us: u64,
    armed_us: u64,
    /// Keep the cut until the verdict, because the sender is probably flooding.
    hold: bool,
    /// First send under the cut, or `None` while the sender is idle.
    start_us: Option<u64>,
    /// The cut has been lifted; only the verdict is outstanding.
    released: bool,
    sent: u64,
    sent_bytes: u64,
    acked: u64,
    lost: u64,
    /// Outcomes from the second half of the cut, after the queue had time to drain.
    late_acked: u64,
    late_lost: u64,
    /// Regression sums over (send offset ms, queueing delay ms).
    n: u64,
    sum_x: u64,
    sum_y: u64,
    sum_xx: u64,
    sum_xy: u64,
    sum_yy: u64,
    last_queue_us: u64,
}

#[derive(Clone, Copy, Debug)]
struct Clamp {
    ceiling_bps: u64,
    /// Delivery rate proven before the clamp.
    proven_bps: u64,
    next_step_us: u64,
    /// Last time the sender pushed against the ceiling.
    pegged_us: u64,
    trial_us: u64,
}

/// Sans-I/O circuit breaker for one congestion domain. It never allocates.
///
/// See the crate documentation for the calling pattern.
#[derive(Clone, Debug)]
pub struct Stormbreaker {
    slots: [Slot; SLOTS],
    cohorts: [Cohort; COHORTS],
    /// First slot that has not been evaluated.
    open_slot: u64,
    min_rtt_us: Option<u64>,
    srtt_us: u64,
    peak_bps: u64,
    /// Best delivery per smoothed round trip, with the same decay as `peak_bps`.
    window_bytes: u64,
    /// Bytes sent and neither acknowledged nor lost.
    inflight_bytes: u64,
    /// Bytes acknowledged after the acknowledgement at `fresh_since_us`.
    fresh_acked: u64,
    fresh_since_us: Option<u64>,

    queue_credit_us: u64,
    /// Part of `queue_credit_us` in which the sender also ignored loss.
    ignored_credit_us: u64,
    /// The last measured slot had a queue that counts as congestion.
    queue_stands: bool,
    overload_credit_us: u64,
    /// Start of the current overload evidence, or `None` when no grace period applies.
    overload_since_us: Option<u64>,
    overload_loss_pm: u64,
    press_credit_us: u64,

    /// Highest slot rate since congestion began or was last answered.
    ref_bps: u64,
    /// Rate of the last slot in which anything was sent.
    last_active_bps: u64,
    /// Consecutive active slots well below `ref_bps`.
    cut_slots: u64,
    /// Consecutive active slots below `ref_bps` for any reason.
    slow_slots: u64,
    slow_bytes: u64,
    /// The sender has cut its rate since the current congestion began.
    answered: bool,
    /// Longest smoothed round trip since the current congestion began.
    slow_rtt_us: u64,

    probe: Option<Probe>,
    last_verdict: Option<Verdict>,
    inconclusive: u32,
    exempt_until_us: u64,
    exempt_bps: u64,
    exempt_len_us: u64,

    clamp: Option<Clamp>,
    clamp_count: u64,
    clamp_ended_us: u64,

    l4s_credit_us: u64,
    bleach_until_us: Option<u64>,
    bleach_len_us: u64,

    unacked_since_us: Option<u64>,
    unacked_packets: u64,
    last_send_us: u64,
    blackhole: bool,

    task_at_us: Option<u64>,
    task_id: u64,
    task_pending: bool,
}

impl Default for Stormbreaker {
    fn default() -> Self {
        Self::new()
    }
}

fn slot_of(us: u64) -> u64 {
    div(us, SLOT_US)
}

fn position(index: u64, len: usize) -> usize {
    let len = u64::try_from(len).unwrap_or(1);
    usize::try_from(index.checked_rem(len).unwrap_or(0)).unwrap_or(0)
}

impl Stormbreaker {
    /// Creates a breaker for a new path.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slots: [Slot::EMPTY; SLOTS],
            cohorts: [Cohort::EMPTY; COHORTS],
            open_slot: 0,
            min_rtt_us: None,
            srtt_us: 0,
            peak_bps: 0,
            window_bytes: 0,
            inflight_bytes: 0,
            fresh_acked: 0,
            fresh_since_us: None,
            queue_credit_us: 0,
            ignored_credit_us: 0,
            queue_stands: false,
            overload_credit_us: 0,
            overload_since_us: None,
            overload_loss_pm: 0,
            press_credit_us: 0,
            ref_bps: 0,
            last_active_bps: 0,
            cut_slots: 0,
            slow_slots: 0,
            slow_bytes: 0,
            answered: false,
            slow_rtt_us: 0,
            probe: None,
            last_verdict: None,
            inconclusive: 0,
            exempt_until_us: 0,
            exempt_bps: 0,
            exempt_len_us: EXEMPT_US,
            clamp: None,
            clamp_count: 0,
            clamp_ended_us: 0,
            l4s_credit_us: 0,
            bleach_until_us: None,
            bleach_len_us: BLEACH_US,
            unacked_since_us: None,
            unacked_packets: 0,
            last_send_us: 0,
            blackhole: false,
            task_at_us: None,
            task_id: 0,
            task_pending: false,
        }
    }

    /// Reports a datagram of `wire_bytes` handed to the network.
    pub fn on_send(&mut self, now_us: u64, wire_bytes: u64) {
        let index = slot_of(now_us);
        if self.task_at_us.is_none() {
            // Idle time carries no evidence, only decay.
            let idle = index.saturating_sub(self.open_slot);
            self.decay(idle.saturating_mul(SLOT_US));
            self.open_slot = index;
            self.schedule(now_us);
        }
        if let Some(s) = self.slot_mut(index) {
            s.sent_bytes = s.sent_bytes.saturating_add(wire_bytes);
        }
        if let Some(c) = self.cohort_mut(index) {
            c.sent = c.sent.saturating_add(1);
            c.sent_bytes = c.sent_bytes.saturating_add(wire_bytes);
        }
        self.inflight_bytes = self.inflight_bytes.saturating_add(wire_bytes);
        if let Some(p) = self.probe.as_mut() {
            p.on_send(now_us, wire_bytes);
        }
        // A silence longer than the timeout restarts the blackhole clock.
        let resumed = now_us.saturating_sub(self.last_send_us) > BLACKHOLE_US;
        if self.unacked_since_us.is_none() || (resumed && !self.blackhole) {
            self.unacked_since_us = Some(now_us);
            self.unacked_packets = 0;
        }
        self.unacked_packets = self.unacked_packets.saturating_add(1);
        self.last_send_us = now_us;
    }

    /// Reports an acknowledged datagram.
    pub fn on_ack(&mut self, now_us: u64, pkt: AckedPacket) {
        let rtt = now_us.saturating_sub(pkt.sent_at_us).max(1);
        let min_rtt = self.min_rtt_us.unwrap_or(rtt).min(rtt);
        self.min_rtt_us = Some(min_rtt);
        self.srtt_us = if self.srtt_us == 0 {
            rtt
        } else {
            div(self.srtt_us.saturating_mul(7).saturating_add(rtt), 8)
        };
        self.unacked_since_us = None;
        self.unacked_packets = 0;
        self.blackhole = false;
        self.measure_delivery(now_us, pkt.wire_bytes);
        self.inflight_bytes = self.inflight_bytes.saturating_sub(pkt.wire_bytes);

        if let Some(s) = self.slot_mut(slot_of(now_us)) {
            s.acked_bytes = s.acked_bytes.saturating_add(pkt.wire_bytes);
            s.rtt_min_us = s.rtt_min_us.min(rtt);
            if pkt.ect1 {
                s.ect1_bytes = s.ect1_bytes.saturating_add(pkt.wire_bytes);
                if pkt.ce {
                    s.ce_bytes = s.ce_bytes.saturating_add(pkt.wire_bytes);
                }
            }
        }
        if let Some(c) = self.cohort_at(pkt.sent_at_us) {
            c.acked = c.acked.saturating_add(1);
        }
        if let Some(p) = self.probe.as_mut() {
            p.on_ack(pkt.sent_at_us, rtt.saturating_sub(min_rtt));
        }
    }

    /// Reports that a datagram of `wire_bytes`, sent at `sent_at_us`, was declared lost by the
    /// transport's own loss detection.
    pub fn on_loss(&mut self, sent_at_us: u64, wire_bytes: u64) {
        self.inflight_bytes = self.inflight_bytes.saturating_sub(wire_bytes);
        if let Some(c) = self.cohort_at(sent_at_us) {
            c.lost = c.lost.saturating_add(1);
            c.lost_bytes = c.lost_bytes.saturating_add(wire_bytes);
        }
        if let Some(p) = self.probe.as_mut() {
            p.on_loss(sent_at_us);
        }
    }

    /// Reports a move to a different network path. Path measurements and evidence restart;
    /// an existing clamp stays, so changing paths is not an escape.
    pub fn on_path_change(&mut self, now_us: u64) {
        self.min_rtt_us = None;
        self.srtt_us = 0;
        self.peak_bps = 0;
        self.window_bytes = 0;
        self.inflight_bytes = 0;
        self.fresh_acked = 0;
        self.fresh_since_us = None;
        self.clear_evidence();
        self.queue_stands = false;
        self.l4s_credit_us = 0;
        self.press_credit_us = 0;
        self.probe = None;
        self.exempt_until_us = 0;
        self.unacked_since_us = None;
        self.unacked_packets = 0;
        self.blackhole = false;
        self.slots = [Slot::EMPTY; SLOTS];
        self.cohorts = [Cohort::EMPTY; COHORTS];
        self.open_slot = slot_of(now_us);
    }

    /// Reports an acknowledgement for a packet number the transport deliberately skipped
    /// (RFC 9000 section 21.4). The receiver is lying, so its feedback cannot justify any rate.
    pub fn on_forged_ack(&mut self, now_us: u64) {
        self.probe = None;
        self.enter_clamp(now_us, 0);
    }

    /// Takes the next task to schedule, if a new one is needed. Call after every other method.
    pub fn poll_task(&mut self) -> Option<ScheduledTask> {
        if !self.task_pending {
            return None;
        }
        self.task_pending = false;
        self.task_at_us.map(|at_us| ScheduledTask {
            at_us,
            id: self.task_id,
        })
    }

    /// Runs a task that has fallen due. Stale and early tasks are ignored.
    pub fn run_task(&mut self, now_us: u64, task: ScheduledTask) {
        if self.task_at_us.is_none() || task.id != self.task_id || now_us < task.at_us {
            return;
        }
        self.evaluate(now_us);
        let quiescent = now_us.saturating_sub(self.last_send_us) > QUIESCENT_US
            && self.clamp.is_none()
            && self.probe.is_none()
            && self.bleach_until_us.is_none();
        if quiescent {
            self.task_at_us = None;
        } else {
            self.schedule(now_us);
        }
    }

    /// Current externally visible state.
    #[must_use]
    pub const fn state(&self) -> State {
        if self.blackhole {
            State::Blackhole
        } else if self.clamp.is_some() {
            State::Clamped
        } else if self.probe.is_some() {
            State::Probing
        } else if self.bleach_until_us.is_some() {
            State::Bleached
        } else {
            State::Open
        }
    }

    /// Result of the most recent probe.
    #[must_use]
    pub const fn last_verdict(&self) -> Option<Verdict> {
        self.last_verdict
    }

    /// Smallest round-trip time seen on this path, or `None` before the first acknowledgement.
    #[must_use]
    pub const fn min_rtt_us(&self) -> Option<u64> {
        self.min_rtt_us
    }

    /// Limits that apply now.
    #[must_use]
    pub fn limits(&self) -> Limits {
        let (rate_bps, max_inflight_bytes) = if self.blackhole {
            // Probes must get out even while older packets are still unaccounted for.
            (BLACKHOLE_BPS, None)
        } else if let Some(c) = self.clamp {
            // Two smoothed round trips at the ceiling, plus a pacer burst.
            let pipe = mul_div(c.ceiling_bps, self.srtt_us, 4_000_000);
            (c.ceiling_bps, Some(pipe.saturating_add(CLAMP_BURST_BYTES)))
        } else if let Some(p) = self.probe.filter(|p| !p.released) {
            (p.cap_bps, Some(self.envelope_inflight()))
        } else {
            self.open_limits()
        };
        Limits {
            rate_bps,
            max_inflight_bytes,
            small_packet_pps: SMALL_PACKET_PPS,
            max_pps: MAX_PPS,
            bleach_ect1: self.bleach_until_us.is_some(),
        }
    }

    /// Whether the rate ceiling is holding the sender back, in any state.
    #[must_use]
    pub fn is_limiting(&self) -> bool {
        let envelope_binds = || {
            self.slot(self.open_slot.saturating_sub(1))
                .is_some_and(|s| self.presses(s))
        };
        self.is_restricted() || envelope_binds()
    }

    /// Whether a clamp, a diagnostic cut, or a blackhole limits the sender. Unlike
    /// [`Self::is_limiting`], this ignores the open envelope.
    #[must_use]
    pub fn is_restricted(&self) -> bool {
        self.blackhole || self.clamp.is_some() || self.probe.is_some_and(|p| !p.released)
    }

    fn presses(&self, slot: &Slot) -> bool {
        rate_bps(slot.sent_bytes, SLOT_US) > scale(self.envelope_bps(), PRESS_PM)
            || self.window_is_full()
    }

    fn open_gain(&self) -> u64 {
        if self.press_credit_us >= OVERLOAD_TRIP_US {
            PRESSED_GAIN_PM
        } else {
            OPEN_GAIN_PM
        }
    }

    fn window_is_full(&self) -> bool {
        self.inflight_bytes > scale(self.envelope_inflight(), PRESS_PM)
    }

    fn envelope_inflight(&self) -> u64 {
        scale(self.window_bytes, self.open_gain()).max(OPEN_MIN_INFLIGHT)
    }

    fn is_marked_now(&self) -> bool {
        (0..2u64).all(|back| {
            self.slot(self.open_slot.saturating_sub(back))
                .is_some_and(Slot::is_marked)
        })
    }

    /// Rate ceiling of the open state for a sender with a full window.
    fn envelope_bps(&self) -> u64 {
        if self.is_marked_now() {
            return scale(self.peak_bps, MARKED_GAIN_PM).max(MARKED_MIN_BPS);
        }
        let floor = rate_bps(OPEN_MIN_INFLIGHT, self.srtt_us.max(1)).max(OPEN_MIN_BPS);
        scale(self.peak_bps, self.open_gain()).max(floor)
    }

    fn open_limits(&self) -> (u64, Option<u64>) {
        let window = self.envelope_inflight();
        if self.inflight_bytes < OPEN_MIN_INFLIGHT && !self.is_marked_now() {
            (OPEN_BURST_BPS, Some(window))
        } else {
            (self.envelope_bps(), Some(window))
        }
    }

    fn schedule(&mut self, now_us: u64) {
        self.task_id = self.task_id.saturating_add(1);
        self.task_at_us = Some(now_us.saturating_add(EVAL_US));
        self.task_pending = true;
    }

    fn slot_mut(&mut self, index: u64) -> Option<&mut Slot> {
        let s = self.slots.get_mut(position(index, SLOTS))?;
        if s.index != index {
            *s = Slot {
                index,
                ..Slot::EMPTY
            };
        }
        Some(s)
    }

    fn slot(&self, index: u64) -> Option<&Slot> {
        self.slots
            .get(position(index, SLOTS))
            .filter(|s| s.index == index)
    }

    fn cohort_mut(&mut self, index: u64) -> Option<&mut Cohort> {
        let c = self.cohorts.get_mut(position(index, COHORTS))?;
        if c.index != index {
            *c = Cohort {
                index,
                judged: false,
                ..Cohort::EMPTY
            };
        }
        Some(c)
    }

    /// The live cohort for a send time. Outcomes older than the ring are dropped.
    fn cohort_at(&mut self, sent_at_us: u64) -> Option<&mut Cohort> {
        let index = slot_of(sent_at_us);
        self.cohorts
            .get_mut(position(index, COHORTS))
            .filter(|c| c.index == index)
    }

    /// Sums `f` over the `count` slots that end before slot `end`.
    fn sum_slots(&self, end: u64, count: u64, f: fn(&Slot) -> u64) -> u64 {
        (1..=count)
            .filter_map(|back| end.checked_sub(back).and_then(|i| self.slot(i)))
            .fold(0u64, |acc, s| acc.saturating_add(f(s)))
    }

    /// Send rate over the 500 ms before slot `end`.
    fn send_rate(&self, end: u64) -> u64 {
        rate_bps(
            self.sum_slots(end, 5, |s| s.sent_bytes),
            SLOT_US.saturating_mul(5),
        )
    }

    /// Best 300 ms delivery rate in the 2 s before slot `end`.
    fn peak_delivery(&self, end: u64) -> u64 {
        let best = (0..18u64)
            .map(|back| self.sum_slots(end.saturating_sub(back), 3, |s| s.acked_bytes))
            .fold(0, u64::max);
        rate_bps(best, SLOT_US.saturating_mul(3))
    }

    fn queue_target(&self) -> u64 {
        self.min_rtt_us
            .unwrap_or(0)
            .saturating_mul(2)
            .max(QUEUE_MIN_US)
    }

    /// Loss over the judged cohorts sent in the last `slots` slots. Outages do not count.
    fn recent_loss_ppm(&self, slots: u64) -> u64 {
        let (mut acked, mut lost) = (0u64, 0u64);
        for h in &self.cohorts {
            if h.judged && h.acked > 0 && self.open_slot.saturating_sub(h.index) <= slots {
                acked = acked.saturating_add(h.acked);
                lost = lost.saturating_add(h.lost);
            }
        }
        mul_div(lost, 1_000_000, acked.saturating_add(lost).max(1))
    }

    fn queue_sign(&self) -> u64 {
        div(self.min_rtt_us.unwrap_or(0), 16).max(QUEUE_SIGN_MIN_US)
    }

    /// Whether the queue has stood for longer than a working controller needs.
    fn queue_persists(&self) -> bool {
        let ignored = self
            .min_rtt_us
            .unwrap_or(0)
            .saturating_mul(IGNORED_PERSIST_RTTS)
            .max(IGNORED_PERSIST_US);
        let patient = self
            .slow_rtt_us
            .saturating_mul(PATIENT_PERSIST_RTTS)
            .max(IGNORED_PERSIST_US);
        self.ignored_credit_us >= ignored || self.queue_credit_us >= patient
    }

    fn standing_queue(&self, slot: &Slot) -> u64 {
        slot.rtt_min_us
            .saturating_sub(self.min_rtt_us.unwrap_or(u64::MAX))
    }

    fn clear_evidence(&mut self) {
        self.queue_credit_us = 0;
        self.ignored_credit_us = 0;
        self.overload_credit_us = 0;
    }

    fn decay(&mut self, elapsed_us: u64) {
        let leak = scale(elapsed_us, LEAK_PM);
        self.queue_credit_us = self.queue_credit_us.saturating_sub(leak);
        self.ignored_credit_us = self.ignored_credit_us.saturating_sub(leak);
        self.overload_credit_us = self.overload_credit_us.saturating_sub(leak);
        self.l4s_credit_us = self.l4s_credit_us.saturating_sub(leak);
        self.press_credit_us = self.press_credit_us.saturating_sub(leak);
    }

    fn evaluate(&mut self, now_us: u64) {
        let current = slot_of(now_us);
        let gap = current.saturating_sub(self.open_slot);
        if gap > MAX_REPLAY_SLOTS {
            self.decay(gap.saturating_mul(SLOT_US));
            self.open_slot = current;
        }
        while self.open_slot < current {
            let index = self.open_slot;
            self.open_slot = index.saturating_add(1);
            if self.window_is_full()
                && let Some(s) = self.slot_mut(index)
            {
                s.blocked = true;
            }
            self.decay(SLOT_US);
            if let Some(slot) = self.slot(index).copied() {
                if slot.sent_bytes > 0 {
                    self.peak_bps = scale(self.peak_bps, PEAK_KEEP_PM);
                    self.window_bytes = scale(self.window_bytes, PEAK_KEEP_PM);
                }
                self.judge_response(&slot);
                self.judge_press(&slot);
                self.judge_queue(&slot, now_us);
                self.judge_l4s(&slot, now_us);
            }
        }
        self.raise_window(current);
        self.judge_cohorts(current, now_us);
        self.check_blackhole(now_us);
        self.step_probe(now_us);
        self.maybe_trip(now_us);
        self.step_clamp(now_us);
        self.step_bleach(now_us);
    }

    fn measure_delivery(&mut self, now_us: u64, wire_bytes: u64) {
        let Some(since) = self.fresh_since_us else {
            self.fresh_since_us = Some(now_us);
            self.fresh_acked = 0;
            return;
        };
        self.fresh_acked = self.fresh_acked.saturating_add(wire_bytes);
        let span = now_us.saturating_sub(since);
        if span >= div(self.srtt_us, 2).max(DELIVERY_SPAN_US) {
            self.peak_bps = self.peak_bps.max(rate_bps(self.fresh_acked, span));
            self.fresh_since_us = None;
        }
    }

    fn raise_window(&mut self, current: u64) {
        // The slots that a round trip touches, as far as they are recorded.
        let count = div(self.srtt_us, SLOT_US)
            .saturating_add(2)
            .min(RECORDED_SLOTS);
        let acked = self.sum_slots(current.saturating_add(1), count, |s| s.acked_bytes);
        self.window_bytes = self.window_bytes.max(acked);
    }

    /// Accumulates time spent pressing against the open envelope. It becomes overload evidence at
    /// the first sign of congestion, before the queue overflows and harms other flows.
    fn judge_press(&mut self, slot: &Slot) {
        if self.presses(slot) {
            self.press_credit_us = self.press_credit_us.saturating_add(SLOT_US);
        }
        let queued = slot.rtt_min_us != u64::MAX && self.standing_queue(slot) > self.queue_sign();
        if self.press_credit_us >= OVERLOAD_TRIP_US && (queued || slot.is_marked()) {
            self.press_credit_us = 0;
            self.overload_credit_us = self.overload_credit_us.max(OVERLOAD_TRIP_US);
            self.overload_since_us = None;
            self.overload_loss_pm = SUSPECT_LOSS_PM;
        }
    }

    /// Accumulates time spent above the queue target.
    fn judge_queue(&mut self, slot: &Slot, now_us: u64) {
        if slot.rtt_min_us == u64::MAX {
            return;
        }
        let end = slot.index.saturating_add(1);
        let sent = self.sum_slots(end, 3, |s| s.sent_bytes);
        let acked = self.sum_slots(end, 3, |s| s.acked_bytes);
        let queue = self.standing_queue(slot);
        let target = self.queue_target();
        if queue > target
            && sent > scale(acked, RUNAWAY_PM)
            && slot.sent_bytes >= OVERLOAD_MIN_LOST_BYTES
        {
            self.add_overload(now_us, SLOT_US, SUSPECT_LOSS_PM);
            if !self.answered {
                self.overload_since_us = None;
            }
        }
        let lossy_queue = scale(self.min_rtt_us.unwrap_or(0), LOSSY_QUEUE_PM);
        let loss_bar = if self.is_steady(end) {
            STEADY_LOSS_PM
        } else {
            LOSSY_LOSS_PM
        };
        let lossy = queue > lossy_queue.max(self.queue_sign())
            && self.min_rtt_us.unwrap_or(0) <= LOSSY_MAX_RTT_US
            && self.recent_loss_ppm(LOSSY_SLOTS) >= loss_bar.saturating_mul(1_000);
        let own_bytes = mul_div(queue, self.peak_bps, 8_000_000);
        let bloated = queue > target && own_bytes > MIN_OWN_QUEUE_BYTES;
        self.queue_stands = bloated || lossy;
        if self.queue_stands {
            self.queue_credit_us = self.queue_credit_us.saturating_add(SLOT_US);
            if !self.answered && self.recent_loss_ppm(LOSSY_SLOTS) >= SOME_LOSS_PPM {
                if sent > scale(acked, EXCESS_PM)
                    && queue > target
                    && rate_bps(slot.sent_bytes, SLOT_US) >= scale(self.ref_bps, RESPONSE_PM)
                {
                    let arrived = mul_div(acked, 1_000, sent.max(1));
                    self.add_overload(now_us, SLOT_US, 1_000u64.saturating_sub(arrived));
                    self.overload_since_us = None;
                }
                self.ignored_credit_us = self.ignored_credit_us.saturating_add(SLOT_US);
            }
        } else {
            self.queue_credit_us = div(self.queue_credit_us, 2);
            self.ignored_credit_us = div(self.ignored_credit_us, 2);
        }
    }

    /// Highest rate that two consecutive active slots both reached, in the second before slot
    /// `end`. A single slot proves nothing: when a sender bursts once per slot length, timing jitter
    /// now and then puts two bursts into one slot, and every later slot would look like a cut.
    fn sustained_peak(&self, end: u64) -> u64 {
        let (mut best, mut last) = (0u64, 0u64);
        for back in (1..=REF_SLOTS).rev() {
            let sent = end
                .checked_sub(back)
                .and_then(|i| self.slot(i))
                .map_or(0, |s| s.sent_bytes);
            if sent > 0 {
                best = best.max(sent.min(last));
                last = sent;
            }
        }
        rate_bps(best, SLOT_US)
    }

    /// Whether the send rate has not moved for a second. A controller that is losing packets does
    /// not hold its rate still.
    fn is_steady(&self, end: u64) -> bool {
        let (mut low, mut high) = (u64::MAX, 0u64);
        for back in 1..=REF_SLOTS {
            let sent = end
                .checked_sub(back)
                .and_then(|i| self.slot(i))
                .map_or(0, |s| s.sent_bytes);
            low = low.min(sent);
            high = high.max(sent);
        }
        low.saturating_add(STEADY_SLACK_BYTES) >= scale(high, STEADY_PM)
    }

    /// Whether the sender still sends at about its highest rate since congestion began. One that is
    /// quiet or slower at this moment may be answering.
    fn offends(&self) -> bool {
        let sent = self.sum_slots(self.open_slot, 1, |s| s.sent_bytes);
        rate_bps(sent, SLOT_US) >= scale(self.ref_bps, RESPONSE_PM)
    }

    /// Looks for a lasting rate cut since congestion began. Empty slots say nothing, because the
    /// pauses of a pulsed sender are not an answer.
    fn judge_response(&mut self, slot: &Slot) {
        let end = slot.index.saturating_add(1);
        if self.queue_credit_us == 0 && self.overload_credit_us == 0 {
            // The rate just before congestion is the one to answer from.
            self.ref_bps = self.sustained_peak(slot.index);
            self.cut_slots = 0;
            self.slow_slots = 0;
            self.slow_bytes = 0;
            self.answered = false;
            self.slow_rtt_us = 0;
        }
        self.slow_rtt_us = self.slow_rtt_us.max(self.srtt_us);
        if slot.sent_bytes == 0 {
            return;
        }
        let rate = rate_bps(slot.sent_bytes, SLOT_US);
        self.ref_bps = self.ref_bps.max(rate.min(self.last_active_bps));
        self.last_active_bps = rate;
        let sent = self.sum_slots(end, 3, |s| s.sent_bytes);
        let acked = self.sum_slots(end, 3, |s| s.acked_bytes);
        if rate >= scale(self.ref_bps, RESPONSE_PM) {
            self.cut_slots = 0;
            self.slow_slots = 0;
            self.slow_bytes = 0;
            return;
        }
        let deep = rate < scale(self.ref_bps, RESPONSE_DEEP_PM);
        if deep || sent <= scale(acked, RESPONSE_EXCESS_PM) {
            self.cut_slots = self.cut_slots.saturating_add(1);
        } else {
            self.cut_slots = 0;
        }
        self.slow_slots = self.slow_slots.saturating_add(1);
        self.slow_bytes = self.slow_bytes.saturating_add(slot.sent_bytes);
        let settled = self.slow_slots >= SETTLED_SLOTS;
        let mean = rate_bps(self.slow_bytes, self.slow_slots.saturating_mul(SLOT_US));
        if self.cut_slots >= RESPONSE_SLOTS
            || (settled && mean < scale(self.ref_bps, SETTLED_DEEP_PM))
        {
            self.answered = true;
            self.ref_bps = rate;
            self.cut_slots = 0;
            self.slow_slots = 0;
            self.slow_bytes = 0;
            self.queue_credit_us = self.queue_credit_us.min(SLOT_US);
            self.ignored_credit_us = 0;
            self.overload_credit_us = 0;
            self.l4s_credit_us = 0;
        } else if settled {
            // Slower than before, but still sending more than arrives: this is its rate now.
            // Evidence starts again.
            self.ref_bps = rate;
            self.slow_slots = 0;
            self.slow_bytes = 0;
            self.ignored_credit_us = 0;
            self.overload_credit_us = 0;
        }
    }

    /// Accumulates time in which the sender ignores CE marks: it sends far above the rate of a
    /// scalable sender at this marking level, or presses against the envelope of a marked sender.
    fn judge_l4s(&mut self, slot: &Slot, now_us: u64) {
        let end = slot.index.saturating_add(1);
        let ect1 = self.sum_slots(end, 5, |s| s.ect1_bytes);
        if ect1 < L4S_MIN_ECT1_BYTES {
            return;
        }
        let ce = self.sum_slots(end, 5, |s| s.ce_bytes);
        let ce_ppm = mul_div(ce, 1_000_000, ect1);
        let fair = prague_bps(self.srtt_us, ce_ppm);
        let excessive =
            ce_ppm >= L4S_MIN_CE_PPM && self.send_rate(end) > fair.saturating_mul(L4S_EXCESS);
        if !excessive && !(slot.is_marked() && self.presses(slot)) {
            return;
        }
        self.l4s_credit_us = self.l4s_credit_us.saturating_add(SLOT_US);
        if self.l4s_credit_us >= L4S_TRIP_US && self.offends() {
            self.l4s_credit_us = 0;
            // A scalable sender that ignores marks for this long has failed the only test that
            // matters, so no probe is needed.
            self.probe = None;
            self.enter_clamp(now_us, self.peak_delivery(end));
            self.bleach_until_us = Some(now_us.saturating_add(self.bleach_len_us));
            self.bleach_len_us = self.bleach_len_us.saturating_mul(2).min(BLEACH_MAX_US);
        }
    }

    /// Judges each send cohort once all of its packets are accounted for.
    fn judge_cohorts(&mut self, current: u64, now_us: u64) {
        // A sender well below the capacity it has seen cannot cause this much loss by itself.
        let major = if self.clamp.is_none() {
            scale(self.peak_bps, OVERLOAD_MAJOR_PM)
        } else {
            0
        };
        let (mut credit, mut worst) = (0u64, 0u64);
        for c in &mut self.cohorts {
            let resolved = c.acked.saturating_add(c.lost);
            if c.judged || c.index >= current || resolved < c.sent {
                continue;
            }
            c.judged = true;
            let loss_pm = mul_div(c.lost, 1_000, resolved.max(1));
            // A cohort with no arrivals is an outage, not an overload.
            if c.acked > 0
                && loss_pm > OVERLOAD_LOSS_PM
                && c.lost_bytes >= OVERLOAD_MIN_LOST_BYTES
                && rate_bps(c.sent_bytes, SLOT_US) >= major
            {
                credit = credit.saturating_add(SLOT_US);
                worst = worst.max(loss_pm);
            }
        }
        if credit > 0 {
            self.add_overload(now_us, credit, worst);
        }
    }

    fn add_overload(&mut self, now_us: u64, credit_us: u64, loss_pm: u64) {
        if self.overload_credit_us == 0 {
            self.overload_since_us = Some(now_us);
        }
        self.overload_credit_us = self.overload_credit_us.saturating_add(credit_us);
        self.overload_loss_pm = loss_pm;
    }

    fn active_slots(&self) -> u64 {
        self.sum_slots(self.open_slot.saturating_add(1), 20, |s| {
            u64::from(s.sent_bytes > 0 || s.blocked)
        })
    }

    fn check_blackhole(&mut self, now_us: u64) {
        let Some(since) = self.unacked_since_us else {
            return;
        };
        let timeout = self.srtt_us.saturating_mul(4).max(BLACKHOLE_US);
        if !self.blackhole
            && self.unacked_packets >= BLACKHOLE_MIN_PACKETS
            && now_us.saturating_sub(since) > timeout
            && self.active_slots() >= BLACKHOLE_ACTIVE_SLOTS
        {
            self.blackhole = true;
            self.probe = None;
        }
    }

    fn maybe_trip(&mut self, now_us: u64) {
        if self.probe.is_some() || self.blackhole {
            return;
        }
        if self.clamp.is_none() && !self.offends() {
            return;
        }
        let grace = if self.answered {
            self.slow_rtt_us.saturating_mul(PATIENT_PERSIST_RTTS)
        } else {
            scale(self.srtt_us, 1_500).saturating_add(RESPONSE_GRACE_US)
        };
        let trigger = if self.overload_credit_us >= OVERLOAD_TRIP_US
            && self
                .overload_since_us
                .is_none_or(|since| now_us.saturating_sub(since) >= grace)
        {
            Trigger::Overload
        } else if self.queue_stands && self.queue_persists() {
            Trigger::Queue
        } else {
            return;
        };
        let end = slot_of(now_us);
        let base_bps = self.peak_delivery(end);
        if self.clamp.is_some() {
            // Overloading even at the ceiling means the path got slower: restart from what it
            // delivers now. A standing queue is already handled by the clamp's own steps.
            if trigger == Trigger::Overload {
                self.enter_clamp(now_us, base_bps);
            }
            self.queue_credit_us = 0;
            self.ignored_credit_us = 0;
            return;
        }
        if now_us < self.exempt_until_us && self.send_rate(end) <= self.exempt_bps {
            return;
        }
        let span = self.min_rtt_us.unwrap_or(0).min(PROBE_MAX_US);
        self.probe = Some(Probe {
            trigger,
            cap_bps: scale(base_bps, PROBE_RATE_PM).max(FLOOR_BPS),
            base_bps,
            span_us: scale(span, 1_500).clamp(PROBE_MIN_US, PROBE_MAX_US),
            armed_us: now_us,
            hold: trigger == Trigger::Overload
                || self.recent_loss_ppm(LOSSY_SLOTS) >= LOSSY_LOSS_PM.saturating_mul(1_000),
            start_us: None,
            released: false,
            sent: 0,
            sent_bytes: 0,
            acked: 0,
            lost: 0,
            late_acked: 0,
            late_lost: 0,
            n: 0,
            sum_x: 0,
            sum_y: 0,
            sum_xx: 0,
            sum_xy: 0,
            sum_yy: 0,
            last_queue_us: 0,
        });
    }

    fn step_probe(&mut self, now_us: u64) {
        let Some(p) = self.probe.as_mut() else {
            return;
        };
        let end = p.start_us.map(|s| s.saturating_add(p.span_us));
        let ended = end.is_some_and(|e| now_us >= e);
        // A suspected flood stays capped until the verdict.
        p.released = ended && !p.hold;
        let resolved = ended && p.acked.saturating_add(p.lost) >= p.sent;
        let deadline = end
            .unwrap_or(p.armed_us)
            .saturating_add(self.srtt_us.saturating_mul(2))
            .saturating_add(PROBE_TIMEOUT_US);
        if !resolved && now_us <= deadline {
            return;
        }
        let p = *p;
        self.probe = None;
        let verdict = p.verdict(self.overload_loss_pm, self.queue_target());
        self.last_verdict = Some(verdict);
        match verdict {
            Verdict::Causal => self.enter_clamp(now_us, p.base_bps),
            Verdict::External => {
                let rate = self.send_rate(slot_of(now_us)).max(p.base_bps);
                if p.trigger == Trigger::Queue {
                    self.exempt_until_us = now_us.saturating_add(self.exempt_len_us);
                    self.exempt_len_us = self.exempt_len_us.saturating_mul(2).min(EXEMPT_MAX_US);
                } else {
                    self.exempt_until_us = now_us.saturating_add(EXEMPT_OVERLOAD_US);
                }
                self.exempt_bps = scale(rate, EXEMPT_HEADROOM_PM);
                self.clear_evidence();
                self.inconclusive = 0;
            }
            Verdict::Inconclusive => {
                self.inconclusive = self.inconclusive.saturating_add(1);
                if self.inconclusive >= MAX_INCONCLUSIVE {
                    self.enter_clamp(now_us, p.base_bps);
                } else {
                    self.queue_credit_us = div(self.queue_credit_us, 2);
                    self.ignored_credit_us = div(self.ignored_credit_us, 2);
                    self.overload_credit_us = div(self.overload_credit_us, 2);
                }
            }
        }
    }

    fn enter_clamp(&mut self, now_us: u64, proven_bps: u64) {
        if self.clamp.is_none() {
            if now_us.saturating_sub(self.clamp_ended_us) > FORGET_US {
                self.clamp_count = 0;
            }
            self.clamp_count = self.clamp_count.saturating_add(1);
        }
        self.inconclusive = 0;
        self.clear_evidence();
        let doublings = u32::try_from(self.clamp_count.saturating_sub(1))
            .unwrap_or(TRIAL_MAX_DOUBLINGS)
            .min(TRIAL_MAX_DOUBLINGS);
        let trial_us = self.clamp.map_or_else(
            || now_us.saturating_add(TRIAL_US.saturating_mul(2u64.saturating_pow(doublings))),
            |c| c.trial_us,
        );
        self.clamp = Some(Clamp {
            ceiling_bps: scale(proven_bps, SHARE_PM).max(FLOOR_BPS),
            proven_bps,
            next_step_us: now_us
                .saturating_add(CLAMP_STEP_US)
                .saturating_add(self.srtt_us),
            pegged_us: now_us,
            trial_us,
        });
    }

    /// The clamp never cuts below a TCP-friendly rate or a fixed share of proven delivery.
    fn clamp_floor(&self, c: &Clamp) -> u64 {
        let loss_ppm = self.recent_loss_ppm(40);
        let friendly = tfrc_bps(self.srtt_us, loss_ppm).min(div(c.proven_bps, 2));
        scale(c.proven_bps, SHARE_PM).max(friendly).max(FLOOR_BPS)
    }

    fn step_clamp(&mut self, now_us: u64) {
        let Some(mut c) = self.clamp else {
            return;
        };
        let last = self
            .slot(self.open_slot.saturating_sub(1))
            .copied()
            .unwrap_or(Slot::EMPTY);
        if rate_bps(last.sent_bytes, SLOT_US) > scale(c.ceiling_bps, PEGGED_PM) {
            c.pegged_us = now_us;
        }
        let hold = EXIT_HOLD_US.saturating_mul(self.clamp_count.clamp(1, 6));
        if now_us.saturating_sub(c.pegged_us) > hold || now_us >= c.trial_us {
            self.clamp = None;
            self.clamp_ended_us = now_us;
            self.clear_evidence();
            return;
        }
        if now_us >= c.next_step_us && last.rtt_min_us != u64::MAX {
            let queue = self.standing_queue(&last);
            let target = self.queue_target();
            let lossy = queue > self.queue_sign()
                && self.recent_loss_ppm(CLAMP_LOSS_SLOTS) >= CLAMP_LOSS_PM.saturating_mul(1_000);
            if queue > target || lossy {
                let floor = self.clamp_floor(&c).min(c.ceiling_bps);
                c.ceiling_bps = scale(c.ceiling_bps, CLAMP_DOWN_PM).max(floor);
            } else if queue < div(target, 2) {
                let growth = if c.ceiling_bps < div(c.proven_bps, 2) {
                    CLAMP_UP_PM
                } else {
                    CLAMP_CREEP_PM
                };
                c.ceiling_bps = scale(c.ceiling_bps, growth);
            }
            c.next_step_us = now_us.saturating_add(CLAMP_STEP_US);
        }
        self.clamp = Some(c);
    }

    /// Bleaching ends by itself, unless the sender is limited for another reason.
    fn step_bleach(&mut self, now_us: u64) {
        if self.bleach_until_us.is_some_and(|until| now_us >= until)
            && self.clamp.is_none()
            && self.probe.is_none()
        {
            self.bleach_until_us = None;
        }
    }
}

impl Probe {
    fn contains(&self, at_us: u64) -> bool {
        self.start_us
            .is_some_and(|s| at_us >= s && at_us < s.saturating_add(self.span_us))
    }

    fn on_send(&mut self, now_us: u64, wire_bytes: u64) {
        if self.start_us.is_none() {
            self.start_us = Some(now_us);
        }
        if self.contains(now_us) {
            self.sent = self.sent.saturating_add(1);
            self.sent_bytes = self.sent_bytes.saturating_add(wire_bytes);
        }
    }

    fn is_late(&self, at_us: u64) -> bool {
        self.start_us
            .is_some_and(|s| at_us >= s.saturating_add(div(self.span_us, 2)))
    }

    fn on_loss(&mut self, sent_at_us: u64) {
        if self.contains(sent_at_us) {
            self.lost = self.lost.saturating_add(1);
            if self.is_late(sent_at_us) {
                self.late_lost = self.late_lost.saturating_add(1);
            }
        }
    }

    fn on_ack(&mut self, sent_at_us: u64, queue_us: u64) {
        if !self.contains(sent_at_us) {
            return;
        }
        self.acked = self.acked.saturating_add(1);
        if self.is_late(sent_at_us) {
            self.late_acked = self.late_acked.saturating_add(1);
        }
        self.last_queue_us = queue_us;
        if self.n >= PROBE_MAX_SAMPLES {
            return;
        }
        let x = div(sent_at_us.saturating_sub(self.start_us.unwrap_or(0)), 1_000);
        let y = div(queue_us, 1_000).min(5_000);
        self.n = self.n.saturating_add(1);
        self.sum_x = self.sum_x.saturating_add(x);
        self.sum_y = self.sum_y.saturating_add(y);
        self.sum_xx = self.sum_xx.saturating_add(x.saturating_mul(x));
        self.sum_xy = self.sum_xy.saturating_add(x.saturating_mul(y));
        self.sum_yy = self.sum_yy.saturating_add(y.saturating_mul(y));
    }

    fn verdict(&self, base_loss_pm: u64, queue_target_us: u64) -> Verdict {
        match self.trigger {
            Trigger::Queue => self.queue_verdict(queue_target_us),
            Trigger::Overload => self.loss_verdict(base_loss_pm),
        }
    }

    /// Did cutting our rate remove the loss? Compares the probe's loss with 60% of the previous
    /// loss, using a two-sigma binomial interval.
    fn loss_verdict(&self, base_loss_pm: u64) -> Verdict {
        let late = self.late_acked.saturating_add(self.late_lost);
        // A pulse that ends early leaves no late packets, so use everything it sent.
        let (lost, n) = if late >= PROBE_MIN_SAMPLES {
            (self.late_lost, late)
        } else {
            (self.lost, self.acked.saturating_add(self.lost))
        };
        if n < PROBE_MIN_SAMPLES {
            return Verdict::Inconclusive;
        }
        let p = mul_div(lost, 1_000, n);
        let variance = div(p.saturating_mul(1_000u64.saturating_sub(p)), n);
        let margin = isqrt(variance).saturating_mul(2);
        let bar = scale(base_loss_pm, 600);
        if p.saturating_add(margin) < bar {
            Verdict::Causal
        } else if p > bar.saturating_add(margin) {
            Verdict::External
        } else {
            Verdict::Inconclusive
        }
    }

    /// How fast did the queue drain? In a saturated FIFO, sending a fraction `f` below our
    /// delivery rate drains the queue at `f * share` seconds per second, where `share` is our
    /// part of the bottleneck. A least-squares slope gives the share and its two-sigma interval.
    fn queue_verdict(&self, queue_target_us: u64) -> Verdict {
        if self.n < PROBE_MIN_SAMPLES {
            return Verdict::Inconclusive;
        }
        if self.last_queue_us < div(queue_target_us, 4) {
            return Verdict::Causal;
        }
        let sent_bps = rate_bps(self.sent_bytes, self.span_us);
        let cut_pm = 1_000u64.saturating_sub(mul_div(sent_bps, 1_000, self.base_bps.max(1)));
        if cut_pm < 200 {
            return Verdict::Inconclusive;
        }
        let n = self.n;
        let sxx = n
            .saturating_mul(self.sum_xx)
            .saturating_sub(self.sum_x.saturating_mul(self.sum_x));
        let syy = n
            .saturating_mul(self.sum_yy)
            .saturating_sub(self.sum_y.saturating_mul(self.sum_y));
        // Positive when the queue drains.
        let sxy = self
            .sum_x
            .saturating_mul(self.sum_y)
            .saturating_sub(n.saturating_mul(self.sum_xy));
        let slope_pm = mul_div(sxy, 1_000, sxx.max(1)).min(2_000);
        let explained = mul_div(slope_pm, sxy, 1_000);
        let residual = div(syy.saturating_sub(explained), n.saturating_sub(2).max(1));
        let margin = isqrt(mul_div(residual, 1_000_000, sxx.max(1))).saturating_mul(2);

        let share = mul_div(slope_pm, 1_000, cut_pm);
        let spread = mul_div(margin, 1_000, cut_pm);
        if share.saturating_sub(spread) > DOMINANT_PM {
            Verdict::Causal
        } else if share.saturating_add(spread) < DOMINANT_PM {
            Verdict::External
        } else {
            Verdict::Inconclusive
        }
    }
}
