"""Scoring for the tracker evaluation: metrics per run, aggregation over seeds, the oracle.

Metric definitions are in docs/eval.md; the names here match it. Inputs are drumeval's output
(what the drummer did) and the truth files written by sim.py or prepared by the corpus
scripts. Nothing here feeds back into a run.
"""

from __future__ import annotations

import math

import numpy as np

STATE = {0: "locked", 1: "searching", 2: "lost", 3: "reacquiring"}
INF = float("inf")


def drummer_beats(run: dict, sr: float) -> dict:
    b = np.array(run["beats"], dtype=float).reshape(-1, 8)
    return {
        "t": b[:, 0] / sr,
        "index": b[:, 1].astype(int),
        "bar_pos": b[:, 2].astype(int),
        "state": b[:, 3].astype(int),
        "audible": b[:, 4] > 0.5,
        "period": b[:, 5],
        "player_period": b[:, 6],
        "conf": b[:, 7],
    }


def ok_threshold(P: float) -> float:
    """A beat is 'right' when it is within this of the intended beat: 30 ms, or 6% of the
    beat at fast tempos where 30 ms would be a large fraction of it."""
    return max(0.030, 0.06 * P)


def match(truth_t: np.ndarray, truth_P: np.ndarray, d: dict):
    """For each truth beat: the nearest audible drummer beat within half a beat (index into
    d, or -1) and its asynchrony (drummer minus truth, seconds)."""
    at = d["t"][d["audible"]]
    aidx = np.nonzero(d["audible"])[0]
    m = np.full(len(truth_t), -1)
    a = np.full(len(truth_t), np.nan)
    if len(at) == 0:
        return m, a
    j = np.searchsorted(at, truth_t)
    for k, t in enumerate(truth_t):
        best = -1
        bd = INF
        for c in (j[k] - 1, j[k]):
            if 0 <= c < len(at) and abs(at[c] - t) < bd:
                bd, best = abs(at[c] - t), c
        if best >= 0 and bd < 0.5 * truth_P[k]:
            m[k] = aidx[best]
            a[k] = at[best] - t
    return m, a


def nearest_truth(truth_t: np.ndarray, x: np.ndarray) -> np.ndarray:
    j = np.clip(np.searchsorted(truth_t, x), 1, len(truth_t) - 1)
    left = truth_t[j - 1]
    right = truth_t[j]
    return np.where(np.abs(x - left) <= np.abs(right - x), j - 1, j)


def first_ok_run(tt, tP, ok, start_t, need):
    """Index of the first truth beat at or after start_t that starts a run of `need`
    consecutive ok beats, or None."""
    run = 0
    for k in range(len(tt)):
        if tt[k] < start_t - 1e-9:
            continue
        run = run + 1 if ok[k] else 0
        if run >= need:
            return k - need + 1
    return None


def score_sim(truth: dict, run: dict) -> dict:
    sr = truth["sr"]
    d = drummer_beats(run, sr)
    T = truth["beats"]
    tt = np.array([b[0] for b in T])
    tbar = np.array([b[1] for b in T])
    tP = np.array([b[2] for b in T])
    texp = np.array([b[3] for b in T])
    tscore = np.array([b[4] for b in T]) > 0
    m, a = match(tt, tP, d)
    thr = np.array([ok_threshold(P) for P in tP])
    dper = np.where(m >= 0, d["period"][np.maximum(m, 0)], np.nan)
    ok = (m >= 0) & (np.abs(a) < thr) & (np.abs(dper / tP - 1) < 0.03)
    out: dict = {}

    sel = tscore & (m >= 0)
    aa = np.abs(a[sel]) * 1000
    out["async_med_ms"] = float(np.median(aa)) if len(aa) else math.nan
    out["async_p90_ms"] = float(np.percentile(aa, 90)) if len(aa) else math.nan
    out["async_bias_ms"] = float(np.median(a[sel]) * 1000) if len(aa) else math.nan
    play = texp == "play"
    out["coverage"] = float(np.mean(m[play] >= 0)) if play.any() else math.nan

    # IBI steadiness: consecutive matched scored truth beats, drummer IBI minus intended IBI.
    e = []
    for k in range(len(tt) - 1):
        if tscore[k] and tscore[k + 1] and m[k] >= 0 and m[k + 1] == m[k] + 1:
            e.append((d["t"][m[k + 1]] - d["t"][m[k]]) - (tt[k + 1] - tt[k]))
    out["ibi_sd_ms"] = float(np.std(e) * 1000) if len(e) > 3 else math.nan

    # Drummer beats against the nearest truth beat.
    if len(d["t"]):
        nt = nearest_truth(tt, d["t"])
        # Only drummer beats inside the played span (not the tail after the last beat).
        inside = (d["t"] >= tt[0] - 0.5 * tP[0]) & (d["t"] <= tt[-1] + 0.5 * tP[-1])
        near = np.abs(d["t"] - tt[nt]) < 0.75 * tP[nt]
        in_play = (texp[nt] == "play") & inside & near
        # False drop-outs: maximal runs of silent drummer beats while the player is steady.
        drop = 0
        prev = False
        for k in range(len(d["t"])):
            silent = in_play[k] and not d["audible"][k] and tt[0] <= d["t"][k] <= tt[-1]
            if silent and not prev:
                drop += 1
            prev = silent
        out["false_dropouts"] = drop
        # Octave errors: audible beats at a period off by a factor (<0.75 or >1.33 of the
        # player's). Phase flips: audible beats half a beat out (0.35-0.65 of a beat).
        aud = d["audible"] & in_play
        ratio = d["period"] / tP[nt]
        rel = (d["t"] - tt[nt]) / tP[nt]
        dist = np.abs(rel)
        octave = aud & ((ratio < 0.75) | (ratio > 1.33))
        # Half a beat from the nearest truth beat means dist near 0.5.
        half = aud & (dist > 0.35)
        out["octave_err_beats"] = int(octave.sum())
        out["half_beat_beats"] = int(half.sum())

        def longest(mask):
            best = cur = 0
            for v in mask:
                cur = cur + 1 if v else 0
                best = max(best, cur)
            return best

        # A flip: 4 beats in a row at the wrong octave, or 8 in a row half a beat out.
        out["flip"] = bool(longest(octave) >= 4 or longest(half) >= 8)
        # Wrong downbeats while locked and right on the beat.
        good = aud & (dist < 0.15)
        out["bar_pos_err"] = float(np.mean(d["bar_pos"][good] != tbar[nt][good])) if good.any() else math.nan
    out["lost_entries"] = sum(1 for s in run.get("states", []) if s[2] == "lost")

    for ev in truth["events"]:
        k = ev["kind"]
        if k == "change":
            i = first_ok_run(tt, tP, ok, ev["t"], 8)
            out["adapt_bars"] = INF if i is None else max(0.0, (tt[i] - ev["t"]) / (4 * ev["period"]))
        elif k == "rush":
            P0 = ev["period"]
            w = d["audible"] & (d["t"] >= ev["t0"]) & (d["t"] <= ev["t1"] + 8 * P0)
            out["rush_bend_pct"] = float(np.max(np.abs(d["period"][w] / P0 - 1)) * 100) if w.any() else math.nan
            ww = (tt >= ev["t0"]) & (tt <= ev["t1"] + 8 * P0) & (m >= 0)
            out["rush_max_async_ms"] = float(np.max(np.abs(a[ww])) * 1000) if ww.any() else math.nan
            i = first_ok_run(tt, tP, ok, ev["t1"], 8)
            out["rush_resettle_bars"] = INF if i is None else max(0.0, (tt[i] - ev["t1"]) / (4 * P0))
        elif k in ("erratic", "silence", "rubato"):
            t0 = ev["t0"]
            ss = next((e for e in truth["events"] if e["kind"] == "steady_start"), None)
            t_end = ss["t"] if ss else ev["t1"]
            sil = np.nonzero((~d["audible"]) & (d["t"] >= t0) & (d["t"] < t_end))[0]
            if len(sil):
                g = d["t"][sil[0]]
                out[f"{k}_give_up_s"] = float(g - t0)
                win = (d["t"] > g) & (d["t"] < ev["t1"])
                out[f"{k}_leak"] = int((d["audible"] & win).sum())
            else:
                out[f"{k}_give_up_s"] = INF
                out[f"{k}_leak"] = int((d["audible"] & (d["t"] >= t0) & (d["t"] < ev["t1"])).sum())
            w = (d["t"] >= t0) & (d["t"] < ev["t1"])
            out[f"{k}_audible_frac"] = float(np.mean(d["audible"][w])) if w.any() else math.nan
        elif k == "steady_start":
            ts, P1 = ev["t"], ev["period"]
            i = first_ok_run(tt, tP, ok, ts, 4)
            out["reentry_bars"] = INF if i is None else max(0.0, (tt[i] - ts) / (4 * P1))
            after = np.nonzero(d["audible"] & (d["t"] >= ts - 0.5 * P1))[0]
            # The first audible beat after the drummer had gone silent.
            silent_before = np.nonzero((~d["audible"]) & (d["t"] < ts + 64 * P1))[0]
            if len(silent_before):
                after = after[d["t"][after] > d["t"][silent_before[0]]]
            if len(after):
                f = after[0]
                j = nearest_truth(tt, np.array([d["t"][f]]))[0]
                out["reentry_phase_ms"] = float(abs(d["t"][f] - tt[j]) * 1000)
                out["reentry_downbeat_ok"] = bool(d["bar_pos"][f] == tbar[j])
            # Audible but wrong between the restart and re-entry.
            w = (tt >= ts) & (tt < (tt[i] if i is not None else tt[-1]))
            out["reentry_wrong_beats"] = int(((m >= 0) & ~ok & w).sum())
    return out


def wrong_prior_adapt(truth: dict, run: dict) -> float:
    """Bars from the start until the drummer is right for 8 beats (wrong host prior)."""
    d = drummer_beats(run, truth["sr"])
    T = truth["beats"]
    tt = np.array([b[0] for b in T])
    tP = np.array([b[2] for b in T])
    m, a = match(tt, tP, d)
    thr = np.array([ok_threshold(P) for P in tP])
    dper = np.where(m >= 0, d["period"][np.maximum(m, 0)], np.nan)
    ok = (m >= 0) & (np.abs(a) < thr) & (np.abs(dper / tP - 1) < 0.03)
    i = first_ok_run(tt, tP, ok, tt[0], 8)
    return INF if i is None else (tt[i] - tt[0]) / (4 * tP[0])


def score_kicks(kicks_t: np.ndarray, run: dict, sr: float, scale: float, player_t: np.ndarray | None = None) -> dict:
    """Real session: truth is the logged kicks (the round-0 drummer's free clock that S played
    along to). Async over audible tracker beats near a kick; coverage; drop-outs; adaptation
    when the prior was scaled. `player_t` (S's keyboard onsets, cues excluded) marks the kicks
    S was actually playing around: a note within 2 beats before and after. Coverage and
    adaptation are also reported over those kicks only, since the tracker is meant to fall
    silent when S stops."""
    d = drummer_beats(run, sr)
    if len(kicks_t) < 4:
        return {}
    ibi = np.diff(kicks_t)
    # Plays are runs of kicks without a gap (the transport stopped between them); each play
    # has its own latched tempo.
    gap = 2.5 * np.median(ibi)
    starts = [0] + [k + 1 for k in range(len(ibi)) if ibi[k] > gap]
    ends = starts[1:] + [len(kicks_t)]
    tP = np.zeros(len(kicks_t))
    for s, e in zip(starts, ends):
        tP[s:e] = np.median(ibi[s : e - 1]) if e - s > 2 else np.median(ibi)
    m, a = match(kicks_t, tP, d)
    thr = np.array([ok_threshold(P) for P in tP])
    dper = np.where(m >= 0, d["period"][np.maximum(m, 0)], np.nan)
    ok = (m >= 0) & (np.abs(a) < thr) & (np.abs(dper / tP - 1) < 0.03)
    out: dict = {}
    playing = np.ones(len(kicks_t), bool)
    if player_t is not None and len(player_t):
        pt = np.sort(player_t)
        lo = np.searchsorted(pt, kicks_t - 2 * tP)
        mid = np.searchsorted(pt, kicks_t)
        hi = np.searchsorted(pt, kicks_t + 2 * tP)
        playing = (mid > lo) & (hi > mid)
    adapt = []
    for s, e in zip(starts, ends):
        pl = np.nonzero(playing[s:e])[0]
        if len(pl) < 16:
            continue  # too little playing to say
        s0 = s + int(pl[0])
        i = first_ok_run(kicks_t[:e], tP[:e], ok[:e], kicks_t[s0], 8)
        adapt.append(INF if i is None else (kicks_t[i] - kicks_t[s0]) / (4 * tP[s0]))
    out["playing_kicks"] = int(playing.sum())
    out["plays"] = len(adapt)
    out["kicks"] = len(kicks_t)
    out["adapt_bars_med"] = float(np.median(adapt))
    out["adapt_bars_max"] = float(np.max(adapt))
    sel = m >= 0
    aa = np.abs(a[sel]) * 1000
    out["coverage"] = float(np.mean(sel))
    out["right_frac"] = float(np.mean(ok))
    out["coverage_playing"] = float(np.mean(sel[playing])) if playing.any() else math.nan
    out["right_playing"] = float(np.mean(ok[playing])) if playing.any() else math.nan
    out["async_med_ms"] = float(np.median(aa)) if len(aa) else math.nan
    out["async_p90_ms"] = float(np.percentile(aa, 90)) if len(aa) else math.nan
    out["lost_entries"] = sum(1 for s in run.get("states", []) if s[2] == "lost")
    return out


def score_corpus(truth: dict, run: dict) -> dict:
    """Public corpus: annotated performance beats; expressive timing, so the drop-out count
    is informational and coverage is the headline."""
    d = drummer_beats(run, truth["sr"])
    tt = np.array([b[0] for b in truth["beats"]])
    tP = np.array([b[2] for b in truth["beats"]])
    m, a = match(tt, tP, d)
    thr = np.array([ok_threshold(P) for P in tP])
    ok = (m >= 0) & (np.abs(a) < thr)
    sel = m >= 0
    aa = np.abs(a[sel]) * 1000
    out = {
        "coverage": float(np.mean(sel)),
        "right_frac": float(np.mean(ok)),
        "async_med_ms": float(np.median(aa)) if len(aa) else math.nan,
        "async_p90_ms": float(np.percentile(aa, 90)) if len(aa) else math.nan,
        "lost_entries": sum(1 for s in run.get("states", []) if s[2] == "lost"),
    }
    if len(d["t"]):
        nt = nearest_truth(tt, d["t"])
        ratio = d["period"] / tP[nt]
        aud = d["audible"]
        out["octave_frac"] = float(np.mean(((ratio < 0.75) | (ratio > 1.33))[aud])) if aud.any() else math.nan
    return out


# Oracle: the targets from the round brief, checked at the default operating point.
TARGETS = [
    ("steady_async_med", "steady median asynchrony < 25 ms (median over seeds)"),
    ("steady_async_p90", "steady p90 asynchrony < 50 ms (median over seeds)"),
    ("settle_adapt", "adapts to an 8-15% tempo change within 4 bars (80% of seeds)"),
    ("no_false_dropouts", "zero false drop-outs while the player is steady (all seeds)"),
    ("erratic_give_up", "gives up in the erratic part and stays silent (all seeds)"),
    ("erratic_reentry", "re-enters within 4 bars of the new steady tempo (80% of seeds)"),
    ("no_flips", "no octave or half-beat flips (all seeds, all scenarios)"),
]


def oracle(rows: list[dict]) -> dict:
    """rows: per-run metric dicts with 'scenario' for one variant, follow 0.5, sigma 15, prior
    scale 1. Returns {target: (passed, detail)}."""

    def by(sc):
        return [r for r in rows if r["scenario"] == sc]

    res = {}
    st = by("steady")
    med = float(np.median([r["async_med_ms"] for r in st]))
    p90 = float(np.median([r["async_p90_ms"] for r in st]))
    res["steady_async_med"] = (med < 25, f"{med:.1f} ms")
    res["steady_async_p90"] = (p90 < 50, f"{p90:.1f} ms")
    ad = [r.get("adapt_bars", INF) for r in by("settle")]
    frac = float(np.mean([x <= 4 for x in ad]))
    res["settle_adapt"] = (frac >= 0.8, f"{frac:.0%} within 4 bars, median {np.median(ad):.1f}")
    steady_like = [r for r in rows if r["scenario"] in ("steady", "drift", "settle", "rush", "halftime")]
    fd = sum(r.get("false_dropouts", 0) for r in steady_like)
    res["no_false_dropouts"] = (fd == 0, f"{fd} drop-outs over {len(steady_like)} runs")
    er = by("erratic")
    gave = [r.get("erratic_give_up_s", INF) < INF and r.get("erratic_leak", 1) == 0 for r in er]
    res["erratic_give_up"] = (all(gave), f"{sum(gave)}/{len(er)} gave up and stayed silent")
    re = [r.get("reentry_bars", INF) for r in er]
    frac = float(np.mean([x <= 4 for x in re]))
    res["erratic_reentry"] = (frac >= 0.8, f"{frac:.0%} within 4 bars, median {np.median(re):.1f}")
    fl = sum(bool(r.get("flip")) for r in rows)
    res["no_flips"] = (fl == 0, f"{fl} runs with a flip")
    return res
