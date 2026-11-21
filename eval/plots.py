"""Plots for the tracker evaluation report (eval/out/plots)."""

from __future__ import annotations

import json
import math
from pathlib import Path

import matplotlib

matplotlib.use("Agg")
import matplotlib.pyplot as plt  # noqa: E402
import numpy as np  # noqa: E402

import score  # noqa: E402

STATE_COLOR = {0: "#d8f0d8", 1: "#fff2c0", 2: "#f4d0d0", 3: "#d8e4f8"}
VAR_COLOR = {"tracker": "#1f6fb4", "free": "#8a8a8a", "naive": "#d0702a"}


def load_runs(path: Path) -> dict:
    return {json.loads(l)["id"]: json.loads(l) for l in path.read_text().splitlines() if l.strip()}


def timeline(ax_t, ax_a, truth, runs_by_var, title):
    sr = truth["sr"]
    tt = np.array([b[0] for b in truth["beats"]])
    tP = np.array([b[2] for b in truth["beats"]])
    ax_t.plot(tt, 60 / tP, color="black", lw=1.5, label="player (intended)")
    for v, run in runs_by_var.items():
        d = score.drummer_beats(run, sr)
        if v == "tracker":
            # Shade the tracker state.
            for k in range(len(d["t"]) - 1):
                ax_t.axvspan(d["t"][k], d["t"][k + 1], color=STATE_COLOR[d["state"][k]], lw=0)
                ax_a.axvspan(d["t"][k], d["t"][k + 1], color=STATE_COLOR[d["state"][k]], lw=0)
        aud = d["audible"]
        ax_t.plot(d["t"][aud], 60 / d["period"][aud], ".", ms=3, color=VAR_COLOR[v], label=f"{v} (audible beats)")
        m, a = score.match(tt, tP, d)
        sel = m >= 0
        ax_a.plot(tt[sel], a[sel] * 1000, ".", ms=3, color=VAR_COLOR[v])
    for ev in truth["events"]:
        for key in ("t", "t0", "t1"):
            if key in ev:
                ax_t.axvline(ev[key], color="#444", lw=0.6, ls=":")
    ax_t.set_ylabel("tempo bpm")
    ax_t.set_title(title, fontsize=10)
    ax_t.legend(fontsize=7, loc="upper right")
    ax_a.axhline(0, color="black", lw=0.5)
    ax_a.set_ylim(-150, 150)
    ax_a.set_ylabel("async ms")
    ax_a.set_xlabel("time s  (shading: green Locked, yellow Searching, red Lost, blue Reacquiring)")


def example(out: Path, split: str, scenario: str, seed: int, fname: str):
    runs = load_runs(out / "runs" / f"sim-{split}.out.jsonl")
    name = f"{scenario}_s{seed}_j15.in.json"
    truth = json.loads((out / "sim" / split / name.replace(".in.json", ".truth.json")).read_text())
    rv = {}
    for v in ("tracker", "free", "naive"):
        r = runs.get(f"{name}|{v}|0.5|1.0|256")
        if r:
            rv[v] = r
    fig, (a1, a2) = plt.subplots(2, 1, figsize=(11, 5.5), sharex=True, gridspec_kw={"height_ratios": [3, 2]})
    timeline(a1, a2, truth, rv, f"{scenario}, {truth['style']}, seed {seed} ({split}), σ 15 ms, Follow 0.5")
    fig.tight_layout()
    fig.savefig(out / "plots" / fname, dpi=110)
    plt.close(fig)


def sweeps(out: Path, splits, rows):
    fig, axs = plt.subplots(1, 3, figsize=(13, 4))
    follows = sorted({r["follow"] for r in rows if r["variant"] == "tracker"})
    for s, mk in zip(splits, ("o-", "s--")):
        for ax, (sc, k, lab) in zip(
            axs,
            (("steady", "async_p90_ms", "steady p90 async ms"), ("settle", "adapt_bars", "settle: bars to adapt"), ("erratic", "reentry_bars", "erratic: re-entry bars")),
        ):
            med, lo, hi = [], [], []
            for f in follows:
                v = [r.get(k, math.nan) for r in rows if r["split"] == s and r["scenario"] == sc and r["variant"] == "tracker" and r["follow"] == f and r["sigma"] == 15.0 and r["scale"] == 1.0]
                v = np.array([min(x, 32) for x in v], dtype=float)  # 'never' drawn at 32
                med.append(np.nanmedian(v))
                lo.append(np.nanmin(v))
                hi.append(np.nanmax(v))
            med, lo, hi = map(np.array, (med, lo, hi))
            ax.errorbar(follows, med, yerr=[med - lo, hi - med], fmt=mk, capsize=3, label=f"{s} seeds (median, min–max)")
            ax.set_xlabel("Follow")
            ax.set_title(lab, fontsize=10)
    axs[0].legend(fontsize=7)
    fig.suptitle("Follow sweep, σ 15 ms", fontsize=10)
    fig.tight_layout()
    fig.savefig(out / "plots" / "follow_sweep.png", dpi=110)
    plt.close(fig)

    fig, axs = plt.subplots(1, 2, figsize=(10, 4))
    for ax, sc in zip(axs, ("steady", "drift")):
        for v in ("tracker", "free", "naive"):
            for s, ls in zip(splits, ("-", "--")):
                med, lo, hi = [], [], []
                sigmas = sorted({r["sigma"] for r in rows})
                for sg in sigmas:
                    x = [r["async_p90_ms"] for r in rows if r["split"] == s and r["scenario"] == sc and r["variant"] == v and r["follow"] == 0.5 and r["sigma"] == sg and r["scale"] == 1.0]
                    med.append(np.median(x))
                    lo.append(np.min(x))
                    hi.append(np.max(x))
                ax.plot(sigmas, med, ls, marker="o", color=VAR_COLOR[v], label=f"{v} ({s})")
                ax.fill_between(sigmas, lo, hi, color=VAR_COLOR[v], alpha=0.12)
        ax.set_xlabel("player jitter σ ms (bass; piano 1.3σ)")
        ax.set_ylabel("p90 |async| ms")
        ax.set_title(sc, fontsize=10)
        ax.set_yscale("log")
    axs[0].legend(fontsize=7)
    fig.suptitle("Jitter sweep, Follow 0.5 (band: min–max over seeds)", fontsize=10)
    fig.tight_layout()
    fig.savefig(out / "plots" / "jitter_sweep.png", dpi=110)
    plt.close(fig)


def session(out: Path, sess):
    if not sess:
        return
    runs, kicks, srs = sess["runs"], sess["kicks"], sess["sr"]
    for name in kicks:
        fig, axs = plt.subplots(3, 1, figsize=(11, 7), sharex=True)
        kt = kicks[name]
        P = float(np.median(np.diff(kt)))
        for ax, scale in zip(axs, (1.0, 0.9, 1.1)):
            for v, col in (("free", VAR_COLOR["free"]), ("tracker", VAR_COLOR["tracker"])):
                r = runs.get(f"{name}|{v}|0.5|{scale}|256")
                if not r:
                    continue
                d = score.drummer_beats(r, srs[name])
                m, a = score.match(kt, np.full(len(kt), P), d)
                sel = m >= 0
                ax.plot(kt[sel], a[sel] * 1000, ".", ms=3, color=col, label=v)
                if v == "tracker":
                    lost = ~d["audible"]
                    ax.plot(d["t"][lost], np.full(lost.sum(), -140), "|", color="#c03030", ms=6, label="tracker silent")
            ax.set_ylim(-150, 150)
            ax.axhline(0, color="black", lw=0.5)
            ax.set_ylabel(f"prior ×{scale}\nasync ms")
        axs[0].legend(fontsize=7, loc="upper right")
        axs[0].set_title(f"S's session: drummer beats against the logged round-0 kicks, Follow 0.5 ({name})", fontsize=10)
        axs[-1].set_xlabel("time s from plugin activation")
        fig.tight_layout()
        fig.savefig(out / "plots" / "session.png", dpi=110)
        plt.close(fig)
        break


def make(out: Path, splits, rows, sess):
    (out / "plots").mkdir(parents=True, exist_ok=True)
    s = splits[-1] if "heldout" in splits else splits[0]
    seed = 100 if s == "heldout" else 0
    example(out, s, "settle", seed, "settle_timeline.png")
    example(out, s, "erratic", seed, "erratic_timeline.png")
    example(out, s, "stop_restart", seed + 1, "stop_restart_timeline.png")
    example(out, s, "halftime", seed, "halftime_timeline.png")
    sweeps(out, splits, rows)
    session(out, sess)
    print(f"plots: {out / 'plots'}")
