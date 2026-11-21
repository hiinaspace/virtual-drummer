//! Transport latch: turns host transport snapshots into `Engine::start`/`stop`.
//!
//! Shared by the plugin and by `drumrender`, so offline replay does exactly what the plugin
//! does.

use crate::engine::{Engine, Output, Pad};
use crate::patterns::Style;
use crate::planner::{CueQuantize, DEFAULT_PAD_NOTES, PlanCtl};
use crate::tracker::{Gains, Onset, TrackerConfig};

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

/// Per-block plugin parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Controls {
    pub enabled: bool,
    pub energy: f32,
    /// 0 = hold my tempo, 1 = follow closely.
    pub follow: f32,
    /// Added to the style's own swing ratio (0 = the style's default, up to 0.15).
    pub swing: f32,
    pub style: Style,
    /// 2, 4 or 8.
    pub phrase_bars: u8,
    pub quantize: CueQuantize,
    /// Beats of warning a cue needs to get its set-up fill.
    pub cue_lead: u8,
    pub break_bars: u8,
    pub solo_bars: u8,
    /// Note numbers of the pads on channel 10: Fill, Break, Variant, Solo, Ending, One.
    pub pad_notes: [u8; 6],
}

impl Default for Controls {
    fn default() -> Self {
        let p = PlanCtl::default();
        Controls {
            enabled: true,
            energy: 0.5,
            follow: 0.5,
            swing: 0.0,
            style: p.style,
            phrase_bars: p.phrase_bars,
            quantize: p.quantize,
            cue_lead: p.lead_beats,
            break_bars: p.break_bars,
            solo_bars: p.solo_bars,
            pad_notes: DEFAULT_PAD_NOTES,
        }
    }
}

impl Controls {
    pub fn plan(&self) -> PlanCtl {
        PlanCtl {
            energy: self.energy,
            swing_adjust: self.swing,
            style: self.style,
            phrase_bars: self.phrase_bars,
            quantize: self.quantize,
            lead_beats: self.cue_lead,
            break_bars: self.break_bars,
            solo_bars: self.solo_bars,
        }
    }
}

pub struct Drummer {
    pub engine: Engine,
    /// Tempo taken at the last latch (for logs and summaries).
    pub latched_tempo: Option<f64>,
    last_follow: Option<u32>,
    /// Gains override (evaluation only): when set, `Controls::follow` is ignored.
    fixed_gains: Option<Gains>,
}

impl Drummer {
    pub fn new(sample_rate: f64) -> Self {
        Self::with_config(sample_rate, TrackerConfig::default())
    }

    pub fn with_config(sample_rate: f64, cfg: TrackerConfig) -> Self {
        Self {
            engine: Engine::with_config(sample_rate, cfg),
            latched_tempo: None,
            last_follow: None,
            fixed_gains: None,
        }
    }

    /// Use these gains whatever the Follow control says (evaluation of broken trackers).
    pub fn fix_gains(&mut self, g: Gains) {
        self.fixed_gains = Some(g);
        self.engine.set_gains(g);
    }

    /// Process one block. When the transport starts running (after pre-roll) the host tempo and
    /// bar phase are read once; after that the transport is only watched for stopping.
    /// `onsets` are this block's tracking inputs and `pads` its channel-10 note-ons, each sorted
    /// by sample.
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &mut self,
        snap: &TransportSnap,
        ctl: &Controls,
        block_start: u64,
        len: usize,
        onsets: &[Onset],
        pads: &[Pad],
        emit: impl FnMut(Output),
    ) {
        if self.fixed_gains.is_none() && self.last_follow != Some(ctl.follow.to_bits()) {
            self.last_follow = Some(ctl.follow.to_bits());
            self.engine.set_gains(Gains::from_follow(ctl.follow as f64));
        }
        let want = ctl.enabled && snap.running();
        if want && !self.engine.is_running() {
            let tempo = snap.tempo.unwrap_or(DEFAULT_TEMPO);
            self.latched_tempo = Some(tempo);
            self.engine
                .start(block_start, tempo, snap.bar_phase(), snap.bar_beats());
        } else if !want && self.engine.is_running() {
            self.engine.stop(block_start);
        }
        self.engine.set_plan_controls(ctl.plan());
        self.engine.set_pad_notes(ctl.pad_notes);
        self.engine.process(block_start, len, onsets, pads, emit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::NoteEvent;
    use crate::patterns::{KICK, RIDE};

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
        d.process(snap, &Controls::default(), start, len, &[], &[], |e| {
            if let Output::Note(n) = e {
                v.push(n)
            }
        });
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
        d.engine.planner_mut().set_feel(false);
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
        assert!(v.iter().all(|e| e.sample >= 512));
        assert!(v.iter().any(|e| e.sample == 512 && e.key == KICK));
        // The host tempo changing afterwards does not move the clock.
        let mut faster = playing(0.01);
        faster.tempo = Some(200.0);
        let rest: Vec<_> = (0..200)
            .flat_map(|i| run(&mut d, &faster, 768 + i * 256, 256))
            .filter(|e| e.on && e.key == KICK)
            .collect();
        // The next kick of the groove is on beat 3 (the host tempo change is ignored).
        assert_eq!(rest[0].sample, 512 + 48_000);
    }

    #[test]
    fn stopped_and_disabled_emit_nothing() {
        let mut d = Drummer::new(48_000.0);
        assert!(run(&mut d, &TransportSnap::default(), 0, 48_000).is_empty());
        let mut v = Vec::new();
        let off = Controls {
            enabled: false,
            ..Controls::default()
        };
        d.process(&playing(0.0), &off, 0, 48_000, &[], &[], |e| v.push(e));
        assert!(v.is_empty());
        let v = run(&mut d, &playing(0.0), 48_000, 48_000);
        assert!(v.iter().any(|e| e.key == RIDE || e.key == KICK));
        let mut stopped = playing(0.0);
        stopped.playing = false;
        let v = run(&mut d, &stopped, 96_000, 96_000);
        assert!(v.iter().all(|e| !e.on));
    }
}
