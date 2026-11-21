//! The tracker's clock plus a sorted event queue of drum notes.
//!
//! Time is in absolute samples (a counter the host wrapper keeps; it never resets). Beats are
//! quarter notes. `start` hands the host tempo and bar phase to the [`Tracker`] once; from then
//! on the tracker's own clock (bent toward the player by the onsets fed to `process`) decides
//! when beats fall. What is played at each beat is decided by the [`Planner`] (patterns, energy,
//! phrases, pad cues). Every event time comes from the tracker's beat times, which depend only
//! on onset times, and pads are merged with onsets in sample order, so the output does not
//! depend on how the host splits blocks.

use crate::DRUM_CHANNEL;
use crate::planner::{CueKind, DEFAULT_PAD_NOTES, PlanCtl, PlanEvent, Planner};
use crate::tracker::{Gains, Onset, Prior, Tracker, TrackerConfig, TrackerEvent};

/// Queue capacity. A block never schedules more than a few events; this bounds it for
/// pathological block sizes (a whole minute in one block would overflow and count drops).
pub const CAPACITY: usize = 256;

/// Note length in seconds (drum instruments ignore it; hosts want a matching note-off).
const NOTE_LEN_S: f64 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoteEvent {
    /// Absolute sample time.
    pub sample: u64,
    pub on: bool,
    /// Zero-based MIDI channel.
    pub channel: u8,
    pub key: u8,
    /// 0..1.
    pub velocity: f32,
}

/// What `process` produces, in time order per kind: tracker and plan events as they happen,
/// then the block's notes (sorted).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Output {
    Note(NoteEvent),
    Track(TrackerEvent),
    Plan(PlanEvent),
}

/// A pad press (a channel-10 note-on): absolute sample and the raw note number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pad {
    pub sample: u64,
    pub key: u8,
}

const EMPTY: NoteEvent = NoteEvent {
    sample: 0,
    on: false,
    channel: 0,
    key: 0,
    velocity: 0.0,
};

struct Queue {
    sample_rate: f64,
    events: [NoteEvent; CAPACITY],
    len: usize,
    dropped: u64,
}

impl Queue {
    fn push(&mut self, e: NoteEvent) {
        if self.len == CAPACITY {
            self.dropped += 1;
            return;
        }
        // Stable sorted insert: after every event at the same or an earlier sample.
        let mut i = self.len;
        while i > 0 && self.events[i - 1].sample > e.sample {
            self.events[i] = self.events[i - 1];
            i -= 1;
        }
        self.events[i] = e;
        self.len += 1;
    }

    fn hit(&mut self, sample: f64, key: u8, velocity: f32) {
        let on = sample.round().max(0.0) as u64;
        let off = on + (NOTE_LEN_S * self.sample_rate).round() as u64;
        self.push(NoteEvent {
            sample: on,
            on: true,
            channel: DRUM_CHANNEL,
            key,
            velocity,
        });
        self.push(NoteEvent {
            sample: off,
            on: false,
            channel: DRUM_CHANNEL,
            key,
            velocity: 0.0,
        });
    }

    /// Drop pending note-ons and the note-offs that belong to them; move the note-offs of
    /// notes already playing to `at`.
    fn flush_ons(&mut self, at: u64) {
        let len = (NOTE_LEN_S * self.sample_rate).round() as u64;
        let n = self.len;
        // Pass 1: every note is an on/off pair `len` apart, so an off whose on is still queued
        // never sounded; mark it (offs carry velocity 0, the mark is negative).
        for r in 0..n {
            let e = self.events[r];
            if !e.on
                && self.events[..n].iter().any(|o| {
                    o.on && o.key == e.key && o.channel == e.channel && o.sample + len == e.sample
                })
            {
                self.events[r].velocity = -1.0;
            }
        }
        // Pass 2: keep the offs of notes already playing, moved to `at`.
        let mut w = 0;
        for r in 0..n {
            let mut e = self.events[r];
            if e.on || e.velocity < 0.0 {
                continue;
            }
            e.sample = e.sample.min(at);
            self.events[w] = e;
            w += 1;
        }
        // Still sorted: offs before `at` keep their order and every later one becomes `at`.
        self.len = w;
    }
}

pub struct Engine {
    tracker: Tracker,
    queue: Queue,
    planner: Planner,
    pad_notes: [u8; 6],
}

impl Engine {
    pub fn new(sample_rate: f64) -> Self {
        Self::with_config(sample_rate, TrackerConfig::default())
    }

    pub fn with_config(sample_rate: f64, cfg: TrackerConfig) -> Self {
        Self {
            tracker: Tracker::new(sample_rate, cfg),
            queue: Queue {
                sample_rate,
                events: [EMPTY; CAPACITY],
                len: 0,
                dropped: 0,
            },
            planner: Planner::new(sample_rate),
            pad_notes: DEFAULT_PAD_NOTES,
        }
    }

    pub fn tracker(&self) -> &Tracker {
        &self.tracker
    }

    pub fn is_running(&self) -> bool {
        self.tracker.is_running()
    }

    /// Events that did not fit in the queue since creation.
    pub fn dropped(&self) -> u64 {
        self.queue.dropped
    }

    pub fn set_energy(&mut self, e: f32) {
        let mut c = self.planner.controls();
        c.energy = e;
        self.planner.set_controls(c);
    }

    /// Extra swing on top of the style's own ratio (0 = the style's default).
    pub fn set_swing(&mut self, adjust: f32) {
        let mut c = self.planner.controls();
        c.swing_adjust = adjust;
        self.planner.set_controls(c);
    }

    pub fn set_plan_controls(&mut self, c: PlanCtl) {
        self.planner.set_controls(c);
    }

    /// Note numbers of the pads, in `CueKind` order (Fill, Break, Variant, Solo, Ending, One).
    pub fn set_pad_notes(&mut self, n: [u8; 6]) {
        self.pad_notes = n;
    }

    pub fn planner(&self) -> &Planner {
        &self.planner
    }

    pub fn planner_mut(&mut self) -> &mut Planner {
        &mut self.planner
    }

    pub fn set_gains(&mut self, g: Gains) {
        self.tracker.set_gains(g);
    }

    /// Latch the clock: at absolute sample `at_sample` the bar position is `phase` beats
    /// (`0 <= phase < bar_beats`) and the host tempo is `tempo_bpm`. Replaces any earlier run.
    pub fn start(&mut self, at_sample: u64, tempo_bpm: f64, phase: f64, bar_beats: f64) {
        self.queue.len = 0;
        self.planner.reset(true);
        self.tracker.start(
            at_sample,
            Prior {
                tempo_bpm,
                bar_phase: phase,
                bar_beats,
            },
        );
    }

    /// Start silent with no usable prior; plays once a tempo is induced from the input.
    pub fn start_lost(&mut self, at_sample: u64, ref_tempo_bpm: f64, bar_beats: f64) {
        self.queue.len = 0;
        self.planner.reset(false);
        self.tracker.start_lost(at_sample, ref_tempo_bpm, bar_beats);
    }

    /// Stop at `at_sample`: pending note-ons are dropped, pending note-offs move to
    /// `at_sample` so nothing is left hanging.
    pub fn stop(&mut self, at_sample: u64) {
        self.tracker.stop();
        self.queue.flush_ons(at_sample);
    }

    /// Upcoming events, sorted by sample.
    pub fn queue(&self) -> &[NoteEvent] {
        &self.queue.events[..self.queue.len]
    }

    /// Remove and return the earliest event that starts before `end_sample`.
    pub fn pop_before(&mut self, end_sample: u64) -> Option<NoteEvent> {
        let q = &mut self.queue;
        if q.len == 0 || q.events[0].sample >= end_sample {
            return None;
        }
        let e = q.events[0];
        q.events.copy_within(1..q.len, 0);
        q.len -= 1;
        Some(e)
    }

    /// Process the block `[block_start, block_start + len)`: feed its onsets and pad presses
    /// (each sorted by sample, all inside the block; at equal samples the onset goes first) to
    /// the tracker and planner, schedule the beats that fall in the block, and emit tracker
    /// events, plan events and then the block's notes in order.
    pub fn process(
        &mut self,
        block_start: u64,
        len: usize,
        onsets: &[Onset],
        pads: &[Pad],
        mut emit: impl FnMut(Output),
    ) {
        enum Ev {
            Track(TrackerEvent),
            Pad(CueKind, u64),
        }
        let end = block_start + len as u64;
        let pad_notes = self.pad_notes;
        let Engine {
            tracker,
            queue,
            planner,
            ..
        } = self;
        let mut on_ev = |e: Ev| match e {
            Ev::Track(t) => {
                emit(Output::Track(t));
                match t {
                    TrackerEvent::Beat(b) => {
                        planner.beat(&b, &mut |s, k, v| queue.hit(s, k, v), &mut |p| {
                            emit(Output::Plan(p))
                        });
                    }
                    TrackerEvent::State { sample, to, .. } => {
                        planner.state(sample, to, &mut |p| emit(Output::Plan(p)));
                    }
                }
            }
            Ev::Pad(c, sample) => planner.pad(sample, c, &mut |p| emit(Output::Plan(p))),
        };
        let (mut i, mut j) = (0, 0);
        loop {
            while i < onsets.len() && !(onsets[i].sample >= block_start && onsets[i].sample < end) {
                i += 1;
            }
            while j < pads.len() && !(pads[j].sample >= block_start && pads[j].sample < end) {
                j += 1;
            }
            let take_onset = match (onsets.get(i), pads.get(j)) {
                (Some(o), Some(p)) => o.sample <= p.sample,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            if take_onset {
                tracker.onset(&onsets[i], &mut |t| on_ev(Ev::Track(t)));
                i += 1;
            } else {
                let p = pads[j];
                j += 1;
                // Pads on unmapped notes are ignored; the first matching cue wins.
                if let Some(k) = pad_notes.iter().position(|n| *n == p.key) {
                    tracker.advance(p.sample, &mut |t| on_ev(Ev::Track(t)));
                    on_ev(Ev::Pad(CueKind::ALL[k], p.sample));
                }
            }
        }
        tracker.advance(end, &mut |t| on_ev(Ev::Track(t)));
        while let Some(e) = self.pop_before(end) {
            emit(Output::Note(e));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Role;
    use crate::patterns::{HAT, KICK, RIDE, Style};

    const SR: f64 = 48_000.0;

    fn engine() -> Engine {
        let mut e = Engine::new(SR);
        e.planner_mut().set_feel(false);
        e
    }

    fn collect_all(
        e: &mut Engine,
        total: u64,
        block: u64,
        onsets: &[Onset],
        pads: &[Pad],
    ) -> Vec<Output> {
        let mut out = Vec::new();
        let mut t = 0;
        let (mut k, mut m) = (0, 0);
        while t < total {
            let n = block.min(total - t);
            let (k0, m0) = (k, m);
            while k < onsets.len() && onsets[k].sample < t + n {
                k += 1;
            }
            while m < pads.len() && pads[m].sample < t + n {
                m += 1;
            }
            e.process(t, n as usize, &onsets[k0..k], &pads[m0..m], |ev| {
                out.push(ev)
            });
            t += n;
        }
        out
    }

    fn collect(e: &mut Engine, total: u64, block: u64, onsets: &[Onset]) -> Vec<NoteEvent> {
        collect_all(e, total, block, onsets, &[])
            .into_iter()
            .filter_map(|o| match o {
                Output::Note(n) => Some(n),
                _ => None,
            })
            .collect()
    }

    fn ons(v: &[NoteEvent], key: u8) -> Vec<u64> {
        v.iter()
            .filter(|e| e.on && e.key == key)
            .map(|e| e.sample)
            .collect()
    }

    #[test]
    fn kicks_land_on_the_clock_from_phase_zero() {
        let mut e = engine();
        e.start(1000, 120.0, 0.0, 4.0);
        let v = collect(&mut e, 100_000, 256, &[]);
        // 120 bpm at 48 kHz: 24000 samples per beat, 96000 per bar. The default layer at
        // energy 0.5 plays core kicks on beats 1 and 3.
        assert_eq!(ons(&v, KICK), vec![1000, 49_000, 97_000]);
    }

    #[test]
    fn mid_beat_phase_waits_for_next_beat() {
        let mut e = engine();
        e.start(2560, 120.0, 1.5, 4.0);
        let v = collect(&mut e, 90_000, 256, &[]);
        // First beat is beat 3 of the bar (step 8: a kick), the next bar line is 48000 later.
        assert_eq!(ons(&v, KICK), vec![14_560, 62_560]);
    }

    #[test]
    fn off_beat_is_straight_or_swung() {
        for (adjust, off) in [(0.0f32, 12_000u64), (0.12, 14_880)] {
            let mut e = engine();
            e.set_plan_controls(PlanCtl {
                style: Style::Straight,
                ..PlanCtl::default()
            });
            e.set_swing(adjust);
            e.start(0, 120.0, 0.0, 4.0);
            let v = collect(&mut e, 100_000, 512, &[]);
            let hats = ons(&v, HAT);
            assert_eq!(
                &hats[..3],
                &[0, off, 24_000],
                "swing adjust {adjust}: {hats:?}"
            );
        }
        // The Swing style is swung by itself: ride skip note at 0.62 of beat 2.
        let mut e = engine();
        e.start(0, 120.0, 0.0, 4.0);
        let v = collect(&mut e, 100_000, 512, &[]);
        assert!(ons(&v, RIDE).contains(&(24_000 + 14_880)));
    }

    fn player(p: f64, n: usize, drift: f64) -> Vec<Onset> {
        // Bass on beats slightly behind the prior, piano off-beats; the period changes by
        // `drift` (relative) per beat.
        let mut onsets: Vec<Onset> = Vec::new();
        let mut t = 0.2;
        let mut p = p;
        for _ in 0..n {
            onsets.push(Onset {
                sample: (t * SR) as u64,
                role: Role::Bass,
                key: 40,
                velocity: 0.8,
            });
            onsets.push(Onset {
                sample: ((t + 0.62 * p) * SR) as u64,
                role: Role::Piano,
                key: 64,
                velocity: 0.6,
            });
            t += p;
            p *= 1.0 + drift;
        }
        onsets.sort_by_key(|o| o.sample);
        onsets
    }

    #[test]
    fn output_is_block_size_invariant() {
        // With a player, patterns (feel on) and a script of pad presses. The pad times are
        // fixed; every block size must give the same notes and plan events.
        let onsets = player(60.0 / 95.0, 40, 0.0);
        let notes = DEFAULT_PAD_NOTES;
        let pads: Vec<Pad> = [
            (150_000u64, 0usize),
            (400_000, 2),
            (401_000, 3),
            (700_000, 1),
            (800_000, 3),
            (1_000_000, 4),
        ]
        .iter()
        .map(|(s, c)| Pad {
            sample: *s,
            key: notes[*c],
        })
        .collect();
        let total = 1_300_000;
        let mut reference = None;
        for block in [1u64, 17, 64, 512, 4096, 200_000, total] {
            let mut e = Engine::new(SR);
            e.set_plan_controls(PlanCtl {
                phrase_bars: 2,
                break_bars: 2,
                solo_bars: 2,
                energy: 0.8,
                ..PlanCtl::default()
            });
            e.start(333, 97.3, 2.25, 4.0);
            // Notes are emitted at the end of each block, so compare them apart from the events.
            let all = collect_all(&mut e, total, block, &onsets, &pads);
            let (notes, events): (Vec<Output>, Vec<Output>) =
                all.into_iter().partition(|o| matches!(o, Output::Note(_)));
            let v = (notes, events);
            match &reference {
                None => reference = Some(v),
                Some(r) => assert_eq!(&v, r, "block {block}"),
            }
        }
        let r = reference.unwrap();
        let notes = r.0.len();
        let plans = r.1.iter().filter(|o| matches!(o, Output::Plan(_))).count();
        assert!(
            notes > 200 && plans > 10,
            "{notes} notes, {plans} plan events"
        );
    }

    #[test]
    fn queue_is_sorted_and_offs_follow_ons() {
        let mut e = Engine::new(SR);
        e.start(0, 240.0, 0.0, 4.0);
        e.process(0, 100_000, &[], &[], |_| {});
        e.process(100_000, 1, &[], &[], |_| {});
        let q = e.queue();
        assert!(q.windows(2).all(|w| w[0].sample <= w[1].sample));
        assert!(q.iter().all(|e| e.channel == 9));
    }

    #[test]
    fn nothing_before_start_or_after_stop() {
        let mut e = Engine::new(SR);
        assert!(collect(&mut e, 50_000, 256, &[]).is_empty());
        e.start(50_000, 120.0, 0.0, 4.0);
        e.process(50_000, 256, &[], &[], |_| {});
        e.stop(60_000);
        let mut after = Vec::new();
        e.process(60_000, 100_000, &[], &[], |ev| {
            if let Output::Note(n) = ev {
                after.push(n)
            }
        });
        assert!(after.iter().all(|ev| !ev.on), "{after:?}");
        assert!(after.iter().all(|ev| ev.sample <= 60_000));
        assert!(!e.is_running());
        assert!(e.queue().is_empty());
    }

    #[test]
    fn stop_never_leaves_an_orphan_note_off() {
        // Stop at points between a note-on and its note-off and between notes: every emitted
        // note-off pairs with an emitted note-on.
        for stop in [6_000u64, 12_500, 24_010, 30_000, 37_000, 48_020] {
            let mut e = Engine::new(SR);
            e.set_energy(0.9);
            e.start(0, 120.0, 0.0, 4.0);
            let mut notes = Vec::new();
            let mut t = 0;
            while t < stop {
                let len = 64.min(stop - t);
                e.process(t, len as usize, &[], &[], |o| {
                    if let Output::Note(n) = o {
                        notes.push(n)
                    }
                });
                t += len;
            }
            e.stop(stop);
            e.process(stop, 50_000, &[], &[], |o| {
                if let Output::Note(n) = o {
                    notes.push(n)
                }
            });
            for key in 30..60u8 {
                let ons = notes.iter().filter(|n| n.on && n.key == key).count();
                let offs = notes.iter().filter(|n| !n.on && n.key == key).count();
                assert_eq!(ons, offs, "stop {stop} key {key}: {notes:?}");
            }
            assert!(e.queue().is_empty());
        }
    }

    #[test]
    fn energy_scales_velocity() {
        let vel = |energy: f32| {
            let mut e = engine();
            e.set_energy(energy);
            e.start(0, 120.0, 1.0, 4.0);
            let mut first = None;
            e.process(0, 1000, &[], &[], |ev| {
                if let Output::Note(n) = ev
                    && n.on
                    && first.is_none()
                {
                    first = Some(n.velocity)
                }
            });
            first.unwrap()
        };
        assert!(vel(1.0) > vel(0.0) + 0.3);
        assert!(vel(0.0) > 0.0 && vel(1.0) <= 1.0);
    }

    #[test]
    fn restart_resets_the_timeline() {
        let mut e = engine();
        e.start(0, 120.0, 0.0, 4.0);
        e.process(0, 30_000, &[], &[], |_| {});
        e.start(100_000, 60.0, 0.0, 4.0);
        let mut v = Vec::new();
        e.process(100_000, 100_000, &[], &[], |ev| {
            if let Output::Note(n) = ev {
                v.push(n)
            }
        });
        assert_eq!(ons(&v, KICK), vec![100_000, 196_000]);
    }
}
