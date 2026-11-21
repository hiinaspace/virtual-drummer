//! The bar-synchronous planner: patterns, energy, phrases and the pad cue queue.
//!
//! Everything here runs in the drummer's own beat space. The planner is called once per beat of
//! the tracker's clock ([`BeatInfo`], audible or not) and by pad presses (which the engine feeds
//! in sample order together with the onsets), so tempo drift never moves a cue: a cue lands on
//! a bar line of the drummer's own count. At a bar line it commits one bar ([`BarPlan`]); each
//! beat of that bar is then rendered with that beat's own period, so a bar stretches with the
//! clock. A committed bar is never changed, except by a `Fill`-type takeover of the last beats
//! (see `Planner::takeover`) and by `One`, which re-anchors the count.
//!
//! No allocation: the cue queue and the plan are fixed-size.

use crate::patterns::{self, Bars, CRASH, Hit, HitKind, Style, StyleData};
use crate::tracker::{BeatInfo, TrackState};

/// Pending cue capacity (each kind can be pending once, so this is never reached).
const QUEUE: usize = 8;
/// Energy hysteresis around the layer boundaries (0.25, 0.5, 0.75).
const HYSTERESIS: f32 = 0.04;
/// Below this energy a fill is the half-bar fill.
const HALF_FILL_BELOW: f32 = 0.35;
/// The soft return after a break plays this much quieter, one layer lower.
const SOFT_SCALE: f32 = 0.82;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CueKind {
    Fill,
    Break,
    Variant,
    Solo,
    Ending,
    One,
}

impl CueKind {
    pub const ALL: [CueKind; 6] = [
        CueKind::Fill,
        CueKind::Break,
        CueKind::Variant,
        CueKind::Solo,
        CueKind::Ending,
        CueKind::One,
    ];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            CueKind::Fill => "fill",
            CueKind::Break => "break",
            CueKind::Variant => "variant",
            CueKind::Solo => "solo",
            CueKind::Ending => "ending",
            CueKind::One => "one",
        }
    }

    pub fn from_name(s: &str) -> Option<CueKind> {
        Self::ALL.into_iter().find(|c| c.name() == s)
    }

    /// Cues that execute at a phrase boundary.
    fn at_boundary(self) -> bool {
        matches!(
            self,
            CueKind::Break | CueKind::Variant | CueKind::Solo | CueKind::Ending
        )
    }
}

/// Default pad notes, in `CueKind` order: Fill, Break, Variant, Solo, Ending, One.
pub const DEFAULT_PAD_NOTES: [u8; 6] = [40, 41, 42, 43, 37, 36];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CueQuantize {
    /// A fill goes in the last bar of the phrase.
    Phrase,
    /// A fill goes in the rest of the current bar (or the next bar if less than 2 beats remain).
    Bar,
}

impl CueQuantize {
    pub fn code(self) -> u8 {
        match self {
            CueQuantize::Phrase => 0,
            CueQuantize::Bar => 1,
        }
    }
    pub fn from_code(c: u8) -> Self {
        if c == 1 {
            CueQuantize::Bar
        } else {
            CueQuantize::Phrase
        }
    }
}

/// What the planner reads from the plugin parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlanCtl {
    pub energy: f32,
    /// Added to the style's own swing ratio (0 = the style's default).
    pub swing_adjust: f32,
    pub style: Style,
    /// 2, 4 or 8.
    pub phrase_bars: u8,
    pub quantize: CueQuantize,
    /// Beats of warning a cue needs to get its set-up fill (0..=4).
    pub lead_beats: u8,
    pub break_bars: u8,
    pub solo_bars: u8,
}

impl Default for PlanCtl {
    fn default() -> Self {
        PlanCtl {
            energy: 0.5,
            swing_adjust: 0.0,
            style: Style::Swing,
            phrase_bars: 4,
            quantize: CueQuantize::Phrase,
            lead_beats: 2,
            break_bars: 4,
            solo_bars: 4,
        }
    }
}

impl PlanCtl {
    fn sane(self) -> PlanCtl {
        PlanCtl {
            energy: if self.energy.is_finite() {
                self.energy.clamp(0.0, 1.0)
            } else {
                0.5
            },
            swing_adjust: if self.swing_adjust.is_finite() {
                self.swing_adjust.clamp(0.0, 0.25)
            } else {
                0.0
            },
            phrase_bars: match self.phrase_bars {
                0..=2 => 2,
                3..=5 => 4,
                _ => 8,
            },
            lead_beats: self.lead_beats.min(4),
            break_bars: self.break_bars.clamp(1, 16),
            solo_bars: self.solo_bars.clamp(1, 16),
            ..self
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CueAction {
    /// Accepted into the queue.
    Queued,
    /// Pressed again before it landed.
    Cancelled,
    /// Executed (at the bar line where its action starts; for `Fill` takeovers at the press).
    Landed,
    /// Thrown away because the tracker went Lost.
    Dropped,
    /// Not accepted (drummer silent, ended, or no clock yet).
    Ignored,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarKind {
    Groove,
    Fill,
    HalfFill,
    Solo,
    Ending,
    Silent,
    Final,
}

impl BarKind {
    pub fn name(self) -> &'static str {
        match self {
            BarKind::Groove => "groove",
            BarKind::Fill => "fill",
            BarKind::HalfFill => "half-fill",
            BarKind::Solo => "solo",
            BarKind::Ending => "ending",
            BarKind::Silent => "silent",
            BarKind::Final => "final",
        }
    }
}

/// What the planner reports (for logs, plots and tests).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PlanEvent {
    /// A bar was committed at this bar line.
    Bar {
        sample: u64,
        /// Bars since the start (monotonic).
        serial: u32,
        /// Index inside the phrase, 0 = first.
        phrase_pos: u8,
        phrase: u32,
        /// True when this bar starts a phrase.
        boundary: bool,
        kind: BarKind,
        layer: u8,
        variant: bool,
    },
    Cue {
        sample: u64,
        cue: CueKind,
        action: CueAction,
    },
    /// The rest of the committed bar was taken over by a fill.
    Takeover { sample: u64, kind: BarKind },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fill {
    None,
    Half,
    Full(u8),
    Ending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Groove,
    Solo,
    Silent,
    Final,
}

#[derive(Clone, Copy, Debug)]
struct BarPlan {
    shape: Shape,
    style: Style,
    layer: u8,
    variant: bool,
    fill: Fill,
    /// Steps below this keep the groove, from here the fill plays.
    fill_from: u8,
    /// Crash and kick on the downbeat (re-entry, return from a solo, resume after an ending).
    arrival: bool,
    /// Play the pickup on the last beat (the last silent bar of a break).
    pickup: bool,
    vel_scale: f32,
    swing: f32,
    serial: u32,
    parity: u8,
    first: bool,
}

const IDLE_PLAN: BarPlan = BarPlan {
    shape: Shape::Silent,
    style: Style::Swing,
    layer: 0,
    variant: false,
    fill: Fill::None,
    fill_from: 0,
    arrival: false,
    pickup: false,
    vel_scale: 1.0,
    swing: 0.5,
    serial: 0,
    parity: 0,
    first: false,
};

impl BarPlan {
    fn kind(&self) -> BarKind {
        match (self.shape, self.fill) {
            (Shape::Silent, _) => BarKind::Silent,
            (Shape::Final, _) => BarKind::Final,
            (Shape::Solo, _) => BarKind::Solo,
            (Shape::Groove, Fill::None) => BarKind::Groove,
            (Shape::Groove, Fill::Half) => BarKind::HalfFill,
            (Shape::Groove, Fill::Full(_)) => BarKind::Fill,
            (Shape::Groove, Fill::Ending) => BarKind::Ending,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Groove,
    /// Silent bars still to play (including the current one when planning).
    Break {
        left: u8,
    },
    Solo {
        left: u8,
        idx: u8,
    },
    /// After the ending's final hit: silent until `One` or a restart.
    Ended,
}

fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

pub struct Planner {
    sr: f64,
    seed: u64,
    feel: bool,
    ctl: PlanCtl,
    // Audibility and entry.
    audible: bool,
    needs_entry: bool,
    entry_arrival: bool,
    // Clock bookkeeping.
    last_beat: Option<BeatInfo>,
    /// Added to the tracker's bar position to get the planner's (`One` moves it).
    offset: u32,
    // Phrase state.
    serial: u32,
    phrase_pos: u8,
    phrase: u32,
    partial: bool,
    force_boundary: bool,
    mode: Mode,
    final_pending: bool,
    soft_left: u8,
    // Energy.
    energy_s: f32,
    layer: u8,
    layer_fresh: bool,
    variant: bool,
    // Queue (FIFO).
    queue: [CueKind; QUEUE],
    qlen: usize,
    plan: BarPlan,
}

impl Planner {
    pub fn new(sample_rate: f64) -> Self {
        Planner {
            sr: sample_rate,
            seed: 0x5eed_d12a,
            feel: true,
            ctl: PlanCtl::default(),
            audible: false,
            needs_entry: true,
            entry_arrival: false,
            last_beat: None,
            offset: 0,
            serial: 0,
            phrase_pos: 0,
            phrase: 0,
            partial: false,
            force_boundary: false,
            mode: Mode::Groove,
            final_pending: false,
            soft_left: 0,
            energy_s: 0.5,
            layer: 0,
            layer_fresh: true,
            variant: false,
            queue: [CueKind::Fill; QUEUE],
            qlen: 0,
            plan: IDLE_PLAN,
        }
    }

    /// Forget the song position. `fresh`: a normal transport start (no arrival accent); false
    /// for a start without a prior (the first entry then gets one).
    pub fn reset(&mut self, fresh: bool) {
        let (sr, seed, feel, ctl) = (self.sr, self.seed, self.feel, self.ctl);
        *self = Planner::new(sr);
        self.seed = seed;
        self.feel = feel;
        self.ctl = ctl;
        self.energy_s = ctl.energy;
        self.entry_arrival = !fresh;
    }

    pub fn set_seed(&mut self, seed: u64) {
        self.seed = seed;
    }

    /// With feel off there is no timing or velocity variation and only core hits play (exact
    /// patterns, for tests).
    pub fn set_feel(&mut self, on: bool) {
        self.feel = on;
    }

    pub fn set_controls(&mut self, c: PlanCtl) {
        self.ctl = c.sane();
        if self.last_beat.is_none() {
            self.energy_s = self.ctl.energy;
        }
    }

    pub fn controls(&self) -> PlanCtl {
        self.ctl
    }

    /// Pending cues in arrival order.
    pub fn pending(&self) -> &[CueKind] {
        &self.queue[..self.qlen]
    }

    pub fn ended(&self) -> bool {
        self.mode == Mode::Ended
    }

    pub fn layer(&self) -> u8 {
        self.layer
    }

    pub fn variant_b(&self) -> bool {
        self.variant
    }

    // ---- queue ---------------------------------------------------------------------------

    fn find(&self, c: CueKind) -> Option<usize> {
        self.queue[..self.qlen].iter().position(|x| *x == c)
    }

    fn remove(&mut self, i: usize) {
        self.queue.copy_within(i + 1..self.qlen, i);
        self.qlen -= 1;
    }

    fn head_boundary_cue(&self) -> Option<CueKind> {
        self.queue[..self.qlen]
            .iter()
            .copied()
            .find(|c| c.at_boundary())
    }

    fn take(&mut self, c: CueKind) -> bool {
        match self.find(c) {
            Some(i) => {
                self.remove(i);
                true
            }
            None => false,
        }
    }

    // ---- clock helpers -------------------------------------------------------------------

    fn tbp(&self, b: &BeatInfo) -> u32 {
        (b.bar_pos + 4 - self.offset % 4) % 4
    }

    /// Where a press at `sample` falls between the last beat and the next: (planner position of
    /// the next beat, beats until that beat).
    fn next_beat(&self, sample: u64) -> Option<(u32, f32)> {
        let last = self.last_beat?;
        let span = (last.period_s * self.sr).max(1.0);
        let frac = ((sample.saturating_sub(last.sample)) as f64 / span).clamp(0.0, 1.0);
        Some(((self.tbp(&last) + 1) % 4, (1.0 - frac) as f32))
    }

    // ---- inputs --------------------------------------------------------------------------

    /// The tracker changed state. Going Lost drops every pending cue except `Ending`.
    pub fn state(&mut self, sample: u64, to: TrackState, emit: &mut impl FnMut(PlanEvent)) {
        if to == TrackState::Lost {
            let mut i = 0;
            while i < self.qlen {
                let c = self.queue[i];
                if c == CueKind::Ending {
                    i += 1;
                } else {
                    self.remove(i);
                    emit(PlanEvent::Cue {
                        sample,
                        cue: c,
                        action: CueAction::Dropped,
                    });
                }
            }
        }
    }

    /// A pad press at `sample` (call after the tracker has advanced to `sample`).
    pub fn pad(&mut self, sample: u64, cue: CueKind, emit: &mut impl FnMut(PlanEvent)) {
        let ev = |action| PlanEvent::Cue {
            sample,
            cue,
            action,
        };
        if cue == CueKind::One {
            self.one(sample, emit);
            return;
        }
        // Silent drummer (Lost, or ended): only an ending can still be queued.
        if !self.audible || self.mode == Mode::Ended || self.last_beat.is_none() {
            if cue == CueKind::Ending && self.mode != Mode::Ended && self.last_beat.is_some() {
                self.toggle(cue, sample, emit);
            } else {
                emit(ev(CueAction::Ignored));
            }
            return;
        }
        if !self.toggle(cue, sample, emit) {
            return;
        }
        self.maybe_takeover(sample, cue, emit);
    }

    /// Queue or cancel. Returns true when it was queued.
    fn toggle(&mut self, cue: CueKind, sample: u64, emit: &mut impl FnMut(PlanEvent)) -> bool {
        if let Some(i) = self.find(cue) {
            self.remove(i);
            emit(PlanEvent::Cue {
                sample,
                cue,
                action: CueAction::Cancelled,
            });
            return false;
        }
        if self.qlen == QUEUE {
            emit(PlanEvent::Cue {
                sample,
                cue,
                action: CueAction::Ignored,
            });
            return false;
        }
        self.queue[self.qlen] = cue;
        self.qlen += 1;
        emit(PlanEvent::Cue {
            sample,
            cue,
            action: CueAction::Queued,
        });
        true
    }

    /// A fill (or ending) cue pressed during the bar in which it should play may take over
    /// the last two beats of that bar, if the next beat is beat 2 or 3 of the bar. Cues for a
    /// phrase boundary also need `lead_beats` of warning before the boundary.
    fn maybe_takeover(&mut self, sample: u64, cue: CueKind, emit: &mut impl FnMut(PlanEvent)) {
        if self.plan.shape != Shape::Groove || self.plan.fill != Fill::None || self.partial {
            return;
        }
        if self.mode != Mode::Groove {
            return;
        }
        let Some((next, to_next)) = self.next_beat(sample) else {
            return;
        };
        if !(1..=2).contains(&next) {
            return;
        }
        let last_bar = self.phrase_pos == self.ctl.phrase_bars - 1;
        let to_bar_end = to_next + (4 - next) as f32;
        let fill = match cue {
            CueKind::Fill => {
                let here = self.ctl.quantize == CueQuantize::Bar || last_bar;
                if !here {
                    return;
                }
                Fill::Half
            }
            c if c.at_boundary() => {
                if !last_bar
                    || self.head_boundary_cue() != Some(c)
                    || to_bar_end < (self.ctl.lead_beats as f32).max(2.0)
                {
                    return;
                }
                if c == CueKind::Ending {
                    Fill::Ending
                } else {
                    Fill::Half
                }
            }
            _ => return,
        };
        self.plan.fill = fill;
        self.plan.fill_from = 8;
        if cue == CueKind::Fill || cue == CueKind::Ending {
            self.take(cue);
            emit(PlanEvent::Cue {
                sample,
                cue,
                action: CueAction::Landed,
            });
        }
        if cue == CueKind::Ending {
            self.final_pending = true;
        }
        emit(PlanEvent::Takeover {
            sample,
            kind: self.plan.kind(),
        });
    }

    /// `One`: this is beat one. Snap the bar and phrase start to the nearest beat of the
    /// drummer's clock (the one just played if the press is in the first half of the beat).
    fn one(&mut self, sample: u64, emit: &mut impl FnMut(PlanEvent)) {
        let Some(last) = self.last_beat else {
            emit(PlanEvent::Cue {
                sample,
                cue: CueKind::One,
                action: CueAction::Ignored,
            });
            return;
        };
        let was_ended = self.mode == Mode::Ended;
        emit(PlanEvent::Cue {
            sample,
            cue: CueKind::One,
            action: CueAction::Landed,
        });
        self.mode = Mode::Groove;
        self.final_pending = false;
        self.soft_left = 0;
        if !self.audible {
            // Lost: the next entry starts afresh anyway; this only lifts an ending.
            self.entry_arrival = was_ended || self.entry_arrival;
            return;
        }
        let span = (last.period_s * self.sr).max(1.0);
        let frac = (sample.saturating_sub(last.sample)) as f64 / span;
        if frac < 0.5 && !was_ended {
            // The beat just played becomes beat one; its notes are out, the rest of the bar is
            // planned afresh.
            self.offset = last.bar_pos % 4;
            self.partial = false;
            self.force_boundary = false;
            self.phrase_pos = 0;
            self.phrase += 1;
            self.serial += 1;
            self.layer_fresh = true;
            self.plan_groove(last.sample, true, false, emit);
        } else {
            // The next beat becomes beat one.
            self.offset = (last.bar_pos + 1) % 4;
            self.partial = false;
            self.force_boundary = true;
            self.entry_arrival = was_ended;
            self.layer_fresh = true;
            // Until that beat, the committed bar plays out (it holds nothing after the last beat
            // that would clash, because the next beat is position 0 and starts a new bar).
        }
    }

    // ---- per beat ------------------------------------------------------------------------

    /// One beat of the drummer's clock. `hit(sample, key, velocity)` receives the notes of this
    /// beat.
    pub fn beat(
        &mut self,
        b: &BeatInfo,
        hit: &mut impl FnMut(f64, u8, f32),
        emit: &mut impl FnMut(PlanEvent),
    ) {
        self.last_beat = Some(*b);
        self.energy_s += 0.3 * (self.ctl.energy - self.energy_s);
        if !b.audible {
            if self.audible {
                self.needs_entry = true;
                self.entry_arrival = true;
            }
            self.audible = false;
            return;
        }
        let entering = !self.audible && self.needs_entry;
        self.audible = true;
        let mut partial_start = false;
        if entering {
            self.needs_entry = false;
            if self.mode != Mode::Ended {
                self.mode = Mode::Groove;
                self.final_pending = false;
                self.soft_left = 0;
                self.layer_fresh = true;
                self.offset = 0;
                if b.bar_pos == 0 {
                    self.force_boundary = true;
                } else {
                    self.partial = true;
                    partial_start = true;
                }
            }
        }
        let tbp = self.tbp(b);
        if tbp == 0 {
            self.bar_line(b, emit);
        } else if partial_start {
            self.plan_groove(b.sample, false, false, emit);
        }
        self.render(tbp, b, hit);
    }

    fn bar_line(&mut self, b: &BeatInfo, emit: &mut impl FnMut(PlanEvent)) {
        let phrase_bars = self.ctl.phrase_bars;
        self.serial += 1;
        let boundary = if self.partial || self.force_boundary {
            self.partial = false;
            self.force_boundary = false;
            self.phrase_pos = 0;
            self.phrase += 1;
            true
        } else {
            self.phrase_pos += 1;
            if self.phrase_pos >= phrase_bars {
                self.phrase_pos = 0;
                self.phrase += 1;
                true
            } else {
                false
            }
        };
        if boundary && self.soft_left > 0 {
            self.soft_left -= 1;
        }
        let arrival = std::mem::take(&mut self.entry_arrival);
        let sample = b.sample;
        match self.mode {
            Mode::Ended => {
                self.plan = BarPlan {
                    shape: Shape::Silent,
                    ..self.make_plan(0, false)
                };
            }
            Mode::Break { left } => self.plan_break(left, sample, emit),
            Mode::Solo { left, idx } => self.plan_solo(left, idx, sample, emit),
            Mode::Groove => {
                if self.final_pending {
                    // The ending figure played in the last bar; this is its final hit.
                    self.final_pending = false;
                    self.mode = Mode::Ended;
                    self.plan = BarPlan {
                        shape: Shape::Final,
                        ..self.make_plan(self.layer, false)
                    };
                    self.report(sample, boundary, emit);
                    return;
                }
                if boundary && let Some(c) = self.head_boundary_cue() {
                    self.take(c);
                    let ev = |action| PlanEvent::Cue {
                        sample,
                        cue: c,
                        action,
                    };
                    match c {
                        CueKind::Variant => {
                            self.variant = !self.variant;
                            emit(ev(CueAction::Landed));
                        }
                        CueKind::Break => {
                            emit(ev(CueAction::Landed));
                            self.mode = Mode::Break {
                                left: self.ctl.break_bars,
                            };
                            self.plan_break(self.ctl.break_bars, sample, emit);
                            return;
                        }
                        CueKind::Solo => {
                            emit(ev(CueAction::Landed));
                            self.mode = Mode::Solo {
                                left: self.ctl.solo_bars,
                                idx: 0,
                            };
                            self.plan_solo(self.ctl.solo_bars, 0, sample, emit);
                            return;
                        }
                        CueKind::Ending => {
                            // Too late for the ending bar: the final hit only.
                            emit(ev(CueAction::Landed));
                            self.mode = Mode::Ended;
                            self.plan = BarPlan {
                                shape: Shape::Final,
                                ..self.make_plan(self.layer, false)
                            };
                            self.report(sample, boundary, emit);
                            return;
                        }
                        _ => {}
                    }
                }
                self.plan_groove(sample, boundary, arrival, emit);
            }
        }
    }

    fn make_plan(&self, layer: u8, arrival: bool) -> BarPlan {
        let sd = self.ctl.style.data();
        let swing = (sd.swing + self.ctl.swing_adjust).clamp(0.5, 0.75);
        BarPlan {
            shape: Shape::Groove,
            style: self.ctl.style,
            layer,
            variant: self.variant,
            fill: Fill::None,
            fill_from: 0,
            arrival,
            pickup: false,
            vel_scale: if self.soft_left > 0 { SOFT_SCALE } else { 1.0 },
            swing,
            serial: self.serial,
            parity: self.phrase_pos % 2,
            first: self.phrase_pos == 0,
        }
    }

    fn report(&self, sample: u64, boundary: bool, emit: &mut impl FnMut(PlanEvent)) {
        emit(PlanEvent::Bar {
            sample,
            serial: self.serial,
            phrase_pos: self.phrase_pos,
            phrase: self.phrase,
            boundary,
            kind: self.plan.kind(),
            layer: self.plan.layer,
            variant: self.plan.variant,
        });
    }

    fn plan_break(&mut self, left: u8, sample: u64, emit: &mut impl FnMut(PlanEvent)) {
        let last = left <= 1;
        self.plan = BarPlan {
            shape: Shape::Silent,
            pickup: last,
            ..self.make_plan(self.layer, false)
        };
        if last {
            self.mode = Mode::Groove;
            self.force_boundary = true;
            self.soft_left = 2;
            self.layer_fresh = true;
        } else {
            self.mode = Mode::Break { left: left - 1 };
        }
        self.drop_fills();
        let b = self.phrase_pos == 0;
        self.report(sample, b, emit);
    }

    fn plan_solo(&mut self, left: u8, idx: u8, sample: u64, emit: &mut impl FnMut(PlanEvent)) {
        let pick = ((mix(self.seed ^ self.serial as u64) % 3) as u8 + idx) % 3;
        self.plan = BarPlan {
            shape: Shape::Solo,
            fill: Fill::Full(pick),
            vel_scale: 1.0,
            ..self.make_plan(3, false)
        };
        if left <= 1 {
            self.mode = Mode::Groove;
            self.force_boundary = true;
            self.entry_arrival = true;
        } else {
            self.mode = Mode::Solo {
                left: left - 1,
                idx: idx + 1,
            };
        }
        self.drop_fills();
        let b = self.phrase_pos == 0;
        self.report(sample, b, emit);
    }

    /// A fill cue pressed during a break or solo has nothing to fill.
    fn drop_fills(&mut self) {
        self.take(CueKind::Fill);
    }

    fn choose_layer(&mut self, phrase_start: bool) -> bool {
        let e = self.ctl.energy;
        if self.layer_fresh {
            self.layer_fresh = false;
            self.layer = ((e * 4.0) as u8).min(3);
            return false;
        }
        let mut d = self.layer;
        while d < 3 && e >= 0.25 * (d + 1) as f32 + HYSTERESIS {
            d += 1;
        }
        while d > 0 && e < 0.25 * d as f32 - HYSTERESIS {
            d -= 1;
        }
        if d > self.layer + 1 && !phrase_start {
            // A jump of two or more layers waits for the phrase boundary.
            return true;
        }
        self.layer = d;
        false
    }

    fn pick_fill(&self) -> Fill {
        if self.ctl.energy < HALF_FILL_BELOW {
            Fill::Half
        } else {
            Fill::Full((mix(self.seed ^ 0xF11 ^ ((self.serial as u64) << 8)) % 3) as u8)
        }
    }

    fn plan_groove(
        &mut self,
        sample: u64,
        boundary: bool,
        arrival: bool,
        emit: &mut impl FnMut(PlanEvent),
    ) {
        let held = self.choose_layer(boundary);
        let last_bar = self.phrase_pos == self.ctl.phrase_bars - 1 && !self.partial;
        let mut layer = self.layer;
        if self.soft_left > 0 {
            layer = layer.saturating_sub(1);
        }
        let mut plan = self.make_plan(layer, arrival);
        if last_bar {
            match self.head_boundary_cue() {
                Some(CueKind::Ending) => {
                    self.take(CueKind::Ending);
                    self.final_pending = true;
                    plan.fill = Fill::Ending;
                    emit(PlanEvent::Cue {
                        sample,
                        cue: CueKind::Ending,
                        action: CueAction::Landed,
                    });
                }
                Some(_) => plan.fill = self.pick_fill(),
                None => {}
            }
            if plan.fill == Fill::None && held {
                plan.fill = self.pick_fill();
            }
        }
        if self.find(CueKind::Fill).is_some() && (self.ctl.quantize == CueQuantize::Bar || last_bar)
        {
            self.take(CueKind::Fill);
            if plan.fill == Fill::None {
                plan.fill = if last_bar {
                    self.pick_fill()
                } else {
                    Fill::Half
                };
            }
            emit(PlanEvent::Cue {
                sample,
                cue: CueKind::Fill,
                action: CueAction::Landed,
            });
        }
        if plan.fill == Fill::Half {
            plan.fill_from = 8;
        }
        self.plan = plan;
        self.report(sample, boundary, emit);
    }

    // ---- rendering -----------------------------------------------------------------------

    fn rnd(&self, serial: u32, step: u8, key: u8, salt: u8) -> f32 {
        let h = mix(self.seed
            ^ ((serial as u64) << 32)
            ^ ((step as u64) << 16)
            ^ ((key as u64) << 8)
            ^ salt as u64);
        (h >> 40) as f32 / (1u64 << 24) as f32
    }

    fn render(&self, tbp: u32, b: &BeatInfo, hit: &mut impl FnMut(f64, u8, f32)) {
        let p = &self.plan;
        let sd: &StyleData = p.style.data();
        let lo = (tbp * 4) as u8;
        let hi = lo + 4;
        let mut play = |src: &[Hit], min: u8, max: u8, skip_downbeat: bool| {
            for h in src {
                if h.step < lo.max(min) || h.step >= hi.min(max) {
                    continue;
                }
                if skip_downbeat && h.step == 0 && (h.key == CRASH || h.key == patterns::KICK) {
                    continue;
                }
                let bar_ok = match h.bars {
                    Bars::Any => true,
                    Bars::Even => p.parity == 0,
                    Bars::Odd => p.parity == 1,
                    Bars::First => p.first,
                };
                if !bar_ok {
                    continue;
                }
                self.emit_hit(p, sd, h, b, hit);
            }
        };
        match p.shape {
            Shape::Silent => {
                if p.pickup {
                    play(sd.pickup, 0, 16, false);
                }
            }
            Shape::Final => play(patterns::FINAL_HIT, 0, 16, false),
            Shape::Solo => {
                if let Fill::Full(i) = p.fill {
                    play(sd.fills[i as usize % 3], 0, 16, false);
                }
            }
            Shape::Groove => {
                let layer = sd.layers[p.layer.min(3) as usize][p.variant as usize];
                match p.fill {
                    Fill::None => play(layer, 0, 16, p.arrival),
                    Fill::Half => {
                        play(layer, 0, p.fill_from, p.arrival);
                        play(sd.half_fill, p.fill_from, 16, false);
                    }
                    Fill::Full(i) => play(sd.fills[i as usize % 3], 0, 16, p.arrival),
                    Fill::Ending => {
                        play(layer, 0, p.fill_from, p.arrival);
                        play(sd.ending, p.fill_from, 16, false);
                    }
                }
                if p.arrival {
                    play(patterns::ARRIVAL, 0, 16, false);
                }
            }
        }
    }

    fn emit_hit(
        &self,
        p: &BarPlan,
        sd: &StyleData,
        h: &Hit,
        b: &BeatInfo,
        hit: &mut impl FnMut(f64, u8, f32),
    ) {
        let e = self.energy_s;
        if h.kind != HitKind::Core {
            if !self.feel {
                return;
            }
            let chance = match h.kind {
                HitKind::Opt => h.p as f32 / 100.0 * (0.45 + 0.55 * e),
                _ => h.p as f32 / 100.0 * (0.2 + 0.9 * e * e),
            };
            if self.rnd(p.serial, h.step, h.key, 1) >= chance {
                return;
            }
        }
        let env = 0.55 + 0.5 * e;
        let mut vel = h.vel as f32 / 127.0 * env * p.vel_scale;
        let mut late_ms = 0.0f32;
        if self.feel {
            vel *= 1.0 + (self.rnd(p.serial, h.step, h.key, 2) - 0.5) * 2.0 * sd.vel_jitter;
            late_ms = self.rnd(p.serial, h.step, h.key, 3) * 2.0 * sd.jitter_ms;
        }
        let frac = patterns::beat_fraction(h.step, p.swing) as f64;
        let t = b.sample as f64 + frac * b.period_s * self.sr + late_ms as f64 * 0.001 * self.sr;
        hit(t, h.key, vel.clamp(0.03, 1.0));
    }
}
