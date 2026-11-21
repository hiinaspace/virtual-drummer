# virtual-drummer

A virtual live drummer for Bitwig: a CLAP note-effect plugin that listens to a keyboard
(piano, left-hand bass, pads on channel 10) and plays General MIDI drums on its own clock.

**Round 1 (this state): it follows you.** On transport start it takes the host tempo and bar
position, then runs its own clock and bends it toward what you play (`drummer::tracker`, see
[docs/tracker.md](docs/tracker.md)). Bass below the split key carries the time, piano above it
helps, and pads on channel 10 are ignored for now. It plays a kick on every beat and a closed
hat on the off-beat. When you stop, or play so erratically that there is no tempo, it goes
silent. It comes back in on a downbeat once it hears a steady tempo again. The DAW grid
never changes. There are no drum patterns, styles, energy mapping or cue handling yet.

## Layout

| crate | what |
|---|---|
| `crates/drummer` | pure library (no deps): `tracker` (beat tracker), `Engine` (tracker clock plus sorted event queue in sample time), `Drummer` (transport latch), `classify` (cue/bass/piano) |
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
beat 1.5, host tempo change, Energy automation, stop) and asserts the exact sample of every
kick and ghost, silence while stopped, sorted in-block output, and the log contents. The
ignored variant tests the built bundle:
`VD_CLAP_PATH=target/bundled/virtual-drummer.clap cargo test -p virtual-drummer --test clap_host -- --ignored`.

## Try it in Bitwig (checklist for S)

1. `scripts/bundle.sh`, then restart Bitwig or rescan so "Virtual Drummer" appears as a note
   effect.
2. Create an instrument track with a GM drum instrument. Put **Virtual Drummer before the
   instrument**. Set the track's input to your keyboard, all channels. Input notes are not
   forwarded.
3. Press play and start playing: walking bass with the left hand, comping with the right. On
   play, expect a kick on every beat and a hat on the off-beat at the project tempo. Then:
   - **Settle at a slower or faster tempo**: the drummer should be with you within a few
     bars.
   - **Rush for a bar and come back**: it should lean a little, not jump.
   - **Stop playing**: it goes quiet after about 6 beats.
   - **Play nonsense for a few bars**: it should go quiet. Then play steadily, at any tempo:
     it should come back in on a downbeat within a few bars.
4. **Follow** (0–100%, default 50%): 0 holds its tempo and only nudges, 100% follows closely.
   Try 25% and 75% on the same playing.
5. **Swing** (0.50–0.75, default 0.60): where the hat sits between beats. 0.5 is straight,
   0.67 is triplet swing.
6. **Energy** sets hit loudness. **Split key** (default 60) is the bass/piano boundary.
   **Enabled** off silences it.
7. The log: `~/.local/state/virtual-drummer/session-<UTC time>.jsonl`. It now also has a `beat`
   line per drummer beat (period, the player period it hears, phase error, confidence, state,
   audible) and a `state` line per transition (`locked`, `searching`, `lost`, `reacquiring`).
   Keep the logs of takes where it misbehaved. `drumrender` replays a log bit-exactly, and the
   log can be added to `corpus/` as a test.
8. What to judge by ear:
   - Does 50% feel like "holds it but listens"?
   - Is going quiet after 6 beats of silence what you want, or should it keep playing alone?
   - Does it give up too easily when you play loosely, or not easily enough?
   - Does the re-entry land on your bar 1?

## Input log format

JSON lines, `sample` counted from plugin activation (one counter across stops), channels
zero-based. Types: `session` (sample_rate), `note_on`/`note_off` (channel, key, velocity,
role), `cc` (channel, cc, value 0..1), `transport` (playing, preroll, tempo, pos_beats,
bar_start_beats, bar, sig; logged on change and every 0.25 s while playing), `params` (energy,
split_key, enabled, follow, swing), `out_note_on`/`out_note_off` (what the plugin emitted), `beat` (one per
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
options. It prints input counts by role, the latched tempo, kick spacing and where the first
hat falls.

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

