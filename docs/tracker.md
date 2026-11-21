# The beat tracker (`drummer::tracker`)

The spec, in S's words: "play steady and try to hold it, bend to the human player to some
degree, and if the human player sticks at a lower tempo, adapt, or if they keep varying, just
give up/stop playing until you can detect a tempo again (or the piano realizes they're totally
off)." Only the plugin adapts; the DAW grid does not follow. The drummer starts from the host
tempo and bar phase latched at play.

## Shape: perception and action are separate

A drummer that follows is two things that pull in different directions: a good estimate of
where the player's beat is, and a clock that does not jump around. One filter cannot be both.
So the tracker has two layers.

**Perception** is a two-state Kalman filter over (time of a reference beat, beat period) that
tracks the *player*. Each bass or piano onset is matched to the nearest predicted beat. Only
onsets close to a beat update it: bass within 0.22 beat, piano within 0.12 beat. Off-beat
comping, swung eighths and bossa syncopation therefore cannot drag the phase. Bass has the
smaller measurement noise (22 ms against 35 ms) and twice the evidence weight, because the left
hand carries the time in all three styles. Chords of one role within 35 ms count as one event.
Large innovations are down-weighted (Huber-like), so a single wild note pulls less.

**Action** is the drummer's own clock: a period `P_d` and the next beat time. Each next beat is
planned as

    base   = last + P_d + bend · (Q − P_d)        # a temporary bend toward the player's tempo Q
    next   = base + α · (player_prediction − base) # close part of the phase gap

and it is re-planned on every onset until it is less than 80 ms away, after which it is
committed. `P_d` itself moves toward `Q` by `beta_slow` each beat. It moves by `beta_fast` more
only after the smoothed tempo difference has stayed beyond 2.5% for `persist_beats`. One rushed
bar bends the drummer but does not change its tempo, while a tempo the player sticks at is
adopted within a few bars. That is "hold it, bend, adapt".

**Follow** (plugin parameter, 0–1) sets every action gain at once:

| gain | Follow 0 | Follow 1 |
|---|---|---|
| α (phase correction per beat) | 0.2 | 0.8 |
| bend | 0.1 | 0.8 |
| beta_slow | 0 | 0.08 |
| beta_fast | 0.12 | 0.4 |
| persist_beats | 9 | 3 |

Perception does not depend on Follow.

## When to play: the state machine

Each beat of the clock is evaluated (`evaluate`).

- *Support*: matched-onset evidence over the last 8 beats.
- *Erratic score*: the worst of four signals. These are the normalised innovation (the
  onsets are not where the filter expects them), the beat-to-beat instability of the perceived
  tempo, the share of bass notes landing on no beat or subdivision, and the share of bass notes
  half a beat off the clock (a sign that the clock is on the off-beat).
- *Confidence* = support × (1 − erratic).

| state | audible | leaves when |
|---|---|---|
| Locked | yes | confidence < 0.35 → Searching |
| Searching (holds its tempo, follows at half α, no bend) | yes | confidence ≥ 0.6 → Locked. 4 strongly erratic beats → Lost. *Doubt* ≥ 8 → Lost |
| Lost (silent; the clock follows perception) | no | agreed induction → Reacquiring |
| Reacquiring (silent) | no | at the next downbeat → Locked, taking the induced tempo and phase |

From any audible state, 6 beats without any onset → Lost (the player stopped).

*Doubt* goes up by 1 per Searching beat and down by 0.25 per confident Locked beat. Playing
that flickers in and out of Searching therefore still adds up to giving up.

**Induction** (`induce`) finds a tempo from scratch. It runs while Searching or Lost, at most
every 120 ms.

- *Search*: a grid of periods (2% steps, 40–240 bpm) times phases anchored on recent onsets.
  The window is a fixed time span (8 reference beats, clamped to 2.5–5 s) and is the same for
  every candidate.
- *Scoring rewards* matched onsets near hypothesis beats. Bass counts with a duration accent
  (the gap to the next bass note, relative to the period). Piano on-beats count half.
- *Scoring costs*: off-beat notes, empty beats, beats without bass, and an octave prior
  (3 × |log2(P / host period)|).
- *Refit*: the best candidate is refined by least squares.
- *Acceptance*: at least 6 matched beats, rms ≤ min(30 ms, 6% of the beat), and at least 2
  bass beats of weight. Then 3 agreeing inductions (period within 3%, phase within 40 ms),
  spanning at least 2 beats. One stray disagreeing induction is forgiven.

The drummer then re-enters on the next downbeat. The downbeat comes from the bass accent where
there is one; otherwise it keeps the old bar count.

All buffers are fixed arrays (a 64-onset ring, a 16-beat hit history). Processing is purely
event-ordered (onsets and the clock's own beats, in sample order), so results do not depend on
the host block size. The evaluation checks this at blocks 1, 64, 256 and 1000. There are no
random numbers.

## Results (round 1, from `eval/run.sh --split all`)

Simulator, σ 15 ms, Follow 0.5, correct prior. Each cell is the median [min–max] over 10 seeds,
tune seeds first and held-out seeds second.

- Steady async median: 9.6 [7.1–14.8] ms tune, 8.5 [6.5–10.9] ms held-out. p90: 22.9 ms tune,
  22.2 ms held-out.
- Settle: 100% tune and 90% held-out adapt within 4 bars (median 2.1 / 2.0 bars).
- Erratic: 9/10 seeds give up and stay silent, both splits. Re-entry is within 4 bars for 90%
  tune and 80% held-out seeds (median 2.6 / 2.4 bars).
- False drop-outs over 50 steady-like runs: 1 tune, 1 held-out.
- Flips: 1 tune run and 4 held-out runs. The held-out ones are mainly stop_restart and rubato
  cases that re-entered on the wrong beat or octave.

Baselines: the free clock is perfect only while the player never changes tempo. The naive
follower's steady p90 is 96 / 132 ms with octave errors everywhere. See `docs/eval.md` and
`eval/out/report.md` for everything.

## What was tried and did not work

Two choices were made by reasoning, not by trying the alternative this round. One is the
two-layer split: a single clock filter has one gain, so it either jitters with the player or
adopts a new tempo slowly. The other is the narrow match windows around beats, because every
style here puts many notes on the eighths. The window width was tried: narrowing the bass
window from 0.22 to 0.18 or 0.15 beat removed the last tune-split flip but caused 5–10 false
drop-outs, so it stays at 0.22.

The rest were tried and changed after the evaluation showed them failing:

- **Playing on through silence.** The first version held its tempo forever when the player
  stopped (the round-0 behaviour). The silence rule fixed stop_restart.
- **Giving up on low confidence alone.** In the erratic scenario, scattered notes kept
  confidence just high enough that the tracker flickered between Locked and Searching and never
  went Lost. The doubt counter (and lowering the Searching limit from 16 to 8) fixed 9 of 10
  seeds.
- **Re-entering when perception looked good again.** While Lost, perception locks onto whatever
  is regular, often the off-beat or double time, and re-entering from it gave phase flips.
  Re-entry is now only through induction.
- **Induction as one best guess.** Erratic playing always has *some* best tempo, and a single
  induction re-entered on noise. Requiring agreement across several inductions over time fixed
  that.
- **Induction windows of N beats.** A window of 8 candidate beats gives slow candidates more
  data and fast ones less, which biased the choice by octave. A fixed time window, bass-led
  scoring, a cost for bass-less beats, a tempo-aware match tolerance (fast tempos need at least
  45 ms) and an octave prior toward the host tempo stopped half-time and double-time
  inductions on the simulator.
- **Counting swung bass eighths as misses.** These pushed swing into Searching. The 1/3
  subdivision now counts as a subdivision.
- **A half-beat suspicion threshold of 0.7.** A straight-8ths player with the clock on the
  off-beat produces about 80% half-beat bass notes, which only halved confidence. At 0.55 the
  flipped clock is pushed into Searching. That fixed a 44-second anti-phase lock after a rubato
  intro.

## Known failures (open)

- **Swing double-time feel when the player rushes** (tune halftime seed 3). The drummer slides
  by about 0.38 beat onto the swung eighth and stays Locked for about 10 s before coming back.
  The swung eighth at −1/3 beat sits just outside the bass window; once the player pushes 30–40
  ms, it falls inside and pulls the phase further.
- **Erratic playing that stays close to the old tempo** (tune erratic seed 7, bossa). The
  tracker never gives up and plays through about 32 beats of the erratic part.
- **Held-out stop_restart seed with a phase error of about 1 s on re-entry** (151 wrong beats)
  and held-out rubato cases with re-entry errors. These are induction picking the wrong
  octave or phase on a restart, and they are the main held-out regression against tune.
- **One false drop-out per split** (a rush or settle where a tempo jump looks erratic for a few
  beats).
- **Classical piano (ASAP).** Coverage is about 1.0 and the right fraction 0.76, but the tracker
  often plays at double the annotated beat (octave fraction 0.58). With continuous sixteenths in
  the left hand, the eighth is as good a pulse as the quarter. This is out of domain for a
  groove drummer, and there is no target for it.
