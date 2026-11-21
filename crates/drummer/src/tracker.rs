//! The drummer's beat tracker: its own clock, bent toward the player.
//!
//! Two layers (see `docs/tracker.md` for the reasoning and what did not work):
//!
//! * **Perception**: a two-state Kalman filter (time of a reference beat, beat period) that
//!   follows the *player*. Onsets are matched to the nearest beat of its prediction; only
//!   onsets near a beat (bass within `window_bass`, piano within `window_piano` of a beat)
//!   update it, so off-beat comping, swung eighths and bossa syncopation do not drag the phase.
//!   Bass outweighs piano through a smaller measurement noise and a larger evidence weight.
//! * **Action**: the drummer's own clock (period `P_d`, next beat time). Each next beat is
//!   planned as `base + alpha * (player_prediction - base)` with
//!   `base = last + P_d + bend * (Q - P_d)` (phase correction plus a temporary bend toward
//!   the player's tempo `Q`), re-planned on every onset until it is less than `commit_s` away.
//!   `P_d` itself adopts `Q` slowly (`beta_slow`) and fast (`beta_fast`) only once a tempo
//!   difference has persisted for `persist_beats`, so one rushed bar bends the drummer but does
//!   not move its tempo, while a tempo the player sticks at is adopted within a few bars. All
//!   gains come from one `Follow` control (0 = hold my tempo, 1 = follow closely).
//!
//! A state machine decides whether the drummer plays: `Locked` (playing, following),
//! `Searching` (playing at the held tempo, not following), `Lost` (silent) and `Reacquiring`
//! (a tempo has been found again; silent until the next downbeat). Tempo induction from
//! scratch (a period x phase search over recent onsets, then a least-squares refit) runs while
//! `Searching` or `Lost`.
//!
//! Everything is causal and driven by event times only (onsets and the clock's own beats are
//! processed in sample order), so the output does not depend on how the host splits blocks.
//! No allocation: all buffers are fixed arrays.

use crate::route::Role;

/// What the tracker is doing; only `Locked` and `Searching` are audible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackState {
    Locked,
    Searching,
    Lost,
    Reacquiring,
}

impl TrackState {
    pub fn as_str(self) -> &'static str {
        match self {
            TrackState::Locked => "locked",
            TrackState::Searching => "searching",
            TrackState::Lost => "lost",
            TrackState::Reacquiring => "reacquiring",
        }
    }
    pub fn code(self) -> u8 {
        match self {
            TrackState::Locked => 0,
            TrackState::Searching => 1,
            TrackState::Lost => 2,
            TrackState::Reacquiring => 3,
        }
    }
    pub fn from_code(c: u8) -> Self {
        match c {
            0 => TrackState::Locked,
            1 => TrackState::Searching,
            2 => TrackState::Lost,
            _ => TrackState::Reacquiring,
        }
    }
    pub fn from_name(s: &str) -> Option<Self> {
        Some(match s {
            "locked" => TrackState::Locked,
            "searching" => TrackState::Searching,
            "lost" => TrackState::Lost,
            "reacquiring" => TrackState::Reacquiring,
            _ => return None,
        })
    }
    pub fn audible(self) -> bool {
        matches!(self, TrackState::Locked | TrackState::Searching)
    }
}

/// One input note-on that counts for tracking (cues are filtered out before).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Onset {
    /// Absolute sample time.
    pub sample: u64,
    pub role: Role,
    pub key: u8,
    /// 0..1.
    pub velocity: f32,
}

/// The start prior from the host transport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prior {
    pub tempo_bpm: f64,
    /// Position in the bar at the start sample, in beats (`0 <= bar_phase < bar_beats`).
    pub bar_phase: f64,
    pub bar_beats: f64,
}

/// One beat of the drummer's clock (audible or not).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BeatInfo {
    pub sample: u64,
    /// Beat number counted from the start (monotonic).
    pub index: i64,
    /// Beat within the bar, 0 = downbeat.
    pub bar_pos: u32,
    /// The drummer's own beat period (s).
    pub period_s: f64,
    /// The perceived player beat period (s).
    pub player_period_s: f64,
    /// Drummer beat time minus the perceived player beat time (s); positive = drummer late.
    pub phase_err_s: f64,
    pub confidence: f32,
    pub state: TrackState,
    pub audible: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrackerEvent {
    Beat(BeatInfo),
    State {
        sample: u64,
        from: TrackState,
        to: TrackState,
    },
}

/// The drummer's correction gains (action layer).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gains {
    /// Fraction of the gap to the player's predicted beat closed per beat (phase correction).
    pub alpha: f64,
    /// Fraction of the player's tempo deviation bent into the next interval, not adopted.
    pub bend: f64,
    /// Per-beat adoption of the player's period, always on.
    pub beta_slow: f64,
    /// Extra per-beat adoption once a tempo difference has persisted.
    pub beta_fast: f64,
    /// Beats a tempo difference (smoothed, beyond `dead_rel`) must persist for fast adoption.
    pub persist_beats: u32,
    /// Relative tempo difference that counts as "different".
    pub dead_rel: f64,
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

impl Gains {
    /// `follow` 0 = hold my tempo, 1 = follow closely.
    pub fn from_follow(follow: f64) -> Self {
        let f = if follow.is_finite() {
            follow.clamp(0.0, 1.0)
        } else {
            0.5
        };
        Gains {
            alpha: lerp(0.2, 0.8, f),
            bend: lerp(0.1, 0.8, f),
            beta_slow: lerp(0.0, 0.08, f),
            beta_fast: lerp(0.12, 0.4, f),
            persist_beats: lerp(9.0, 3.0, f).round() as u32,
            dead_rel: 0.025,
        }
    }

    /// No correction at all: a free-running clock (used to prove the evaluation discriminates).
    pub const ZERO: Gains = Gains {
        alpha: 0.0,
        bend: 0.0,
        beta_slow: 0.0,
        beta_fast: 0.0,
        persist_beats: u32::MAX,
        dead_rel: 0.025,
    };
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackerConfig {
    pub gains: Gains,
    /// Measurement noise of a bass / piano onset around the player's beat (s).
    pub sigma_bass: f64,
    pub sigma_piano: f64,
    /// Evidence weight of a matched bass / piano onset.
    pub weight_bass: f64,
    pub weight_piano: f64,
    /// Match windows around a predicted beat, in beats.
    pub window_bass: f64,
    pub window_piano: f64,
    /// Kalman process noise per beat: phase (s) and relative period.
    pub phase_noise: f64,
    pub period_noise: f64,
    /// Prior uncertainty of the host tempo (relative) and phase (s) at start.
    pub prior_period_rel: f64,
    pub prior_phase_s: f64,
    /// Notes of the same role closer than this to the previous one are one event (chords).
    pub chord_merge_s: f64,
    pub min_period_s: f64,
    pub max_period_s: f64,
    /// A planned beat closer than this is committed (no more re-planning).
    pub commit_s: f64,
    /// Beat evidence over the last 8 beats that counts as full support.
    pub support_full: f64,
    pub lock_conf: f64,
    pub search_conf: f64,
    pub reacq_conf: f64,
    /// Searching this many beats (weak evidence; doubt decays by a quarter per confident
    /// Locked beat) gives up.
    pub lost_after_search: u32,
    /// Strongly erratic evidence for this many beats gives up.
    pub lost_after_erratic: u32,
    /// No onset at all for this many drummer beats gives up (the player stopped).
    pub lost_after_silence: f64,
    /// Allow tempo induction from scratch while Searching / Lost.
    pub induction: bool,
    /// Induction score cost of a candidate tempo one octave from the host tempo latched at start.
    pub ind_octave_cost: f64,
    /// Induction score cost of a beat without a bass note (when there is bass at all).
    pub ind_bassless_cost: f64,
    /// Agreeing inductions needed before re-entry...
    pub ind_agree: u32,
    /// ...spanning at least this many beats.
    pub ind_span_beats: f64,
    /// Share of bass notes half a beat off the clock (EMA) above which the phase is suspect.
    pub half_suspect: f64,
    /// Allow leaving `Locked` at all (false: never give up; used to prove the harness discriminates).
    pub state_machine: bool,
}

impl TrackerConfig {
    pub fn new(follow: f64) -> Self {
        TrackerConfig {
            gains: Gains::from_follow(follow),
            sigma_bass: 0.022,
            sigma_piano: 0.035,
            weight_bass: 1.0,
            weight_piano: 0.5,
            window_bass: 0.22,
            window_piano: 0.12,
            phase_noise: 0.004,
            period_noise: 0.012,
            prior_period_rel: 0.10,
            prior_phase_s: 0.03,
            chord_merge_s: 0.035,
            min_period_s: 60.0 / 240.0,
            max_period_s: 60.0 / 40.0,
            commit_s: 0.08,
            support_full: 2.5,
            lock_conf: 0.6,
            search_conf: 0.35,
            reacq_conf: 0.7,
            lost_after_search: 8,
            lost_after_erratic: 4,
            lost_after_silence: 6.0,
            induction: true,
            ind_octave_cost: 3.0,
            ind_bassless_cost: 0.7,
            ind_agree: 3,
            ind_span_beats: 2.0,
            half_suspect: 0.55,
            state_machine: true,
        }
    }
}

impl Default for TrackerConfig {
    fn default() -> Self {
        Self::new(0.5)
    }
}

const RING: usize = 64;
const HITS: usize = 16;
/// Induction period grid: min_period * GRID_RATIO^k.
const GRID_RATIO: f64 = 1.02;
const GRID_MAX: usize = 100;
/// Induction looks at this many beats of the candidate period.
const IND_BEATS: f64 = 8.0;
const IND_MAX_ANCHORS: usize = 12;

/// Induction match tolerance in beats: a tenth of a beat, but at least 45 ms (fast tempos)
/// and at most a fifth of a beat.
fn ind_tol(p: f64) -> f64 {
    (0.045 / p).clamp(0.1, 0.2)
}

#[derive(Clone, Copy, Debug, Default)]
struct Ev {
    t: f64,
    w: f64,
    bass: bool,
}

#[derive(Clone, Copy, Debug)]
struct Hyp {
    period: f64,
    /// Time of hypothesis beat 0.
    phase_t: f64,
    /// Hypothesis beat index of the latest matched event.
    j_last: i64,
    /// Hypothesis beat index of a downbeat, when the input says where one is.
    j_down: Option<i64>,
}

/// The tracker. Construct with [`Tracker::new`], then [`Tracker::start`] at transport start.
pub struct Tracker {
    cfg: TrackerConfig,
    sr: f64,
    running: bool,
    state: TrackState,
    heard_onset: bool,
    // Perception (Kalman over the player's beats): beat `k_idx` at `k_tau`, period `k_q`.
    k_tau: f64,
    k_idx: i64,
    k_q: f64,
    p00: f64,
    p01: f64,
    p11: f64,
    // Action (the drummer's clock).
    d_period: f64,
    d_last_t: f64,
    d_next_t: f64,
    d_next_idx: i64,
    bar_len: i64,
    bar_origin: i64,
    // Period adoption.
    disc_ema: f64,
    persist: u32,
    // Evidence.
    hits: [(i64, f64); HITS],
    nis_ema: f64,
    miss_ema: f64,
    instab_ema: f64,
    q_at_last_beat: f64,
    search_beats: u32,
    erratic_beats: u32,
    good_beats: u32,
    entry_idx: i64,
    conf: f64,
    erratic: f64,
    // Chord merging, per role (bass, piano).
    last_onset_t: [f64; 2],
    // Recent events for induction.
    ring: [Ev; RING],
    ring_head: usize,
    ring_len: usize,
    last_induction_t: f64,
    /// Last induced hypothesis (period, phase, when) and how many in a row agreed with it.
    ind_last: Option<(f64, f64, f64)>,
    ind_agree: u32,
    ind_since: f64,
    ind_stray: bool,
    /// Share of recent bass notes half a beat off the perceived beat.
    half_ema: f64,
    /// Accumulated Searching beats (see `lost_after_search`).
    doubt: f64,
    /// Reference tempo for octave choice: the host tempo, then the last locked tempo.
    ref_period: f64,
    /// The host tempo latched at start (period, seconds).
    host_period: f64,
}

impl Tracker {
    pub fn new(sample_rate: f64, cfg: TrackerConfig) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        Tracker {
            cfg,
            sr,
            running: false,
            state: TrackState::Lost,
            heard_onset: false,
            k_tau: 0.0,
            k_idx: 0,
            k_q: 0.5,
            p00: 0.0,
            p01: 0.0,
            p11: 0.0,
            d_period: 0.5,
            d_last_t: 0.0,
            d_next_t: 0.0,
            d_next_idx: 0,
            bar_len: 4,
            bar_origin: 0,
            disc_ema: 0.0,
            persist: 0,
            hits: [(i64::MIN, 0.0); HITS],
            nis_ema: 1.0,
            miss_ema: 0.0,
            instab_ema: 0.0,
            q_at_last_beat: 0.5,
            search_beats: 0,
            erratic_beats: 0,
            good_beats: 0,
            entry_idx: 0,
            conf: 0.0,
            erratic: 0.0,
            last_onset_t: [f64::NEG_INFINITY; 2],
            ring: [Ev::default(); RING],
            ring_head: 0,
            ring_len: 0,
            last_induction_t: f64::NEG_INFINITY,
            ind_last: None,
            ind_agree: 0,
            ind_since: 0.0,
            ind_stray: false,
            half_ema: 0.0,
            doubt: 0.0,
            ref_period: 0.5,
            host_period: 0.5,
        }
    }

    pub fn config(&self) -> &TrackerConfig {
        &self.cfg
    }

    /// Change the correction gains (the `Follow` control) without touching any other state.
    pub fn set_gains(&mut self, g: Gains) {
        self.cfg.gains = g;
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn state(&self) -> TrackState {
        self.state
    }

    pub fn period_s(&self) -> f64 {
        self.d_period
    }

    pub fn confidence(&self) -> f64 {
        self.conf
    }

    fn clamp_period(&self, p: f64) -> f64 {
        if p.is_finite() {
            p.clamp(self.cfg.min_period_s, self.cfg.max_period_s)
        } else {
            0.5
        }
    }

    fn reset_common(&mut self, bar_beats: f64) {
        self.running = true;
        self.heard_onset = false;
        self.bar_len = if bar_beats.is_finite() && bar_beats >= 1.0 {
            (bar_beats.round() as i64).max(1)
        } else {
            4
        };
        self.disc_ema = 0.0;
        self.persist = 0;
        self.hits = [(i64::MIN, 0.0); HITS];
        self.nis_ema = 1.0;
        self.miss_ema = 0.0;
        self.half_ema = 0.0;
        self.instab_ema = 0.0;
        self.search_beats = 0;
        self.erratic_beats = 0;
        self.good_beats = 0;
        self.last_onset_t = [f64::NEG_INFINITY; 2];
        self.ring_len = 0;
        self.ring_head = 0;
        self.last_induction_t = f64::NEG_INFINITY;
        self.ind_last = None;
        self.ind_agree = 0;
        self.doubt = 0.0;
        self.erratic = 0.0;
    }

    /// Start (or restart) at absolute sample `at_sample` from the host prior: the drummer plays
    /// (`Locked`) from the next beat boundary at the host tempo.
    pub fn start(&mut self, at_sample: u64, prior: Prior) {
        let tempo = if prior.tempo_bpm.is_finite() && prior.tempo_bpm > 1.0 {
            prior.tempo_bpm
        } else {
            120.0
        };
        let bar_beats = if prior.bar_beats.is_finite() && prior.bar_beats >= 1.0 {
            prior.bar_beats
        } else {
            4.0
        };
        let phase = if prior.bar_phase.is_finite() {
            prior.bar_phase.rem_euclid(bar_beats)
        } else {
            0.0
        };
        self.reset_common(bar_beats);
        let q = self.clamp_period(60.0 / tempo);
        let t0 = at_sample as f64 / self.sr;
        let first_idx = phase.ceil() as i64;
        let first_t = t0 + (first_idx as f64 - phase) * q;
        self.k_q = q;
        self.k_idx = first_idx;
        self.k_tau = first_t;
        self.p00 = self.cfg.prior_phase_s * self.cfg.prior_phase_s;
        self.p01 = 0.0;
        self.p11 = (self.cfg.prior_period_rel * q).powi(2);
        self.d_period = q;
        self.d_next_idx = first_idx;
        self.d_next_t = first_t;
        self.d_last_t = first_t - q;
        self.bar_origin = 0;
        self.q_at_last_beat = q;
        self.ref_period = q;
        self.host_period = q;
        // Trust the host at start: full support for the beats "before" the first.
        for i in 1..=8 {
            self.add_hit(first_idx - i, 1.0);
        }
        self.conf = 1.0;
        self.state = TrackState::Locked;
    }

    /// Start with no usable prior: silent until a tempo is induced from the input.
    pub fn start_lost(&mut self, at_sample: u64, ref_tempo_bpm: f64, bar_beats: f64) {
        self.start(
            at_sample,
            Prior {
                tempo_bpm: ref_tempo_bpm,
                bar_phase: 0.0,
                bar_beats,
            },
        );
        self.hits = [(i64::MIN, 0.0); HITS];
        self.conf = 0.0;
        self.state = TrackState::Lost;
        self.heard_onset = true;
    }

    pub fn stop(&mut self) {
        self.running = false;
    }

    fn pred(&self, n: i64) -> f64 {
        self.k_tau + (n - self.k_idx) as f64 * self.k_q
    }

    fn add_hit(&mut self, idx: i64, v: f64) {
        let slot = &mut self.hits[idx.rem_euclid(HITS as i64) as usize];
        if slot.0 != idx {
            *slot = (idx, 0.0);
        }
        if v > slot.1 {
            slot.1 = v;
        }
    }

    fn hit(&self, idx: i64) -> f64 {
        let slot = self.hits[idx.rem_euclid(HITS as i64) as usize];
        if slot.0 == idx { slot.1 } else { 0.0 }
    }

    fn kalman_predict_to(&mut self, n: i64) {
        if n <= self.k_idx {
            return;
        }
        let d = (n - self.k_idx) as f64;
        self.k_tau += d * self.k_q;
        self.p00 += 2.0 * d * self.p01 + d * d * self.p11 + d * self.cfg.phase_noise.powi(2);
        self.p01 += d * self.p11;
        self.p11 += d * (self.cfg.period_noise * self.k_q).powi(2);
        self.k_idx = n;
    }

    fn kalman_update(&mut self, z: f64, r: f64) {
        let nu = z - self.k_tau;
        let s = self.p00 + r;
        let k0 = self.p00 / s;
        let k1 = self.p01 / s;
        self.k_tau += k0 * nu;
        self.k_q = self.clamp_period(self.k_q + k1 * nu);
        let (p00, p01, p11) = (self.p00, self.p01, self.p11);
        self.p00 = ((1.0 - k0) * p00).max(1e-8);
        self.p01 = (1.0 - k0) * p01;
        self.p11 = (p11 - k1 * p01).max(1e-10);
        // Keep the period uncertainty bounded (a quarter of the period).
        let cap = (0.25 * self.k_q).powi(2);
        if self.p11 > cap {
            self.p11 = cap;
        }
    }

    /// Plan the next beat at time `now`.
    fn plan(&self, now: f64) -> f64 {
        let (alpha, bend) = match self.state {
            TrackState::Locked => (self.cfg.gains.alpha, self.cfg.gains.bend),
            TrackState::Searching => (0.5 * self.cfg.gains.alpha, 0.0),
            // Silent: the clock simply follows the perceived player.
            TrackState::Lost | TrackState::Reacquiring => (1.0, 1.0),
        };
        let base = self.d_last_t + self.d_period + bend * (self.k_q - self.d_period);
        let target = self.pred(self.d_next_idx);
        let t = base + alpha * (target - base);
        t.max(self.d_last_t + 0.5 * self.d_period).max(now)
    }

    fn set_state(&mut self, to: TrackState, t: f64, emit: &mut impl FnMut(TrackerEvent)) {
        if to == self.state {
            return;
        }
        let from = self.state;
        self.state = to;
        if matches!(to, TrackState::Lost | TrackState::Reacquiring) {
            self.doubt = 0.0;
        }
        self.search_beats = 0;
        self.erratic_beats = 0;
        self.good_beats = 0;
        emit(TrackerEvent::State {
            sample: self.to_sample(t),
            from,
            to,
        });
    }

    fn to_sample(&self, t: f64) -> u64 {
        (t * self.sr).round().max(0.0) as u64
    }

    fn next_downbeat_from(&self, idx: i64) -> i64 {
        let off = (idx - self.bar_origin).rem_euclid(self.bar_len);
        if off == 0 {
            idx
        } else {
            idx + self.bar_len - off
        }
    }

    /// Evidence and state machine, evaluated at each beat of the clock.
    fn evaluate(&mut self, idx: i64, t: f64, emit: &mut impl FnMut(TrackerEvent)) {
        let mut support = 0.0;
        for k in 1..=8 {
            support += self.hit(idx - k);
        }
        let instab = self.instab_ema.sqrt();
        let e = ((self.nis_ema - 2.5) / 4.0)
            .max((instab - 0.02) / 0.03)
            .max((self.miss_ema - 0.25) / 0.3)
            // Most bass notes half a beat off: the clock is probably on the off-beat (a
            // bossa line sits near 0.5, a flipped walking line near 1).
            .max((self.half_ema - self.cfg.half_suspect) / 0.15)
            .clamp(0.0, 1.0);
        self.erratic = e;
        self.conf = (support / self.cfg.support_full).min(1.0) * (1.0 - e);
        if !self.cfg.state_machine || !self.heard_onset {
            return;
        }
        let c = self.conf;
        let last = self.last_onset_t[0].max(self.last_onset_t[1]);
        if self.state.audible() && t - last > self.cfg.lost_after_silence * self.d_period {
            // The player stopped: do not play on alone.
            self.set_state(TrackState::Lost, t, emit);
            return;
        }
        match self.state {
            TrackState::Locked => {
                if c < self.cfg.search_conf {
                    self.set_state(TrackState::Searching, t, emit);
                } else {
                    // Doubt decays slowly, so flickering in and out of Searching adds up.
                    self.doubt = (self.doubt - 0.25).max(0.0);
                }
            }
            TrackState::Searching => {
                self.search_beats += 1;
                self.doubt += 1.0;
                if e >= 0.8 {
                    self.erratic_beats += 1;
                } else {
                    self.erratic_beats = 0;
                }
                if c >= self.cfg.lock_conf {
                    self.set_state(TrackState::Locked, t, emit);
                } else if self.erratic_beats >= self.cfg.lost_after_erratic
                    || self.doubt >= self.cfg.lost_after_search as f64
                {
                    self.set_state(TrackState::Lost, t, emit);
                }
            }
            TrackState::Lost => {
                // With induction on, only an induced hypothesis re-enters (onset()); the
                // perceived phase may have wandered while Lost.
                if !self.cfg.induction && c >= self.cfg.reacq_conf && e < 0.3 {
                    self.good_beats += 1;
                } else {
                    self.good_beats = 0;
                }
                if self.good_beats >= 4 {
                    self.entry_idx = self.next_downbeat_from(idx + 1);
                    self.set_state(TrackState::Reacquiring, t, emit);
                }
            }
            TrackState::Reacquiring => {
                if c < 0.4 {
                    self.set_state(TrackState::Lost, t, emit);
                } else if idx >= self.entry_idx {
                    // Enter in time: take the player's tempo and phase as the drummer's.
                    self.d_period = self.k_q;
                    self.disc_ema = 0.0;
                    self.persist = 0;
                    self.set_state(TrackState::Locked, t, emit);
                }
            }
        }
    }

    /// Emit every beat of the clock that falls before absolute sample `until`.
    pub fn advance(&mut self, until: u64, emit: &mut impl FnMut(TrackerEvent)) {
        if !self.running {
            return;
        }
        while self.to_sample(self.d_next_t) < until {
            let t = self.d_next_t;
            let idx = self.d_next_idx;
            self.evaluate(idx, t, emit);
            // Tempo stability of the perceived player, per beat.
            let rel = self.k_q / self.q_at_last_beat - 1.0;
            self.instab_ema += 0.25 * (rel * rel - self.instab_ema);
            self.q_at_last_beat = self.k_q;
            let bar_pos = (idx - self.bar_origin).rem_euclid(self.bar_len) as u32;
            emit(TrackerEvent::Beat(BeatInfo {
                sample: self.to_sample(t),
                index: idx,
                bar_pos,
                period_s: self.d_period,
                player_period_s: self.k_q,
                phase_err_s: t - self.pred(idx),
                confidence: self.conf as f32,
                state: self.state,
                audible: self.state.audible(),
            }));
            // Period adoption.
            match self.state {
                TrackState::Locked => {
                    let g = self.cfg.gains;
                    let disc = self.k_q / self.d_period - 1.0;
                    self.disc_ema += 0.3 * (disc - self.disc_ema);
                    if self.disc_ema.abs() > g.dead_rel {
                        self.persist = self.persist.saturating_add(1);
                    } else {
                        self.persist = 0;
                    }
                    let beta = g.beta_slow
                        + if self.persist >= g.persist_beats {
                            g.beta_fast
                        } else {
                            0.0
                        };
                    self.d_period =
                        self.clamp_period(self.d_period + beta * (self.k_q - self.d_period));
                    self.ref_period = self.d_period;
                }
                TrackState::Searching => {}
                TrackState::Lost | TrackState::Reacquiring => {
                    self.d_period = self.k_q;
                    self.disc_ema = 0.0;
                    self.persist = 0;
                }
            }
            self.d_last_t = t;
            self.d_next_idx = idx + 1;
            self.d_next_t = self.plan(t);
        }
    }

    /// Feed one onset (call in sample order). Beats before it are emitted first.
    pub fn onset(&mut self, o: &Onset, emit: &mut impl FnMut(TrackerEvent)) {
        if !self.running || o.role == Role::Cue {
            return;
        }
        self.advance(o.sample, emit);
        let t = o.sample as f64 / self.sr;
        let bass = o.role == Role::Bass;
        let ri = if bass { 0 } else { 1 };
        if t - self.last_onset_t[ri] < self.cfg.chord_merge_s {
            return;
        }
        self.last_onset_t[ri] = t;
        let w = if bass {
            self.cfg.weight_bass
        } else {
            self.cfg.weight_piano
        };
        self.ring[self.ring_head] = Ev { t, w, bass };
        self.ring_head = (self.ring_head + 1) % RING;
        self.ring_len = (self.ring_len + 1).min(RING);
        self.heard_onset = true;

        // Match against the perceived player's beats.
        let n = self.k_idx + ((t - self.k_tau) / self.k_q).round() as i64;
        if n >= self.k_idx {
            let x = (t - self.pred(n)) / self.k_q;
            let window = if bass {
                self.cfg.window_bass
            } else {
                self.cfg.window_piano
            };
            if x.abs() <= window {
                self.kalman_predict_to(n);
                let sigma = if bass {
                    self.cfg.sigma_bass
                } else {
                    self.cfg.sigma_piano
                };
                let mut r = sigma * sigma;
                let nu = t - self.k_tau;
                let nis = nu * nu / (self.p00 + r);
                if nis > 6.25 {
                    // Soft gate: a far-off match pulls less (Huber-like).
                    r *= nis / 6.25;
                }
                self.kalman_update(t, r);
                self.nis_ema += 0.2 * (nis.min(16.0) - self.nis_ema);
                let g = (-0.5 * (nu / sigma).powi(2)).exp();
                self.add_hit(n, (w * g).min(1.0));
                if bass {
                    self.miss_ema += 0.15 * (0.0 - self.miss_ema);
                    self.half_ema += 0.1 * (0.0 - self.half_ema);
                }
            } else if bass {
                // A bass note off the beat: fine on an eighth (straight or swung: bossa
                // pickups, walking skips, double-time feel), a miss anywhere else.
                let f = x.abs();
                let half = (0.38..=0.5).contains(&f);
                let on_sub = half || (f - 1.0 / 3.0).abs() < 0.06 || (f - 0.25).abs() < 0.06;
                let m = if on_sub { 0.0 } else { 1.0 };
                self.miss_ema += 0.15 * (m - self.miss_ema);
                if half {
                    self.half_ema += 0.1 * (1.0 - self.half_ema);
                }
            }
        }

        // Re-plan the next beat if it is not committed yet.
        if self.d_next_t - t > self.cfg.commit_s {
            self.d_next_t = self.plan(t);
        }

        if self.cfg.induction
            && matches!(self.state, TrackState::Searching | TrackState::Lost)
            && t - self.last_induction_t >= 0.12
        {
            self.last_induction_t = t;
            if let Some(h) = self.induce(t) {
                // Erratic playing produces a different "best" tempo every time; a real one
                // comes back the same. Re-enter only after `ind_agree` agreeing inductions.
                // A hypothesis must keep predicting: agreeing inductions spanning two beats.
                let agrees = self.ind_last.is_some_and(|(p0, ph0, t0)| {
                    let x = (h.phase_t - ph0) / p0;
                    (h.period / p0 - 1.0).abs() < 0.03
                        && (x - x.round()).abs() * p0 < 0.04
                        && t - t0 < 4.0 * p0
                });
                // One stray disagreeing induction (often the octave reading) is forgiven.
                if agrees {
                    self.ind_agree += 1;
                    self.ind_stray = false;
                    self.ind_last = Some((h.period, h.phase_t, t));
                } else if self.ind_agree >= 2 && !self.ind_stray {
                    self.ind_stray = true;
                } else {
                    self.ind_agree = 1;
                    self.ind_stray = false;
                    self.ind_since = t;
                    self.ind_last = Some((h.period, h.phase_t, t));
                }
                if self.ind_agree >= self.cfg.ind_agree
                    && t - self.ind_since >= self.cfg.ind_span_beats * h.period
                {
                    self.ind_agree = 0;
                    self.ind_stray = false;
                    self.ind_last = None;
                    self.reacquire(h, t, emit);
                }
            }
        }
    }

    fn ring_iter(&self) -> impl Iterator<Item = &Ev> {
        // Newest first.
        (0..self.ring_len).map(move |i| &self.ring[(self.ring_head + RING - 1 - i) % RING])
    }

    /// Induction looks at the same stretch of time for every candidate period, so slow
    /// candidates do not win by seeing more events.
    fn ind_window(&self) -> f64 {
        (IND_BEATS * self.ref_period).clamp(2.5, 5.0)
    }

    /// Score a (period, phase) hypothesis over the events of the induction window.
    /// Returns (score, distinct matched beats among the last 8).
    fn score_hyp(&self, now: f64, p: f64, phase_t: f64) -> (f64, u32) {
        let t0 = now - self.ind_window();
        let tol = ind_tol(p);
        let j_now = ((now - phase_t) / p + 0.1).floor() as i64;
        let mut s = 0.0;
        let mut mask: u32 = 0;
        let mut bass_mask: u32 = 0;
        let mut any_bass = false;
        let mut first_back = 0i64;
        let mut later_bass = f64::INFINITY;
        for e in self.ring_iter() {
            if e.t < t0 {
                break;
            }
            any_bass |= e.bass;
            // Durational accent: a bass note followed by a long gap is more likely on the beat
            // than one followed by a short one (the pickup into the beat in a bossa or a
            // straight-eighth bass line). Scales the hit by 0.5..1.
            let accent = if e.bass {
                let ioi = later_bass - e.t;
                later_bass = e.t;
                (ioi / p).clamp(0.5, 1.0)
            } else {
                1.0
            };
            let x = (e.t - phase_t) / p;
            let j = x.round() as i64;
            let r = x - j as f64;
            let back = j_now - j;
            if back > first_back {
                first_back = back;
            }
            if r.abs() <= tol {
                // The bass carries the beat; piano chords on the beat count for less, since
                // straight-eighth comping fits the double tempo just as well.
                let k = if e.bass { accent } else { 0.5 };
                s += k * e.w * (1.0 - (r / tol).powi(2));
                if (0..16).contains(&back) {
                    mask |= 1 << back;
                    if e.bass {
                        bass_mask |= 1 << back;
                    }
                }
            } else {
                // Off the beat: an eighth (straight or swung) costs little, anything else
                // counts against the hypothesis; more for bass.
                let f = r.abs();
                let sub = 0.5 - f <= 0.6 * tol + 0.04 || (f - 1.0 / 3.0).abs() < 0.6 * tol;
                let k = match (e.bass, sub) {
                    (true, true) => 0.1,
                    (true, false) => 0.3,
                    (false, true) => 0.0,
                    (false, false) => 0.15,
                };
                s -= k * e.w;
            }
        }
        let span = first_back.clamp(0, 15) as u32;
        let all = (1u32 << (span + 1)) - 1;
        let empty = (span + 1).saturating_sub((mask & all).count_ones());
        s -= 0.35 * empty as f64;
        if any_bass {
            // Beats without a bass note: walking and straight bass sit on every beat, so a
            // double-tempo reading leaves every other beat bass-less.
            let bassless = (span + 1).saturating_sub((bass_mask & all).count_ones());
            s -= self.cfg.ind_bassless_cost * bassless as f64;
        }
        // Prior: the host tempo, which S set; a candidate an octave away from it costs
        // `ind_octave_cost`. (The last played tempo is a worse anchor: one wrong re-entry
        // would drag the next induction after it.)
        s -= self.cfg.ind_octave_cost * (p / self.host_period).log2().abs();
        (s, (mask & 0xff).count_ones())
    }

    /// Tempo induction from scratch over the recent events. `None` unless a steady tempo
    /// explains them well.
    fn induce(&self, now: f64) -> Option<Hyp> {
        if self.ring_len < 6 {
            return None;
        }
        let mut best: Option<(f64, f64, f64)> = None; // (score, period, phase)
        let mut p = self.cfg.min_period_s;
        let mut k = 0;
        while p <= self.cfg.max_period_s && k < GRID_MAX {
            let t0 = now - self.ind_window();
            let has_bass = self.ring_iter().take_while(|e| e.t >= t0).any(|e| e.bass);
            let mut anchors = 0;
            for a in self.ring_iter() {
                if a.t < t0 || anchors >= IND_MAX_ANCHORS {
                    break;
                }
                if has_bass && !a.bass {
                    continue;
                }
                anchors += 1;
                let (s, _) = self.score_hyp(now, p, a.t);
                if best.is_none_or(|b| s > b.0) {
                    best = Some((s, p, a.t));
                }
            }
            p *= GRID_RATIO;
            k += 1;
        }
        let (_, p, phase) = best?;
        // Refit: weighted least squares of event time against beat number.
        let mut period = p;
        let mut phase_t = phase;
        let mut rms = f64::INFINITY;
        let mut j_last = 0i64;
        let mut j_first = i64::MAX;
        let mut bass_w = 0.0;
        let mut any_bass = false;
        for _ in 0..2 {
            let t0 = now - self.ind_window();
            let (mut sw, mut sj, mut st, mut sjj, mut sjt) = (0.0, 0.0, 0.0, 0.0, 0.0);
            let mut n = 0;
            j_last = i64::MIN;
            j_first = i64::MAX;
            bass_w = 0.0;
            any_bass = false;
            for e in self.ring_iter() {
                if e.t < t0 {
                    break;
                }
                any_bass |= e.bass;
                let x = (e.t - phase_t) / period;
                let j = x.round() as i64;
                if (x - j as f64).abs() > 1.2 * ind_tol(period) {
                    continue;
                }
                let jf = j as f64;
                sw += e.w;
                sj += e.w * jf;
                st += e.w * e.t;
                sjj += e.w * jf * jf;
                sjt += e.w * jf * e.t;
                n += 1;
                j_last = j_last.max(j);
                j_first = j_first.min(j);
                if e.bass {
                    bass_w += e.w;
                }
            }
            if n < 4 {
                return None;
            }
            let den = sw * sjj - sj * sj;
            if den.abs() < 1e-12 {
                return None;
            }
            let b = (sw * sjt - sj * st) / den;
            let a = (st - b * sj) / sw;
            if !(b.is_finite() && a.is_finite()) || (b / p - 1.0).abs() > 0.06 {
                return None;
            }
            period = b;
            phase_t = a;
            let mut ss = 0.0;
            for e in self.ring_iter() {
                if e.t < t0 {
                    break;
                }
                let x = (e.t - phase_t) / period;
                let j = x.round() as i64;
                let r = (x - j as f64) * period;
                if (x - j as f64).abs() <= 1.2 * ind_tol(period) {
                    ss += e.w * r * r;
                }
            }
            rms = (ss / sw).sqrt();
        }
        if period < self.cfg.min_period_s || period > self.cfg.max_period_s {
            return None;
        }
        let (_, matched) = self.score_hyp(now, period, phase_t);
        let recent = phase_t + j_last as f64 * period >= now - 1.5 * period;
        let enough_bass = !any_bass || bass_w >= 2.0;
        if matched < 6 || rms > (0.030f64).min(0.06 * period) || !recent || !enough_bass {
            return None;
        }
        // Downbeat guess: after a silence the first matched event starts a bar; otherwise the
        // old bar count is kept.
        let t_first = phase_t + j_first as f64 * period;
        let prev_t = self
            .ring_iter()
            .find(|e| e.t < t_first - 0.06)
            .map_or(f64::NEG_INFINITY, |e| e.t);
        let j_down = (t_first - prev_t >= (1.0f64).max(1.5 * period)).then_some(j_first);
        Some(Hyp {
            period,
            phase_t,
            j_last,
            j_down,
        })
    }

    fn reacquire(&mut self, h: Hyp, now: f64, emit: &mut impl FnMut(TrackerEvent)) {
        let q = self.clamp_period(h.period);
        // The hypothesis' next beat becomes the clock's next beat number.
        let j_next = ((now - h.phase_t) / q).floor() as i64 + 1;
        let t_next = h.phase_t + j_next as f64 * q;
        let idx_next = self.d_next_idx;
        let to_idx = |j: i64| idx_next - (j_next - j);
        self.k_q = q;
        self.k_idx = to_idx(h.j_last);
        self.k_tau = h.phase_t + h.j_last as f64 * q;
        self.p00 = 0.015f64.powi(2);
        self.p01 = 0.0;
        self.p11 = (0.02 * q).powi(2);
        self.d_period = q;
        self.d_next_t = t_next.max(now);
        self.d_last_t = t_next - q;
        if let Some(j) = h.j_down {
            self.bar_origin = to_idx(j);
        }
        self.ref_period = q;
        // Evidence: the matched beats of the hypothesis.
        self.hits = [(i64::MIN, 0.0); HITS];
        let t0 = now - IND_BEATS * q;
        for i in 0..self.ring_len {
            let e = self.ring[(self.ring_head + RING - 1 - i) % RING];
            if e.t < t0 {
                break;
            }
            let x = (e.t - h.phase_t) / q;
            let j = x.round() as i64;
            if (x - j as f64).abs() <= ind_tol(q) {
                self.add_hit(to_idx(j), e.w.min(1.0));
            }
        }
        self.nis_ema = 1.0;
        self.miss_ema = 0.0;
        self.half_ema = 0.0;
        self.instab_ema = 0.0;
        self.q_at_last_beat = q;
        self.disc_ema = 0.0;
        self.persist = 0;
        self.entry_idx = self.next_downbeat_from(idx_next);
        if self.state == TrackState::Reacquiring {
            return;
        }
        self.set_state(TrackState::Reacquiring, now, emit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 48_000.0;

    fn onset(t: f64, role: Role) -> Onset {
        Onset {
            sample: (t * SR).round() as u64,
            role,
            key: if role == Role::Bass { 40 } else { 64 },
            velocity: 0.7,
        }
    }

    /// Run a tracker over onsets in blocks of `block` samples; collect events.
    fn run(
        cfg: TrackerConfig,
        prior: Prior,
        onsets: &[Onset],
        total: u64,
        block: u64,
    ) -> Vec<TrackerEvent> {
        let mut tr = Tracker::new(SR, cfg);
        tr.start(0, prior);
        let mut out = Vec::new();
        let mut k = 0;
        let mut t = 0;
        while t < total {
            let end = (t + block).min(total);
            while k < onsets.len() && onsets[k].sample < end {
                tr.onset(&onsets[k], &mut |e| out.push(e));
                k += 1;
            }
            tr.advance(end, &mut |e| out.push(e));
            t = end;
        }
        out
    }

    fn prior(bpm: f64) -> Prior {
        Prior {
            tempo_bpm: bpm,
            bar_phase: 0.0,
            bar_beats: 4.0,
        }
    }

    /// Tiny deterministic noise source for tests (xorshift).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
        fn gauss(&mut self) -> f64 {
            let u = self.next().max(1e-12);
            let v = self.next();
            (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
        }
    }

    fn walking(period: f64, beats: usize, jitter: f64, seed: u64) -> Vec<Onset> {
        let mut rng = Rng(seed | 1);
        (0..beats)
            .map(|k| onset(k as f64 * period + jitter * rng.gauss() + 0.03, Role::Bass))
            .filter(|o| o.sample > 0)
            .collect()
    }

    fn beats(v: &[TrackerEvent]) -> Vec<BeatInfo> {
        v.iter()
            .filter_map(|e| match e {
                TrackerEvent::Beat(b) => Some(*b),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn no_input_free_runs_at_the_prior() {
        let v = beats(&run(
            TrackerConfig::default(),
            prior(120.0),
            &[],
            200_000,
            256,
        ));
        let s: Vec<u64> = v.iter().map(|b| b.sample).collect();
        assert_eq!(&s[..5], &[0, 24_000, 48_000, 72_000, 96_000]);
        assert!(v.iter().all(|b| b.state == TrackState::Locked && b.audible));
    }

    #[test]
    fn block_size_invariant() {
        let ons = walking(0.55, 80, 0.015, 7);
        let total = (50.0 * SR) as u64;
        let reference = run(TrackerConfig::default(), prior(120.0), &ons, total, 256);
        for block in [1u64, 13, 64, 1024, 48_000, total] {
            let v = run(TrackerConfig::default(), prior(120.0), &ons, total, block);
            assert_eq!(v, reference, "block {block}");
        }
        assert!(beats(&reference).len() > 60);
    }

    #[test]
    fn deterministic_across_runs() {
        let ons = walking(0.5, 60, 0.02, 3);
        let a = run(TrackerConfig::default(), prior(120.0), &ons, 1_500_000, 512);
        let b = run(TrackerConfig::default(), prior(120.0), &ons, 1_500_000, 512);
        assert_eq!(a, b);
    }

    #[test]
    fn adopts_a_slower_player() {
        // Host says 120, the player walks at 108 (10% slower) from the start.
        let p = 60.0 / 108.0;
        let ons = walking(p, 64, 0.012, 11);
        let v = beats(&run(
            TrackerConfig::default(),
            prior(120.0),
            &ons,
            (36.0 * SR) as u64,
            256,
        ));
        let late: Vec<&BeatInfo> = v.iter().filter(|b| b.sample as f64 / SR > 20.0).collect();
        assert!(!late.is_empty());
        for b in &late {
            assert_eq!(b.state, TrackState::Locked, "{b:?}");
            assert!(
                (b.period_s / p - 1.0).abs() < 0.02,
                "period {} vs {p}",
                b.period_s
            );
        }
    }

    #[test]
    fn zero_gains_do_not_follow() {
        let p = 60.0 / 108.0;
        let ons = walking(p, 64, 0.012, 11);
        let cfg = TrackerConfig {
            gains: Gains::ZERO,
            state_machine: false,
            ..TrackerConfig::default()
        };
        let v = beats(&run(cfg, prior(120.0), &ons, (30.0 * SR) as u64, 256));
        let s: Vec<u64> = v.iter().map(|b| b.sample).collect();
        assert!(
            v.iter()
                .all(|b| (b.period_s - 0.5).abs() < 1e-12 && b.audible)
        );
        assert!(s.windows(2).all(|w| w[1] - w[0] == 24_000));
    }

    #[test]
    fn gives_up_on_silence_and_comes_back() {
        // 16 beats at 120, 12 s of silence, then 24 beats at 100.
        let mut ons = walking(0.5, 16, 0.01, 5);
        let p2 = 0.6;
        let start2 = 8.0 + 12.0;
        let mut rng = Rng(99);
        for k in 0..24 {
            ons.push(onset(
                start2 + k as f64 * p2 + 0.01 * rng.gauss(),
                Role::Bass,
            ));
        }
        let ev = run(
            TrackerConfig::default(),
            prior(120.0),
            &ons,
            (40.0 * SR) as u64,
            256,
        );
        let states: Vec<(u64, TrackState)> = ev
            .iter()
            .filter_map(|e| match e {
                TrackerEvent::State { sample, to, .. } => Some((*sample, *to)),
                _ => None,
            })
            .collect();
        assert!(states.iter().any(|s| s.1 == TrackState::Lost), "{states:?}");
        let b = beats(&ev);
        let back: Vec<&BeatInfo> = b
            .iter()
            .filter(|x| x.audible && x.sample as f64 / SR > start2)
            .collect();
        assert!(!back.is_empty(), "never came back: {states:?}");
        let first = back[0].sample as f64 / SR;
        assert!(first < start2 + 16.0 * p2, "came back late at {first}");
        assert!((back.last().unwrap().period_s / p2 - 1.0).abs() < 0.03);
        // Silent between giving up and coming back.
        let lost_at = states.iter().find(|s| s.1 == TrackState::Lost).unwrap().0;
        assert!(
            b.iter()
                .filter(|x| x.sample > lost_at && (x.sample as f64 / SR) < start2)
                .all(|x| !x.audible)
        );
    }

    #[test]
    fn state_stays_bounded() {
        // Garbage input: random onsets for a minute. Nothing may blow up.
        let mut rng = Rng(1234);
        let mut t = 0.1;
        let mut ons = Vec::new();
        while t < 60.0 {
            t += 0.05 + 0.6 * rng.next();
            let role = if rng.next() < 0.5 {
                Role::Bass
            } else {
                Role::Piano
            };
            ons.push(onset(t, role));
        }
        let ev = run(
            TrackerConfig::default(),
            prior(120.0),
            &ons,
            (62.0 * SR) as u64,
            256,
        );
        for b in beats(&ev) {
            assert!(b.period_s.is_finite() && b.period_s >= 0.25 && b.period_s <= 1.5);
            assert!(b.player_period_s.is_finite());
            assert!(b.confidence.is_finite() && (0.0..=1.0).contains(&b.confidence));
            assert!(b.phase_err_s.is_finite());
        }
    }

    #[test]
    fn off_beat_piano_does_not_drag_the_phase() {
        // Bass on beats at 120, piano on swung eighths (2/3 of a beat): phase error stays small.
        let mut ons = walking(0.5, 64, 0.0, 1);
        for k in 0..64 {
            ons.push(onset(0.03 + k as f64 * 0.5 + 0.5 * 2.0 / 3.0, Role::Piano));
        }
        ons.sort_by_key(|o| o.sample);
        let v = beats(&run(
            TrackerConfig::default(),
            prior(120.0),
            &ons,
            (32.0 * SR) as u64,
            256,
        ));
        for b in v.iter().filter(|b| b.sample as f64 / SR > 4.0) {
            let truth = 0.03 + (b.sample as f64 / SR / 0.5).round() * 0.5;
            assert!(((b.sample as f64 / SR) - truth).abs() < 0.012, "{b:?}");
        }
    }
}
