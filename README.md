# virtual-drummer

A virtual live drummer for Bitwig: a CLAP note-effect plugin that listens to a keyboard
(piano, left-hand bass, pads on channel 10) and plays General MIDI drums on its own clock.

**Round 0 (this state) proves plumbing only.** On transport start it takes the host tempo and
bar position once, then runs its own free clock and plays a kick (GM 36, channel 10) on every
beat plus one deliberately off-grid closed hat (GM 42, 2.37 beats into each bar), and stops
when the transport stops. It logs everything it hears to a file. No drum patterns, tempo
tracking or styles yet.

## Layout

| crate | what |
|---|---|
| `crates/drummer` | pure library (no deps): `Engine` (clock plus sorted event queue in sample time), `Drummer` (transport latch), `classify` (cue/bass/piano) |
| `crates/drumrender` | CLI: replay a MIDI file or a plugin input log through the same `Drummer`, write drum MIDI, print a summary |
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

1. `scripts/bundle.sh`, restart Bitwig or rescan so "Virtual Drummer" appears (note effect).
2. New instrument track with a GM drum instrument. Put **Virtual Drummer before the
   instrument**. Set the track's input to your keyboard, all channels. Input notes are not
   forwarded, so the drum instrument only hears the plugin.
3. Press play (with or without count-in). Expect: after any count-in, a kick on every beat at
   the project tempo, and an off-beat closed hat once per bar (about 2.4 beats in). Stop:
   everything stops. Kicks keep their own spacing if you change the project tempo while
   playing (the grid is not followed).
4. Play keys and pads (pads on channel 10). Nothing sounds yet; they are only logged.
5. **Energy**: right-click the Energy knob and map it to a modulator or automation lane.
   Higher energy means louder hits. **Split key**: notes below it count as bass, others as piano
   (default 60). **Enabled** off silences it.
6. The log: `~/.local/state/virtual-drummer/session-<UTC time>.jsonl` (or under
   `$XDG_STATE_HOME`). One file per plugin activation, created on the first event (an idle
   plugin writes nothing). Check that pad notes show `"channel":9`, `"role":"cue"`, that
   `transport` lines show `"preroll":true` during the count-in, and what `pos_beats` does there.
7. Things I could not check: does the plugin get `process()` calls with the transport stopped
   (it declares no audio ports); does Bitwig pass the pre-roll flag or negative positions in a
   count-in; does the note output reach the instrument; do channel numbers and CC64 arrive.

## Input log format

JSON lines, `sample` counted from plugin activation (one counter across stops), channels
zero-based. Types: `session` (sample_rate), `note_on`/`note_off` (channel, key, velocity,
role), `cc` (channel, cc, value 0..1), `transport` (playing, preroll, tempo, pos_beats,
bar_start_beats, bar, sig; logged on change and every 0.25 s while playing), `params` (energy,
split_key, enabled), `out_note_on`/`out_note_off` (what the plugin emitted), `dropped`.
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
