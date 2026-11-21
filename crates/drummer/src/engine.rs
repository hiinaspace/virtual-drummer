//! The clock and the event queue.
//!
//! Time is in absolute samples (a counter the host wrapper keeps; it never resets). Beats are
//! quarter notes. `start` fixes a timeline once: bar position `phase` (in beats from the bar
//! start) corresponds to sample `at_sample`, and one beat is `60 / tempo` seconds from then on.
//! The host grid is not consulted again. Every event time is computed straight from the beat
//! number, so the output does not depend on how the host splits the audio into blocks.

use crate::{DRUM_CHANNEL, HAT, KICK};

/// Queue capacity. A block never schedules more than a few events; this bounds it for
/// pathological block sizes (a whole minute in one block would overflow and count drops).
pub const CAPACITY: usize = 256;

/// Bar position of the ghost hit, in beats from the bar start (not on any 16th-note grid).
pub const GHOST_OFFSET_BEATS: f64 = 2.37;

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

const EMPTY: NoteEvent = NoteEvent {
    sample: 0,
    on: false,
    channel: 0,
    key: 0,
    velocity: 0.0,
};

#[derive(Clone, Copy, Debug)]
struct Run {
    samples_per_beat: f64,
    bar_beats: f64,
    /// Sample of bar-beat 0 of the bar that was current at `start`.
    origin: f64,
    /// Next kick, as a beat number counted from the latch bar's downbeat.
    next_kick: u64,
    /// Next ghost, as a bar number counted from the latch bar.
    next_ghost: u64,
    ghost_offset: f64,
}

pub struct Engine {
    sample_rate: f64,
    energy: f32,
    run: Option<Run>,
    queue: [NoteEvent; CAPACITY],
    len: usize,
    dropped: u64,
}

impl Engine {
    pub fn new(sample_rate: f64) -> Self {
        Self {
            sample_rate,
            energy: 0.5,
            run: None,
            queue: [EMPTY; CAPACITY],
            len: 0,
            dropped: 0,
        }
    }

    pub fn is_running(&self) -> bool {
        self.run.is_some()
    }

    /// Events that did not fit in the queue since creation.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    pub fn set_energy(&mut self, e: f32) {
        self.energy = if e.is_finite() {
            e.clamp(0.0, 1.0)
        } else {
            0.5
        };
    }

    /// Latch the clock: at absolute sample `at_sample` the bar position is `phase` beats
    /// (`0 <= phase < bar_beats`) and the tempo is `tempo_bpm`. Replaces any earlier run.
    pub fn start(&mut self, at_sample: u64, tempo_bpm: f64, phase: f64, bar_beats: f64) {
        let tempo = if tempo_bpm.is_finite() && tempo_bpm > 1.0 {
            tempo_bpm
        } else {
            120.0
        };
        let bar_beats = if bar_beats.is_finite() && bar_beats >= 1.0 {
            bar_beats
        } else {
            4.0
        };
        let phase = if phase.is_finite() {
            phase.rem_euclid(bar_beats)
        } else {
            0.0
        };
        let spb = self.sample_rate * 60.0 / tempo;
        let ghost_offset = GHOST_OFFSET_BEATS.rem_euclid(bar_beats);
        self.len = 0;
        self.run = Some(Run {
            samples_per_beat: spb,
            bar_beats,
            origin: at_sample as f64 - phase * spb,
            next_kick: phase.ceil() as u64,
            next_ghost: if ghost_offset >= phase { 0 } else { 1 },
            ghost_offset,
        });
    }

    /// Stop at `at_sample`: pending note-ons are dropped, pending note-offs move to
    /// `at_sample` so nothing is left hanging.
    pub fn stop(&mut self, at_sample: u64) {
        self.run = None;
        let mut w = 0;
        for r in 0..self.len {
            let mut e = self.queue[r];
            if !e.on {
                e.sample = at_sample;
                self.queue[w] = e;
                w += 1;
            }
        }
        self.len = w;
    }

    fn push(&mut self, e: NoteEvent) {
        if self.len == CAPACITY {
            self.dropped += 1;
            return;
        }
        // Stable sorted insert: after every event at the same or an earlier sample.
        let mut i = self.len;
        while i > 0 && self.queue[i - 1].sample > e.sample {
            self.queue[i] = self.queue[i - 1];
            i -= 1;
        }
        self.queue[i] = e;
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

    /// Schedule every hit that starts before `end_sample`.
    pub fn schedule_until(&mut self, end_sample: u64) {
        let Some(mut run) = self.run else { return };
        let end = end_sample as f64;
        let energy = self.energy;
        loop {
            let kick_t = run.origin + run.next_kick as f64 * run.samples_per_beat;
            let ghost_beat = run.next_ghost as f64 * run.bar_beats + run.ghost_offset;
            let ghost_t = run.origin + ghost_beat * run.samples_per_beat;
            if kick_t.min(ghost_t) >= end {
                break;
            }
            if kick_t <= ghost_t {
                let downbeat = (run.next_kick as f64 % run.bar_beats) == 0.0;
                let v = 0.5 + 0.45 * energy + if downbeat { 0.05 } else { 0.0 };
                self.hit(kick_t, KICK, v.min(1.0));
                run.next_kick += 1;
            } else {
                self.hit(ghost_t, HAT, 0.25 + 0.35 * energy);
                run.next_ghost += 1;
            }
        }
        self.run = Some(run);
    }

    /// Upcoming events, sorted by sample.
    pub fn queue(&self) -> &[NoteEvent] {
        &self.queue[..self.len]
    }

    /// Remove and return the earliest event that starts before `end_sample`.
    pub fn pop_before(&mut self, end_sample: u64) -> Option<NoteEvent> {
        if self.len == 0 || self.queue[0].sample >= end_sample {
            return None;
        }
        let e = self.queue[0];
        self.queue.copy_within(1..self.len, 0);
        self.len -= 1;
        Some(e)
    }

    /// Schedule up to the end of the block `[block_start, block_start + len)` and emit its
    /// events in order.
    pub fn process(&mut self, block_start: u64, len: usize, mut emit: impl FnMut(NoteEvent)) {
        let end = block_start + len as u64;
        self.schedule_until(end);
        while let Some(e) = self.pop_before(end) {
            emit(e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 48_000.0;

    fn collect(e: &mut Engine, total: u64, block: u64) -> Vec<NoteEvent> {
        let mut out = Vec::new();
        let mut t = 0;
        while t < total {
            let n = block.min(total - t);
            e.process(t, n as usize, |ev| out.push(ev));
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
        let v = collect(&mut e, 100_000, 256);
        // 120 bpm at 48 kHz: 24000 samples per beat.
        assert_eq!(ons(&v, KICK), vec![1000, 25_000, 49_000, 73_000, 97_000]);
    }

    #[test]
    fn mid_beat_phase_waits_for_next_beat() {
        let mut e = Engine::new(SR);
        e.start(2560, 120.0, 1.5, 4.0);
        let v = collect(&mut e, 90_000, 256);
        assert_eq!(ons(&v, KICK), vec![14_560, 38_560, 62_560, 86_560]);
    }

    #[test]
    fn ghost_is_off_grid_once_per_bar() {
        let mut e = Engine::new(SR);
        e.start(0, 120.0, 0.0, 4.0);
        let v = collect(&mut e, 200_000, 512);
        let ghosts = ons(&v, HAT);
        // Beat 2.37 of each 4-beat bar: 2.37 * 24000 = 56880, then + 96000.
        assert_eq!(ghosts, vec![56_880, 152_880]);
        for g in ghosts {
            let sixteenth = 6000.0;
            let r = (g as f64 / sixteenth).fract();
            assert!(r > 0.05 && r < 0.95, "ghost at {g} is on a 16th grid line");
        }
    }

    #[test]
    fn ghost_already_passed_in_latch_bar_goes_to_next_bar() {
        let mut e = Engine::new(SR);
        e.start(0, 120.0, 3.0, 4.0);
        let v = collect(&mut e, 100_000, 256);
        // Phase 3.0: kick now; the next ghost is bar 1 beat 2.37 = 3.0 -> 6.37 = 3.37 beats away.
        assert_eq!(ons(&v, HAT), vec![(3.37f64 * 24_000.0).round() as u64]);
        assert_eq!(ons(&v, KICK)[0], 0);
    }

    #[test]
    fn output_is_block_size_invariant() {
        let mut reference = None;
        for block in [1u64, 17, 64, 512, 4096, 200_000] {
            let mut e = Engine::new(SR);
            e.start(333, 97.3, 2.25, 4.0);
            let v = collect(&mut e, 200_000, block);
            match &reference {
                None => reference = Some(v),
                Some(r) => assert_eq!(&v, r, "block {block}"),
            }
        }
        assert!(reference.unwrap().len() > 10);
    }

    #[test]
    fn queue_is_sorted_and_offs_follow_ons() {
        let mut e = Engine::new(SR);
        e.start(0, 240.0, 0.0, 4.0);
        e.schedule_until(100_000);
        let q = e.queue();
        assert!(q.windows(2).all(|w| w[0].sample <= w[1].sample));
        let ons = q.iter().filter(|e| e.on).count();
        let offs = q.iter().filter(|e| !e.on).count();
        assert_eq!(ons, offs);
        assert!(q.iter().all(|e| e.channel == 9));
    }

    #[test]
    fn nothing_before_start_or_after_stop() {
        let mut e = Engine::new(SR);
        assert!(collect(&mut e, 50_000, 256).is_empty());
        e.start(50_000, 120.0, 0.0, 4.0);
        e.process(50_000, 256, |_| {});
        e.stop(60_000);
        let mut after = Vec::new();
        e.process(60_000, 100_000, |ev| after.push(ev));
        assert!(after.iter().all(|ev| !ev.on), "{after:?}");
        assert!(after.iter().all(|ev| ev.sample == 60_000));
        assert!(!e.is_running());
        assert!(e.queue().is_empty());
    }

    #[test]
    fn energy_scales_velocity() {
        let vel = |energy: f32| {
            let mut e = Engine::new(SR);
            e.set_energy(energy);
            e.start(0, 120.0, 1.0, 4.0);
            let mut first = None;
            e.process(0, 1000, |ev| {
                if ev.on && first.is_none() {
                    first = Some(ev.velocity)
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
        e.process(0, 30_000, |_| {});
        e.start(100_000, 60.0, 0.0, 4.0);
        let mut v = Vec::new();
        e.process(100_000, 100_000, |ev| v.push(ev));
        assert_eq!(ons(&v, KICK), vec![100_000, 148_000, 196_000]);
    }
}
