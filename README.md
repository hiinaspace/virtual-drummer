# virtual-drummer

A virtual live drummer for Bitwig: a CLAP note-effect plugin that listens to a keyboard
(piano, left-hand bass, pads on channel 10) and plays General MIDI drums on its own clock.

**Round 2 (this state): it follows you and plays styles.** On transport start it takes the host
tempo and bar position, then runs its own clock and bends it toward what you play
(`drummer::tracker`, see [docs/tracker.md](docs/tracker.md)). Bass below the split key carries
the time, piano above it helps. On that clock a planner (`drummer::planner`, see
[docs/planner.md](docs/planner.md)) plays one bar at a time from a pattern library in three
styles (Swing, Bossa, Straight 8ths): four energy layers, two variants, fills, a break, a solo
and an ending. **Energy** changes what is played, not only how loud. Pads on channel 10 are
cues: Fill, Break, Variant, Solo, Ending and One. When you stop, or play so erratically that
there is no tempo, it goes silent and comes back in on a downbeat once it hears a steady tempo
again. The DAW grid never changes. Not yet: a musically timed tempo change (idea in the planner
doc).

## Layout

| crate | what |
|---|---|
| `crates/drummer` | pure library (no deps): `tracker` (beat tracker), `planner` and `patterns` (bar planner, styles, cue queue), `Engine` (tracker clock, planner and sorted event queue in sample time), `Drummer` (transport latch), `classify` (cue/bass/piano) |
| `crates/drumrender` | CLI: replay a MIDI file or a plugin input log through the same `Drummer`, write drum MIDI, print a summary; `drumeval`, the batch runner for the evaluation |
| `eval/` | tracker evaluation: player simulator, scorer, report and plots ([docs/eval.md](docs/eval.md)) |
| `corpus/` | S's session logs used as real test data |
| `crates/plugin` | `virtual-drummer`, the nice-plug 0.4.2 CLAP shell, the input logger, and a headless CLAP host test |
| `xtask` | nice-plug bundler |

## Build and test (devbox, not the desktop)

Builds and tests run on the cluster devbox (`cc-dev`, see the `cc-jobs` skill). From the
checkout on the desktop:

```sh
cc-dev up --flake . --cpu 4 --mem 8Gi --disk 12Gi   # once; builds the image from flake.nix
cc-dev exec -s -- cargo fmt --all --check
cc-dev exec -s -- cargo clippy --workspace --all-targets -- -D warnings
cc-dev exec -s -- cargo test --workspace </dev/null
cc-dev exec -s -- cargo test -p virtual-drummer --features assert_process_allocs --test clap_host
cc-dev stop                                           # frees the pod, keeps the cache volume
```

`</dev/null` is needed whenever `cc-dev exec` runs inside a script or heredoc.

Install (build on the devbox, drop the nix library path, validate):

```sh
scripts/bundle.sh        # -> ~/.clap/virtual-drummer.clap
```

The nix-built `.clap` carries a RUNPATH into the nix store (glibc 2.44), which would pull a
second libc into Bitwig. `patchelf --remove-rpath` makes it resolve libc, libm and libgcc_s from
the system, as `walking-bass.clap` does. Building for other machines is deferred.

The headless host test (`crates/plugin/tests/clap_host.rs`) drives the plugin over the real
C ABI with a simulated transport (stopped, count-in with the pre-roll flag, playing at bar
beat 1.5, host tempo change, Energy automation, a pad cue, stop) and asserts the 17 parameters,
the first beat, a fill takeover, silence while stopped, sorted in-block output, and the log
contents. Planner behaviour is tested in `crates/drummer/tests/planner.rs`. The
ignored variant tests the built bundle:
`VD_CLAP_PATH=target/bundled/virtual-drummer.clap cargo test -p virtual-drummer --test clap_host -- --ignored`.

## Try it in Bitwig (round 2 checklist)

1. `scripts/bundle.sh`, then restart Bitwig or rescan so "Virtual Drummer" appears as a note
   effect.
2. Create an instrument track with a GM drum instrument. Put **Virtual Drummer before the
   instrument**. Set the track's input to your keyboard, all channels. Input notes are not
   forwarded.
3. Press play and play: walking bass with the left hand, comping with the right. Expect a swing
   groove (ride and pedal hat) at the project tempo. The tracker still behaves as in round 1:
   settle at another tempo and it is with you within a few bars; rush and come back and it
   leans; stop playing and it goes quiet after about 6 beats; play nonsense and it goes quiet,
   then comes back in on a downbeat when you are steady.
4. **Style**: Swing, Bossa, Straight 8ths. Switch while it plays: the new style starts at the
   next bar line. Check that each one sounds like what its name says.
5. **Energy sweep**: automate or drag Energy from 0 to 1 over about 16 bars. Expect a quiet
   ride and pedal hat at the bottom, more hits and a fuller kit at each of three steps (0.25,
   0.5, 0.75), and loud, busy playing at the top. Jumping 0.1 to 0.9 should wait for the next
   phrase boundary and be led in by a fill. Going down lands at the next bar.
6. **Pads** (channel 10, velocity does not matter), with the default notes. Try each one
   while playing a steady groove:
   - **Fill**, note 40: a fill in the last bar of the phrase (set Cue quantize to Bar to fill
     the rest of the bar you are in).
   - **Break**, note 41: at the phrase boundary the drums drop out for 4 bars, with a fill into
     it and a soft return.
   - **Variant**, note 42: the groove switches A/B at the next phrase boundary, led in by a fill.
   - **Solo**, note 43: 4 bars of tom and snare fills, then back with a crash.
   - **Ending**, note 37: an ending figure, a last hit, then silence until play restarts or One.
   - **One**, note 36: tap on beat 1 to move the drummer's bar 1 to where you are.
   - Press a pending cue again: it cancels. Press a cue less than 2 beats before the boundary
     (Cue lead): it still lands, without its fill.
7. **Phrase bars** (2, 4, 8, default 4): changes how long a phrase is. Break bars and Solo bars
   (1 to 16) set those lengths. The pad notes are parameters too ("Pad: Fill" and so on).
8. **Follow** (0 to 100 %, default 50 %): 0 holds its tempo and only nudges, 100 % follows
   closely. **Swing** adds 0 to +0.15 to the style's own swing. **Split key** (default 60) is the
   bass/piano boundary. **Enabled** off silences it.
9. The log: `~/.local/state/virtual-drummer/session-<UTC time>.jsonl` (see below). Keep the logs
   of takes where it misbehaved. `drumrender` replays a log bit-exactly, and the log can be
   added to `corpus/` as a test.
10. What to judge by ear:
    - Do the three styles feel right, and does each Energy step change the playing in a way
      that is musical, not only louder?
    - Do the cues land where you expected (on your bar lines, with the drummer's count), also
      after a tempo change?
    - Are the pad defaults comfortable? Is 4 bars right for Break and Solo?
    - Does the soft return after a break feel like a drummer coming back in?

## Input log format

JSON lines, `sample` counted from plugin activation (one counter across stops), channels
zero-based. Types: `session` (sample_rate), `note_on`/`note_off` (channel, key, velocity,
role; channel-10 note-ons are the pad cues), `cc` (channel, cc, value 0..1), `transport` (playing, preroll, tempo, pos_beats,
bar_start_beats, bar, sig; logged on change and every 0.25 s while playing), `params` (energy,
split_key, enabled, follow, swing, style, phrase_bars, cue_quantize, cue_lead, break_bars, solo_bars, pads), `out_note_on`/`out_note_off` (what the plugin emitted), `beat` (one per
tracker beat: index, bar_pos, state, audible, period_s, player_period_s, phase_err_s, conf),
`state` (tracker transitions: from, state), `reset`, `dropped`.
The audio thread only pushes into an `rtrb` ring; a background thread writes the file.

## drumrender

```sh
cc-dev exec -s -- cargo run -q -p drumrender -- take.jsonl -o /tmp/drums.mid          # a plugin log
cc-dev exec -s -- cargo run -q -p drumrender -- song.mid --tempo 100 --count-in-bars 1 -o /tmp/drums.mid
```

For a log it replays the recorded transport (splitting blocks at each snapshot, as the host
does); for a MIDI file it simulates a constant-tempo transport with an optional count-in
(first tempo of the file, or `--tempo`). `--block`, `--sr`, `--split`, `--energy` are
options. It prints input counts by role, the latched tempo, the planner's bars and cue events.
`--bars N` renders with no player at all. The planner flags (`--style`, `--energy`, `--cue`, ...)
are in [docs/planner.md](docs/planner.md); `eval/planner_tour.sh` and `eval/plot_planner.py` make
the per-style renders and piano rolls.

## Tracker evaluation

```sh
cc-dev exec -s -- eval/run.sh --split all </dev/null    # ~25 s plus plots; writes eval/out/
```

It simulates players across eight scenarios, several seeds, jitter levels and Follow settings.
It runs the tracker and two baselines (a free clock and a naive follower), replays S's
session log from the right and from wrong priors, and runs the steadiest ASAP piano
performances. It writes `eval/out/report.md`, `results.json` and `plots/`. The tune seeds
(0–9) and the held-out seeds (100–109) are reported separately. Metrics and targets are in
[docs/eval.md](docs/eval.md).


## Licence

MIT OR Apache-2.0, at your option. See `LICENSE-MIT` and `LICENSE-APACHE`.
