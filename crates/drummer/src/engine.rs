//! The tracker's clock plus a sorted event queue of drum notes.
//!
//! Time is in absolute samples (a counter the host wrapper keeps; it never resets). Beats are
//! quarter notes. `start` hands the host tempo and bar phase to the [`Tracker`] once; from then
//! on the tracker's own clock (bent toward the player by the onsets fed to `process`) decides
//! when beats fall. Round 1 pattern: a kick on every audible beat and a closed hat on the
//! (straight or swung) off-beat. Every event time comes from the tracker's beat times, which
//! depend only on onset times, so the output does not depend on how the host splits blocks.

use crate::tracker::{BeatInfo, Gains, Onset, Prior, Tracker, TrackerConfig, TrackerEvent};
use crate::{DRUM_CHANNEL, HAT, KICK};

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

/// What `process` produces, in time order per kind: tracker events as they happen, then the
/// block's notes (sorted).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Output {
    Note(NoteEvent),
    Track(TrackerEvent),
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
    energy: f32,
    swing: f64,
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

    fn beat(&mut self, b: &BeatInfo) {
        if !b.audible {
            return;
        }
        let e = self.energy;
        let v = 0.5 + 0.45 * e + if b.bar_pos == 0 { 0.05 } else { 0.0 };
        self.hit(b.sample as f64, KICK, v.min(1.0));
        let hat = b.sample as f64 + self.swing * b.period_s * self.sample_rate;
        self.hit(hat, HAT, 0.25 + 0.35 * e);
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
                energy: 0.5,
                swing: 0.5,
                events: [EMPTY; CAPACITY],
                len: 0,
                dropped: 0,
            },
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
        self.queue.energy = if e.is_finite() {
            e.clamp(0.0, 1.0)
        } else {
            0.5
        };
    }

    /// Off-beat position of the hat as a fraction of the beat: 0.5 straight, ~0.62 swung.
    pub fn set_swing(&mut self, s: f32) {
        self.queue.swing = if s.is_finite() {
            (s as f64).clamp(0.5, 0.75)
        } else {
            0.5
        };
    }

    pub fn set_gains(&mut self, g: Gains) {
        self.tracker.set_gains(g);
    }

    /// Latch the clock: at absolute sample `at_sample` the bar position is `phase` beats
    /// (`0 <= phase < bar_beats`) and the host tempo is `tempo_bpm`. Replaces any earlier run.
    pub fn start(&mut self, at_sample: u64, tempo_bpm: f64, phase: f64, bar_beats: f64) {
        self.queue.len = 0;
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

    /// Process the block `[block_start, block_start + len)`: feed its onsets (sorted by sample,
    /// all inside the block) to the tracker, schedule the beats that fall in the block, and emit
    /// tracker events and then the block's notes in order.
    pub fn process(
        &mut self,
        block_start: u64,
        len: usize,
        onsets: &[Onset],
        mut emit: impl FnMut(Output),
    ) {
        let end = block_start + len as u64;
        let Engine { tracker, queue } = self;
        let mut on_ev = |e: TrackerEvent| {
            if let TrackerEvent::Beat(b) = &e {
                queue.beat(b);
            }
            emit(Output::Track(e));
        };
        for o in onsets {
            if o.sample >= block_start && o.sample < end {
                tracker.onset(o, &mut on_ev);
            }
        }
        tracker.advance(end, &mut on_ev);
        while let Some(e) = self.pop_before(end) {
            emit(Output::Note(e));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Role;

    const SR: f64 = 48_000.0;

    fn collect(e: &mut Engine, total: u64, block: u64, onsets: &[Onset]) -> Vec<NoteEvent> {
        let mut out = Vec::new();
        let mut t = 0;
        let mut k = 0;
        while t < total {
            let n = block.min(total - t);
            let k0 = k;
            while k < onsets.len() && onsets[k].sample < t + n {
                k += 1;
            }
            e.process(t, n as usize, &onsets[k0..k], |ev| {
                if let Output::Note(n) = ev {
                    out.push(n)
                }
            });
            t += n;
        }
        out
    }

    fn ons(v: &[NoteEvent], key: u8) -> Vec<u64> {
        v.iter()
            .filter(|e| e.on && e.key == key)
            .map(|e| e.sample)
            .collect()
    }

    #[test]
    fn kicks_land_on_beats_from_phase_zero() {
        let mut e = Engine::new(SR);
        e.start(1000, 120.0, 0.0, 4.0);
        let v = collect(&mut e, 100_000, 256, &[]);
        // 120 bpm at 48 kHz: 24000 samples per beat.
        assert_eq!(ons(&v, KICK), vec![1000, 25_000, 49_000, 73_000, 97_000]);
    }

    #[test]
    fn mid_beat_phase_waits_for_next_beat() {
        let mut e = Engine::new(SR);
        e.start(2560, 120.0, 1.5, 4.0);
        let v = collect(&mut e, 90_000, 256, &[]);
        assert_eq!(ons(&v, KICK), vec![14_560, 38_560, 62_560, 86_560]);
    }

    #[test]
    fn hat_on_the_off_beat_straight_and_swung() {
        for (swing, off) in [(0.5f32, 12_000u64), (0.62, 14_880)] {
            let mut e = Engine::new(SR);
            e.set_swing(swing);
            e.start(0, 120.0, 0.0, 4.0);
            let v = collect(&mut e, 100_000, 512, &[]);
            let hats = ons(&v, HAT);
            assert_eq!(
                &hats[..3],
                &[off, off + 24_000, off + 48_000],
                "swing {swing}"
            );
        }
    }

    #[test]
    fn output_is_block_size_invariant() {
        // With a player: bass on beats slightly behind a 97.3 bpm prior, piano off-beats.
        let p = 60.0 / 95.0;
        let mut onsets: Vec<Onset> = (0..40)
            .flat_map(|k| {
                let t = 0.2 + k as f64 * p;
                [
                    Onset {
                        sample: (t * SR) as u64,
                        role: Role::Bass,
                        key: 40,
                        velocity: 0.8,
                    },
                    Onset {
                        sample: ((t + 0.62 * p) * SR) as u64,
                        role: Role::Piano,
                        key: 64,
                        velocity: 0.6,
                    },
                ]
            })
            .collect();
        onsets.sort_by_key(|o| o.sample);
        let total = 1_300_000;
        let mut reference = None;
        for block in [1u64, 17, 64, 512, 4096, 200_000, total] {
            let mut e = Engine::new(SR);
            e.start(333, 97.3, 2.25, 4.0);
            let v = collect(&mut e, total, block, &onsets);
            match &reference {
                None => reference = Some(v),
                Some(r) => assert_eq!(&v, r, "block {block}"),
            }
        }
        assert!(reference.unwrap().len() > 60);
    }

    #[test]
    fn queue_is_sorted_and_offs_follow_ons() {
        let mut e = Engine::new(SR);
        e.start(0, 240.0, 0.0, 4.0);
        e.process(0, 100_000, &[], |_| {});
        e.process(100_000, 1, &[], |_| {});
        let q = e.queue();
        assert!(q.windows(2).all(|w| w[0].sample <= w[1].sample));
        assert!(q.iter().all(|e| e.channel == 9));
    }

    #[test]
    fn nothing_before_start_or_after_stop() {
        let mut e = Engine::new(SR);
        assert!(collect(&mut e, 50_000, 256, &[]).is_empty());
        e.start(50_000, 120.0, 0.0, 4.0);
        e.process(50_000, 256, &[], |_| {});
        e.stop(60_000);
        let mut after = Vec::new();
        e.process(60_000, 100_000, &[], |ev| {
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
        // Stop between a kick and its hat, and between a note-on and its note-off: every
        // emitted note-off pairs with an emitted note-on.
        for stop in [6_000u64, 12_500, 24_010, 30_000, 37_000] {
            let mut e = Engine::new(SR);
            e.start(0, 120.0, 0.0, 4.0);
            let mut notes = Vec::new();
            let mut t = 0;
            while t < stop {
                let len = 64.min(stop - t);
                e.process(t, len as usize, &[], |o| {
                    if let Output::Note(n) = o {
                        notes.push(n)
                    }
                });
                t += len;
            }
            e.stop(stop);
            e.process(stop, 50_000, &[], |o| {
                if let Output::Note(n) = o {
                    notes.push(n)
                }
            });
            for key in [KICK, HAT] {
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
            let mut e = Engine::new(SR);
            e.set_energy(energy);
            e.start(0, 120.0, 1.0, 4.0);
            let mut first = None;
            e.process(0, 1000, &[], |ev| {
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
        let mut e = Engine::new(SR);
        e.start(0, 120.0, 0.0, 4.0);
        e.process(0, 30_000, &[], |_| {});
        e.start(100_000, 60.0, 0.0, 4.0);
        let mut v = Vec::new();
        e.process(100_000, 100_000, &[], |ev| {
            if let Output::Note(n) = ev {
                v.push(n)
            }
        });
        assert_eq!(ons(&v, KICK), vec![100_000, 148_000, 196_000]);
    }
}
