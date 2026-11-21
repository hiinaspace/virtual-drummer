#!/usr/bin/env bash
# Render the planner offline: per style, one free-running MIDI at energy 0.2 / 0.5 / 0.9 and a
# "tour" with an energy ramp and every cue. Writes MIDI + plan JSON into eval/out/planner/.
# Run on the devbox (cc-dev exec -s -- eval/planner_tour.sh); plots: eval/plot_planner.py.
# The directory is regenerable, so it is tagged as a cache.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=${1:-eval/out/planner}
mkdir -p "$OUT"
printf 'Signature: 8a477f597d28d172789f06886806bc55\n' > "$OUT/CACHEDIR.TAG"
cargo build --release -q -p drumrender
BIN=target/release/drumrender
declare -A TEMPO=([swing]=132 [bossa]=118 [straight]=120)
for style in swing bossa straight; do
  t=${TEMPO[$style]}
  for e in 0.2 0.5 0.9; do
    $BIN --bars 16 --style "$style" --tempo "$t" --energy "$e" -o "$OUT/${style}_e${e}.mid" \
      --json "$OUT/${style}_e${e}.json" >/dev/null
  done
  # Tour: 44 bars of 4-bar phrases. Cues are pressed mid-bar, a bar or more before they land.
  $BIN --bars 44 --style "$style" --tempo "$t" \
    --energy 0:0.15,10:0.5,16:0.95,26:0.95,30:0.3 \
    --cue fill@2.3 --cue variant@5.3 --cue break@9.5 --cue solo@17.5 --cue fill@26.2 \
    --cue ending@29.4 --cue one@38.0 \
    -o "$OUT/${style}_tour.mid" --json "$OUT/${style}_tour.json" >/dev/null
done
ls "$OUT"
