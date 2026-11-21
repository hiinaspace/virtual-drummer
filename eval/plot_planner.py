# /// script
# requires-python = ">=3.10"
# dependencies = ["matplotlib"]
# ///
"""Piano roll of a drumrender --json sidecar: notes by instrument, bar lines, phrase
boundaries, bar kinds, cue presses and landings, and the energy curve with the chosen layer.

    uv run eval/plot_planner.py plan.json [-o plan.png] [--title TEXT]
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt  # noqa: E402
from matplotlib.lines import Line2D  # noqa: E402
from matplotlib.patches import Patch  # noqa: E402

# Rows from the bottom up: key, label.
ROWS = [
    (36, "kick 36"),
    (37, "side stick 37"),
    (38, "snare 38"),
    (41, "low tom 41"),
    (45, "mid tom 45"),
    (48, "high tom 48"),
    (44, "pedal hat 44"),
    (42, "closed hat 42"),
    (46, "open hat 46"),
    (51, "ride 51"),
    (53, "bell 53"),
    (49, "crash 49"),
]
ROW_Y = {k: i for i, (k, _) in enumerate(ROWS)}
KIND_COLOR = {
    "fill": "#f3c87a",
    "half-fill": "#f8e0b0",
    "solo": "#a9d3a0",
    "ending": "#e8a0a0",
    "final": "#d07070",
    "silent": "#d4d4d4",
}
CUE_COLOR = {"fill": "#d9822b", "break": "#7a4fb0", "variant": "#2b7ad9", "solo": "#2e9a4a",
             "ending": "#c43030", "one": "#222222"}
ACTION_MARK = {"queued": "v", "cancelled": "x", "dropped": "x", "ignored": "s"}


def plot(path: Path, out: Path, title: str | None) -> None:
    d = json.loads(path.read_text())
    bars = d["bars"]  # [t, serial, phrase_pos, phrase, boundary, kind, layer, variant]
    length = d["length_s"]
    notes = d["notes"]
    t0 = min([b[0] for b in bars] + [n[0] for n in notes] + [0.0])
    fig, (ax, ae) = plt.subplots(
        2, 1, figsize=(15, 6.6), sharex=True, gridspec_kw={"height_ratios": [5, 1.15]}
    )
    # Bar kinds as background bands.
    for i, b in enumerate(bars):
        end = bars[i + 1][0] if i + 1 < len(bars) else length
        if b[5] in KIND_COLOR:
            for a in (ax, ae):
                a.axvspan(b[0], end, color=KIND_COLOR[b[5]], alpha=0.45, lw=0)
        ax.text(b[0] + 0.03, len(ROWS) - 0.15, f"{b[1]}", fontsize=7, color="#555", va="top")
        # Variant B marker.
        if b[7]:
            ax.text(end - 0.03, len(ROWS) - 0.15, "B", fontsize=7, color="#2b7ad9", ha="right", va="top")
    # Bar lines and phrase boundaries.
    for b in bars:
        for a in (ax, ae):
            a.axvline(b[0], color="#222" if b[4] else "#999", lw=1.4 if b[4] else 0.6, zorder=1)
    # Notes.
    for t, key, vel in notes:
        y = ROW_Y.get(key)
        if y is None:
            y = len(ROWS) + 0.2
        ax.scatter([t], [y], s=14 + 70 * vel, c=[plt.cm.viridis(0.1 + 0.85 * vel)], zorder=3,
                   edgecolors="none")
    ax.set_yticks(range(len(ROWS)), [r[1] for r in ROWS], fontsize=8)
    ax.set_ylim(-0.7, len(ROWS) + 0.4)
    # Cues: press (queued) as a triangle on top, landing as a dashed line to the bars below.
    for t, name, action in d["cues"]:
        col = CUE_COLOR.get(name, "k")
        if action == "landed":
            for a in (ax, ae):
                a.axvline(t, color=col, ls="--", lw=1.3, zorder=2)
            ax.scatter([t], [-0.45], marker="*", s=110, color=col, zorder=4)
        else:
            ax.scatter([t], [len(ROWS) + 0.1], marker=ACTION_MARK.get(action, "o"), s=70,
                       color=col, zorder=4, clip_on=False)
            ax.text(t, len(ROWS) + 0.28, f"{name}\n{action}", fontsize=6.5, color=col, ha="center",
                    va="bottom", clip_on=False)
    for t, kind in d["takeovers"]:
        ax.text(t, -0.55, f"takeover:{kind}", fontsize=6, color="#a05000", rotation=0, va="center")
        ax.axvline(t, color="#a05000", lw=0.9, ls=":", zorder=2)
    # Energy and layer.
    et = [e[0] for e in d["energy"]]
    ev = [e[1] for e in d["energy"]]
    # Hold the last value to the end of the song (a constant energy is a single point).
    et, ev = et + [length], ev + [ev[-1]]
    ae.step(et, ev, where="post", color="#1f6fb4", lw=1.6, label="energy")
    ae.step([b[0] for b in bars] + [length], [b[6] / 3 for b in bars] + [bars[-1][6] / 3],
            where="post", color="#d0702a", lw=1.4, label="layer (0..3)/3")
    ae.set_ylim(-0.05, 1.05)
    ae.set_ylabel("energy", fontsize=8)
    ae.legend(loc="upper right", fontsize=7, ncol=2, frameon=False)
    ae.set_xlabel("seconds")
    ae.set_xlim(t0, length)
    handles = [Patch(color=c, alpha=0.6, label=k) for k, c in KIND_COLOR.items()]
    handles += [Line2D([0], [0], color="#222", lw=1.4, label="phrase boundary"),
                Line2D([0], [0], color="#999", lw=0.6, label="bar line"),
                Line2D([0], [0], marker="v", color="#555", lw=0, label="cue pressed"),
                Line2D([0], [0], ls="--", marker="*", color="#555", lw=1.3, label="cue landed")]
    ax.legend(handles=handles, loc="upper center", bbox_to_anchor=(0.5, -0.02), ncol=10,
              fontsize=7, frameon=False)
    ttl = title or f"{path.stem}: {d['style']}, {d['tempo']:.0f} bpm, phrase {d['phrase_bars']} bars"
    fig.suptitle(ttl, fontsize=11, y=0.995)
    fig.tight_layout(rect=(0, 0.03, 1, 0.97))
    fig.subplots_adjust(top=0.86)
    fig.savefig(out, dpi=110)


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("json", type=Path)
    ap.add_argument("-o", "--out", type=Path)
    ap.add_argument("--title")
    a = ap.parse_args()
    plot(a.json, a.out or a.json.with_suffix(".png"), a.title)
