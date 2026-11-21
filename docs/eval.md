# Tracker evaluation

One command on the devbox:

```sh
cc-dev exec -s -- eval/run.sh --split all </dev/null     # or --split tune, --quick, --no-plots
```

It builds `drumeval` (release), simulates players (`eval/sim.py`), runs every case through the
real tracker and the baselines (`drumeval`, Rust, the same `Engine` the plugin runs), scores them
(`eval/score.py`), and writes `eval/out/report.md`, `eval/out/results.json` and
`eval/out/plots/*.png`. `eval/out/` and `eval/data/` are git-ignored and carry a `CACHEDIR.TAG`.
The first run downloads the ASAP corpus (`eval/fetch_asap.py`). It exits non-zero if the
tracker misses a target, a deliberately broken tracker passes the oracle, or block-size
determinism breaks. Run time on the devbox: about 25 s for both splits with plots off.

`--cfg '{"key": value}'` (or `--cfg @file.json`) overrides `TrackerConfig` fields for the
tracker runs; that is how tuning was done, on the tune split only.

## Separation of inputs and truth

`sim.py` writes each case as two files: `<id>.in.json` (what the plugin would see: sample
rate, the host prior latched at the transport start, keyboard onsets as `[sample, "b"|"p",
key, velocity]`) and `<id>.truth.json` (the player's intended beats, tempo, events). `drumeval`
reads only the input file; only the scorer reads truth.

## Splits

Seeds 0–9 are the tune split, seeds 100–109 the held-out split. All tuning used the tune split;
the held-out split was run once at the end with the final defaults. The report shows them in
separate sections, with the spread (median [min–max] over seeds).

## Simulator (`eval/sim.py`)

A procedural player: bass below the split key, piano chords (3–4 notes, spread by up to a few ms) above
it. Timing is the intended beat plus an AR(1) wander (slow push and drag) plus Gaussian jitter,
σ for bass and 1.3σ for piano. Styles: swing (walking bass on every beat, Charleston comping,
eighths at 2/3), bossa (bass on 1, 2.5, 3, 4.5; 3-2 comping) and straight 8ths (bass on 1, 2, 3,
3.5, 4; piano eighths). Random skipped notes, anticipated downbeats and sparse bars. The style
and start tempo are drawn per seed (swing 100–180, bossa 110–150, straight 80–140 bpm). The
transport latches at 1 s on the player's first downbeat, at the player's tempo (the "correct
prior"); `tempo_scale` 0.9 / 1.1 gives a wrong prior.

Scenarios (about 30 bars each; bars marked unscored, like the return from a rush or the first bars at a new tempo, are left out of the async numbers):

| scenario | what the player does | expected drummer |
|---|---|---|
| steady | one tempo, 32 bars; two sparse bars (one chord) in the middle | play throughout |
| drift | 8 bars steady, ±5% over 16 bars, 8 bars steady | follow |
| settle | 8 bars, then 8–15% slower or faster for good | adopt within ~4 bars |
| rush | 1–2 bars 3–6% fast, then as much slower to return to the grid | bend, do not adopt |
| erratic | 8 bars, 8 bars of scattered notes at a random tempo per beat, then a new steady tempo (×0.8–1.25) | give up, re-enter |
| stop_restart | 8 bars, 4–8 s silence, restart at a new tempo (≥6% away, inside the new style's range) and a new style | stop, re-enter |
| halftime | 8 bars, 8 bars half-time feel, 8 bars double-time feel, 8 bars normal | no octave flips |
| rubato | 4 bars of free rubato (notes nowhere near a grid), then the groove (first 4 bars unscored) | stay quiet or harmless, lock in |

Jitter sweep: σ = 10, 15, 20, 25 ms. Follow sweep: 0, 0.25, 0.5, 0.75, 1.

## Variants

- `tracker`: `drummer::tracker` as the plugin runs it.
- `free`: the round-0 behaviour, a free clock at the latched host tempo (baseline).
- `naive`: snaps its beat to every bass onset and its period to the last bass interval
  (baseline).
- `broken_gains`: the tracker with every correction gain zero (must fail adaptation targets).
- `broken_states`: the tracker that never leaves Locked (must fail give-up targets).

## Metrics

A drummer beat is *matched* to a truth beat when it is the nearest audible drummer beat within
half a beat. *Asynchrony* is drummer minus truth time. A beat is *right* when matched with
|async| below `max(30 ms, 6% of the beat)`.

- **async med / p90**: median and 90th percentile of |async| over matched beats in scored
  segments (steady parts; segments the scenario marks unscored, like the bar after a rush, are
  excluded).
- **IBI sd**: standard deviation of the drummer's inter-beat interval minus the truth interval.
- **false drop-outs**: drummer beats that are silent inside the played span within 0.75 beat of
  a truth beat the scenario expects to be played. Counted over steady, drift, settle, rush and
  halftime (the oracle) and reported everywhere.
- **octave / phase error beats**: audible drummer beats whose period differs from the truth
  period by more than ×0.75–1.33 (octave), or that sit more than 0.35 beat from the nearest truth
  beat (half-beat).
- **flip**: a run of ≥4 octave-error beats or ≥8 half-beat beats.
- **bars to adapt** (settle, wrong prior): bars from the change (or the start) until the first
  run of 8 consecutive right beats.
- **rush bend %**: largest drummer tempo change during the rush; **rush max async**; **bars to
  resettle** after it.
- **give up s** (erratic, stop_restart): seconds from the start of the erratic or silent part to
  the drummer going silent; **leak beats**: audible beats in that part; **audible in rubato**:
  fraction of rubato beats audible.
- **re-entry bars**: bars from the new steady tempo to the first 4 consecutive right beats;
  **re-entry phase ms**: |async| of the first re-entered beat; **downbeat ok**: re-entry put
  the drummer's bar 1 on the player's bar 1; **wrong beats**: audible beats after the change that
  are not right.
- **Lost entries**: number of transitions into Lost.

## Oracle (targets, σ 15 ms, Follow 0.5, correct prior)

| target | rule |
|---|---|
| steady median async | median over seeds < 25 ms |
| steady p90 async | median over seeds < 50 ms |
| settle adapt | ≥80% of seeds adapt within 4 bars |
| no false drop-outs | 0 over all steady-like runs |
| erratic give-up | every seed goes silent in the erratic part and stays silent until it ends (no audible beat after giving up) |
| erratic re-entry | ≥80% of seeds re-enter within 4 bars |
| no flips | 0 runs with a flip over all scenarios |

The broken variants are scored by the same oracle; if one passes every target the run fails.

## Determinism

Selected cases (steady, erratic, settle at σ 15) also run with host block sizes 1, 64 and 1000;
every beat and state change must be identical to the block-256 run.

## S's session log (real data)

`corpus/session-*.jsonl` is a round-0 plugin log: S played along to the round-0 free clock.
`drumeval` replays it through the tracker exactly as the plugin would (same transport
snapshots). Truth is the logged kicks (the clock S heard). Each transport play has its own
period. Run from the logged host prior and from prior ×0.9 and ×1.1. Kicks *while playing*
have a non-cue note within two beats before and after; coverage there separates real drop-outs
from the tracker correctly going quiet when S stopped. Since S followed a fixed grid, `free` at
×1.0 is right by construction; S's own |async| to that grid is p50 18 ms / p90 49 ms (bass), so
the tracker, which follows S, cannot score much better than that against the kicks.

## Public corpus: ASAP

`eval/fetch_asap.py` downloads ASAP (Foscarin et al. 2020, github.com/fosfrancesco/asap-dataset,
pinned commit, sha256 recorded in `eval/out/asap/SOURCE.json`). Licence CC BY-NC-SA 4.0: used
for evaluation only and never committed or redistributed. Classical solo piano with annotated
performance beats: performances in 2/4 or 4/4 with at least 64 beats, the steadiest per piece
by IBI coefficient of variation, lowest 12, cropped to 120 s from the first annotated downbeat.
The left hand (below the split key) stands in for bass. The prior is the piece's median tempo.
Reported separately: coverage, right fraction, async, and octave fraction. This is
out-of-domain (expressive tempo, no groove), so there is no target.
