//! drumrender: replay the drummer core over a MIDI file or a plugin input log with a simulated
//! (MIDI) or recorded (log) transport, write the drum output as a MIDI file and print a summary.
//!
//! ```text
//! drumrender IN.(mid|jsonl) [-o drums.mid] [--tempo BPM] [--count-in-bars N] [--block N]
//!            [--sr HZ] [--split KEY] [--energy 0..1]
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use drummer::{Drummer, NoteEvent, Role, TransportSnap, classify};
use midly::num::{u4, u7, u15, u24, u28};
use midly::{Format, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind};
use serde_json::Value;

const PPQ: u16 = 960;

#[derive(Clone, Copy, Debug, PartialEq)]
enum InKind {
    NoteOn,
    NoteOff,
    Cc,
}

#[derive(Clone, Copy, Debug)]
struct InEvent {
    sample: u64,
    kind: InKind,
    channel: u8,
    number: u8,
}

#[derive(Clone, Copy, Debug)]
struct ParamsAt {
    sample: u64,
    energy: f32,
    split: u8,
    enabled: bool,
}

enum TransportSource {
    /// Constant tempo, `count_in_beats` of pre-roll, then playing from sample 0 of the song.
    Simulated { tempo: f64, count_in_beats: f64 },
    /// Snapshots from a plugin log (state changes plus periodic).
    Recorded(Vec<(u64, TransportSnap)>),
}

struct Replay {
    sr: f64,
    events: Vec<InEvent>,
    params: Vec<ParamsAt>,
    transport: TransportSource,
    total_samples: u64,
}

struct Args {
    input: PathBuf,
    out: PathBuf,
    tempo: Option<f64>,
    count_in_bars: f64,
    block: usize,
    sr: f64,
    split: u8,
    energy: f32,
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

// ---- input: MIDI file -------------------------------------------------------------------

fn load_midi(path: &Path, a: &Args) -> Result<Replay, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let smf = Smf::parse(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    let Timing::Metrical(tpb) = smf.header.timing else {
        return Err("SMPTE-timed MIDI files are not supported".into());
    };
    let tpb = tpb.as_int() as f64;
    let mut file_tempo_us: Option<u32> = None;
    let mut raw: Vec<(u64, InKind, u8, u8)> = Vec::new();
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
                        MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => {
                            raw.push((tick, InKind::NoteOn, ch, key.as_int()))
                        }
                        MidiMessage::NoteOn { key, .. } | MidiMessage::NoteOff { key, .. } => {
                            raw.push((tick, InKind::NoteOff, ch, key.as_int()))
                        }
                        MidiMessage::Controller { controller, .. } => {
                            raw.push((tick, InKind::Cc, ch, controller.as_int()))
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
    let tempo = a
        .tempo
        .or(file_tempo_us.map(|us| 60_000_000.0 / us as f64))
        .unwrap_or(120.0);
    let count_in_beats = a.count_in_bars * 4.0;
    let sr = a.sr;
    // The file's first tempo is used for the whole file (tempo maps are not applied).
    let to_samples =
        |tick: u64| ((tick as f64 / tpb + count_in_beats) * 60.0 / tempo * sr).round() as u64;
    raw.sort_by_key(|r| r.0);
    let events: Vec<InEvent> = raw
        .into_iter()
        .map(|(t, kind, channel, number)| InEvent {
            sample: to_samples(t),
            kind,
            channel,
            number,
        })
        .collect();
    let last = events.last().map_or(0, |e| e.sample);
    // Run one bar past the last input event so the drummer plays out.
    let total = last + (4.0 * 60.0 / tempo * sr) as u64;
    Ok(Replay {
        sr,
        events,
        params: vec![ParamsAt {
            sample: 0,
            energy: a.energy,
            split: a.split,
            enabled: true,
        }],
        transport: TransportSource::Simulated {
            tempo,
            count_in_beats,
        },
        total_samples: total,
    })
}

// ---- input: plugin log ------------------------------------------------------------------

fn load_log(path: &Path, a: &Args) -> Result<Replay, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut sr = a.sr;
    let mut events = Vec::new();
    let mut snaps = Vec::new();
    let mut params = vec![ParamsAt {
        sample: 0,
        energy: a.energy,
        split: a.split,
        enabled: true,
    }];
    let mut last_sample = 0u64;
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(line).map_err(|e| format!("line {}: {e}", n + 1))?;
        let ty = v["type"].as_str().unwrap_or("");
        let sample = v["sample"].as_u64().unwrap_or(0);
        let u8f = |k: &str| v[k].as_u64().unwrap_or(0) as u8;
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
                params.push(ParamsAt {
                    sample,
                    energy: v["energy"].as_f64().unwrap_or(a.energy as f64) as f32,
                    split: v["split_key"].as_u64().unwrap_or(a.split as u64) as u8,
                    enabled: v["enabled"].as_bool().unwrap_or(true),
                });
            }
            _ => {} // out_note_on/off, dropped, unknown: ignored
        }
    }
    Ok(Replay {
        sr,
        events,
        params,
        transport: TransportSource::Recorded(snaps),
        total_samples: last_sample + a.block as u64,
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

    fn snap_at(&self, sample: u64, sr: f64) -> TransportSnap {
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

fn replay(r: &Replay, block: usize) -> (Vec<NoteEvent>, Option<f64>) {
    let mut d = Drummer::new(r.sr);
    let mut out = Vec::new();
    let mut bounds = r.transport.boundaries(r.sr);
    bounds.extend(r.params.iter().map(|p| p.sample));
    bounds.sort_unstable();
    bounds.dedup();
    let mut t = 0u64;
    while t < r.total_samples {
        let next_bound = bounds.get(bounds.partition_point(|b| *b <= t)).copied();
        let mut end = (t + block as u64).min(r.total_samples);
        if let Some(b) = next_bound {
            end = end.min(b);
        }
        let snap = r.transport.snap_at(t, r.sr);
        let pi = r
            .params
            .partition_point(|p| p.sample <= t)
            .saturating_sub(1);
        let p = r.params[pi];
        d.process(&snap, p.enabled, p.energy, t, (end - t) as usize, |e| {
            out.push(e)
        });
        t = end;
    }
    (out, d.latched_tempo)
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

fn summary(r: &Replay, a: &Args, out: &[NoteEvent], tempo: Option<f64>) {
    let mut roles: BTreeMap<&str, usize> = BTreeMap::new();
    let mut ccs = 0;
    for e in &r.events {
        match e.kind {
            InKind::NoteOn => {
                let p = r.params.iter().rev().find(|p| p.sample <= e.sample);
                let split = p.map_or(a.split, |p| p.split);
                let role: Role = classify(e.channel, e.number, split);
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
        println!(
            "         first hat at sample {h}, {:.3} beats after the first kick (off-grid if not a multiple of 0.25)",
            beats
        );
    }
}

fn main() -> ExitCode {
    let a = match parse_args() {
        Ok(a) => a,
        Err(m) => {
            if !m.is_empty() {
                eprintln!("drumrender: {m}");
            }
            eprintln!(
                "usage: drumrender IN.(mid|jsonl) [-o drums.mid] [--tempo BPM] [--count-in-bars N] [--block N] [--sr HZ] [--split KEY] [--energy 0..1]"
            );
            return ExitCode::from(2);
        }
    };
    let is_log = a.input.extension().is_some_and(|e| e == "jsonl");
    let r = if is_log {
        load_log(&a.input, &a)
    } else {
        load_midi(&a.input, &a)
    };
    let r = match r {
        Ok(r) => r,
        Err(m) => {
            eprintln!("drumrender: {m}");
            return ExitCode::FAILURE;
        }
    };
    let (out, tempo) = replay(&r, a.block);
    if let Err(m) = write_midi(&a.out, &out, r.sr, tempo.or(a.tempo).unwrap_or(120.0)) {
        eprintln!("drumrender: {m}");
        return ExitCode::FAILURE;
    }
    summary(&r, &a, &out, tempo);
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> Args {
        Args {
            input: PathBuf::new(),
            out: PathBuf::new(),
            tempo: None,
            count_in_bars: 0.0,
            block: 256,
            sr: 48_000.0,
            split: 60,
            energy: 0.5,
        }
    }

    #[test]
    fn simulated_count_in_delays_the_first_kick() {
        let r = Replay {
            sr: 48_000.0,
            events: vec![],
            params: vec![ParamsAt {
                sample: 0,
                energy: 0.5,
                split: 60,
                enabled: true,
            }],
            transport: TransportSource::Simulated {
                tempo: 120.0,
                count_in_beats: 8.0,
            },
            total_samples: 480_000,
        };
        let (out, tempo) = replay(&r, 1000);
        assert_eq!(tempo, Some(120.0));
        let kicks: Vec<u64> = out
            .iter()
            .filter(|e| e.on && e.key == 36)
            .map(|e| e.sample)
            .collect();
        assert_eq!(&kicks[..3], &[192_000, 216_000, 240_000]);
    }

    #[test]
    fn log_replay_follows_recorded_transport() {
        let dir = std::env::temp_dir().join(format!("drumrender-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("take.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"type\":\"session\",\"plugin\":\"virtual-drummer\",\"sample_rate\":48000}\n",
                "{\"type\":\"note_on\",\"channel\":9,\"key\":36,\"velocity\":0.8,\"role\":\"cue\",\"sample\":100}\n",
                "{\"type\":\"note_on\",\"channel\":0,\"key\":40,\"velocity\":0.8,\"role\":\"bass\",\"sample\":200}\n",
                "{\"type\":\"transport\",\"playing\":true,\"preroll\":false,\"tempo\":120.0,\"pos_beats\":1.5,\"bar_start_beats\":0.0,\"bar\":0,\"sig\":[4,4],\"sample\":2560}\n",
                "{\"type\":\"transport\",\"playing\":false,\"preroll\":false,\"tempo\":120.0,\"pos_beats\":9.0,\"bar_start_beats\":8.0,\"bar\":2,\"sig\":[4,4],\"sample\":140800}\n",
            ),
        )
        .unwrap();
        let r = load_log(&path, &args()).unwrap();
        assert_eq!(r.events.len(), 2);
        let (out, _) = replay(&r, 256);
        let kicks: Vec<u64> = out
            .iter()
            .filter(|e| e.on && e.key == 36)
            .map(|e| e.sample)
            .collect();
        assert_eq!(
            kicks,
            vec![14_560, 38_560, 62_560, 86_560, 110_560, 134_560]
        );
        assert!(out.iter().all(|e| e.sample <= 140_800 + 2400));
        std::fs::remove_dir_all(&dir).ok();
    }
}
