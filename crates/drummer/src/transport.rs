//! Transport latch: turns host transport snapshots into `Engine::start`/`stop`.
//!
//! Shared by the plugin and by `drumrender`, so offline replay does exactly what the plugin
//! does.

use crate::engine::{Engine, NoteEvent};

/// What the drummer needs from the host transport, one snapshot per block.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct TransportSnap {
    pub playing: bool,
    /// `None` when the host does not report pre-roll.
    pub preroll: Option<bool>,
    pub tempo: Option<f64>,
    /// Song position in quarter notes at the start of the block.
    pub pos_beats: Option<f64>,
    /// Start of the current bar in quarter notes.
    pub bar_start_beats: Option<f64>,
    pub sig_num: Option<i32>,
    pub sig_den: Option<i32>,
}

pub const DEFAULT_TEMPO: f64 = 120.0;

impl TransportSnap {
    /// Bar length in quarter notes (4 for 4/4, 3.5 for 7/8).
    pub fn bar_beats(&self) -> f64 {
        match (self.sig_num, self.sig_den) {
            (Some(n), Some(d)) if n > 0 && d > 0 => n as f64 * 4.0 / d as f64,
            _ => 4.0,
        }
    }

    /// Position inside the bar in quarter notes, `0 <= phase < bar_beats`.
    pub fn bar_phase(&self) -> f64 {
        let bar = self.bar_beats();
        match (self.pos_beats, self.bar_start_beats) {
            (Some(p), Some(b)) if p >= b && p - b < bar => p - b,
            (Some(p), _) => p.rem_euclid(bar),
            _ => 0.0,
        }
    }

    /// Playing, past any pre-roll or count-in.
    pub fn running(&self) -> bool {
        self.playing && self.preroll != Some(true) && self.pos_beats.is_none_or(|p| p >= 0.0)
    }
}

pub struct Drummer {
    pub engine: Engine,
    /// Tempo taken at the last latch (for logs and summaries).
    pub latched_tempo: Option<f64>,
}

impl Drummer {
    pub fn new(sample_rate: f64) -> Self {
        Self {
            engine: Engine::new(sample_rate),
            latched_tempo: None,
        }
    }

    /// Process one block. When the transport starts running (after pre-roll) the host tempo and
    /// bar phase are read once; after that the transport is only watched for stopping.
    pub fn process(
        &mut self,
        snap: &TransportSnap,
        enabled: bool,
        energy: f32,
        block_start: u64,
        len: usize,
        emit: impl FnMut(NoteEvent),
    ) {
        let want = enabled && snap.running();
        if want && !self.engine.is_running() {
            let tempo = snap.tempo.unwrap_or(DEFAULT_TEMPO);
            self.latched_tempo = Some(tempo);
            self.engine
                .start(block_start, tempo, snap.bar_phase(), snap.bar_beats());
        } else if !want && self.engine.is_running() {
            self.engine.stop(block_start);
        }
        self.engine.set_energy(energy);
        self.engine.process(block_start, len, emit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HAT, KICK};

    fn playing(pos: f64) -> TransportSnap {
        TransportSnap {
            playing: true,
            preroll: Some(false),
            tempo: Some(120.0),
            pos_beats: Some(pos),
            bar_start_beats: Some((pos / 4.0).floor() * 4.0),
            sig_num: Some(4),
            sig_den: Some(4),
        }
    }

    fn run(d: &mut Drummer, snap: &TransportSnap, start: u64, len: usize) -> Vec<NoteEvent> {
        let mut v = Vec::new();
        d.process(snap, true, 0.5, start, len, |e| v.push(e));
        v
    }

    #[test]
    fn phase_and_bars() {
        assert_eq!(playing(5.5).bar_phase(), 1.5);
        let mut s = playing(9.0);
        s.sig_num = Some(7);
        s.sig_den = Some(8);
        assert_eq!(s.bar_beats(), 3.5);
        s.bar_start_beats = None;
        assert_eq!(s.bar_phase(), 9.0f64.rem_euclid(3.5));
        assert_eq!(TransportSnap::default().bar_phase(), 0.0);
    }

    #[test]
    fn waits_for_preroll_then_latches_once() {
        let mut d = Drummer::new(48_000.0);
        let mut pre = playing(-4.0);
        pre.preroll = Some(true);
        assert!(run(&mut d, &pre, 0, 256).is_empty());
        // Hosts that report negative positions instead of the flag.
        let mut neg = playing(-1.0);
        neg.preroll = None;
        assert!(run(&mut d, &neg, 256, 256).is_empty());
        assert!(!d.engine.is_running());
        // Pre-roll over: latch at block start with phase 0.
        let v = run(&mut d, &playing(0.0), 512, 256);
        assert_eq!(v[0].sample, 512);
        assert_eq!(v[0].key, KICK);
        // The host tempo changing afterwards does not move the clock.
        let mut faster = playing(0.01);
        faster.tempo = Some(200.0);
        let rest: Vec<_> = (0..200)
            .flat_map(|i| run(&mut d, &faster, 768 + i * 256, 256))
            .filter(|e| e.on && e.key == KICK)
            .collect();
        assert_eq!(rest[0].sample, 512 + 24_000);
    }

    #[test]
    fn stopped_and_disabled_emit_nothing() {
        let mut d = Drummer::new(48_000.0);
        assert!(run(&mut d, &TransportSnap::default(), 0, 48_000).is_empty());
        let mut v = Vec::new();
        d.process(&playing(0.0), false, 0.5, 0, 48_000, |e| v.push(e));
        assert!(v.is_empty());
        let v = run(&mut d, &playing(0.0), 48_000, 48_000);
        assert!(v.iter().any(|e| e.key == HAT || e.key == KICK));
        let mut stopped = playing(0.0);
        stopped.playing = false;
        let v = run(&mut d, &stopped, 96_000, 96_000);
        assert!(v.iter().all(|e| !e.on));
    }
}
