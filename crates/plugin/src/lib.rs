//! Virtual Drummer: a thin CLAP note effect around `drummer::Drummer`.
//!
//! One note input, one note output. Input notes are logged and not forwarded (channel 10 is
//! cues; other notes are bass or piano by the split key). When the host transport starts
//! playing (after any pre-roll) the drummer takes host tempo and bar phase once, then runs its
//! own clock, bent toward the bass and piano onsets by the tracker (`Follow` sets how much),
//! and emits General MIDI drums on channel 10 while the tracker is locked, until the
//! transport stops. Tracker beats and state changes are logged so a take can be replayed.

use std::sync::Arc;

use drummer::{
    Controls, Drummer, NoteEvent as DrumNote, Onset, Output, Role, TrackerEvent, TransportSnap,
    classify,
};
use nice_plug::midi::{Channel, Key, VoiceID};
use nice_plug::prelude::*;

pub mod logger;
use logger::{InputLogger, Kind, NO_SNAP, NO_TRK, Record, Snap, Trk};

/// Onsets kept per block (more are dropped from tracking, still logged).
const MAX_ONSETS: usize = 512;

#[derive(Params)]
pub struct DrummerParams {
    /// Automatable; map it to a Bitwig modulator or automation lane.
    #[id = "energy"]
    pub energy: FloatParam,
    /// Notes below this key are bass, the rest piano (channel 10 is always cues).
    #[id = "splitkey"]
    pub split_key: IntParam,
    #[id = "enabled"]
    pub enabled: BoolParam,
    /// 0 = hold my tempo, 1 = follow the player closely.
    #[id = "follow"]
    pub follow: FloatParam,
    /// Off-beat hat position: 50 % straight, about 60-67 % swung.
    #[id = "swing"]
    pub swing: FloatParam,
}

impl Default for DrummerParams {
    fn default() -> Self {
        Self {
            energy: FloatParam::new("Energy", 0.5, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_unit(" %")
                .with_value_to_string(formatters::v2s_f32_percentage(0))
                .with_string_to_value(formatters::s2v_f32_percentage()),
            split_key: IntParam::new("Split key", 60, IntRange::Linear { min: 0, max: 127 }),
            enabled: BoolParam::new("Enabled", true),
            follow: FloatParam::new("Follow", 0.5, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_unit(" %")
                .with_value_to_string(formatters::v2s_f32_percentage(0))
                .with_string_to_value(formatters::s2v_f32_percentage()),
            swing: FloatParam::new(
                "Swing",
                0.6,
                FloatRange::Linear {
                    min: 0.5,
                    max: 0.75,
                },
            )
            .with_unit(" %")
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),
        }
    }
}

type LastKey = (bool, u8, i64, i32, i32, bool);
type LastParams = (u32, u8, bool, u32, u32);

const NO_ONSET: Onset = Onset {
    sample: 0,
    role: Role::Bass,
    key: 0,
    velocity: 0.0,
};

pub struct VirtualDrummer {
    params: Arc<DrummerParams>,
    drummer: Drummer,
    logger: Option<InputLogger>,
    sample_rate: f32,
    sample_time: u64,
    last_key: LastKey,
    next_periodic: u64,
    last_params: Option<LastParams>,
    logged_any: bool,
    onsets: Box<[Onset; MAX_ONSETS]>,
}

impl Default for VirtualDrummer {
    fn default() -> Self {
        Self {
            params: Arc::new(DrummerParams::default()),
            drummer: Drummer::new(48_000.0),
            logger: None,
            sample_rate: 48_000.0,
            sample_time: 0,
            last_key: (false, 2, 0, 0, 0, false),
            next_periodic: 0,
            last_params: None,
            logged_any: false,
            onsets: Box::new([NO_ONSET; MAX_ONSETS]),
        }
    }
}

fn channel_number(c: Channel) -> u8 {
    match c {
        Channel::Number(n) => n,
        Channel::Wildcard => 0,
    }
}

fn role_code(r: Role) -> u8 {
    match r {
        Role::Cue => 1,
        Role::Bass => 2,
        Role::Piano => 3,
    }
}

fn snap_from(t: &Transport) -> TransportSnap {
    TransportSnap {
        playing: t.playing,
        preroll: t.preroll_active,
        tempo: t.tempo,
        pos_beats: t.pos_beats,
        bar_start_beats: if t.pos_beats.is_some() {
            t.bar_start_pos_beats
        } else {
            None
        },
        sig_num: t.time_sig_numerator,
        sig_den: t.time_sig_denominator,
    }
}

fn log_snap(s: &TransportSnap, t: &Transport) -> Snap {
    Snap {
        playing: s.playing,
        preroll: match s.preroll {
            Some(false) => 0,
            Some(true) => 1,
            None => 2,
        },
        tempo: s.tempo.unwrap_or(f64::NAN),
        pos_beats: s.pos_beats.unwrap_or(f64::NAN),
        bar_start_beats: s.bar_start_beats.unwrap_or(f64::NAN),
        bar: t.bar_number.unwrap_or(i32::MIN),
        sig_num: s.sig_num.unwrap_or(0),
        sig_den: s.sig_den.unwrap_or(0),
    }
}

impl VirtualDrummer {
    fn push(&mut self, r: Record) {
        if let Some(l) = self.logger.as_mut() {
            l.push(r);
            self.logged_any = true;
        }
    }
}

impl Plugin for VirtualDrummer {
    const NAME: &'static str = "Virtual Drummer";
    const VENDOR: &'static str = "Hiina";
    const URL: &'static str = "";
    const EMAIL: &'static str = "hiina@hiina.space";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    // Note effect: no audio ports. (Untested in Bitwig whether process() keeps running with
    // the transport stopped; the fallback is a stereo pass-through layout.)
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[];

    const MIDI_INPUT: MidiConfig = MidiConfig::MidiCCs;
    const MIDI_OUTPUT: MidiConfig = MidiConfig::Basic;
    const SAMPLE_ACCURATE_AUTOMATION: bool = false;

    type Editor = ();
    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn activate(
        &mut self,
        _audio_io_layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        _context: &mut impl ActivateContext<Self>,
    ) -> bool {
        self.sample_rate = buffer_config.sample_rate;
        self.drummer = Drummer::new(buffer_config.sample_rate as f64);
        self.sample_time = 0;
        self.last_key = (false, 2, 0, 0, 0, false);
        self.next_periodic = 0;
        self.last_params = None;
        self.logged_any = false;
        if self.logger.is_none()
            && let Some(dir) = logger::default_dir()
        {
            self.logger = InputLogger::start(dir).ok();
        }
        if let Some(l) = &self.logger {
            l.set_sample_rate(buffer_config.sample_rate);
        }
        true
    }

    fn reset(&mut self) {
        let t = self.sample_time;
        self.drummer.engine.stop(t);
        // Force a transport line on the next block: the drummer re-latches there.
        self.last_key.1 = u8::MAX;
        self.push(Record {
            kind: Kind::Reset,
            channel: 0,
            number: 0,
            value: 0.0,
            role: 0,
            sample: t,
            mono_ns: self.logger.as_ref().map_or(0, |l| l.now_ns()),
            snap: NO_SNAP,
            trk: NO_TRK,
            extra: [0.0; 2],
        });
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        let n = buffer.samples();
        let block_start = self.sample_time;
        let mono_ns = self.logger.as_ref().map_or(0, |l| l.now_ns());
        let split = self.params.split_key.value().clamp(0, 127) as u8;
        let enabled = self.params.enabled.value();
        let energy = self.params.energy.value();
        let follow = self.params.follow.value();
        let swing = self.params.swing.value();
        let mut n_onsets = 0usize;

        // Input: classify and log; nothing is forwarded.
        while let Some(ev) = context.next_event() {
            let (kind, channel, number, value, timing, role) = match ev {
                NoteEvent::NoteOn {
                    timing,
                    channel,
                    key: Key::Number(k),
                    velocity,
                    ..
                } => {
                    let ch = channel_number(channel);
                    (
                        Kind::NoteOn,
                        ch,
                        k,
                        velocity,
                        timing,
                        role_code(classify(ch, k, split)),
                    )
                }
                NoteEvent::NoteOff {
                    timing,
                    channel,
                    key: Key::Number(k),
                    velocity,
                    ..
                } => {
                    let ch = channel_number(channel);
                    (
                        Kind::NoteOff,
                        ch,
                        k,
                        velocity,
                        timing,
                        role_code(classify(ch, k, split)),
                    )
                }
                NoteEvent::MidiCC {
                    timing,
                    channel,
                    cc,
                    value,
                } => (Kind::Cc, channel, cc, value, timing, 0),
                _ => continue,
            };
            let sample = block_start + timing as u64;
            if kind == Kind::NoteOn && role != role_code(Role::Cue) && n_onsets < MAX_ONSETS {
                self.onsets[n_onsets] = Onset {
                    sample,
                    role: if role == role_code(Role::Bass) {
                        Role::Bass
                    } else {
                        Role::Piano
                    },
                    key: number,
                    velocity: value,
                };
                n_onsets += 1;
            }
            self.push(Record {
                kind,
                channel,
                number,
                value,
                role,
                sample,
                mono_ns,
                snap: NO_SNAP,
                trk: NO_TRK,
                extra: [0.0; 2],
            });
        }

        // Transport: log state changes (and every quarter second while playing).
        let transport = context.transport();
        let snap = snap_from(transport);
        let key: LastKey = (
            snap.playing,
            match snap.preroll {
                Some(false) => 0,
                Some(true) => 1,
                None => 2,
            },
            snap.tempo.map_or(0, |t| (t * 100.0).round() as i64),
            snap.sig_num.unwrap_or(0),
            snap.sig_den.unwrap_or(0),
            // Logged when the drummer would latch or unlatch, so replay latches on this sample.
            snap.running(),
        );
        let was_playing = self.last_key.0;
        let changed = key != self.last_key && (snap.playing || was_playing);
        let periodic = snap.playing && block_start >= self.next_periodic;
        if changed || periodic {
            let s = log_snap(&snap, transport);
            self.last_key = key;
            self.next_periodic = block_start + (self.sample_rate / 4.0) as u64;
            self.push(Record {
                kind: Kind::Transport,
                channel: 0,
                number: 0,
                value: 0.0,
                role: 0,
                sample: block_start,
                mono_ns,
                snap: s,
                trk: NO_TRK,
                extra: [0.0; 2],
            });
        }

        // Parameters: logged when changed, but never the first thing in an idle session.
        let cur = (
            energy.to_bits(),
            split,
            enabled,
            follow.to_bits(),
            swing.to_bits(),
        );
        if Some(cur) != self.last_params && self.logged_any {
            self.last_params = Some(cur);
            self.push(Record {
                kind: Kind::Params,
                channel: enabled as u8,
                number: split,
                value: energy,
                role: 0,
                sample: block_start,
                mono_ns,
                snap: NO_SNAP,
                trk: NO_TRK,
                extra: [follow, swing],
            });
        }

        // Output.
        let Self {
            drummer,
            logger,
            onsets,
            ..
        } = self;
        let ctl = Controls {
            enabled,
            energy,
            follow,
            swing,
        };
        let ons = &onsets[..n_onsets];
        drummer.process(&snap, &ctl, block_start, n, ons, |out: Output| match out {
            Output::Note(e) => {
                let e: DrumNote = e;
                let timing =
                    (e.sample.saturating_sub(block_start) as u32).min(n.saturating_sub(1) as u32);
                let channel = Channel::Number(e.channel);
                let key = Key::Number(e.key);
                let ev = if e.on {
                    NoteEvent::NoteOn {
                        timing,
                        voice_id: VoiceID::Wildcard,
                        channel,
                        key,
                        velocity: e.velocity,
                    }
                } else {
                    NoteEvent::NoteOff {
                        timing,
                        voice_id: VoiceID::Wildcard,
                        channel,
                        key,
                        velocity: 0.0,
                    }
                };
                let _ = context.try_send_event(ev);
                if let Some(l) = logger.as_mut() {
                    l.push(Record {
                        kind: if e.on {
                            Kind::OutNoteOn
                        } else {
                            Kind::OutNoteOff
                        },
                        channel: e.channel,
                        number: e.key,
                        value: e.velocity,
                        role: 0,
                        sample: block_start + timing as u64,
                        mono_ns,
                        snap: NO_SNAP,
                        trk: NO_TRK,
                        extra: [0.0; 2],
                    });
                }
            }
            Output::Track(t) => {
                let Some(l) = logger.as_mut() else { return };
                let (kind, sample, trk) = match t {
                    TrackerEvent::Beat(b) => (
                        Kind::Beat,
                        b.sample,
                        Trk {
                            index: b.index,
                            bar_pos: b.bar_pos,
                            state: b.state.code(),
                            from: b.state.code(),
                            audible: b.audible,
                            period_s: b.period_s,
                            player_period_s: b.player_period_s,
                            phase_err_s: b.phase_err_s,
                            conf: b.confidence,
                        },
                    ),
                    TrackerEvent::State { sample, from, to } => (
                        Kind::State,
                        sample,
                        Trk {
                            state: to.code(),
                            from: from.code(),
                            ..NO_TRK
                        },
                    ),
                };
                l.push(Record {
                    kind,
                    channel: 0,
                    number: 0,
                    value: 0.0,
                    role: 0,
                    sample,
                    mono_ns,
                    snap: NO_SNAP,
                    trk,
                    extra: [0.0; 2],
                });
            }
        });

        self.sample_time += n as u64;
        ProcessStatus::KeepAlive
    }
}

impl ClapPlugin for VirtualDrummer {
    const CLAP_ID: &'static str = "space.hiina.virtual-drummer";
    const CLAP_DESCRIPTION: Option<&'static str> =
        Some("Virtual drummer note effect: General MIDI drums on its own clock");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::NoteEffect, ClapFeature::Utility];

    fn remote_controls(&self, context: &mut impl RemoteControlsContext) {
        let p = &self.params;
        context.add_section("Virtual Drummer", |section| {
            section.add_page("Drummer", |page| {
                page.add_param(&p.energy);
                page.add_param(&p.follow);
                page.add_param(&p.swing);
                page.add_param(&p.split_key);
                page.add_param(&p.enabled);
            });
        });
    }
}

nice_export_clap!(VirtualDrummer);
