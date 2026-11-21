"""Procedural player simulator for the tracker evaluation.

One keyboard: walking (or style) bass below the split key, comping chords above it. The
player's intended beats follow a tempo plan per scenario; onsets get Gaussian jitter of
sigma (bass) and 1.3 sigma (piano) plus a slow shared wander, skipped notes, anticipations
and sparse passages.

Each case writes two files: `<id>.in.json` (what the drummer may see: sample rate, the host
prior, start and end, onsets) and `<id>.truth.json` (intended beats with tags, events and
windows, used only by score.py). drumeval never reads the truth file.

The random structure of a case depends only on (scenario, seed); the jitter sweep scales the
same unit normals, so cases at different sigma differ only in timing noise.
"""

from __future__ import annotations

import json
import math
import sys
from dataclasses import dataclass, field
from pathlib import Path

import numpy as np

SR = 48_000
SPLIT = 60
BAR = 4
STYLES = ["swing", "bossa", "straight"]
SCENARIOS = [
    "steady",
    "drift",
    "settle",
    "rush",
    "erratic",
    "stop_restart",
    "halftime",
    "rubato",
]
TEMPO_RANGE = {"swing": (100, 180), "bossa": (110, 150), "straight": (80, 140)}


@dataclass
class Beat:
    t: float  # intended time, seconds from the case start (sample 0)
    bar_pos: int
    period: float  # local intended period
    expect: str  # play | either | silent
    score: bool  # counts for asynchrony / IBI
    style: str
    feel: str = "normal"  # normal | half | double | rubato | erratic


@dataclass
class Case:
    id: str
    scenario: str
    seed: int
    sigma: float
    style: str
    tempo: float
    beats: list[Beat] = field(default_factory=list)
    onsets: list[tuple[float, str, int, float]] = field(default_factory=list)
    events: list[dict] = field(default_factory=list)
    end_t: float = 0.0


class Player:
    """Turns intended beats into onsets. Unit normals are drawn in a fixed order so that the
    structure is independent of sigma."""

    def __init__(self, rng: np.random.Generator, sigma: float):
        self.rng = rng
        self.sigma = sigma / 1000.0
        self.wander = 0.0
        self.root = 36 + int(rng.integers(0, 12))
        self.pushed = False

    def _noise(self, role: str) -> float:
        # AR(1) wander shared by both hands (sd ~ sigma/2), plus per-note jitter.
        self.wander = 0.9 * self.wander + math.sqrt(1 - 0.81) * 0.5 * self.rng.standard_normal()
        z = self.rng.standard_normal()
        k = 1.0 if role == "b" else 1.3
        return self.sigma * (self.wander + k * z)

    def bass(self, out, t: float, vel: float = 0.7):
        n = self._noise("b")
        key = self.root + int(self.rng.integers(0, 12))
        out.append((t + n, "b", min(key, SPLIT - 1), vel + 0.1 * self.rng.random()))

    def chord(self, out, t: float, vel: float = 0.55):
        n = self._noise("p")
        base = 60 + int(self.rng.integers(0, 10))
        for j, iv in enumerate((0, 4, 7, 10)[: 3 + int(self.rng.integers(0, 2))]):
            spread = 0.004 * self.rng.random() * j
            out.append((t + n + spread, "p", base + iv, vel + 0.1 * self.rng.random()))


def eighth(style: str) -> float:
    return 2 / 3 if style == "swing" else 0.5


def play_bar(p: Player, out, beats: list[Beat], style: str, feel: str, sparse: bool, bar_no: int):
    """Onsets for one bar. `beats` are its 4 intended beats (the next bar's first beat is
    appended for anticipations when present)."""
    rng = p.rng
    P = beats[0].period
    t = [b.t for b in beats]

    def at(pos: float) -> float:
        i = int(math.floor(pos))
        f = pos - i
        if i + 1 < len(t):
            return t[i] + f * (t[i + 1] - t[i])
        return t[i] + f * P

    # Draw every random decision even when unused, so structure does not depend on style.
    skip = rng.random(5) < 0.07
    antic = rng.random() < 0.08
    comp_var = rng.random(4)
    if feel == "rubato":
        # Sustained chords and an occasional bass note, nothing on a grid.
        for i in range(4):
            if comp_var[i] < 0.6:
                p.chord(out, t[i] + 0.25 * P * rng.standard_normal(), 0.45)
            if comp_var[i] < 0.25:
                p.bass(out, t[i] + 0.2 * P * rng.standard_normal(), 0.5)
        return
    if feel == "erratic":
        n = int(rng.integers(3, 9))
        for _ in range(n):
            x = at(4 * rng.random())
            if rng.random() < 0.5:
                p.bass(out, x)
            else:
                p.chord(out, x)
        return
    if sparse:
        p.chord(out, t[0], 0.4)
        return
    e = eighth(style)
    # Bass.
    if feel == "half":
        bass_pos = [0.0, 2.0]
    elif feel == "double":
        bass_pos = [i + f for i in range(4) for f in (0.0, e)]
    elif style == "swing":
        bass_pos = [0.0, 1.0, 2.0, 3.0]
    elif style == "bossa":
        bass_pos = [0.0, 1.5, 2.0, 3.5]
    else:
        bass_pos = [0.0, 1.0, 2.0, 2.5, 3.0]
    pushed = p.pushed
    p.pushed = False
    for j, pos in enumerate(bass_pos):
        if pos == 0.0 and pushed:
            continue  # this downbeat was anticipated at the end of the previous bar
        if skip[j % 5] and pos != 0.0:
            continue
        p.bass(out, at(pos))
    if antic and len(t) > 4 and feel == "normal":
        # Anticipation: the next downbeat's bass note lands an eighth early instead.
        p.bass(out, t[4] - (1 - e) * P, 0.75)
        p.pushed = True
    # Piano comping.
    if feel == "half":
        comp = [0.0]
    elif feel == "double":
        comp = [0.0, 1.0 + e, 2.0, 3.0 + e]
    elif style == "swing":
        comp = [0.0, 1.0 + e]  # Charleston
        if comp_var[0] < 0.3:
            comp.append(3.0 + e)
    elif style == "bossa":
        comp = [0.0, 1.5, 3.0] if bar_no % 2 == 0 else [1.0, 2.5]  # 3-2
    else:
        comp = [i * 0.5 for i in range(8)]
    for pos in comp:
        p.chord(out, at(pos), 0.6 if pos == int(pos) else 0.5)


def tempo_plan(scenario: str, rng: np.random.Generator, T0: float, styles: list[str]):
    """List of segments: (bars, tempo_from, tempo_to, feel, style, expect, score)."""
    s0, s1 = styles
    sign = 1 if rng.random() < 0.5 else -1
    if scenario == "steady":
        return [(32, T0, T0, "normal", s0, "play", True)], {"sparse": (16, 18)}
    if scenario == "drift":
        T1 = T0 * (1 + sign * 0.05)
        return [
            (8, T0, T0, "normal", s0, "play", True),
            (16, T0, T1, "normal", s0, "play", True),
            (8, T1, T1, "normal", s0, "play", True),
        ], {}
    if scenario == "settle":
        T1 = T0 * (1 + sign * rng.uniform(0.08, 0.15))
        return [
            (8, T0, T0, "normal", s0, "play", True),
            (2, T0, T1, "normal", s0, "play", False),
            (6, T1, T1, "normal", s0, "play", False),
            (16, T1, T1, "normal", s0, "play", True),
        ], {"change_bar": 10, "T1": T1}
    if scenario == "rush":
        # The player rushes for 1-2 bars, then drifts back onto the band's grid over as many
        # bars (a player hears the drummer and returns to it), then plays at T0 on the grid.
        nb = 1 + int(rng.integers(0, 2))
        T1 = T0 * rng.uniform(1.03, 1.06)
        T2 = 1.0 / (2.0 / T0 - 1.0 / T1)
        return [
            (12, T0, T0, "normal", s0, "play", True),
            (nb, T1, T1, "normal", s0, "play", False),
            (nb, T2, T2, "normal", s0, "play", False),
            (2, T0, T0, "normal", s0, "play", False),
            (16 - 2 * nb, T0, T0, "normal", s0, "play", True),
        ], {"rush_bars": nb, "T1": T1}
    if scenario == "erratic":
        r = rng.uniform(0.8, 1.25)
        if abs(r - 1) < 0.06:
            r = 1.12
        T1 = T0 * r
        return [
            (8, T0, T0, "normal", s0, "play", True),
            (8, T0, T0, "erratic", s0, "either", False),
            (4, T1, T1, "normal", s0, "either", False),
            (16, T1, T1, "normal", s0, "play", True),
        ], {"T1": T1}
    if scenario == "stop_restart":
        r = rng.uniform(0.75, 1.3)
        if abs(r - 1) < 0.06:
            r = 0.85
        # The new tempo stays in the new style's usual range (a 180 bpm bossa is really a
        # 90 bpm one in two), and at least 6% from the old one.
        lo, hi = TEMPO_RANGE[s1]
        T1 = min(max(T0 * r, lo), hi)
        if abs(T1 / T0 - 1) < 0.06:
            T1 = T0 * (0.88 if T0 * 0.88 >= lo else 1.12)
        gap = rng.uniform(4.0, 8.0)
        return [
            (8, T0, T0, "normal", s0, "play", True),
            ("gap", gap),
            (4, T1, T1, "normal", s1, "either", False),
            (16, T1, T1, "normal", s1, "play", True),
        ], {"T1": T1, "gap": gap}
    if scenario == "halftime":
        return [
            (8, T0, T0, "normal", s0, "play", True),
            (8, T0, T0, "half", s0, "play", True),
            (8, T0, T0, "double", s0, "play", True),
            (8, T0, T0, "normal", s0, "play", True),
        ], {}
    if scenario == "rubato":
        return [
            (4, T0, T0, "rubato", s0, "either", False),
            (4, T0, T0, "normal", s0, "either", False),
            (20, T0, T0, "normal", s0, "play", True),
        ], {}
    raise ValueError(scenario)


def build(scenario: str, seed: int, sigma: float) -> Case:
    rng = np.random.default_rng([seed, SCENARIOS.index(scenario), 7])
    style = STYLES[seed % 3]
    s1 = STYLES[(seed + 1) % 3]
    lo, hi = TEMPO_RANGE[style]
    T0 = float(rng.uniform(lo, hi))
    plan, info = tempo_plan(scenario, rng, T0, [style, s1])
    case = Case(f"{scenario}_s{seed}_j{int(sigma)}", scenario, seed, sigma, style, T0)
    player = Player(np.random.default_rng([seed, SCENARIOS.index(scenario), 11]), sigma)
    t = 1.0  # sample 0 is the case start; the transport latches at 1 s
    bar_no = 0
    bar_beats: list[list[Beat]] = []
    for seg in plan:
        if seg[0] == "gap":
            case.events.append({"kind": "silence", "t0": t, "t1": t + seg[1]})
            t += seg[1]
            continue
        bars, Ta, Tb, feel, sty, expect, score = seg
        n = bars * BAR
        first = len(case.beats)
        for i in range(n):
            T = Ta + (Tb - Ta) * (i + 0.5) / n
            if feel == "erratic":
                P = 60.0 / T * math.exp(0.3 * rng.standard_normal())
            elif feel == "rubato":
                P = 60.0 / T * math.exp(0.35 * rng.standard_normal())
            else:
                P = 60.0 / T
            case.beats.append(Beat(t, i % BAR, P, expect, score, sty, feel))
            t += P
        segbeats = case.beats[first:]
        if feel in ("erratic", "rubato"):
            case.events.append({"kind": feel, "t0": segbeats[0].t, "t1": t})
        for b in range(bars):
            bar_beats.append(segbeats[b * BAR : (b + 1) * BAR])
        bar_no += bars
    # Mark the tempo-change events in beat time.
    if scenario == "settle":
        cb = info["change_bar"] * BAR
        case.events.append(
            {"kind": "change", "t": case.beats[cb].t, "period": 60.0 / info["T1"], "t_start": case.beats[8 * BAR].t}
        )
    if scenario == "rush":
        r0 = 12 * BAR
        r1 = r0 + 2 * info["rush_bars"] * BAR  # the rush and the return to the grid
        case.events.append(
            {"kind": "rush", "t0": case.beats[r0].t, "t1": case.beats[r1].t, "period": 60.0 / T0}
        )
    if scenario in ("erratic", "stop_restart", "rubato"):
        # The new steady playing starts at the first beat after the erratic part or the gap.
        if scenario == "erratic":
            k = 16 * BAR
        elif scenario == "stop_restart":
            k = 8 * BAR
        else:
            k = 4 * BAR
        case.events.append(
            {"kind": "steady_start", "t": case.beats[k].t, "period": case.beats[k].period, "index": k}
        )
    if scenario == "drift":
        case.events.append({"kind": "drift", "t0": case.beats[8 * BAR].t, "t1": case.beats[24 * BAR].t})
    if scenario == "halftime":
        case.events.append({"kind": "half", "t0": case.beats[8 * BAR].t, "t1": case.beats[16 * BAR].t})
        case.events.append({"kind": "double", "t0": case.beats[16 * BAR].t, "t1": case.beats[24 * BAR].t})
    sparse = info.get("sparse")
    for i, bb in enumerate(bar_beats):
        nxt = bar_beats[i + 1][0] if i + 1 < len(bar_beats) and bar_beats[i + 1][0].t - bb[-1].t < 2 * bb[-1].period else None
        beats = bb + ([nxt] if nxt else [])
        is_sparse = bool(sparse and sparse[0] <= i < sparse[1])
        play_bar(player, case.onsets, beats, bb[0].style, bb[0].feel, is_sparse, i)
    if sparse:
        case.events.append({"kind": "sparse", "t0": bar_beats[sparse[0]][0].t, "t1": bar_beats[sparse[1]][0].t})
    case.end_t = t + 2.0
    case.onsets.sort(key=lambda o: o[0])
    return case


def write(case: Case, out_dir: Path) -> tuple[Path, Path]:
    out_dir.mkdir(parents=True, exist_ok=True)
    inp = {
        "sr": SR,
        "prior": {"tempo": case.tempo, "bar_phase": 0.0, "bar_beats": BAR},
        "start_sample": SR,  # the transport latches at 1 s, on the player's first downbeat
        "end_sample": int(round(case.end_t * SR)),
        "mode": "prior",
        "onsets": [
            [int(round(t * SR)), r, int(k), round(float(v), 3)] for (t, r, k, v) in case.onsets if t >= 0
        ],
    }
    truth = {
        "id": case.id,
        "scenario": case.scenario,
        "seed": case.seed,
        "sigma_ms": case.sigma,
        "style": case.style,
        "tempo": case.tempo,
        "sr": SR,
        "beats": [[round(b.t, 6), b.bar_pos, round(b.period, 6), b.expect, int(b.score), b.feel] for b in case.beats],
        "events": case.events,
    }
    pi = out_dir / f"{case.id}.in.json"
    pt = out_dir / f"{case.id}.truth.json"
    pi.write_text(json.dumps(inp))
    pt.write_text(json.dumps(truth))
    return pi, pt


def main(argv: list[str]) -> int:
    import argparse

    ap = argparse.ArgumentParser()
    ap.add_argument("out", type=Path)
    ap.add_argument("--seeds", default="0-9")
    ap.add_argument("--sigmas", default="10,15,20,25")
    ap.add_argument("--scenarios", default=",".join(SCENARIOS))
    a = ap.parse_args(argv)
    lo, _, hi = a.seeds.partition("-")
    seeds = range(int(lo), int(hi or lo) + 1)
    n = 0
    for sc in a.scenarios.split(","):
        for seed in seeds:
            for sg in a.sigmas.split(","):
                write(build(sc, seed, float(sg)), a.out)
                n += 1
    print(f"sim: wrote {n} cases to {a.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
