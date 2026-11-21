//! Planner behaviour through the whole engine: cues, energy, break, ending, One.

use drummer::{
    BarKind, CueAction, CueKind, CueQuantize, DEFAULT_PAD_NOTES, Engine, NoteEvent, Onset, Output,
    Pad, PlanCtl, PlanEvent, Role,
};

const SR: f64 = 48_000.0;
/// 120 bpm: 24000 samples per beat, 96000 per bar.
const BEAT: u64 = 24_000;
const BAR: u64 = 96_000;

fn engine(ctl: PlanCtl) -> Engine {
    let mut e = Engine::new(SR);
    e.planner_mut().set_feel(false);
    e.set_plan_controls(ctl);
    e
}

fn pad(sample: u64, cue: CueKind) -> Pad {
    Pad {
        sample,
        key: DEFAULT_PAD_NOTES[cue.index()],
    }
}

/// Run `[from, to)` in blocks of `block`, returning everything emitted.
fn run(
    e: &mut Engine,
    from: u64,
    to: u64,
    block: u64,
    onsets: &[Onset],
    pads: &[Pad],
) -> Vec<Output> {
    let mut out = Vec::new();
    let mut t = from;
    while t < to {
        let n = block.min(to - t);
        let sel = |s: u64| s >= t && s < t + n;
        let o: Vec<Onset> = onsets.iter().copied().filter(|x| sel(x.sample)).collect();
        let p: Vec<Pad> = pads.iter().copied().filter(|x| sel(x.sample)).collect();
        e.process(t, n as usize, &o, &p, |ev| out.push(ev));
        t += n;
    }
    out
}

#[derive(Clone, Copy, Debug)]
struct Bar {
    sample: u64,
    phrase_pos: u8,
    boundary: bool,
    kind: BarKind,
    layer: u8,
    variant: bool,
}

fn bars(out: &[Output]) -> Vec<Bar> {
    out.iter()
        .filter_map(|o| match o {
            Output::Plan(PlanEvent::Bar {
                sample,
                phrase_pos,
                boundary,
                kind,
                layer,
                variant,
                ..
            }) => Some(Bar {
                sample: *sample,
                phrase_pos: *phrase_pos,
                boundary: *boundary,
                kind: *kind,
                layer: *layer,
                variant: *variant,
            }),
            _ => None,
        })
        .collect()
}

fn cues(out: &[Output], cue: CueKind) -> Vec<(u64, CueAction)> {
    out.iter()
        .filter_map(|o| match o {
            Output::Plan(PlanEvent::Cue {
                sample,
                cue: c,
                action,
            }) if *c == cue => Some((*sample, *action)),
            _ => None,
        })
        .collect()
}

fn takeovers(out: &[Output]) -> usize {
    out.iter()
        .filter(|o| matches!(o, Output::Plan(PlanEvent::Takeover { .. })))
        .count()
}

fn notes(out: &[Output]) -> Vec<NoteEvent> {
    out.iter()
        .filter_map(|o| match o {
            Output::Note(n) if n.on => Some(*n),
            _ => None,
        })
        .collect()
}

fn is_fill(k: BarKind) -> bool {
    matches!(k, BarKind::Fill | BarKind::HalfFill)
}

/// A bass on every beat and a piano on the off-beat; the period changes by `drift` per beat.
fn player(start_s: f64, period: f64, n: usize, drift: f64) -> Vec<Onset> {
    let mut v = Vec::new();
    let (mut t, mut p) = (start_s, period);
    for _ in 0..n {
        v.push(Onset {
            sample: (t * SR) as u64,
            role: Role::Bass,
            key: 40,
            velocity: 0.8,
        });
        v.push(Onset {
            sample: ((t + 0.62 * p) * SR) as u64,
            role: Role::Piano,
            key: 64,
            velocity: 0.6,
        });
        t += p;
        p *= 1.0 + drift;
    }
    v.sort_by_key(|o| o.sample);
    v
}

fn ctl() -> PlanCtl {
    PlanCtl::default()
}

#[test]
fn fill_cue_lands_in_the_last_bar_of_the_phrase_while_the_tempo_drifts() {
    // The player speeds up 0.3% per beat; the cue is pressed early in the phrase.
    let onsets = player(0.2, 60.0 / 100.0, 90, -0.003);
    let mut e = engine(ctl());
    e.start(0, 100.0, 0.0, 4.0);
    let out = run(
        &mut e,
        0,
        1_400_000,
        512,
        &onsets,
        &[pad(100_000, CueKind::Fill)],
    );
    let b = bars(&out);
    let fills: Vec<&Bar> = b.iter().filter(|x| is_fill(x.kind)).collect();
    assert!(!fills.is_empty(), "{b:?}");
    for f in &fills {
        assert_eq!(f.phrase_pos, 3, "fill off the phrase end: {f:?}");
    }
    assert_eq!(fills.len(), 1, "one press, one fill: {b:?}");
    let c = cues(&out, CueKind::Fill);
    assert_eq!(c[0].1, CueAction::Queued);
    assert_eq!(c[1].1, CueAction::Landed);
    assert!(c[1].0 >= fills[0].sample.saturating_sub(1), "{c:?}");
    // The bar after the fill starts the next phrase.
    let i = b.iter().position(|x| x.sample == fills[0].sample).unwrap();
    assert!(b[i + 1].boundary && b[i + 1].phrase_pos == 0);
    // Without the cue there is no fill at all in this stretch? (energy 0.5 plays plain bars)
    let mut e2 = engine(ctl());
    e2.start(0, 100.0, 0.0, 4.0);
    let none = run(&mut e2, 0, 1_400_000, 512, &onsets, &[]);
    assert!(bars(&none).iter().all(|x| !is_fill(x.kind)));
}

#[test]
fn cue_counts_bars_from_the_reentry_after_lost() {
    // Start lost; the player arrives 5 s in. Pads before the entry are ignored; a Fill pressed
    // after it lands in the fourth bar counted from the entry, not from the transport start.
    let onsets = player(5.0, 0.5, 60, 0.0);
    let mut e = engine(ctl());
    e.start_lost(0, 120.0, 4.0);
    let out = run(
        &mut e,
        0,
        1_800_000,
        1024,
        &onsets,
        &[
            pad(1000, CueKind::Fill),
            pad(400_000, CueKind::Fill),
            pad(450_000, CueKind::Fill),
        ],
    );
    let c = cues(&out, CueKind::Fill);
    assert_eq!(c[0], (1000, CueAction::Ignored), "{c:?}");
    assert_eq!(c[1], (400_000, CueAction::Ignored), "{c:?}");
    assert_eq!(c[2].1, CueAction::Queued, "{c:?}");
    let b = bars(&out);
    assert!(!b.is_empty());
    assert_eq!((b[0].phrase_pos, b[0].boundary), (0, true), "{b:?}");
    let fill = b.iter().find(|x| is_fill(x.kind)).expect("no fill");
    assert_eq!(fill.phrase_pos, 3, "{b:?}");
    let k = b.iter().position(|x| x.sample == fill.sample).unwrap();
    assert_eq!(k, 3, "fill is the fourth bar after the entry: {b:?}");
}

#[test]
fn pressing_a_pending_cue_again_cancels_it() {
    let mut e = engine(ctl());
    e.start(0, 120.0, 0.0, 4.0);
    let pads = [pad(50_000, CueKind::Variant), pad(60_000, CueKind::Variant)];
    let out = run(&mut e, 0, 5 * BAR, 512, &[], &pads);
    let c = cues(&out, CueKind::Variant);
    assert_eq!(
        c.iter().map(|x| x.1).collect::<Vec<_>>(),
        vec![CueAction::Queued, CueAction::Cancelled]
    );
    assert!(bars(&out).iter().all(|x| !x.variant));
    assert!(e.planner().pending().is_empty());
    // A press that is not cancelled does toggle the variant at the phrase boundary.
    let mut e = engine(ctl());
    e.start(0, 120.0, 0.0, 4.0);
    let out = run(
        &mut e,
        0,
        6 * BAR,
        512,
        &[],
        &[pad(50_000, CueKind::Variant)],
    );
    let b = bars(&out);
    assert!(
        b[3].kind != BarKind::Silent && is_fill(b[3].kind),
        "led in by a fill: {b:?}"
    );
    assert!(b[4].boundary && b[4].variant && !b[3].variant, "{b:?}");
}

#[test]
fn cue_lead_skips_the_setup_fill_when_pressed_too_late() {
    // Break pressed in the last bar of the phrase (bar 3 = samples 288000..384000), 1.5 beats
    // in. The fill needs the rest of the bar to be at least `lead` beats: 2.5 beats remain.
    let press = 3 * BAR + BEAT + BEAT / 2;
    let count = |lead: u8| {
        let mut e = engine(PlanCtl {
            lead_beats: lead,
            ..ctl()
        });
        e.start(0, 120.0, 0.0, 4.0);
        let out = run(&mut e, 0, 5 * BAR, 512, &[], &[pad(press, CueKind::Break)]);
        (takeovers(&out), bars(&out))
    };
    let (with, b_with) = count(2);
    assert_eq!(with, 1, "{b_with:?}");
    let (without, b_without) = count(4);
    assert_eq!(without, 0, "{b_without:?}");
    // The break still starts on the boundary in both cases.
    assert_eq!(b_with[4].kind, BarKind::Silent);
    assert_eq!(b_without[4].kind, BarKind::Silent);
}

#[test]
fn energy_layers_use_hysteresis_and_hold_big_jumps_to_the_phrase() {
    let mut e = engine(PlanCtl {
        energy: 0.30,
        ..ctl()
    });
    e.start(0, 120.0, 0.0, 4.0);
    // Phrase 1 (bars 0..3) at energy 0.30 (layer 1); wobble just across the 0.25 threshold
    // does not flip the layer back and forth.
    let mut out = run(&mut e, 0, BAR, 512, &[], &[]);
    for (i, en) in [0.26f32, 0.24, 0.26].iter().enumerate() {
        e.set_energy(*en);
        out.extend(run(
            &mut e,
            (1 + i as u64) * BAR,
            (2 + i as u64) * BAR,
            512,
            &[],
            &[],
        ));
    }
    let b = bars(&out);
    assert!(b.iter().all(|x| x.layer == 1), "wobble flipped: {b:?}");
    // A one-layer rise (to layer 2) lands on the next bar line planned after the change.
    let mut e = engine(PlanCtl {
        energy: 0.30,
        ..ctl()
    });
    e.start(0, 120.0, 0.0, 4.0);
    let mut out = run(&mut e, 0, BAR + 1000, 512, &[], &[]);
    e.set_energy(0.60);
    out.extend(run(&mut e, BAR + 1000, 3 * BAR, 512, &[], &[]));
    let b = bars(&out);
    assert_eq!((b[0].layer, b[1].layer, b[2].layer), (1, 1, 2), "{b:?}");
    // A rise by two or more layers waits for the phrase boundary and is led in by a fill.
    let mut e = engine(PlanCtl {
        energy: 0.20,
        ..ctl()
    });
    e.start(0, 120.0, 0.0, 4.0);
    let mut out = run(&mut e, 0, BAR + 1000, 512, &[], &[]);
    e.set_energy(0.95);
    out.extend(run(&mut e, BAR + 1000, 6 * BAR, 512, &[], &[]));
    let b = bars(&out);
    assert_eq!(b[0].layer, 0, "{b:?}");
    assert!(b[1..4].iter().all(|x| x.layer == 0), "jumped early: {b:?}");
    assert!(is_fill(b[3].kind), "no fill into the boundary: {b:?}");
    assert!(b[4].boundary && b[4].layer == 3, "{b:?}");
    // A fall lands at the next bar line, with no fill.
    let mut e = engine(PlanCtl {
        energy: 0.95,
        ..ctl()
    });
    e.start(0, 120.0, 0.0, 4.0);
    let mut out = run(&mut e, 0, BAR + 1000, 512, &[], &[]);
    e.set_energy(0.1);
    out.extend(run(&mut e, BAR + 1000, 3 * BAR, 512, &[], &[]));
    let b = bars(&out);
    assert_eq!((b[0].layer, b[1].layer, b[2].layer), (3, 3, 0), "{b:?}");
    assert!(!is_fill(b[2].kind));
}

#[test]
fn break_lasts_break_bars_and_returns_softly() {
    let mut e = engine(PlanCtl {
        break_bars: 2,
        ..ctl()
    });
    e.start(0, 120.0, 0.0, 4.0);
    // Pressed in the first bar of phrase 1; the break starts at the boundary (bar 4).
    let out = run(
        &mut e,
        0,
        12 * BAR,
        512,
        &[],
        &[pad(BAR / 2, CueKind::Break)],
    );
    let b = bars(&out);
    assert!(is_fill(b[3].kind), "set-up fill: {b:?}");
    let kinds: Vec<BarKind> = b[4..8].iter().map(|x| x.kind).collect();
    assert_eq!(
        kinds,
        vec![
            BarKind::Silent,
            BarKind::Silent,
            BarKind::Groove,
            BarKind::Groove
        ],
        "{b:?}"
    );
    assert!(b[6].boundary, "return starts a phrase");
    // Silence for the break bars (apart from the last bar's pickup).
    let n = notes(&out);
    let vels = |k: usize| -> Vec<f32> {
        n.iter()
            .filter(|x| x.sample >= b[k].sample && x.sample < b[k + 1].sample)
            .map(|x| x.velocity)
            .collect()
    };
    assert_eq!(vels(4).len(), 0);
    // The return is soft: quieter than the same layer later on.
    let mean = |k: usize| {
        let v = vels(k);
        v.iter().sum::<f32>() / v.len().max(1) as f32
    };
    assert!(!vels(6).is_empty());
    assert!(mean(6) < mean(10) - 0.02, "{} vs {}", mean(6), mean(10));
}

#[test]
fn ending_plays_a_figure_then_stays_silent_until_one() {
    let mut e = engine(ctl());
    e.start(0, 120.0, 0.0, 4.0);
    let out = run(
        &mut e,
        0,
        10 * BAR,
        512,
        &[],
        &[pad(BAR / 2, CueKind::Ending)],
    );
    let b = bars(&out);
    assert_eq!(b[3].kind, BarKind::Ending, "{b:?}");
    assert_eq!(b[4].kind, BarKind::Final, "{b:?}");
    assert!(b[5..].iter().all(|x| x.kind == BarKind::Silent), "{b:?}");
    // The last note-on is the final hit, early in bar 4.
    let n = notes(&out);
    let last = n.last().unwrap().sample;
    assert!(last >= b[4].sample && last < b[4].sample + BEAT, "{last}");
    assert!(e.planner().ended());
    // A pad other than One does nothing while ended; One resumes on the next beat.
    let press = 10 * BAR + 10_000;
    let mut more = run(
        &mut e,
        10 * BAR,
        10 * BAR + 20_000,
        512,
        &[],
        &[pad(10 * BAR + 5_000, CueKind::Fill)],
    );
    assert_eq!(cues(&more, CueKind::Fill)[0].1, CueAction::Ignored);
    more.extend(run(
        &mut e,
        10 * BAR + 20_000,
        12 * BAR,
        512,
        &[],
        &[pad(press + 20_000, CueKind::One)],
    ));
    assert!(!e.planner().ended());
    assert!(notes(&more).iter().any(|x| x.sample > press + 20_000));
}

#[test]
fn one_snaps_the_bar_to_the_nearest_beat() {
    let mut e = engine(ctl());
    e.start(0, 120.0, 0.0, 4.0);
    // Beat 3 of bar 1 is sample 96000 + 2*24000 = 144000; press 2000 after it.
    let out = run(
        &mut e,
        0,
        8 * BAR,
        512,
        &[],
        &[pad(144_000 + 2_000, CueKind::One)],
    );
    let b = bars(&out);
    let c = cues(&out, CueKind::One);
    assert_eq!(c, vec![(146_000, CueAction::Landed)]);
    // A new bar and phrase start at that beat.
    let re = b
        .iter()
        .find(|x| x.sample == 144_000)
        .expect("no bar at the snapped beat");
    assert!(re.boundary && re.phrase_pos == 0, "{b:?}");
    // From then on bars are 96000 apart from there.
    let next = b
        .iter()
        .find(|x| x.sample == 144_000 + BAR)
        .expect("bar spacing");
    assert_eq!(next.phrase_pos, 1);
    // Pressed late in the beat (after the half), the next beat becomes beat one.
    let mut e = engine(ctl());
    e.start(0, 120.0, 0.0, 4.0);
    let out = run(
        &mut e,
        0,
        8 * BAR,
        512,
        &[],
        &[pad(144_000 + 15_000, CueKind::One)],
    );
    let b = bars(&out);
    let re = b
        .iter()
        .find(|x| x.sample == 168_000)
        .expect("no bar at the next beat");
    assert!(re.boundary && re.phrase_pos == 0, "{b:?}");
}

#[test]
fn lost_drops_pending_cues_except_ending() {
    let mut e = engine(ctl());
    e.start(0, 120.0, 0.0, 4.0);
    let out = run(
        &mut e,
        0,
        BAR / 2,
        512,
        &[],
        &[pad(1_000, CueKind::Variant), pad(2_000, CueKind::Ending)],
    );
    assert_eq!(
        e.planner().pending().len(),
        2,
        "{:?}",
        cues(&out, CueKind::Variant)
    );
    let mut seen = Vec::new();
    e.planner_mut()
        .state(BAR / 2, drummer::TrackState::Lost, &mut |p| seen.push(p));
    assert_eq!(e.planner().pending(), &[CueKind::Ending]);
    assert!(matches!(
        seen[0],
        PlanEvent::Cue {
            cue: CueKind::Variant,
            action: CueAction::Dropped,
            ..
        }
    ));
}

#[test]
fn bar_quantize_fills_the_rest_of_the_bar() {
    let mut e = engine(PlanCtl {
        quantize: CueQuantize::Bar,
        ..ctl()
    });
    e.start(0, 120.0, 0.0, 4.0);
    let out = run(
        &mut e,
        0,
        3 * BAR,
        512,
        &[],
        &[pad(BAR + BEAT + 3_000, CueKind::Fill)],
    );
    let b = bars(&out);
    assert_eq!(takeovers(&out), 1);
    assert_eq!(
        cues(&out, CueKind::Fill).last().unwrap().1,
        CueAction::Landed
    );
    let _ = b;
}
