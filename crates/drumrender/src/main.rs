//! drumrender: replay the drummer core over a MIDI file or a plugin input log with a simulated
//! (MIDI) or recorded (log) transport, write the drum output as a MIDI file and print a summary.
//!
//! ```text
//! drumrender IN.(mid|jsonl) [-o drums.mid] [--tempo BPM] [--count-in-bars N] [--block N]
//!            [--sr HZ] [--split KEY] [--follow 0..1] [--check]
//!            [--style swing|bossa|straight] [--energy 0..1 | bar:value,bar:value,...]
//!            [--swing 0..0.15] [--phrase-bars 2|4|8] [--cue-quantize phrase|bar]
//!            [--cue-lead 0..4] [--break-bars N] [--solo-bars N]
//!            [--cue NAME@TIME]... [--seed N] [--no-feel] [--json plan.json]
//! drumrender --bars N [same options]      # no player: the drummer free-runs for N bars
//! ```
//!
//! `--check` (logs only) asserts that the replay reproduces the logged output notes and tracker
//! beats exactly and exits non-zero otherwise. A cue is `fill`, `break`, `variant`, `solo`,
//! `ending` or `one`; TIME is bars after the start of the song (`6.5`) or seconds (`12s`).
//! `--json` writes the notes, bar lines, cue events and energy curve for plotting.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use drummer::{CueQuantize, NoteEvent, PlanEvent, Role, Style, TrackState, classify};
use drumrender::{
    InKind, Opts, PLUGIN_DEFAULTS, ParamsAt, Replay, ReplayOut, add_cues, check, empty_replay,
    energy_params, load_log, load_midi, replay,
};
use midly::num::{u4, u7, u15, u24, u28};
use midly::{Format, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind};
use serde_json::json;

const PPQ: u16 = 960;

struct Args {
    input: Option<PathBuf>,
    out: PathBuf,
    tempo: Option<f64>,
    count_in_bars: f64,
    block: usize,
    sr: f64,
    split: u8,
    energy: String,
    follow: Option<f32>,
    check: bool,
    bars: Option<f64>,
    base: ParamsAt,
    cues: Vec<String>,
    seed: Option<u64>,
    feel: bool,
    json: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        input: None,
        out: PathBuf::from("drums.mid"),
        tempo: None,
        count_in_bars: 0.0,
        block: 256,
        sr: 48_000.0,
        split: 60,
        energy: "0.5".into(),
        follow: None,
        check: false,
        bars: None,
        base: PLUGIN_DEFAULTS,
        cues: Vec::new(),
        seed: None,
        feel: true,
        json: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut val = |name: &str| it.next().ok_or(format!("{name} needs a value"));
        let num = |s: String, n: &str| s.parse::<f64>().map_err(|_| format!("bad {n}: {s}"));
        match arg.as_str() {
            "-o" | "--out" => a.out = PathBuf::from(val("-o")?),
            "--tempo" => a.tempo = Some(num(val("--tempo")?, "--tempo")?),
            "--count-in-bars" => a.count_in_bars = num(val("--count-in-bars")?, "--count-in-bars")?,
            "--block" => a.block = num(val("--block")?, "--block")? as usize,
            "--sr" => a.sr = num(val("--sr")?, "--sr")?,
            "--split" => a.split = num(val("--split")?, "--split")? as u8,
            "--energy" => a.energy = val("--energy")?,
            "--follow" => a.follow = Some(num(val("--follow")?, "--follow")? as f32),
            "--check" => a.check = true,
            "--bars" => a.bars = Some(num(val("--bars")?, "--bars")?),
            "--style" => {
                let s = val("--style")?;
                a.base.style = Style::from_name(&s).ok_or(format!("unknown style {s}"))?;
            }
            "--swing" => a.base.swing = num(val("--swing")?, "--swing")? as f32,
            "--phrase-bars" => {
                a.base.phrase_bars = num(val("--phrase-bars")?, "--phrase-bars")? as u8
            }
            "--cue-quantize" => {
                a.base.quantize = match val("--cue-quantize")?.as_str() {
                    "phrase" => CueQuantize::Phrase,
                    "bar" => CueQuantize::Bar,
                    s => return Err(format!("bad --cue-quantize {s} (phrase|bar)")),
                }
            }
            "--cue-lead" => a.base.cue_lead = num(val("--cue-lead")?, "--cue-lead")? as u8,
            "--break-bars" => a.base.break_bars = num(val("--break-bars")?, "--break-bars")? as u8,
            "--solo-bars" => a.base.solo_bars = num(val("--solo-bars")?, "--solo-bars")? as u8,
            "--cue" => a.cues.push(val("--cue")?),
            "--seed" => a.seed = Some(num(val("--seed")?, "--seed")? as u64),
            "--no-feel" => a.feel = false,
            "--json" => a.json = Some(PathBuf::from(val("--json")?)),
            "-h" | "--help" => return Err(String::new()),
            s if s.starts_with('-') => return Err(format!("unknown option {s}")),
            _ => a.input = Some(PathBuf::from(arg)),
        }
    }
    if (a.input.is_none() && a.bars.is_none()) || a.block == 0 {
        return Err(String::new());
    }
    Ok(a)
}

// ---- output ----------------------------------------------------------------------------

fn write_midi(path: &Path, events: &[NoteEvent], sr: f64, tempo: f64) -> Result<(), String> {
    let ticks = |s: u64| (s as f64 / sr * tempo / 60.0 * PPQ as f64).round() as u64;
    let mut track: Vec<TrackEvent> = vec![TrackEvent {
        delta: u28::new(0),
        kind: TrackEventKind::Meta(MetaMessage::Tempo(u24::new(
            (60_000_000.0 / tempo).round() as u32
        ))),
    }];
    let mut prev = 0u64;
    for e in events {
        let t = ticks(e.sample).max(prev);
        let message = if e.on {
            MidiMessage::NoteOn {
                key: u7::new(e.key),
                vel: u7::new((e.velocity * 127.0).round().clamp(1.0, 127.0) as u8),
            }
        } else {
            MidiMessage::NoteOff {
                key: u7::new(e.key),
                vel: u7::new(0),
            }
        };
        track.push(TrackEvent {
            delta: u28::new((t - prev) as u32),
            kind: TrackEventKind::Midi {
                channel: u4::new(e.channel),
                message,
            },
        });
        prev = t;
    }
    track.push(TrackEvent {
        delta: u28::new(0),
        kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
    });
    let smf = Smf {
        header: Header::new(Format::SingleTrack, Timing::Metrical(u15::new(PPQ))),
        tracks: vec![track],
    };
    smf.save(path)
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn key_name(k: u8) -> String {
    match k {
        36 => "kick",
        37 => "side-stick",
        38 => "snare",
        41 | 45 | 48 => "tom",
        42 => "hat",
        44 => "pedal-hat",
        46 => "open-hat",
        49 => "crash",
        51 => "ride",
        53 => "bell",
        _ => return format!("note{k}"),
    }
    .to_string()
}

fn summary(r: &Replay, a: &Args, out: &ReplayOut, states: &[(u64, TrackState, TrackState)]) {
    let mut roles: BTreeMap<&str, usize> = BTreeMap::new();
    let mut ccs = 0;
    for e in &r.events {
        match e.kind {
            InKind::NoteOn => {
                let p = r.params.iter().rev().find(|p| p.sample <= e.sample);
                let split = p.map_or(a.split, |p| p.split);
                let role: Role = e.role.unwrap_or(classify(e.channel, e.number, split));
                *roles.entry(role.as_str()).or_default() += 1;
            }
            InKind::Cc => ccs += 1,
            InKind::NoteOff => {}
        }
    }
    let name = a
        .input
        .as_ref()
        .map_or("(no input)".to_string(), |p| p.display().to_string());
    println!(
        "input:   {name} ({} events; note-ons by role {roles:?}; {ccs} cc)",
        r.events.len(),
    );
    match out.latched_tempo {
        Some(t) => println!(
            "clock:   latched at {t:.2} bpm, first note at sample {}",
            out.notes.iter().find(|e| e.on).map_or(0, |e| e.sample)
        ),
        None => println!("clock:   never latched (transport never ran)"),
    }
    let mut by_key: BTreeMap<String, usize> = BTreeMap::new();
    for e in out.notes.iter().filter(|e| e.on) {
        *by_key.entry(key_name(e.key)).or_default() += 1;
    }
    println!(
        "output:  {} notes -> {}  {by_key:?}",
        out.notes.iter().filter(|e| e.on).count(),
        a.out.display()
    );
    let bars = out
        .plans
        .iter()
        .filter(|p| matches!(p, PlanEvent::Bar { .. }))
        .count();
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    for p in &out.plans {
        if let PlanEvent::Bar { kind, .. } = p {
            *kinds.entry(kind.name()).or_default() += 1;
        }
    }
    println!("planner: {bars} bars {kinds:?}");
    for p in &out.plans {
        if let PlanEvent::Cue {
            sample,
            cue,
            action,
        } = p
        {
            let secs = *sample as f64 / r.sr;
            println!(
                "         cue {:<8} {:<9} at {secs:.3} s",
                cue.name(),
                format!("{action:?}"),
            );
        }
    }
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for s in states {
        *counts.entry(s.2.as_str()).or_default() += 1;
    }
    println!(
        "tracker: {} state changes, entries per state {:?}",
        states.len(),
        counts
    );
}

fn write_json(
    path: &Path,
    r: &Replay,
    a: &Args,
    out: &ReplayOut,
    tempo: f64,
) -> Result<(), String> {
    let t = |s: u64| s as f64 / r.sr;
    let notes: Vec<_> = out
        .notes
        .iter()
        .filter(|e| e.on)
        .map(|e| json!([t(e.sample), e.key, e.velocity]))
        .collect();
    let mut bars = Vec::new();
    let mut cues = Vec::new();
    let mut takeovers = Vec::new();
    for p in &out.plans {
        match p {
            PlanEvent::Bar {
                sample,
                serial,
                phrase_pos,
                phrase,
                boundary,
                kind,
                layer,
                variant,
            } => bars.push(json!([
                t(*sample),
                serial,
                phrase_pos,
                phrase,
                boundary,
                kind.name(),
                layer,
                variant
            ])),
            PlanEvent::Cue {
                sample,
                cue,
                action,
            } => cues.push(json!([
                t(*sample),
                cue.name(),
                format!("{action:?}").to_lowercase()
            ])),
            PlanEvent::Takeover { sample, kind } => {
                takeovers.push(json!([t(*sample), kind.name()]))
            }
        }
    }
    let beats: Vec<_> = out
        .beats
        .iter()
        .map(|b| json!([t(b.sample), b.bar_pos, b.audible]))
        .collect();
    let energy: Vec<_> = r
        .params
        .iter()
        .map(|p| json!([t(p.sample), p.energy]))
        .collect();
    let v = json!({
        "sr": r.sr,
        "tempo": tempo,
        "style": a.base.style.name(),
        "phrase_bars": a.base.phrase_bars,
        "count_in_beats": a.count_in_bars * 4.0,
        "notes": notes,
        "bars": bars,
        "cues": cues,
        "takeovers": takeovers,
        "beats": beats,
        "energy": energy,
        "length_s": t(r.total_samples),
    });
    std::fs::write(path, serde_json::to_string(&v).unwrap())
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn main() -> ExitCode {
    let a = match parse_args() {
        Ok(a) => a,
        Err(m) => {
            if !m.is_empty() {
                eprintln!("drumrender: {m}");
            }
            eprintln!(
                "usage: drumrender IN.(mid|jsonl) | --bars N  [-o drums.mid] [--tempo BPM] [--count-in-bars N] [--block N] [--sr HZ] [--split KEY] [--follow 0..1] [--check]\n       [--style swing|bossa|straight] [--energy 0..1|bar:value,...] [--swing 0..0.15] [--phrase-bars 2|4|8] [--cue-quantize phrase|bar] [--cue-lead 0..4]\n       [--break-bars N] [--solo-bars N] [--cue NAME@TIME]... [--seed N] [--no-feel] [--json plan.json]"
            );
            return ExitCode::from(2);
        }
    };
    let is_log = a
        .input
        .as_ref()
        .is_some_and(|p| p.extension().is_some_and(|e| e == "jsonl"));
    let mut base = a.base;
    base.split = a.split;
    let r = match (&a.input, a.bars) {
        (Some(p), _) if is_log => load_log(p, a.sr, a.block),
        (Some(p), _) => load_midi(p, a.tempo, a.count_in_bars, a.sr, base),
        (None, Some(bars)) => Ok(empty_replay(
            bars,
            a.tempo.unwrap_or(120.0),
            a.count_in_bars,
            a.sr,
            base,
        )),
        _ => unreachable!(),
    };
    let mut r = match r {
        Ok(r) => r,
        Err(m) => {
            eprintln!("drumrender: {m}");
            return ExitCode::FAILURE;
        }
    };
    let sim_tempo = match &r.transport {
        drumrender::TransportSource::Simulated { tempo, .. } => Some(*tempo),
        _ => None,
    };
    if !is_log {
        let tempo = sim_tempo.unwrap_or(120.0);
        let count_in_beats = a.count_in_bars * 4.0;
        match energy_params(
            base,
            &a.energy,
            tempo,
            count_in_beats,
            r.sr,
            r.total_samples,
        ) {
            Ok(p) => r.params = p,
            Err(m) => {
                eprintln!("drumrender: {m}");
                return ExitCode::FAILURE;
            }
        }
        if let Err(m) = add_cues(&mut r, &a.cues, tempo) {
            eprintln!("drumrender: {m}");
            return ExitCode::FAILURE;
        }
    } else if !a.cues.is_empty() {
        eprintln!("drumrender: --cue needs a MIDI or --bars run (a log has its own pads)");
        return ExitCode::from(2);
    }
    let opts = Opts {
        block: a.block,
        follow: a.follow,
        seed: a.seed,
        feel: a.feel,
        ..Opts::default()
    };
    let out = replay(&r, &opts);
    let tempo = out.latched_tempo.or(a.tempo).unwrap_or(120.0);
    if let Err(m) = write_midi(&a.out, &out.notes, r.sr, tempo) {
        eprintln!("drumrender: {m}");
        return ExitCode::FAILURE;
    }
    if let Some(p) = &a.json
        && let Err(m) = write_json(p, &r, &a, &out, tempo)
    {
        eprintln!("drumrender: {m}");
        return ExitCode::FAILURE;
    }
    summary(&r, &a, &out, &out.states);
    if a.check {
        if !is_log {
            eprintln!("drumrender: --check needs a plugin log");
            return ExitCode::from(2);
        }
        match check(&r, &out) {
            Ok(n) => println!(
                "check:   replay reproduces the logged output ({n} notes, {} beats)",
                r.logged.beats.len()
            ),
            Err(m) => {
                eprintln!("drumrender: check failed: {m}");
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}
