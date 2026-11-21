//! Offline replay of the drummer core: the same `Drummer` the plugin runs, fed from a MIDI file
//! (simulated constant-tempo transport) or from a plugin session log (the recorded transport,
//! parameters and input notes). A log replay can be checked bit-exactly against the output
//! events and tracker beats the plugin logged.

use std::path::Path;

use drummer::{
    BeatInfo, Controls, Drummer, Gains, NoteEvent, Onset, Output, Role, TrackState, TrackerConfig,
    TrackerEvent, TransportSnap, classify,
};
use midly::{MetaMessage, MidiMessage, Smf, Timing, TrackEventKind};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InKind {
    NoteOn,
    NoteOff,
    Cc,
}

#[derive(Clone, Copy, Debug)]
pub struct InEvent {
    pub sample: u64,
    pub kind: InKind,
    pub channel: u8,
    pub number: u8,
    pub velocity: f32,
    /// The role the plugin logged (newer logs); otherwise classified at replay.
    pub role: Option<Role>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParamsAt {
    pub sample: u64,
    pub energy: f32,
    pub split: u8,
    pub enabled: bool,
    pub follow: f32,
    pub swing: f32,
}

/// The plugin's parameter defaults (what a log means when it has no `params` line yet).
pub const PLUGIN_DEFAULTS: ParamsAt = ParamsAt {
    sample: 0,
    energy: 0.5,
    split: 60,
    enabled: true,
    follow: 0.5,
    swing: 0.6,
};

pub enum TransportSource {
    /// Constant tempo, `count_in_beats` of pre-roll, then playing from sample 0 of the song.
    Simulated { tempo: f64, count_in_beats: f64 },
    /// Snapshots from a plugin log (state changes plus periodic).
    Recorded(Vec<(u64, TransportSnap)>),
}

/// What a plugin log says the plugin did (for the bit-exact check).
#[derive(Default)]
pub struct Logged {
    pub notes: Vec<NoteEvent>,
    /// (sample, index, state, audible)
    pub beats: Vec<(u64, i64, TrackState, bool)>,
    pub has_tracker: bool,
    pub dropped: bool,
}

pub struct Replay {
    pub sr: f64,
    pub events: Vec<InEvent>,
    pub params: Vec<ParamsAt>,
    pub transport: TransportSource,
    pub resets: Vec<u64>,
    pub total_samples: u64,
    pub logged: Logged,
}

/// Replay options beyond what the input says.
#[derive(Clone, Copy, Debug)]
pub struct Opts {
    pub block: usize,
    pub cfg: TrackerConfig,
    /// Override the logged Follow value.
    pub follow: Option<f32>,
    /// Ignore Follow and use these gains (evaluation of deliberately broken trackers).
    pub fixed_gains: Option<Gains>,
    /// Multiply the host tempo the drummer latches (wrong-prior experiments).
    pub tempo_scale: f64,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            block: 256,
            cfg: TrackerConfig::default(),
            follow: None,
            fixed_gains: None,
            tempo_scale: 1.0,
        }
    }
}

#[derive(Default)]
pub struct ReplayOut {
    pub notes: Vec<NoteEvent>,
    pub beats: Vec<BeatInfo>,
    pub states: Vec<(u64, TrackState, TrackState)>,
    pub latched_tempo: Option<f64>,
}

// ---- input: MIDI file -------------------------------------------------------------------

/// Load a MIDI file. The first tempo of the file (or `tempo`) is used for the whole file
/// (tempo maps are not applied).
pub fn load_midi(
    path: &Path,
    tempo: Option<f64>,
    count_in_bars: f64,
    sr: f64,
    base: ParamsAt,
) -> Result<Replay, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let smf = Smf::parse(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    let Timing::Metrical(tpb) = smf.header.timing else {
        return Err("SMPTE-timed MIDI files are not supported".into());
    };
    let tpb = tpb.as_int() as f64;
    let mut file_tempo_us: Option<u32> = None;
    let mut raw: Vec<(u64, InKind, u8, u8, f32)> = Vec::new();
    for track in &smf.tracks {
        let mut tick = 0u64;
        for ev in track {
            tick += ev.delta.as_int() as u64;
            match ev.kind {
                TrackEventKind::Meta(MetaMessage::Tempo(t)) => {
                    file_tempo_us.get_or_insert(t.as_int());
                }
                TrackEventKind::Midi { channel, message } => {
                    let ch = channel.as_int();
                    match message {
                        MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => raw.push((
                            tick,
                            InKind::NoteOn,
                            ch,
                            key.as_int(),
                            vel.as_int() as f32 / 127.0,
                        )),
                        MidiMessage::NoteOn { key, .. } | MidiMessage::NoteOff { key, .. } => {
                            raw.push((tick, InKind::NoteOff, ch, key.as_int(), 0.0))
                        }
                        MidiMessage::Controller { controller, .. } => {
                            raw.push((tick, InKind::Cc, ch, controller.as_int(), 0.0))
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
    let tempo = tempo
        .or(file_tempo_us.map(|us| 60_000_000.0 / us as f64))
        .unwrap_or(120.0);
    let count_in_beats = count_in_bars * 4.0;
    let to_samples =
        |tick: u64| ((tick as f64 / tpb + count_in_beats) * 60.0 / tempo * sr).round() as u64;
    raw.sort_by_key(|r| r.0);
    let events: Vec<InEvent> = raw
        .into_iter()
        .map(|(t, kind, channel, number, velocity)| InEvent {
            sample: to_samples(t),
            kind,
            channel,
            number,
            velocity,
            role: None,
        })
        .collect();
    let last = events.last().map_or(0, |e| e.sample);
    // Run one bar past the last input event so the drummer plays out.
    let total = last + (4.0 * 60.0 / tempo * sr) as u64;
    Ok(Replay {
        sr,
        events,
        params: vec![base],
        transport: TransportSource::Simulated {
            tempo,
            count_in_beats,
        },
        resets: vec![],
        total_samples: total,
        logged: Logged::default(),
    })
}

// ---- input: plugin log ------------------------------------------------------------------

fn role_from(s: &str) -> Option<Role> {
    match s {
        "cue" => Some(Role::Cue),
        "bass" => Some(Role::Bass),
        "piano" => Some(Role::Piano),
        _ => None,
    }
}

pub fn load_log(path: &Path, default_sr: f64, block: usize) -> Result<Replay, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_log(&text, default_sr, block)
}

pub fn parse_log(text: &str, default_sr: f64, block: usize) -> Result<Replay, String> {
    let mut sr = default_sr;
    let mut events = Vec::new();
    let mut snaps = Vec::new();
    let mut params = vec![PLUGIN_DEFAULTS];
    let mut resets = Vec::new();
    let mut logged = Logged::default();
    let mut last_sample = 0u64;
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(line).map_err(|e| format!("line {}: {e}", n + 1))?;
        let ty = v["type"].as_str().unwrap_or("");
        let sample = v["sample"].as_u64().unwrap_or(0);
        let u8f = |k: &str| v[k].as_u64().unwrap_or(0) as u8;
        let f32f = |k: &str| v[k].as_f64().unwrap_or(0.0) as f32;
        match ty {
            "session" => {
                if let Some(r) = v["sample_rate"].as_f64().filter(|r| *r > 0.0) {
                    sr = r;
                }
            }
            "note_on" | "note_off" | "cc" => {
                let (kind, num) = match ty {
                    "note_on" => (InKind::NoteOn, u8f("key")),
                    "note_off" => (InKind::NoteOff, u8f("key")),
                    _ => (InKind::Cc, u8f("cc")),
                };
                events.push(InEvent {
                    sample,
                    kind,
                    channel: u8f("channel"),
                    number: num,
                    velocity: if ty == "cc" {
                        f32f("value")
                    } else {
                        f32f("velocity")
                    },
                    role: v["role"].as_str().and_then(role_from),
                });
                last_sample = last_sample.max(sample);
            }
            "transport" => {
                let sig = v["sig"].as_array();
                snaps.push((
                    sample,
                    TransportSnap {
                        playing: v["playing"].as_bool().unwrap_or(false),
                        preroll: v["preroll"].as_bool(),
                        tempo: v["tempo"].as_f64(),
                        pos_beats: v["pos_beats"].as_f64(),
                        bar_start_beats: v["bar_start_beats"].as_f64(),
                        sig_num: sig.and_then(|s| s.first()?.as_i64()).map(|x| x as i32),
                        sig_den: sig.and_then(|s| s.get(1)?.as_i64()).map(|x| x as i32),
                    },
                ));
                last_sample = last_sample.max(sample);
            }
            "params" => {
                let d = PLUGIN_DEFAULTS;
                params.push(ParamsAt {
                    sample,
                    energy: v["energy"].as_f64().map_or(d.energy, |x| x as f32),
                    split: v["split_key"].as_u64().map_or(d.split, |x| x as u8),
                    enabled: v["enabled"].as_bool().unwrap_or(d.enabled),
                    follow: v["follow"].as_f64().map_or(d.follow, |x| x as f32),
                    swing: v["swing"].as_f64().map_or(d.swing, |x| x as f32),
                });
            }
            "reset" => resets.push(sample),
            "out_note_on" | "out_note_off" => {
                logged.notes.push(NoteEvent {
                    sample,
                    on: ty == "out_note_on",
                    channel: u8f("channel"),
                    key: u8f("key"),
                    velocity: f32f("velocity"),
                });
                last_sample = last_sample.max(sample);
            }
            "beat" => {
                logged.has_tracker = true;
                logged.beats.push((
                    sample,
                    v["index"].as_i64().unwrap_or(0),
                    v["state"]
                        .as_str()
                        .and_then(TrackState::from_name)
                        .unwrap_or(TrackState::Lost),
                    v["audible"].as_bool().unwrap_or(false),
                ));
                last_sample = last_sample.max(sample);
            }
            "dropped" => logged.dropped = true,
            _ => {}
        }
    }
    Ok(Replay {
        sr,
        events,
        params,
        transport: TransportSource::Recorded(snaps),
        resets,
        total_samples: last_sample + block as u64,
        logged,
    })
}

// ---- replay ----------------------------------------------------------------------------

impl TransportSource {
    /// Sample positions where the snapshot may change (blocks are split there).
    fn boundaries(&self, sr: f64) -> Vec<u64> {
        match self {
            TransportSource::Simulated {
                tempo,
                count_in_beats,
            } => vec![(count_in_beats * 60.0 / tempo * sr).round() as u64],
            TransportSource::Recorded(s) => s.iter().map(|x| x.0).collect(),
        }
    }

    pub fn snap_at(&self, sample: u64, sr: f64) -> TransportSnap {
        match self {
            TransportSource::Simulated {
                tempo,
                count_in_beats,
            } => {
                let pos = sample as f64 / sr * tempo / 60.0 - count_in_beats;
                TransportSnap {
                    playing: true,
                    preroll: Some(pos < 0.0),
                    tempo: Some(*tempo),
                    pos_beats: Some(pos),
                    bar_start_beats: Some((pos / 4.0).floor() * 4.0),
                    sig_num: Some(4),
                    sig_den: Some(4),
                }
            }
            TransportSource::Recorded(s) => {
                let i = s.partition_point(|x| x.0 <= sample);
                if i == 0 {
                    return TransportSnap::default();
                }
                let (at, mut snap) = s[i - 1];
                if at == sample {
                    return snap;
                }
                if let (true, Some(t), Some(p)) = (snap.playing, snap.tempo, snap.pos_beats) {
                    let adv = (sample - at) as f64 / sr * t / 60.0;
                    snap.pos_beats = Some(p + adv);
                    // The bar start only moves in whole bars.
                    if let Some(b) = snap.bar_start_beats {
                        let bar = snap.bar_beats();
                        snap.bar_start_beats = Some(b + ((p + adv - b) / bar).floor() * bar);
                    }
                }
                snap
            }
        }
    }
}

/// The tracking inputs of a replay: note-ons that are not cues, sorted by sample.
pub fn onsets(r: &Replay) -> Vec<Onset> {
    let mut v: Vec<Onset> = r
        .events
        .iter()
        .filter(|e| e.kind == InKind::NoteOn)
        .filter_map(|e| {
            let role = e.role.unwrap_or_else(|| {
                let pi = r
                    .params
                    .partition_point(|p| p.sample <= e.sample)
                    .saturating_sub(1);
                classify(e.channel, e.number, r.params[pi].split)
            });
            (role != Role::Cue).then_some(Onset {
                sample: e.sample,
                role,
                key: e.number,
                velocity: e.velocity,
            })
        })
        .collect();
    v.sort_by_key(|o| o.sample);
    v
}

pub fn replay(r: &Replay, o: &Opts) -> ReplayOut {
    let mut d = Drummer::with_config(r.sr, o.cfg);
    if let Some(g) = o.fixed_gains {
        d.fix_gains(g);
    }
    let ons = onsets(r);
    let mut out = ReplayOut::default();
    let mut bounds = r.transport.boundaries(r.sr);
    bounds.extend(r.params.iter().map(|p| p.sample));
    bounds.extend(r.resets.iter().copied());
    bounds.sort_unstable();
    bounds.dedup();
    let mut t = 0u64;
    let mut k = 0usize;
    let mut ri = 0usize;
    while t < r.total_samples {
        while ri < r.resets.len() && r.resets[ri] <= t {
            if r.resets[ri] == t {
                d.engine.stop(t);
            }
            ri += 1;
        }
        let next_bound = bounds.get(bounds.partition_point(|b| *b <= t)).copied();
        let mut end = (t + o.block as u64).min(r.total_samples);
        if let Some(b) = next_bound {
            end = end.min(b);
        }
        let mut snap = r.transport.snap_at(t, r.sr);
        if let Some(tempo) = snap.tempo.as_mut() {
            *tempo *= o.tempo_scale;
        }
        let pi = r
            .params
            .partition_point(|p| p.sample <= t)
            .saturating_sub(1);
        let p = r.params[pi];
        let ctl = Controls {
            enabled: p.enabled,
            energy: p.energy,
            follow: o.follow.unwrap_or(p.follow),
            swing: p.swing,
        };
        let k0 = k;
        while k < ons.len() && ons[k].sample < end {
            k += 1;
        }
        // Onsets before this block's start (none in practice) are dropped like the plugin would.
        let block_ons: Vec<Onset> = ons[k0..k]
            .iter()
            .filter(|x| x.sample >= t)
            .copied()
            .collect();
        d.process(
            &snap,
            &ctl,
            t,
            (end - t) as usize,
            &block_ons,
            |e| match e {
                Output::Note(n) => out.notes.push(n),
                Output::Track(TrackerEvent::Beat(b)) => out.beats.push(b),
                Output::Track(TrackerEvent::State { sample, from, to }) => {
                    out.states.push((sample, from, to))
                }
            },
        );
        t = end;
    }
    out.latched_tempo = d.latched_tempo;
    out
}

/// Compare a replay against what the plugin logged. `Ok(n)` = n notes matched.
pub fn check(r: &Replay, out: &ReplayOut) -> Result<usize, String> {
    if r.logged.dropped {
        return Err("the log reports dropped records; it cannot be checked".into());
    }
    let want = &r.logged.notes;
    let got = &out.notes;
    for (i, (w, g)) in want.iter().zip(got.iter()).enumerate() {
        if w != g {
            return Err(format!("note {i}: logged {w:?}, replayed {g:?}"));
        }
    }
    if want.len() != got.len() {
        return Err(format!(
            "logged {} notes, replayed {}",
            want.len(),
            got.len()
        ));
    }
    if r.logged.has_tracker {
        let gb: Vec<(u64, i64, TrackState, bool)> = out
            .beats
            .iter()
            .map(|b| (b.sample, b.index, b.state, b.audible))
            .collect();
        if gb != r.logged.beats {
            let i = gb
                .iter()
                .zip(r.logged.beats.iter())
                .position(|(a, b)| a != b)
                .unwrap_or(gb.len().min(r.logged.beats.len()));
            return Err(format!(
                "tracker beats differ at {i}: logged {:?}, replayed {:?} ({} vs {} beats)",
                r.logged.beats.get(i),
                gb.get(i),
                r.logged.beats.len(),
                gb.len()
            ));
        }
    }
    Ok(want.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_replay_follows_recorded_transport() {
        let text = concat!(
            "{\"type\":\"session\",\"plugin\":\"virtual-drummer\",\"sample_rate\":48000}\n",
            "{\"type\":\"note_on\",\"channel\":9,\"key\":36,\"velocity\":0.8,\"role\":\"cue\",\"sample\":100}\n",
            "{\"type\":\"note_on\",\"channel\":0,\"key\":40,\"velocity\":0.8,\"role\":\"bass\",\"sample\":200}\n",
            "{\"type\":\"transport\",\"playing\":true,\"preroll\":false,\"tempo\":120.0,\"pos_beats\":1.5,\"bar_start_beats\":0.0,\"bar\":0,\"sig\":[4,4],\"sample\":2560}\n",
            "{\"type\":\"transport\",\"playing\":false,\"preroll\":false,\"tempo\":120.0,\"pos_beats\":9.0,\"bar_start_beats\":8.0,\"bar\":2,\"sig\":[4,4],\"sample\":140800}\n",
        );
        let r = parse_log(text, 48_000.0, 256).unwrap();
        assert_eq!(r.events.len(), 2);
        assert_eq!(onsets(&r).len(), 1); // the cue is not an onset
        let out = replay(&r, &Opts::default());
        let kicks: Vec<u64> = out
            .notes
            .iter()
            .filter(|e| e.on && e.key == 36)
            .map(|e| e.sample)
            .collect();
        assert_eq!(
            kicks,
            vec![14_560, 38_560, 62_560, 86_560, 110_560, 134_560]
        );
        assert!(out.notes.iter().all(|e| e.sample <= 140_800 + 2400));
    }

    #[test]
    fn simulated_count_in_delays_the_first_kick() {
        let r = Replay {
            sr: 48_000.0,
            events: vec![],
            params: vec![PLUGIN_DEFAULTS],
            transport: TransportSource::Simulated {
                tempo: 120.0,
                count_in_beats: 8.0,
            },
            resets: vec![],
            total_samples: 480_000,
            logged: Logged::default(),
        };
        let out = replay(
            &r,
            &Opts {
                block: 1000,
                ..Opts::default()
            },
        );
        assert_eq!(out.latched_tempo, Some(120.0));
        let kicks: Vec<u64> = out
            .notes
            .iter()
            .filter(|e| e.on && e.key == 36)
            .map(|e| e.sample)
            .collect();
        assert_eq!(&kicks[..3], &[192_000, 216_000, 240_000]);
    }
}
