//! drumrender: replay the drummer core over a MIDI file or a plugin input log with a simulated
//! (MIDI) or recorded (log) transport, write the drum output as a MIDI file and print a summary.
//!
//! ```text
//! drumrender IN.(mid|jsonl) [-o drums.mid] [--tempo BPM] [--count-in-bars N] [--block N]
//!            [--sr HZ] [--split KEY] [--energy 0..1] [--follow 0..1] [--check]
//! ```
//!
//! `--check` (logs only) asserts that the replay reproduces the logged output notes and tracker
//! beats exactly and exits non-zero otherwise.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use drummer::{NoteEvent, Role, TrackState, classify};
use drumrender::{
    InKind, Opts, PLUGIN_DEFAULTS, ParamsAt, Replay, check, load_log, load_midi, replay,
};
use midly::num::{u4, u7, u15, u24, u28};
use midly::{Format, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind};

const PPQ: u16 = 960;

struct Args {
    input: PathBuf,
    out: PathBuf,
    tempo: Option<f64>,
    count_in_bars: f64,
    block: usize,
    sr: f64,
    split: u8,
    energy: f32,
    follow: Option<f32>,
    check: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        input: PathBuf::new(),
        out: PathBuf::from("drums.mid"),
        tempo: None,
        count_in_bars: 0.0,
        block: 256,
        sr: 48_000.0,
        split: 60,
        energy: 0.5,
        follow: None,
        check: false,
    };
    let mut it = std::env::args().skip(1);
    let mut have_input = false;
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
            "--energy" => a.energy = num(val("--energy")?, "--energy")? as f32,
            "--follow" => a.follow = Some(num(val("--follow")?, "--follow")? as f32),
            "--check" => a.check = true,
            "-h" | "--help" => return Err(String::new()),
            s if s.starts_with('-') => return Err(format!("unknown option {s}")),
            _ => {
                a.input = PathBuf::from(arg);
                have_input = true;
            }
        }
    }
    if !have_input || a.block == 0 {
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

fn summary(
    r: &Replay,
    a: &Args,
    out: &[NoteEvent],
    tempo: Option<f64>,
    states: &[(u64, TrackState, TrackState)],
) {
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
    let kicks: Vec<u64> = out
        .iter()
        .filter(|e| e.on && e.key == drummer::KICK)
        .map(|e| e.sample)
        .collect();
    let hats: Vec<u64> = out
        .iter()
        .filter(|e| e.on && e.key == drummer::HAT)
        .map(|e| e.sample)
        .collect();
    let secs = |s: u64| s as f64 / r.sr;
    println!(
        "input:   {} ({} events; note-ons by role {:?}; {} cc)",
        a.input.display(),
        r.events.len(),
        roles,
        ccs
    );
    match tempo {
        Some(t) => println!(
            "clock:   latched at {:.2} bpm, first kick at sample {}",
            t,
            kicks.first().copied().unwrap_or(0)
        ),
        None => println!("clock:   never latched (transport never ran)"),
    }
    println!(
        "output:  {} kicks, {} hats, {} events -> {}",
        kicks.len(),
        hats.len(),
        out.len(),
        a.out.display()
    );
    if kicks.len() > 1 {
        let iv: Vec<u64> = kicks.windows(2).map(|w| w[1] - w[0]).collect();
        println!(
            "         kick interval {}..{} samples ({:.4}..{:.4} s)",
            iv.iter().min().unwrap(),
            iv.iter().max().unwrap(),
            secs(*iv.iter().min().unwrap()),
            secs(*iv.iter().max().unwrap())
        );
    }
    if let (Some(&h), Some(&k)) = (hats.first(), kicks.first()) {
        let spb = (kicks.get(1).copied().unwrap_or(k) as i64 - k as i64).max(1) as f64;
        let beats = (h as f64 - k as f64) / spb;
        println!("         first hat at sample {h}, {beats:.3} beats after the first kick");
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

fn main() -> ExitCode {
    let a = match parse_args() {
        Ok(a) => a,
        Err(m) => {
            if !m.is_empty() {
                eprintln!("drumrender: {m}");
            }
            eprintln!(
                "usage: drumrender IN.(mid|jsonl) [-o drums.mid] [--tempo BPM] [--count-in-bars N] [--block N] [--sr HZ] [--split KEY] [--energy 0..1] [--follow 0..1] [--check]"
            );
            return ExitCode::from(2);
        }
    };
    let is_log = a.input.extension().is_some_and(|e| e == "jsonl");
    let r = if is_log {
        load_log(&a.input, a.sr, a.block)
    } else {
        load_midi(
            &a.input,
            a.tempo,
            a.count_in_bars,
            a.sr,
            ParamsAt {
                energy: a.energy,
                split: a.split,
                ..PLUGIN_DEFAULTS
            },
        )
    };
    let r = match r {
        Ok(r) => r,
        Err(m) => {
            eprintln!("drumrender: {m}");
            return ExitCode::FAILURE;
        }
    };
    let opts = Opts {
        block: a.block,
        follow: a.follow,
        ..Opts::default()
    };
    let out = replay(&r, &opts);
    if let Err(m) = write_midi(
        &a.out,
        &out.notes,
        r.sr,
        out.latched_tempo.or(a.tempo).unwrap_or(120.0),
    ) {
        eprintln!("drumrender: {m}");
        return ExitCode::FAILURE;
    }
    summary(&r, &a, &out.notes, out.latched_tempo, &out.states);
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
