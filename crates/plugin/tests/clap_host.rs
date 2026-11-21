//! A minimal CLAP host that drives the plugin through its real C ABI with a simulated
//! transport and captures the note events it emits.
//!
//! Scenario (48 kHz, 256-sample blocks, host tempo 120 then 150 after sample 70000):
//!   blocks 0..4    transport stopped; input notes and a CC arrive
//!   blocks 5..9    count-in: playing + pre-roll flag, negative song position
//!   block 10       playing at beat 1.5 of the bar (sample 2560): the drummer latches here
//!   beats 1..4     bass notes 300 samples behind the drummer's beats (the tracker follows)
//!   sample 80000   Energy automated to 1.0
//!   block 550      transport stops (sample 140800); a pad arrives while stopped
//!
//! The log the plugin writes is then replayed through `drumrender` (the offline path) and must
//! reproduce the plugin's output notes and tracker beats exactly, at several block sizes.
//!
//! `linked_plugin_through_clap_abi` uses the plugin linked into this binary.
//! `bundle_through_clap_abi` (ignored) dlopens a built bundle:
//! `VD_CLAP_PATH=~/.clap/virtual-drummer.clap cargo test -p virtual-drummer --test clap_host -- --ignored`

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::ptr;

use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::*;
use clap_sys::ext::audio_ports::{CLAP_EXT_AUDIO_PORTS, clap_plugin_audio_ports};
use clap_sys::ext::note_ports::{CLAP_EXT_NOTE_PORTS, clap_note_port_info, clap_plugin_note_ports};
use clap_sys::ext::params::{
    CLAP_EXT_PARAMS, CLAP_PARAM_IS_AUTOMATABLE, clap_param_info, clap_plugin_params,
};
use clap_sys::ext::remote_controls::{
    CLAP_EXT_REMOTE_CONTROLS, clap_plugin_remote_controls, clap_remote_controls_page,
};
use clap_sys::ext::state::{CLAP_EXT_STATE, clap_plugin_state};
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::fixedpoint::CLAP_BEATTIME_FACTOR;
use clap_sys::host::clap_host;
use clap_sys::plugin::clap_plugin;
use clap_sys::process::clap_process;
use clap_sys::stream::{clap_istream, clap_ostream};
use clap_sys::version::CLAP_VERSION;

use virtual_drummer as _; // link the plugin (and its `clap_entry`) into this test

unsafe extern "C" {
    static clap_entry: clap_plugin_entry;
}

const SR: f64 = 48_000.0;
const BLOCK: u32 = 256;
const TOTAL_BLOCKS: u64 = 782;
const START: u64 = 2560; // block 10: playing at bar phase 1.5
const STOP: u64 = 140_800; // block 550
const SPB: u64 = 24_000; // samples per beat at the start tempo, 120 bpm

unsafe extern "C" fn host_get_extension(_: *const clap_host, _: *const c_char) -> *const c_void {
    ptr::null()
}
unsafe extern "C" fn host_noop(_: *const clap_host) {}

fn host() -> clap_host {
    clap_host {
        clap_version: CLAP_VERSION,
        host_data: ptr::null_mut(),
        name: c"vd-test-host".as_ptr(),
        vendor: c"test".as_ptr(),
        url: c"".as_ptr(),
        version: c"0".as_ptr(),
        get_extension: Some(host_get_extension),
        request_restart: Some(host_noop),
        request_process: Some(host_noop),
        request_callback: Some(host_noop),
    }
}

#[derive(Clone, Copy)]
enum Ev {
    Note(clap_event_note),
    Midi(clap_event_midi),
    Param(clap_event_param_value),
}

impl Ev {
    fn header_mut(&mut self) -> &mut clap_event_header {
        match self {
            Ev::Note(n) => &mut n.header,
            Ev::Midi(m) => &mut m.header,
            Ev::Param(p) => &mut p.header,
        }
    }
    fn header(&self) -> *const clap_event_header {
        match self {
            Ev::Note(n) => &n.header,
            Ev::Midi(m) => &m.header,
            Ev::Param(p) => &p.header,
        }
    }
}

fn hdr(size: usize, type_: u16) -> clap_event_header {
    clap_event_header {
        size: size as u32,
        time: 0,
        space_id: CLAP_CORE_EVENT_SPACE_ID,
        type_,
        flags: 0,
    }
}

fn note(on: bool, channel: i16, key: i16, vel: f64) -> Ev {
    Ev::Note(clap_event_note {
        header: hdr(
            size_of::<clap_event_note>(),
            if on {
                CLAP_EVENT_NOTE_ON
            } else {
                CLAP_EVENT_NOTE_OFF
            },
        ),
        note_id: -1,
        port_index: 0,
        channel,
        key,
        velocity: vel,
    })
}

fn midi(data: [u8; 3]) -> Ev {
    Ev::Midi(clap_event_midi {
        header: hdr(size_of::<clap_event_midi>(), CLAP_EVENT_MIDI),
        port_index: 0,
        data,
    })
}

fn param(id: u32, value: f64) -> Ev {
    Ev::Param(clap_event_param_value {
        header: hdr(size_of::<clap_event_param_value>(), CLAP_EVENT_PARAM_VALUE),
        param_id: id,
        cookie: ptr::null_mut(),
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
        value,
    })
}

/// Captured plugin output.
#[derive(Clone, Copy, Debug)]
struct Out {
    sample: u64,
    on: bool,
    channel: i16,
    key: i16,
    velocity: f64,
    note_id: i32,
}

struct Capture {
    block_start: u64,
    block_len: u32,
    last_time: u32,
    events: Vec<Out>,
    errors: Vec<String>,
}

unsafe extern "C" fn in_size(list: *const clap_input_events) -> u32 {
    unsafe { (*((*list).ctx as *const Vec<Ev>)).len() as u32 }
}
unsafe extern "C" fn in_get(list: *const clap_input_events, i: u32) -> *const clap_event_header {
    unsafe {
        let v = &*((*list).ctx as *const Vec<Ev>);
        v.get(i as usize).map_or(ptr::null(), |e| e.header())
    }
}
unsafe extern "C" fn out_push(
    list: *const clap_output_events,
    h: *const clap_event_header,
) -> bool {
    unsafe {
        let cap = &mut *((*list).ctx as *mut Capture);
        let h = &*h;
        if h.time >= cap.block_len {
            cap.errors.push(format!(
                "event time {} outside block of {}",
                h.time, cap.block_len
            ));
        }
        if h.time < cap.last_time {
            cap.errors.push(format!(
                "events not sorted: {} after {}",
                h.time, cap.last_time
            ));
        }
        cap.last_time = h.time;
        if h.type_ == CLAP_EVENT_NOTE_ON || h.type_ == CLAP_EVENT_NOTE_OFF {
            let n = &*(h as *const clap_event_header as *const clap_event_note);
            cap.events.push(Out {
                sample: cap.block_start + h.time as u64,
                on: h.type_ == CLAP_EVENT_NOTE_ON,
                channel: n.channel,
                key: n.key,
                velocity: n.velocity,
                note_id: n.note_id,
            });
        } else {
            cap.errors
                .push(format!("unexpected output event type {}", h.type_));
        }
    }
    true
}

unsafe extern "C" fn ostream_write(s: *const clap_ostream, buf: *const c_void, size: u64) -> i64 {
    unsafe {
        let v = &mut *((*s).ctx as *mut Vec<u8>);
        v.extend_from_slice(std::slice::from_raw_parts(buf as *const u8, size as usize));
    }
    size as i64
}
struct Reader {
    data: Vec<u8>,
    pos: usize,
}
unsafe extern "C" fn istream_read(s: *const clap_istream, buf: *mut c_void, size: u64) -> i64 {
    unsafe {
        let r = &mut *((*s).ctx as *mut Reader);
        let n = (size as usize).min(r.data.len() - r.pos);
        ptr::copy_nonoverlapping(r.data.as_ptr().add(r.pos), buf as *mut u8, n);
        r.pos += n;
        n as i64
    }
}

fn cstr(a: &[c_char]) -> String {
    unsafe { CStr::from_ptr(a.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

/// The host transport for the block starting at `s`.
fn transport_at(s: u64) -> clap_event_transport {
    let tempo = if s < 70_000 { 120.0 } else { 150.0 };
    let mut flags = CLAP_TRANSPORT_HAS_TEMPO
        | CLAP_TRANSPORT_HAS_BEATS_TIMELINE
        | CLAP_TRANSPORT_HAS_TIME_SIGNATURE;
    let beats: f64 = if s < 1280 {
        0.0
    } else if s < START {
        // Count-in: playing, pre-roll flag set, negative song position.
        flags |= CLAP_TRANSPORT_IS_PLAYING | CLAP_TRANSPORT_IS_WITHIN_PRE_ROLL;
        (s as f64 - START as f64) / SPB as f64
    } else if s < STOP {
        flags |= CLAP_TRANSPORT_IS_PLAYING;
        1.5 + (s - START) as f64 / SPB as f64
    } else {
        9.0
    };
    let bar = (beats / 4.0).floor();
    clap_event_transport {
        header: hdr(size_of::<clap_event_transport>(), CLAP_EVENT_TRANSPORT),
        flags,
        song_pos_beats: (beats * CLAP_BEATTIME_FACTOR as f64) as i64,
        song_pos_seconds: 0,
        tempo,
        tempo_inc: 0.0,
        loop_start_beats: 0,
        loop_end_beats: 0,
        loop_start_seconds: 0,
        loop_end_seconds: 0,
        bar_start: (bar * 4.0 * CLAP_BEATTIME_FACTOR as f64) as i64,
        bar_number: bar as i32,
        tsig_num: 4,
        tsig_denom: 4,
    }
}

/// Input script: (absolute sample, event).
fn script(energy_id: u32) -> Vec<(u64, Ev)> {
    vec![
        (700, note(true, 9, 36, 0.9)),  // pad: cue
        (1000, note(true, 0, 40, 0.8)), // below the split key: bass
        (1010, note(false, 0, 40, 0.5)),
        (1100, note(true, 0, 72, 0.7)), // above: piano
        (1200, midi([0xB0, 64, 127])),  // CC64
        // Bass on beats 1..4 after the latch, a little behind the drummer.
        (START + SPB / 2 + SPB + 300, note(true, 0, 41, 0.6)),
        (START + SPB / 2 + SPB + 2300, note(false, 0, 41, 0.5)),
        (START + SPB / 2 + 2 * SPB + 300, note(true, 0, 43, 0.6)),
        (START + SPB / 2 + 2 * SPB + 2300, note(false, 0, 43, 0.5)),
        (80_000, param(energy_id, 1.0)), // Energy automation
        (START + SPB / 2 + 3 * SPB + 300, note(true, 0, 45, 0.6)),
        (START + SPB / 2 + 3 * SPB + 2300, note(false, 0, 45, 0.5)),
        (START + SPB / 2 + 4 * SPB + 300, note(true, 0, 47, 0.6)),
        (START + SPB / 2 + 4 * SPB + 2300, note(false, 0, 47, 0.5)),
        (150_000, note(true, 9, 38, 1.0)), // pad while stopped
    ]
}

unsafe fn ext<T>(plugin: *const clap_plugin, id: &CStr) -> *const T {
    unsafe { ((*plugin).get_extension.unwrap())(plugin, id.as_ptr()) as *const T }
}

fn state_dir() -> PathBuf {
    std::env::temp_dir().join(format!("vd-clap-host-test-{}", std::process::id()))
}

fn ons(out: &[Out], key: i16) -> Vec<&Out> {
    out.iter().filter(|e| e.on && e.key == key).collect()
}

unsafe fn exercise(entry: &clap_plugin_entry, path: &Path) {
    unsafe {
        let cpath = CString::new(path.to_string_lossy().as_bytes()).unwrap();
        assert!((entry.init.unwrap())(cpath.as_ptr()), "entry.init failed");
        let factory = (entry.get_factory.unwrap())(CLAP_PLUGIN_FACTORY_ID.as_ptr())
            as *const clap_plugin_factory;
        assert!(!factory.is_null());
        assert_eq!(((*factory).get_plugin_count.unwrap())(factory), 1);
        let desc = ((*factory).get_plugin_descriptor.unwrap())(factory, 0);
        let id = CStr::from_ptr((*desc).id);
        assert_eq!(id.to_str().unwrap(), "space.hiina.virtual-drummer");
        assert_eq!(
            CStr::from_ptr((*desc).name).to_str().unwrap(),
            "Virtual Drummer"
        );
        let mut features = Vec::new();
        let mut f = (*desc).features;
        while !(*f).is_null() {
            features.push(CStr::from_ptr(*f).to_string_lossy().into_owned());
            f = f.add(1);
        }
        assert!(features.iter().any(|f| f == "note-effect"), "{features:?}");

        let h = host();
        let plugin = ((*factory).create_plugin.unwrap())(factory, &h, id.as_ptr());
        assert!(!plugin.is_null());
        assert!(((*plugin).init.unwrap())(plugin));

        // Parameters: Energy, Follow, Swing, Split key, Enabled.
        let params: *const clap_plugin_params = ext(plugin, CLAP_EXT_PARAMS);
        assert!(!params.is_null());
        assert_eq!(((*params).count.unwrap())(plugin), 5);
        let mut energy_id = None;
        let mut names = Vec::new();
        for i in 0..5 {
            let mut info: clap_param_info = std::mem::zeroed();
            assert!(((*params).get_info.unwrap())(plugin, i, &mut info));
            let name = cstr(&info.name);
            if name == "Energy" {
                energy_id = Some(info.id);
                assert_eq!(
                    (info.min_value, info.max_value, info.default_value),
                    (0.0, 1.0, 0.5)
                );
                assert!(
                    info.flags & CLAP_PARAM_IS_AUTOMATABLE != 0,
                    "Energy must be automatable"
                );
            }
            if name == "Follow" {
                assert_eq!(
                    (info.min_value, info.max_value, info.default_value),
                    (0.0, 1.0, 0.5)
                );
                assert!(info.flags & CLAP_PARAM_IS_AUTOMATABLE != 0);
            }
            names.push(name);
        }
        names.sort();
        assert_eq!(names, ["Enabled", "Energy", "Follow", "Split key", "Swing"]);
        let energy_id = energy_id.expect("no Energy parameter");

        // Ports: one note in, one note out, no audio.
        let np: *const clap_plugin_note_ports = ext(plugin, CLAP_EXT_NOTE_PORTS);
        assert_eq!(((*np).count.unwrap())(plugin, true), 1);
        assert_eq!(((*np).count.unwrap())(plugin, false), 1);
        for is_input in [true, false] {
            let mut npi: clap_note_port_info = std::mem::zeroed();
            assert!(((*np).get.unwrap())(plugin, 0, is_input, &mut npi));
            assert!(npi.supported_dialects != 0);
        }
        let ap: *const clap_plugin_audio_ports = ext(plugin, CLAP_EXT_AUDIO_PORTS);
        if !ap.is_null() {
            assert_eq!(((*ap).count.unwrap())(plugin, true), 0);
            assert_eq!(((*ap).count.unwrap())(plugin, false), 0);
        }
        let rc: *const clap_plugin_remote_controls = ext(plugin, CLAP_EXT_REMOTE_CONTROLS);
        assert!(!rc.is_null(), "no remote controls");
        let mut page: clap_remote_controls_page = std::mem::zeroed();
        assert!(((*rc).get.unwrap())(plugin, 0, &mut page));
        assert_eq!(cstr(&page.page_name), "Drummer");

        // Process.
        assert!(((*plugin).activate.unwrap())(plugin, SR, 1, BLOCK));
        assert!(((*plugin).start_processing.unwrap())(plugin));
        let script = script(energy_id);
        let mut cap = Capture {
            block_start: 0,
            block_len: BLOCK,
            last_time: 0,
            // Preallocated: the host's push callback runs inside process(), where the
            // allocation checker (feature assert_process_allocs) would abort on a realloc.
            events: Vec::with_capacity(4096),
            errors: Vec::with_capacity(16),
        };
        let mut k = 0;
        for b in 0..TOTAL_BLOCKS {
            let pos = b * BLOCK as u64;
            let mut evs: Vec<Ev> = Vec::new();
            while k < script.len() && script[k].0 < pos + BLOCK as u64 {
                assert!(script[k].0 >= pos);
                let mut e = script[k].1;
                e.header_mut().time = (script[k].0 - pos) as u32;
                evs.push(e);
                k += 1;
            }
            let in_events = clap_input_events {
                ctx: &evs as *const Vec<Ev> as *mut c_void,
                size: Some(in_size),
                get: Some(in_get),
            };
            cap.block_start = pos;
            cap.last_time = 0;
            let out_events = clap_output_events {
                ctx: &mut cap as *mut Capture as *mut c_void,
                try_push: Some(out_push),
            };
            let tr = transport_at(pos);
            let process = clap_process {
                steady_time: pos as i64,
                frames_count: BLOCK,
                transport: &tr,
                audio_inputs: ptr::null(),
                audio_outputs: ptr::null_mut(),
                audio_inputs_count: 0,
                audio_outputs_count: 0,
                in_events: &in_events,
                out_events: &out_events,
            };
            let status = ((*plugin).process.unwrap())(plugin, &process);
            assert!(status != clap_sys::process::CLAP_PROCESS_ERROR);
        }
        assert!(cap.errors.is_empty(), "{:?}", cap.errors);
        check_output(&cap.events);

        // State round trip.
        let st: *const clap_plugin_state = ext(plugin, CLAP_EXT_STATE);
        let mut bytes: Vec<u8> = Vec::new();
        let os = clap_ostream {
            ctx: &mut bytes as *mut Vec<u8> as *mut c_void,
            write: Some(ostream_write),
        };
        assert!(((*st).save.unwrap())(plugin, &os));
        let mut reader = Reader {
            data: bytes,
            pos: 0,
        };
        let is = clap_istream {
            ctx: &mut reader as *mut Reader as *mut c_void,
            read: Some(istream_read),
        };
        assert!(((*st).load.unwrap())(plugin, &is));

        ((*plugin).stop_processing.unwrap())(plugin);
        ((*plugin).deactivate.unwrap())(plugin);
        ((*plugin).destroy.unwrap())(plugin);
        (entry.deinit.unwrap())();
    }
}

fn check_output(out: &[Out]) {
    eprintln!("captured {} output events", out.len());
    // Kicks: every beat from the first beat boundary after the latch (bar position 1.5 at
    // sample 2560, so beat 2.0 is 12000 samples later). The host tempo changes to 150 at sample
    // 70000 and the drummer ignores it; the bass, 300 samples behind, bends it a little later.
    let kicks = ons(out, 36);
    let got: Vec<u64> = kicks.iter().map(|e| e.sample).collect();
    let first = START + SPB / 2;
    assert_eq!(got.len(), 6, "kick samples {got:?}");
    assert_eq!(&got[..2], &[first, first + SPB], "kick samples {got:?}");
    for (i, w) in got.windows(2).enumerate() {
        let d = w[1] as i64 - w[0] as i64;
        assert!(
            (d - SPB as i64).abs() < 400,
            "kick interval {i}: {d} ({got:?})"
        );
    }
    // Followed the late bass (300 samples behind the free clock): the last kicks are later
    // than the free clock and within 300 samples (6 ms) of where the bass sits. A few samples
    // past the bass is expected: the filter reads part of the constant offset as a slower
    // period until the bass stops.
    let lag = got[5] as i64 - (first + 5 * SPB) as i64;
    assert!(lag > 150 && lag < 600, "lag {lag} ({got:?})");
    assert!(kicks.iter().all(|e| e.channel == 9 && e.note_id == -1));
    // Hats on the swung off-beat (default Swing 0.6 of the drummer's beat) after each kick that
    // has one before the stop.
    let hats = ons(out, 42);
    assert_eq!(
        hats.len(),
        5,
        "{:?}",
        hats.iter().map(|h| h.sample).collect::<Vec<_>>()
    );
    for (h, k) in hats.iter().zip(kicks.iter()) {
        let off = h.sample as i64 - k.sample as i64;
        assert!(
            (off - 14_400).abs() < 200,
            "hat {} after kick {}",
            h.sample,
            k.sample
        );
        assert_eq!(h.channel, 9);
    }
    // Every note-on has its note-off, and nothing is emitted before the latch or after the stop.
    assert_eq!(
        out.iter().filter(|e| !e.on).count(),
        out.iter().filter(|e| e.on).count()
    );
    let (lo, hi) = (
        out.iter().map(|e| e.sample).min().unwrap(),
        out.iter().map(|e| e.sample).max().unwrap(),
    );
    assert!(lo >= first, "event at {lo} before the first beat");
    assert!(hi <= STOP, "event at {hi} after the transport stopped");
    assert!(
        out.windows(2).all(|w| w[0].sample <= w[1].sample),
        "output not sample-sorted"
    );
    // Energy automation (to 1.0 at sample 80000) raises later hits.
    assert!(
        (kicks[1].velocity - 0.725).abs() < 1e-3,
        "{}",
        kicks[1].velocity
    ); // energy 0.5
    assert!(
        (kicks[2].velocity - 0.775).abs() < 1e-3,
        "{}",
        kicks[2].velocity
    ); // downbeat accent
    assert!(
        (kicks[3].velocity - 0.95).abs() < 1e-3,
        "{}",
        kicks[3].velocity
    ); // energy 1.0
    assert!((hats[0].velocity - 0.425).abs() < 1e-3 && (hats[4].velocity - 0.6).abs() < 1e-3);
}

/// Replay the log through the offline path and require the plugin's exact output.
fn check_replay(text: &str) {
    let r = drumrender::parse_log(text, 48_000.0, 256).expect("log parses");
    assert!(r.logged.has_tracker, "no beat lines in the log");
    for block in [256usize, 64, 1000, 7] {
        let out = drumrender::replay(
            &r,
            &drumrender::Opts {
                block,
                ..drumrender::Opts::default()
            },
        );
        match drumrender::check(&r, &out) {
            Ok(n) => assert!(n >= 20, "only {n} notes"),
            Err(m) => panic!("replay at block {block} differs from the plugin: {m}"),
        }
    }
}

fn check_log(dir: &Path) {
    let dir = dir.join("virtual-drummer");
    let files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("no log dir {}: {e}", dir.display()))
        .flatten()
        .collect();
    assert_eq!(files.len(), 1, "expected one log file");
    let text = std::fs::read_to_string(files[0].path()).unwrap();
    eprintln!(
        "log {}: {} lines",
        files[0].path().display(),
        text.lines().count()
    );
    let count = |t: &str| text.matches(&format!("\"type\":\"{t}\"")).count();
    assert_eq!(
        (count("note_on"), count("note_off"), count("cc")),
        (8, 5, 1),
        "{text}"
    );
    assert_eq!((count("out_note_on"), count("out_note_off")), (11, 11));
    assert!(count("beat") >= 6, "{text}");
    assert!(
        text.contains("\"state\":\"locked\",\"audible\":true"),
        "{text}"
    );
    assert!(text.contains("\"follow\":0.5,\"swing\":0.6"), "{text}");
    // Roles, sample-accurate input timestamps.
    assert!(
        text.contains("\"channel\":9,\"key\":36,\"velocity\":0.9,\"role\":\"cue\",\"sample\":700,"),
        "{text}"
    );
    assert!(
        text.contains("\"key\":40,\"velocity\":0.8,\"role\":\"bass\",\"sample\":1000,"),
        "{text}"
    );
    assert!(
        text.contains("\"key\":72,\"velocity\":0.7,\"role\":\"piano\",\"sample\":1100,"),
        "{text}"
    );
    assert!(
        text.contains("\"type\":\"cc\",\"channel\":0,\"cc\":64,\"value\":1,\"sample\":1200,"),
        "{text}"
    );
    assert!(
        text.contains("\"key\":38,\"velocity\":1,\"role\":\"cue\",\"sample\":150000,"),
        "{text}"
    );
    // Transport: pre-roll seen, then playing at the start, tempo change, stop.
    assert!(text.contains("\"playing\":true,\"preroll\":true"), "{text}");
    assert!(text.contains("\"playing\":true,\"preroll\":false,\"tempo\":120,\"pos_beats\":1.5,\"bar_start_beats\":0,\"bar\":0,\"sig\":[4,4],\"sample\":2560,"), "{text}");
    assert!(text.contains("\"tempo\":150,"), "{text}");
    assert!(
        text.contains("\"playing\":false") && text.contains("\"sample\":140800,"),
        "{text}"
    );
    // Energy automation was logged.
    assert!(text.contains("\"type\":\"params\",\"energy\":1,"), "{text}");
    assert!(
        text.lines()
            .next()
            .unwrap()
            .contains("\"type\":\"session\"")
    );
    // Replayable bit-exactly by drumrender.
    check_replay(&text);
}

#[test]
fn linked_plugin_through_clap_abi() {
    let dir = state_dir().join("linked");
    let _ = std::fs::remove_dir_all(&dir);
    // SAFETY: set before the plugin reads it; the ignored bundle test runs separately.
    unsafe { std::env::set_var("XDG_STATE_HOME", &dir) };
    unsafe { exercise(&*ptr::addr_of!(clap_entry), Path::new("linked")) };
    check_log(&dir);
    if let Some(keep) = std::env::var_os("VD_KEEP_LOG") {
        // For the drumrender round-trip: copy the log somewhere stable.
        let f = std::fs::read_dir(dir.join("virtual-drummer"))
            .unwrap()
            .flatten()
            .next()
            .unwrap();
        std::fs::copy(f.path(), keep).unwrap();
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
#[ignore = "needs VD_CLAP_PATH pointing at a built .clap bundle"]
fn bundle_through_clap_abi() {
    let path = PathBuf::from(std::env::var_os("VD_CLAP_PATH").expect("set VD_CLAP_PATH"));
    let dir = state_dir().join("bundle");
    let _ = std::fs::remove_dir_all(&dir);
    unsafe { std::env::set_var("XDG_STATE_HOME", &dir) };
    unsafe {
        let lib = libloading::Library::new(&path).expect("dlopen failed");
        let entry: libloading::Symbol<*const clap_plugin_entry> =
            lib.get(b"clap_entry\0").expect("no clap_entry symbol");
        exercise(&**entry, &path);
        drop(lib);
    }
    check_log(&dir);
    std::fs::remove_dir_all(&dir).ok();
}
