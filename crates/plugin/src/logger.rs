//! Real-time-safe input logger (pattern from walking-bass-synth).
//!
//! The audio thread pushes fixed-size [`Record`]s into a lock-free SPSC ring (`rtrb`); a
//! background thread drains it and appends JSON lines to
//! `$XDG_STATE_HOME/virtual-drummer/session-<UTC start>.jsonl` (default
//! `~/.local/state/virtual-drummer/`). The file is created on the first record, so an idle
//! plugin writes nothing. The audio thread never allocates, locks or does I/O.
//!
//! Line types: `session`, `note_on`, `note_off`, `cc`, `transport`, `params`, `out_note_on`,
//! `out_note_off`, `beat` (one per tracker beat), `state` (tracker transitions), `reset`,
//! `dropped`. `sample` counts from plugin activation; channels are zero-based
//! (drums = 9).

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const RING: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    NoteOn,
    NoteOff,
    Cc,
    Transport,
    Params,
    OutNoteOn,
    OutNoteOff,
    Beat,
    State,
    Reset,
}

/// Tracker fields of `beat` / `state` records.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Trk {
    pub index: i64,
    pub bar_pos: u32,
    /// `TrackState::code`; for `State` records `state` is the new state.
    pub state: u8,
    pub from: u8,
    pub audible: bool,
    pub period_s: f64,
    pub player_period_s: f64,
    pub phase_err_s: f64,
    pub conf: f32,
}

pub const NO_TRK: Trk = Trk {
    index: 0,
    bar_pos: 0,
    state: 0,
    from: 0,
    audible: false,
    period_s: f64::NAN,
    player_period_s: f64::NAN,
    phase_err_s: f64::NAN,
    conf: 0.0,
};

/// Transport fields of a `transport` record; `NAN` / `i32::MIN` / `2` mean "host gave none".
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Snap {
    pub playing: bool,
    /// 0 = no, 1 = yes, 2 = not reported.
    pub preroll: u8,
    pub tempo: f64,
    pub pos_beats: f64,
    pub bar_start_beats: f64,
    pub bar: i32,
    pub sig_num: i32,
    pub sig_den: i32,
}

pub const NO_SNAP: Snap = Snap {
    playing: false,
    preroll: 2,
    tempo: f64::NAN,
    pos_beats: f64::NAN,
    bar_start_beats: f64::NAN,
    bar: i32::MIN,
    sig_num: 0,
    sig_den: 0,
};

/// One event, as plain data.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Record {
    pub kind: Kind,
    /// Zero-based MIDI channel. For `Params`: 1 if enabled.
    pub channel: u8,
    /// Key for notes, controller number for CCs, split key for `Params`.
    pub number: u8,
    /// Velocity or CC value 0..1 as the host sent it; the Energy value for `Params`.
    pub value: f32,
    /// 0 none, 1 cue, 2 bass, 3 piano (input notes only).
    pub role: u8,
    /// Absolute sample time since the plugin was activated.
    pub sample: u64,
    /// Monotonic nanoseconds since the logger started (taken at the start of the block).
    pub mono_ns: u64,
    pub snap: Snap,
    pub trk: Trk,
    /// `Params`: Follow and Swing.
    pub extra: [f32; 2],
    /// `Params`: style, phrase bars, cue quantize, cue lead, break bars, solo bars, then the six
    /// pad notes (Fill, Break, Variant, Solo, Ending, One).
    pub ctl: [u8; 12],
}

pub const NO_CTL: [u8; 12] = [0; 12];

struct Shared {
    stop: AtomicBool,
    dropped: AtomicU64,
    sample_rate: AtomicU32,
}

/// Audio-thread side.
pub struct InputLogger {
    producer: rtrb::Producer<Record>,
    shared: Arc<Shared>,
    epoch: Instant,
    thread: Option<JoinHandle<()>>,
}

impl InputLogger {
    /// Start the background writer. Call from a non-real-time thread.
    pub fn start(dir: PathBuf) -> std::io::Result<Self> {
        let (producer, consumer) = rtrb::RingBuffer::new(RING);
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
            sample_rate: AtomicU32::new(0),
        });
        let epoch = Instant::now();
        let start_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let sh = shared.clone();
        let thread = std::thread::Builder::new()
            .name("virtual-drummer-log".into())
            .spawn(move || writer_thread(consumer, sh, dir, start_unix))?;
        Ok(Self {
            producer,
            shared,
            epoch,
            thread: Some(thread),
        })
    }

    /// A vDSO clock read: no syscall, lock or allocation.
    #[inline]
    pub fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos() as u64
    }

    pub fn set_sample_rate(&self, sr: f32) {
        self.shared.sample_rate.store(sr as u32, Ordering::Relaxed);
    }

    /// Wait-free; drops (and counts) the record if the ring is full.
    #[inline]
    pub fn push(&mut self, r: Record) {
        if self.producer.push(r).is_err() {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Drop for InputLogger {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// `~/.local/state/virtual-drummer` (honours `XDG_STATE_HOME`).
pub fn default_dir() -> Option<PathBuf> {
    if let Some(x) = std::env::var_os("XDG_STATE_HOME").filter(|x| !x.is_empty()) {
        return Some(PathBuf::from(x).join("virtual-drummer"));
    }
    std::env::var_os("HOME").map(|h| {
        PathBuf::from(h)
            .join(".local")
            .join("state")
            .join("virtual-drummer")
    })
}

/// UTC `YYYYMMDDTHHMMSS.mmmZ` from a Unix time (civil-from-days, no time crate needed).
pub fn timestamp(d: Duration) -> String {
    let secs = d.as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}.{:03}Z",
        sod / 3600,
        (sod / 60) % 60,
        sod % 60,
        d.subsec_millis()
    )
}

fn f64_json(v: f64) -> String {
    if v.is_finite() {
        format!("{v}")
    } else {
        "null".into()
    }
}

fn state_name(c: u8) -> &'static str {
    drummer::TrackState::from_code(c).as_str()
}

pub fn record_json(r: &Record) -> String {
    let v = if r.value.is_finite() { r.value } else { 0.0 };
    let tail = format!("\"sample\":{},\"mono_ns\":{}", r.sample, r.mono_ns);
    let role = match r.role {
        1 => "cue",
        2 => "bass",
        3 => "piano",
        _ => "",
    };
    match r.kind {
        Kind::NoteOn | Kind::NoteOff => {
            let ty = if r.kind == Kind::NoteOn {
                "note_on"
            } else {
                "note_off"
            };
            format!(
                "{{\"type\":\"{ty}\",\"channel\":{},\"key\":{},\"velocity\":{v},\"role\":\"{role}\",{tail}}}",
                r.channel, r.number
            )
        }
        Kind::OutNoteOn | Kind::OutNoteOff => {
            let ty = if r.kind == Kind::OutNoteOn {
                "out_note_on"
            } else {
                "out_note_off"
            };
            format!(
                "{{\"type\":\"{ty}\",\"channel\":{},\"key\":{},\"velocity\":{v},{tail}}}",
                r.channel, r.number
            )
        }
        Kind::Cc => format!(
            "{{\"type\":\"cc\",\"channel\":{},\"cc\":{},\"value\":{v},{tail}}}",
            r.channel, r.number
        ),
        Kind::Params => format!(
            "{{\"type\":\"params\",\"energy\":{v},\"split_key\":{},\"enabled\":{},\"follow\":{},\"swing\":{},\"style\":{},\"phrase_bars\":{},\"cue_quantize\":{},\"cue_lead\":{},\"break_bars\":{},\"solo_bars\":{},\"pads\":[{},{},{},{},{},{}],{tail}}}",
            r.number,
            r.channel != 0,
            r.extra[0],
            r.extra[1],
            r.ctl[0],
            r.ctl[1],
            r.ctl[2],
            r.ctl[3],
            r.ctl[4],
            r.ctl[5],
            r.ctl[6],
            r.ctl[7],
            r.ctl[8],
            r.ctl[9],
            r.ctl[10],
            r.ctl[11]
        ),
        Kind::Beat => {
            let k = &r.trk;
            format!(
                "{{\"type\":\"beat\",\"index\":{},\"bar_pos\":{},\"state\":\"{}\",\"audible\":{},\"period_s\":{},\"player_period_s\":{},\"phase_err_ms\":{},\"conf\":{},{tail}}}",
                k.index,
                k.bar_pos,
                state_name(k.state),
                k.audible,
                f64_json(k.period_s),
                f64_json(k.player_period_s),
                f64_json((k.phase_err_s * 1e6).round() / 1e3),
                k.conf
            )
        }
        Kind::State => format!(
            "{{\"type\":\"state\",\"from\":\"{}\",\"to\":\"{}\",{tail}}}",
            state_name(r.trk.from),
            state_name(r.trk.state)
        ),
        Kind::Reset => format!("{{\"type\":\"reset\",{tail}}}"),
        Kind::Transport => {
            let s = &r.snap;
            let preroll = match s.preroll {
                0 => "false",
                1 => "true",
                _ => "null",
            };
            let bar = if s.bar == i32::MIN {
                "null".to_string()
            } else {
                s.bar.to_string()
            };
            let sig = if s.sig_num > 0 && s.sig_den > 0 {
                format!("[{},{}]", s.sig_num, s.sig_den)
            } else {
                "null".into()
            };
            format!(
                "{{\"type\":\"transport\",\"playing\":{},\"preroll\":{preroll},\"tempo\":{},\"pos_beats\":{},\"bar_start_beats\":{},\"bar\":{bar},\"sig\":{sig},{tail}}}",
                s.playing,
                f64_json(s.tempo),
                f64_json(s.pos_beats),
                f64_json(s.bar_start_beats)
            )
        }
    }
}

fn open_log(dir: &PathBuf, start_unix: Duration) -> Option<BufWriter<File>> {
    std::fs::create_dir_all(dir).ok()?;
    let ts = timestamp(start_unix);
    for n in 0..100 {
        let name = if n == 0 {
            format!("session-{ts}.jsonl")
        } else {
            format!("session-{ts}-{n}.jsonl")
        };
        if let Ok(f) = OpenOptions::new()
            .append(true)
            .create_new(true)
            .open(dir.join(name))
        {
            return Some(BufWriter::new(f));
        }
    }
    None
}

fn writer_thread(
    mut consumer: rtrb::Consumer<Record>,
    shared: Arc<Shared>,
    dir: PathBuf,
    start_unix: Duration,
) {
    let mut out: Option<BufWriter<File>> = None;
    let mut failed = false;
    let mut reported_dropped = 0u64;
    loop {
        let stopping = shared.stop.load(Ordering::Acquire);
        let mut wrote = false;
        while let Ok(r) = consumer.pop() {
            if out.is_none() && !failed {
                match open_log(&dir, start_unix) {
                    Some(mut w) => {
                        let _ = writeln!(
                            w,
                            "{{\"type\":\"session\",\"plugin\":\"virtual-drummer\",\"version\":\"{}\",\"start_unix_s\":{:.3},\"sample_rate\":{},\"channels_zero_based\":true}}",
                            env!("CARGO_PKG_VERSION"),
                            start_unix.as_secs_f64(),
                            shared.sample_rate.load(Ordering::Relaxed)
                        );
                        out = Some(w);
                    }
                    None => failed = true,
                }
            }
            if let Some(w) = out.as_mut() {
                let _ = writeln!(w, "{}", record_json(&r));
                wrote = true;
            }
        }
        let dropped = shared.dropped.load(Ordering::Relaxed);
        if dropped != reported_dropped
            && let Some(w) = out.as_mut()
        {
            let _ = writeln!(w, "{{\"type\":\"dropped\",\"total\":{dropped}}}");
            reported_dropped = dropped;
            wrote = true;
        }
        if wrote && let Some(w) = out.as_mut() {
            let _ = w.flush();
        }
        if stopping {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if let Some(mut w) = out {
        let _ = w.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(kind: Kind, sample: u64) -> Record {
        Record {
            kind,
            channel: 0,
            number: 40,
            value: 0.5,
            role: 2,
            sample,
            mono_ns: 7,
            snap: NO_SNAP,
            trk: NO_TRK,
            extra: [0.0; 2],
            ctl: NO_CTL,
        }
    }

    #[test]
    fn timestamp_formats_utc() {
        let d = Duration::from_millis(1_794_488_701_250);
        assert_eq!(timestamp(d), "20261112T130501.250Z");
        assert_eq!(timestamp(Duration::ZERO), "19700101T000000.000Z");
    }

    #[test]
    fn json_lines_are_valid_shapes() {
        let n = record_json(&rec(Kind::NoteOn, 128));
        assert_eq!(
            n,
            "{\"type\":\"note_on\",\"channel\":0,\"key\":40,\"velocity\":0.5,\"role\":\"bass\",\"sample\":128,\"mono_ns\":7}"
        );
        let mut t = rec(Kind::Transport, 9);
        t.snap = Snap {
            playing: true,
            preroll: 0,
            tempo: 120.0,
            pos_beats: 1.5,
            bar_start_beats: 0.0,
            bar: 0,
            sig_num: 4,
            sig_den: 4,
        };
        let j = record_json(&t);
        assert!(
            j.contains("\"playing\":true,\"preroll\":false,\"tempo\":120,\"pos_beats\":1.5"),
            "{j}"
        );
        assert!(j.contains("\"sig\":[4,4]"), "{j}");
        let none = record_json(&rec(Kind::Transport, 1));
        assert!(
            none.contains("\"tempo\":null")
                && none.contains("\"preroll\":null")
                && none.contains("\"bar\":null"),
            "{none}"
        );
    }

    #[test]
    fn logger_writes_json_lines() {
        let dir = std::env::temp_dir().join(format!("vd-logger-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        {
            let mut l = InputLogger::start(dir.clone()).unwrap();
            l.set_sample_rate(48_000.0);
            l.push(rec(Kind::NoteOn, 128));
            l.push(rec(Kind::Cc, 256));
        }
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(files.len(), 1);
        let name = files[0].file_name().into_string().unwrap();
        assert!(
            name.starts_with("session-") && name.ends_with(".jsonl"),
            "{name}"
        );
        let text = std::fs::read_to_string(files[0].path()).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert!(lines[0].contains("\"type\":\"session\"") && lines[0].contains("48000"));
        assert!(lines[1].contains("\"sample\":128"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn no_file_without_records() {
        let dir = std::env::temp_dir().join(format!("vd-logger-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        drop(InputLogger::start(dir.clone()).unwrap());
        assert!(!dir.exists());
    }
}
