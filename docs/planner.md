# The planner

Round 2 replaced the kick-and-hat placeholder with a bar-synchronous planner over a pattern
library (`crates/drummer/src/planner.rs`, `patterns.rs`). It sits behind the tracker: the tracker
says where the beats are, the planner decides what to play on them.

## Clock

The planner lives in the drummer's own beat space, 4/4 only. The engine calls it once per beat
of the tracker's clock (audible or not) and for every pad press, in sample order together with
the onsets, so block size cannot change the result.

- **Bar line.** The bar position the tracker reports (0..3) gives the bar. At a bar line the
  planner commits one bar (`BarPlan`): the groove layer, the variant, any fill, and the style's
  swing. Each beat of that bar is then rendered with that beat's own period, so a bar stretches
  with the tempo the drummer is following. Tempo drift therefore never moves a cue: a cue lands
  on a bar line of the drummer's own count, not at a wall-clock time.
- **Phrase.** `Phrase bars` (2, 4 or 8, default 4) bars make a phrase. The bar count restarts at
  each re-entry after Lost: the first bar the drummer plays is bar 1 of a phrase, and a Fill
  pressed before the re-entry is ignored.
- **Committed bars.** A committed bar is never rewritten. The one exception is a takeover: a Fill
  (or a set-up fill for Break, Variant, Solo, Ending) pressed during the bar in which it should
  play, with at least two beats left, replaces the second half of that bar. `One` also re-anchors
  the count (below).
- **Feel.** Seeded and deterministic: the same seed and the same input give the
  same notes. Per hit, `Opt` and `Ghost` hits are kept with a probability that rises with
  energy, timing is late by 0..2x the style's jitter (2 to 4 ms) and velocity varies by 5 to 7 %.
  `--no-feel` in `drumrender` switches the variation off (core hits only).

## Styles

| style | swing ratio | character |
|---|---|---|
| Swing | 0.62 | ride and pedal hat timekeeping, ghost notes and comping that thicken with the layer |
| Bossa | 0.50 | side stick clave over hats, building to ride and a bossa kick |
| Straight 8ths | 0.50 | hat eighths, then open hat, backbeat and kick patterns, a crash on the phrase start at the top |

Each style has four orchestration layers (0 sparse, 3 full kit; the exact hits are in
`patterns.rs`). Every layer has two variants (A/B). Every style also has three one-bar fills, one half-bar fill, a pickup
(the last beat before a return) and an ending figure. The `Swing` control is an adjust added to
the style's own ratio (0 = the style's default, up to +0.15).

GM notes: 36 kick, 37 side stick, 38 snare, 42 closed hat, 44 pedal hat, 46 open hat, 51 ride,
53 bell, 49 crash, 41/45/48 toms.

## Energy

Energy (0..1) does two things.

- **Velocity**, continuously: the hit velocity scales with a smoothed energy
  (`0.55 + 0.5 x energy`, smoothed by 0.3 per beat), and ghosts and optional hits fade in with it.
- **Layer**, sampled at bar lines: 0..3 for energy bands of 0.25, with a 0.04 hysteresis around
  each boundary, so a value wobbling on a boundary does not flip the layer. A change of one layer
  lands at the next bar line. A jump of two or more layers is held until the phrase boundary and
  led in by a fill in the last bar of the phrase. A decrease always lands at the next bar and
  never needs a fill. Below energy 0.35 a fill is the half-bar fill.

## Cues

Pads are channel-10 note-ons; velocity is ignored. Pressing a pending cue again cancels it.
Cues wait in a fixed-size FIFO (no allocation).

| cue | default pad | what happens |
|---|---|---|
| Fill | 40 | a fill in the last bar of the phrase; with `Cue quantize = Bar`, the rest of the bar it was pressed in (takeover) |
| Break | 41 | at the next phrase boundary, drop out for `Break bars` (default 4) bars. A set-up fill leads in, the last silent bar plays the pickup, and the return is soft (quieter, one layer lower, for the first phrase) |
| Variant | 42 | toggle A/B at the phrase boundary, led in by a fill |
| Solo | 43 | at the phrase boundary, `Solo bars` (default 4) of a tom and snare fill pattern at the top layer, then back to the groove with a crash |
| Ending | 37 | the ending figure in the last bar of the phrase, a final hit on the next downbeat, then silence until the transport restarts or One |
| One | 36 | "this is beat one": snaps bar 1 (and phrase 1) to the nearest beat of the drummer's clock, executed immediately. A press in the first half of a beat makes that beat one (the rest of the bar is planned again); later, the next beat becomes one. It also lifts an Ending. |

**Cue lead** (0 to 4 beats, default 2): a cue that needs a set-up fill (Break, Variant, Solo,
Ending) and arrives with fewer than that many beats left before the boundary skips the fill. The
cue still lands, without the fill. Fill takeovers always need two beats.

**Lost.** When the tracker goes Lost the drummer drops every pending cue except Ending. While
silent only Ending (queued for the re-entry) and One are accepted; other pads are ignored.

The pad notes are parameters ("Pad: Fill" and so on, 0..127). The defaults come from the notes
the player's own session log used on channel 10: 40 most (14 presses), then 41, 42, 43, and 36
twice. So Fill, Break, Variant and Solo take 40 to 43 in that order of use. Ending and One are
used rarely and cost a bad moment if hit by accident, so they sit on 37 and 36, away from the
busy pair. Change them to fit a controller.

## Offline use

`drumrender --bars N` free-runs the drummer for N bars with no player. Options: `--style`,
`--energy` (constant, or `bar:value,bar:value` breakpoints), `--phrase-bars`, `--cue-quantize`,
`--cue-lead`, `--break-bars`, `--solo-bars`, `--swing`, `--seed`, `--no-feel`, `--cue NAME@TIME`
(bars, or `12s` for seconds), `--json plan.json` (notes, bar lines, cue events, takeovers, beats
and the energy curve). `eval/planner_tour.sh` renders every style at energy 0.2, 0.5 and 0.9 and a
tour with an energy ramp and every cue; `eval/plot_planner.py` draws piano rolls from the JSON
files, with bar lines, phrase boundaries, bar kinds, cue presses and landings.

## Open choices

Where the design could go either way, the simpler one was picked.

1. **Swing control.** The `Swing` parameter is an adjust (0 .. +0.15) added to each style's own
   ratio, not an absolute ratio. Otherwise switching style would need a second control.
2. **Arrival.** A re-entry, a return from a solo and a resume after an ending start with a crash
   and kick accent on the downbeat. There is no pickup before a re-entry, because the drummer
   cannot know in advance when it will lock.
3. **One's offset.** `One` is a planner-side offset on the tracker's bar position; the tracker
   itself is not told, so its own bar count (used for re-entry) is unchanged.
4. **Cue order.** One boundary cue is executed per phrase boundary, in the order pressed; the
   others wait for later phrases. Fill is independent and may land in the same phrase.
5. **Fill fallbacks.** A Fill with `Cue quantize = Phrase` pressed in the last bar of the phrase
   is a takeover if two beats remain, otherwise it is queued and lands at the end of the next
   phrase. With `Cue quantize = Bar` and fewer than two beats left the fill lands in the next bar.
6. **Plan events are not logged.** The plugin's session log records pads and the notes the plugin
   emitted, not the planner's own events; offline replays regenerate them bit-exactly from the
   log. The log's `params` line carries the new controls so replays reproduce them.
7. **The seed is not a parameter.** It is fixed in the plugin (so a take can be replayed) and
   settable in `drumrender --seed`.
8. **Silent pads.** While the drummer is silent (Lost, or after an Ending) every pad except
   Ending and One is ignored, not queued.

## Deferred: musically timed tempo change

Today the tempo follows the player. Idea: a "tempo target" parameter the drummer adopts at a
phrase boundary (a ritardando or a push into the next section, led in by a fill), after which the
tracker follows the player again. Not done: it needs a way for the tracker to take a prior at a
bar line without leaving Locked, and a decision about what the player is expected to do meanwhile.
