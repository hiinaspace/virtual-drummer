//! Offline replay of the drummer core: the same `Drummer` the plugin runs, fed from a MIDI file
//! (simulated constant-tempo transport) or from a plugin session log (the recorded transport,
//! parameters and input notes). A log replay can be checked bit-exactly against the output
//! events and tracker beats the plugin logged.

use std::path::Path;

use drummer::{
    BeatInfo, Controls, CueKind, CueQuantize, DEFAULT_PAD_NOTES, Drummer, Gains, NoteEvent, Onset,
    Output, Pad, PlanEvent, Role, Style, TrackState, TrackerConfig, TrackerEvent, TransportSnap,
    classify,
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
    pub style: Style,
    pub phrase_bars: u8,
    pub quantize: CueQuantize,
    pub cue_lead: u8,
    pub break_bars: u8,
    pub solo_bars: u8,
    pub pad_notes: [u8; 6],
}

/// The plugin's parameter defaults (what a log means when it has no `params` line yet).
pub const PLUGIN_DEFAULTS: ParamsAt = ParamsAt {
    sample: 0,
    energy: 0.5,
    split: 60,
    enabled: true,
    follow: 0.5,
    swing: 0.0,
    style: Style::Swing,
    phrase_bars: 4,
    quantize: CueQuantize::Phrase,
    cue_lead: 2,
    break_bars: 4,
    solo_bars: 4,
    pad_notes: DEFAULT_PAD_NOTES,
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
    /// Planner seed (default: the planner's own).
    pub seed: Option<u64>,
    /// Planner feel (timing and velocity variation, optional hits); off gives exact patterns.
    pub feel: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            block: 256,
            cfg: TrackerConfig::default(),
            follow: None,
            fixed_gains: None,
            tempo_scale: 1.0,
            seed: None,
            feel: true,
        }
    }
}

#[derive(Default)]
pub struct ReplayOut {
    pub notes: Vec<NoteEvent>,
    pub plans: Vec<PlanEvent>,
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

// ---- input: scripted (no player) ---------------------------------------------------------

/// A replay with no keyboard input: just the simulated transport, for `bars` bars after a
/// count-in. The tracker has nothing to follow, so the drummer free-runs at `tempo`.
pub fn empty_replay(bars: f64, tempo: f64, count_in_bars: f64, sr: f64, base: ParamsAt) -> Replay {
    let count_in_beats = count_in_bars * 4.0;
    Replay {
        sr,
        events: vec![],
        params: vec![base],
        transport: TransportSource::Simulated {
            tempo,
            count_in_beats,
        },
        resets: vec![],
        total_samples: ((count_in_beats + bars * 4.0) * 60.0 / tempo * sr).round() as u64,
        logged: Logged::default(),
    }
}

/// Where a scripted time falls: bars after the start of the song (the end of the count-in), or
/// seconds with an `s` suffix.
pub fn time_to_sample(spec: &str, tempo: f64, count_in_beats: f64, sr: f64) -> Result<u64, String> {
    let bad = || format!("bad time {spec:?} (bars, or seconds with an s suffix)");
    let (num, secs) = match spec.strip_suffix('s') {
        Some(n) => (n, true),
        None => (spec, false),
    };
    let x: f64 = num.parse().map_err(|_| bad())?;
    if !x.is_finite() || x < 0.0 {
        return Err(bad());
    }
    let beats = if secs {
        x * tempo / 60.0 + count_in_beats
    } else {
        x * 4.0 + count_in_beats
    };
    Ok((beats * 60.0 / tempo * sr).round() as u64)
}

/// Add scripted pad presses (`name@time`) to a replay as channel-10 note-ons on the pad notes
/// of the base parameters.
pub fn add_cues(r: &mut Replay, specs: &[String], tempo: f64) -> Result<(), String> {
    let count_in_beats = match r.transport {
        TransportSource::Simulated { count_in_beats, .. } => count_in_beats,
        _ => 0.0,
    };
    for spec in specs {
        let (name, time) = spec
            .split_once('@')
            .ok_or_else(|| format!("bad cue {spec:?}: want NAME@TIME"))?;
        let cue = CueKind::from_name(name)
            .ok_or_else(|| format!("unknown cue {name:?} (fill break variant solo ending one)"))?;
        let sample = time_to_sample(time, tempo, count_in_beats, r.sr)?;
        r.events.push(InEvent {
            sample,
            kind: InKind::NoteOn,
            channel: drummer::DRUM_CHANNEL,
            number: r.params[0].pad_notes[cue.index()],
            velocity: 0.8,
            role: None,
        });
    }
    r.events.sort_by_key(|e| e.sample);
    Ok(())
}

/// Turn an energy spec into parameter changes: `0.6` is constant; `0:0.2,8:0.9,16:0.3` are
/// (bar, value) breakpoints joined by straight lines and held at the ends. Changes are sampled
/// every quarter beat.
pub fn energy_params(
    base: ParamsAt,
    spec: &str,
    tempo: f64,
    count_in_beats: f64,
    sr: f64,
    total: u64,
) -> Result<Vec<ParamsAt>, String> {
    let bad = || format!("bad energy {spec:?} (0..1, or bar:value,bar:value,...)");
    if !spec.contains(':') {
        let e: f32 = spec.parse().map_err(|_| bad())?;
        return Ok(vec![ParamsAt { energy: e, ..base }]);
    }
    let mut pts: Vec<(f64, f32)> = Vec::new();
    for p in spec.split(',') {
        let (b, v) = p.split_once(':').ok_or_else(bad)?;
        pts.push((b.parse().map_err(|_| bad())?, v.parse().map_err(|_| bad())?));
    }
    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
    let at = |bar: f64| -> f32 {
        if bar <= pts[0].0 {
            return pts[0].1;
        }
        for w in pts.windows(2) {
            if bar <= w[1].0 {
                let f = ((bar - w[0].0) / (w[1].0 - w[0].0).max(1e-9)) as f32;
                return w[0].1 + f * (w[1].1 - w[0].1);
            }
        }
        pts[pts.len() - 1].1
    };
    let step = (60.0 / tempo * sr / 4.0).round().max(1.0) as u64;
    let mut v = Vec::new();
    let mut s = 0u64;
    while s < total {
        let beat = s as f64 / sr * tempo / 60.0 - count_in_beats;
        v.push(ParamsAt {
            sample: s,
            energy: at(beat / 4.0).clamp(0.0, 1.0),
            ..base
        });
        s += step;
    }
    Ok(v)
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
                    style: v["style"]
                        .as_u64()
                        .map_or(d.style, |x| Style::from_code(x as u8)),
                    phrase_bars: v["phrase_bars"].as_u64().map_or(d.phrase_bars, |x| x as u8),
                    quantize: v["cue_quantize"]
                        .as_u64()
                        .map_or(d.quantize, |x| CueQuantize::from_code(x as u8)),
                    cue_lead: v["cue_lead"].as_u64().map_or(d.cue_lead, |x| x as u8),
                    break_bars: v["break_bars"].as_u64().map_or(d.break_bars, |x| x as u8),
                    solo_bars: v["solo_bars"].as_u64().map_or(d.solo_bars, |x| x as u8),
                    pad_notes: v["pads"].as_array().map_or(d.pad_notes, |a| {
                        let mut n = d.pad_notes;
                        for (i, x) in a.iter().take(6).enumerate() {
                            n[i] = x.as_u64().unwrap_or(n[i] as u64) as u8;
                        }
                        n
                    }),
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

/// The pad presses of a replay: note-ons that are cues, sorted by sample.
pub fn pads(r: &Replay) -> Vec<Pad> {
    let mut v: Vec<Pad> = r
        .events
        .iter()
        .filter(|e| e.kind == InKind::NoteOn)
        .filter(|e| {
            e.role.unwrap_or_else(|| {
                let pi = r
                    .params
                    .partition_point(|p| p.sample <= e.sample)
                    .saturating_sub(1);
                classify(e.channel, e.number, r.params[pi].split)
            }) == Role::Cue
        })
        .map(|e| Pad {
            sample: e.sample,
            key: e.number,
        })
        .collect();
    v.sort_by_key(|p| p.sample);
    v
}

pub fn replay(r: &Replay, o: &Opts) -> ReplayOut {
    let mut d = Drummer::with_config(r.sr, o.cfg);
    if let Some(seed) = o.seed {
        d.engine.planner_mut().set_seed(seed);
    }
    d.engine.planner_mut().set_feel(o.feel);
    if let Some(g) = o.fixed_gains {
        d.fix_gains(g);
    }
    let ons = onsets(r);
    let pds = pads(r);
    let mut pk = 0usize;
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
            style: p.style,
            phrase_bars: p.phrase_bars,
            quantize: p.quantize,
            cue_lead: p.cue_lead,
            break_bars: p.break_bars,
            solo_bars: p.solo_bars,
            pad_notes: p.pad_notes,
        };
        let pk0 = pk;
        while pk < pds.len() && pds[pk].sample < end {
            pk += 1;
        }
        let block_pads: Vec<Pad> = pds[pk0..pk]
            .iter()
            .filter(|x| x.sample >= t)
            .copied()
            .collect();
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
            &block_pads,
            |e| match e {
                Output::Note(n) => out.notes.push(n),
                Output::Plan(p) => out.plans.push(p),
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
        let out = replay(
            &r,
            &Opts {
                feel: false,
                ..Opts::default()
            },
        );
        let kicks: Vec<u64> = out
            .notes
            .iter()
            .filter(|e| e.on && e.key == 36)
            .map(|e| e.sample)
            .collect();
        // Energy 0.5 plays layer 2: core kicks on beats 1 and 3 of the
        // bar. The log starts mid-bar at 1.5, so the first beat is beat 3.
        assert_eq!(kicks, vec![14_560, 62_560, 110_560]);
        assert!(out.notes.iter().all(|e| e.sample <= 140_800 + 2400));
    }

    #[test]
    fn scripted_cues_and_energy() {
        let base = PLUGIN_DEFAULTS;
        let mut r = empty_replay(12.0, 120.0, 1.0, 48_000.0, base);
        add_cues(&mut r, &["break@3".into(), "fill@0.5".into()], 120.0).unwrap();
        // One bar of count-in: bar 3 after the start is 4 bars = 384000 samples in.
        assert_eq!(r.events[1].sample, 4 * 96_000);
        assert_eq!(r.events[1].number, DEFAULT_PAD_NOTES[1]);
        assert_eq!(r.events[0].sample, 96_000 + 48_000);
        assert!(add_cues(&mut r, &["jump@1".into()], 120.0).is_err());
        let p = energy_params(base, "0:0.2,4:0.8", 120.0, 4.0, 48_000.0, 1_000_000).unwrap();
        assert!((p[0].energy - 0.2).abs() < 1e-6);
        let mid = p
            .iter()
            .find(|x| x.sample >= 4 * 96_000 / 2 + 96_000)
            .unwrap();
        assert!((mid.energy - 0.5).abs() < 0.01, "{}", mid.energy);
        assert!((p.last().unwrap().energy - 0.8).abs() < 1e-6);
        assert_eq!(
            energy_params(base, "0.3", 120.0, 0.0, 48_000.0, 10).unwrap()[0].energy,
            0.3
        );
        assert_eq!(time_to_sample("2s", 120.0, 0.0, 48_000.0).unwrap(), 96_000);
        let out = replay(&r, &Opts::default());
        assert!(out.plans.iter().any(|p| matches!(
            p,
            PlanEvent::Cue {
                cue: CueKind::Break,
                action: drummer::CueAction::Landed,
                ..
            }
        )));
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
                feel: false,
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
        assert_eq!(&kicks[..3], &[192_000, 240_000, 288_000]);
    }
}
