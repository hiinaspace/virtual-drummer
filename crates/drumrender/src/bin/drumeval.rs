//! drumeval: the evaluation runner. Feeds input onsets (simulated players or plugin logs)
//! through the drummer exactly as the plugin would and writes what the drummer did. It never
//! reads ground truth: scoring is a separate step (`eval/score.py`).
//!
//! ```text
//! drumeval MANIFEST.jsonl OUT.jsonl [--threads N]
//! ```
//!
//! Manifest line: `{"id", "input", "kind": "scenario"|"log", "variant", "follow",
//! "tempo_scale", "block", "cfg": {field: value}}`. Variants: `tracker`, `free` (free-running
//! clock at the start tempo), `naive` (snap to every bass onset), `broken_gains` (all
//! correction gains zero), `broken_states` (never gives up).
//!
//! Scenario input: `{"sr", "prior": {"tempo", "bar_phase", "bar_beats"}, "start_sample",
//! "end_sample", "mode": "prior"|"lost", "onsets": [[sample, "b"|"p", key, velocity], ...]}`.

use std::io::{BufRead, BufWriter, Write};
use std::path::Path;
use std::process::ExitCode;

use drummer::{
    BeatInfo, Engine, Gains, Onset, Output, Role, TrackState, TrackerConfig, TrackerEvent,
};
use serde_json::{Value, json};

struct Run {
    beats: Vec<BeatInfo>,
    states: Vec<(u64, TrackState, TrackState)>,
    latched: Option<f64>,
}

struct Scenario {
    sr: f64,
    tempo: f64,
    bar_phase: f64,
    bar_beats: f64,
    start: u64,
    end: u64,
    lost: bool,
    onsets: Vec<Onset>,
}

fn load_scenario(path: &Path) -> Result<Scenario, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let f = |x: &Value, d: f64| x.as_f64().unwrap_or(d);
    let mut onsets: Vec<Onset> = v["onsets"]
        .as_array()
        .ok_or("no onsets")?
        .iter()
        .filter_map(|o| {
            let a = o.as_array()?;
            Some(Onset {
                sample: a.first()?.as_u64()?,
                role: if a.get(1)?.as_str()? == "b" {
                    Role::Bass
                } else {
                    Role::Piano
                },
                key: a.get(2)?.as_u64()? as u8,
                velocity: a.get(3)?.as_f64()? as f32,
            })
        })
        .collect();
    onsets.sort_by_key(|o| o.sample);
    Ok(Scenario {
        sr: f(&v["sr"], 48_000.0),
        tempo: f(&v["prior"]["tempo"], 120.0),
        bar_phase: f(&v["prior"]["bar_phase"], 0.0),
        bar_beats: f(&v["prior"]["bar_beats"], 4.0),
        start: v["start_sample"].as_u64().unwrap_or(0),
        end: v["end_sample"].as_u64().ok_or("no end_sample")?,
        lost: v["mode"].as_str() == Some("lost"),
        onsets,
    })
}

fn apply_cfg(cfg: &mut TrackerConfig, over: &Value) -> Result<(), String> {
    let Some(m) = over.as_object() else {
        return Ok(());
    };
    for (k, v) in m {
        let x = v.as_f64().ok_or(format!("cfg {k}: not a number"))?;
        match k.as_str() {
            "sigma_bass" => cfg.sigma_bass = x,
            "sigma_piano" => cfg.sigma_piano = x,
            "weight_bass" => cfg.weight_bass = x,
            "weight_piano" => cfg.weight_piano = x,
            "window_bass" => cfg.window_bass = x,
            "window_piano" => cfg.window_piano = x,
            "phase_noise" => cfg.phase_noise = x,
            "period_noise" => cfg.period_noise = x,
            "commit_s" => cfg.commit_s = x,
            "support_full" => cfg.support_full = x,
            "lost_after_search" => cfg.lost_after_search = x as u32,
            "lost_after_erratic" => cfg.lost_after_erratic = x as u32,
            "lost_after_silence" => cfg.lost_after_silence = x,
            "ind_octave_cost" => cfg.ind_octave_cost = x,
            "ind_bassless_cost" => cfg.ind_bassless_cost = x,
            "ind_agree" => cfg.ind_agree = x as u32,
            "ind_span_beats" => cfg.ind_span_beats = x,
            "lock_conf" => cfg.lock_conf = x,
            "search_conf" => cfg.search_conf = x,
            "half_suspect" => cfg.half_suspect = x,
            _ => return Err(format!("unknown cfg field {k}")),
        }
    }
    Ok(())
}

/// The drummer over a scenario, block by block, as the plugin would run it.
fn run_tracker(s: &Scenario, cfg: TrackerConfig, gains: Gains, block: u64) -> Run {
    let mut e = Engine::with_config(s.sr, cfg);
    e.set_gains(gains);
    let mut run = Run {
        beats: Vec::new(),
        states: Vec::new(),
        latched: Some(s.tempo),
    };
    let mut t = s.start;
    if s.lost {
        e.start_lost(s.start, s.tempo, s.bar_beats);
        run.latched = None;
    } else {
        e.start(s.start, s.tempo, s.bar_phase, s.bar_beats);
    }
    let mut k = s.onsets.partition_point(|o| o.sample < s.start);
    while t < s.end {
        let end = (t + block).min(s.end);
        let k0 = k;
        while k < s.onsets.len() && s.onsets[k].sample < end {
            k += 1;
        }
        e.process(t, (end - t) as usize, &s.onsets[k0..k], &[], |o| match o {
            Output::Track(TrackerEvent::Beat(b)) => run.beats.push(b),
            Output::Track(TrackerEvent::State { sample, from, to }) => {
                run.states.push((sample, from, to))
            }
            Output::Note(_) | Output::Plan(_) => {}
        });
        t = end;
    }
    run
}

/// Baseline: the kick lands one period after each bass onset; the period is the last bass
/// inter-onset interval when it is within a factor 1.5 of the start period.
fn run_naive(s: &Scenario) -> Run {
    let p0 = 60.0 / s.tempo;
    let sr = s.sr;
    let mut period = p0;
    let mut next = s.start as f64 / sr + (s.bar_phase.ceil() - s.bar_phase) * p0;
    let mut last_bass: Option<f64> = None;
    let mut beats = Vec::new();
    let mut idx = s.bar_phase.ceil() as i64;
    let end = s.end as f64 / sr;
    let push = |t: f64, idx: i64, period: f64, beats: &mut Vec<BeatInfo>| {
        beats.push(BeatInfo {
            sample: (t * sr).round() as u64,
            index: idx,
            bar_pos: idx.rem_euclid(4) as u32,
            period_s: period,
            player_period_s: period,
            phase_err_s: 0.0,
            confidence: 1.0,
            state: TrackState::Locked,
            audible: true,
        })
    };
    for o in s
        .onsets
        .iter()
        .filter(|o| o.role == Role::Bass && o.sample >= s.start)
    {
        let t = o.sample as f64 / sr;
        while next < t {
            push(next, idx, period, &mut beats);
            idx += 1;
            next += period;
        }
        if let Some(lb) = last_bass {
            let ioi = t - lb;
            if ioi > p0 / 1.5 && ioi < p0 * 1.5 {
                period = ioi;
            }
        }
        last_bass = Some(t);
        next = t + period;
    }
    while next < end {
        push(next, idx, period, &mut beats);
        idx += 1;
        next += period;
    }
    Run {
        beats,
        states: Vec::new(),
        latched: Some(s.tempo),
    }
}

fn run_one(line: &Value) -> Result<Value, String> {
    let id = line["id"].as_str().ok_or("no id")?.to_string();
    let input = Path::new(line["input"].as_str().ok_or("no input")?);
    let kind = line["kind"].as_str().unwrap_or("scenario");
    let variant = line["variant"].as_str().unwrap_or("tracker");
    let follow = line["follow"].as_f64().unwrap_or(0.5);
    let block = line["block"].as_u64().unwrap_or(256).max(1);
    let tempo_scale = line["tempo_scale"].as_f64().unwrap_or(1.0);
    let mut cfg = TrackerConfig::new(follow);
    apply_cfg(&mut cfg, &line["cfg"])?;
    let mut gains = Gains::from_follow(follow);
    match variant {
        "tracker" | "naive" => {}
        "free" => {
            gains = Gains::ZERO;
            cfg.state_machine = false;
            cfg.induction = false;
        }
        "broken_gains" => gains = Gains::ZERO,
        "broken_states" => {
            cfg.state_machine = false;
            cfg.induction = false;
        }
        v => return Err(format!("unknown variant {v}")),
    }
    cfg.gains = gains;
    let run = match kind {
        "scenario" => {
            let mut s = load_scenario(input)?;
            s.tempo *= tempo_scale;
            if variant == "naive" {
                run_naive(&s)
            } else {
                run_tracker(&s, cfg, gains, block)
            }
        }
        "log" => {
            if variant == "naive" {
                return Err("naive baseline is not defined for logs".into());
            }
            let r = drumrender::load_log(input, 48_000.0, block as usize)?;
            let out = drumrender::replay(
                &r,
                &drumrender::Opts {
                    block: block as usize,
                    cfg,
                    follow: Some(follow as f32),
                    fixed_gains: Some(gains),
                    tempo_scale,
                    ..drumrender::Opts::default()
                },
            );
            Run {
                beats: out.beats,
                states: out.states,
                latched: out.latched_tempo,
            }
        }
        k => return Err(format!("unknown kind {k}")),
    };
    let beats: Vec<Value> = run
        .beats
        .iter()
        .map(|b| {
            json!([
                b.sample,
                b.index,
                b.bar_pos,
                b.state.code(),
                b.audible as u8,
                b.period_s,
                b.player_period_s,
                (b.confidence as f64 * 1000.0).round() / 1000.0
            ])
        })
        .collect();
    let states: Vec<Value> = run
        .states
        .iter()
        .map(|(s, f, t)| json!([s, f.as_str(), t.as_str()]))
        .collect();
    Ok(json!({"id": id, "beats": beats, "states": states, "latched": run.latched}))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    if let Ok(n) = std::env::var("CC_JOB_CPU")
        && let Ok(n) = n.parse::<usize>()
    {
        threads = n.max(1);
    }
    let mut pos = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--threads" {
            threads = args
                .get(i + 1)
                .and_then(|x| x.parse().ok())
                .unwrap_or(threads);
            i += 2;
        } else {
            pos.push(args[i].clone());
            i += 1;
        }
    }
    if pos.len() != 2 {
        eprintln!("usage: drumeval MANIFEST.jsonl OUT.jsonl [--threads N]");
        return ExitCode::from(2);
    }
    let f = match std::fs::File::open(&pos[0]) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("drumeval: {}: {e}", pos[0]);
            return ExitCode::FAILURE;
        }
    };
    let lines: Vec<Value> = std::io::BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(&l).ok())
        .collect();
    let chunk = lines.len().div_ceil(threads.max(1)).max(1);
    let results: Vec<Result<Value, String>> = std::thread::scope(|sc| {
        let hs: Vec<_> = lines
            .chunks(chunk)
            .map(|c| sc.spawn(move || c.iter().map(run_one).collect::<Vec<_>>()))
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    let out = match std::fs::File::create(&pos[1]) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("drumeval: {}: {e}", pos[1]);
            return ExitCode::FAILURE;
        }
    };
    let mut w = BufWriter::new(out);
    let mut failed = 0;
    for (r, l) in results.iter().zip(lines.iter()) {
        match r {
            Ok(v) => {
                let _ = writeln!(w, "{v}");
            }
            Err(m) => {
                failed += 1;
                eprintln!("drumeval: {}: {m}", l["id"]);
            }
        }
    }
    let _ = w.flush();
    eprintln!("drumeval: {} runs, {failed} failed", results.len());
    if failed > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
