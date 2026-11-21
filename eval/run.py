"""One-command tracker evaluation (see docs/eval.md). Run through eval/run.sh on the devbox.

    eval/run.sh [--split tune|heldout|all] [--quick]

Writes eval/out/report.md, eval/out/results.json and eval/out/plots/*.png. eval/out is
regenerable and carries a CACHEDIR.TAG.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import subprocess
import sys
import time
from collections import defaultdict
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import score  # noqa: E402
import sim  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "eval" / "out"
SPLITS = {"tune": range(0, 10), "heldout": range(100, 110)}
SIGMAS = [10, 15, 20, 25]
FOLLOWS = [0.0, 0.25, 0.5, 0.75, 1.0]
SESSION_LOGS = sorted((ROOT / "corpus").glob("session-*.jsonl"))
TAG = "Signature: 8a477f597d28d172789f06886806bc55\n# eval output, regenerable by eval/run.sh\n"


def cachedir(p: Path):
    p.mkdir(parents=True, exist_ok=True)
    (p / "CACHEDIR.TAG").write_text(TAG)


CFG_OVERRIDE: dict = {}


def drumeval(manifest: list[dict], name: str) -> dict[str, dict]:
    if CFG_OVERRIDE:
        manifest = [{**m, "cfg": {**CFG_OVERRIDE, **m.get("cfg", {})}} if m["variant"] != "naive" else m for m in manifest]
    mp = OUT / "runs" / f"{name}.manifest.jsonl"
    op = OUT / "runs" / f"{name}.out.jsonl"
    mp.parent.mkdir(parents=True, exist_ok=True)
    mp.write_text("".join(json.dumps(m) + "\n" for m in manifest))
    exe = os.environ.get("DRUMEVAL", str(ROOT / "target" / "release" / "drumeval"))
    t0 = time.time()
    subprocess.run([exe, str(mp), str(op)], check=True)
    print(f"run: {name}: {len(manifest)} runs in {time.time() - t0:.1f} s", flush=True)
    return {json.loads(l)["id"]: json.loads(l) for l in op.read_text().splitlines() if l.strip()}


def sim_cases(split: str, quick: bool) -> list[tuple[str, int, int, Path, Path]]:
    d = OUT / "sim" / split
    cases = []
    seeds = list(SPLITS[split])[: 3 if quick else None]
    for sc in sim.SCENARIOS:
        for seed in seeds:
            for sg in SIGMAS:
                pi, pt = sim.write(sim.build(sc, seed, float(sg)), d)
                cases.append((sc, seed, sg, pi, pt))
    return cases


def sim_manifest(cases, quick: bool):
    man = []
    for sc, seed, sg, pi, _ in cases:
        base = {"input": str(pi), "kind": "scenario"}
        follows = [0.5] if quick else FOLLOWS
        for f in follows:
            man.append({**base, "id": f"{pi.name}|tracker|{f}|1.0|256", "variant": "tracker", "follow": f})
        for v in ("free", "naive"):
            man.append({**base, "id": f"{pi.name}|{v}|0.5|1.0|256", "variant": v, "follow": 0.5})
        if sg == 15:
            for v in ("broken_gains", "broken_states"):
                man.append({**base, "id": f"{pi.name}|{v}|0.5|1.0|256", "variant": v, "follow": 0.5})
            if sc == "steady":
                for scale in (0.9, 1.1):
                    for f in follows:
                        man.append({**base, "id": f"{pi.name}|tracker|{f}|{scale}|256", "variant": "tracker", "follow": f, "tempo_scale": scale})
                    man.append({**base, "id": f"{pi.name}|free|0.5|{scale}|256", "variant": "free", "follow": 0.5, "tempo_scale": scale})
                    man.append({**base, "id": f"{pi.name}|naive|0.5|{scale}|256", "variant": "naive", "follow": 0.5, "tempo_scale": scale})
            if sc in ("steady", "erratic", "settle"):
                for blk in (1, 64, 1000):
                    if blk == 1 and seed % 3:
                        continue
                    man.append({**base, "id": f"{pi.name}|tracker|0.5|1.0|{blk}", "variant": "tracker", "follow": 0.5, "block": blk})
    return man


def parse_id(i: str):
    name, v, f, scale, blk = i.split("|")
    return name, v, float(f), float(scale), int(blk)


def score_sim_split(split: str, cases, runs: dict) -> list[dict]:
    truth = {pi.name: json.loads(pt.read_text()) for *_, pi, pt in cases}
    rows = []
    det_fail = []
    for rid, run in runs.items():
        name, v, f, scale, blk = parse_id(rid)
        t = truth[name]
        if blk != 256:
            ref = runs.get(f"{name}|{v}|{f}|{scale}|256")
            if ref is None or ref["beats"] != run["beats"] or ref["states"] != run["states"]:
                det_fail.append(rid)
            continue
        r = {"split": split, "scenario": t["scenario"], "seed": t["seed"], "sigma": t["sigma_ms"], "style": t["style"], "variant": v, "follow": f, "scale": scale, "id": name}
        if scale != 1.0:
            r["prior_adapt_bars"] = score.wrong_prior_adapt(t, run)
            r.update({k: x for k, x in score.score_sim(t, run).items() if k in ("async_med_ms", "async_p90_ms", "false_dropouts", "flip")})
        else:
            r.update(score.score_sim(t, run))
        rows.append(r)
    n_det = sum(1 for rid in runs if parse_id(rid)[4] != 256)
    print(f"score: {split}: {len(rows)} runs; block-size determinism {n_det - len(det_fail)}/{n_det} identical", flush=True)
    return rows, det_fail, n_det


def session_eval():
    """S's session logs: truth = the logged kicks (the round-0 free clock S played to)."""
    if not SESSION_LOGS:
        return [], {}
    man = []
    for lp in SESSION_LOGS:
        for scale in (1.0, 0.9, 1.1):
            for f in FOLLOWS:
                man.append({"id": f"{lp.name}|tracker|{f}|{scale}|256", "input": str(lp), "kind": "log", "variant": "tracker", "follow": f, "tempo_scale": scale})
            man.append({"id": f"{lp.name}|free|0.5|{scale}|256", "input": str(lp), "kind": "log", "variant": "free", "follow": 0.5, "tempo_scale": scale})
    runs = drumeval(man, "session")
    kicks = {}
    player = {}
    sr = {}
    for lp in SESSION_LOGS:
        ks, pl = [], []
        rate = 48000.0
        for line in lp.read_text().splitlines():
            e = json.loads(line)
            if e.get("type") == "session":
                rate = float(e.get("sample_rate", rate))
            if e.get("type") == "out_note_on" and e.get("key") == 36:
                ks.append(e["sample"] / rate)
            if e.get("type") == "note_on" and e.get("channel") != 9:
                pl.append(e["sample"] / rate)
        kicks[lp.name] = np.array(ks)
        player[lp.name] = np.array(pl)
        sr[lp.name] = rate
    rows = []
    for rid, run in runs.items():
        name, v, f, scale, _ = parse_id(rid)
        r = {"log": name, "variant": v, "follow": f, "scale": scale}
        r.update(score.score_kicks(kicks[name], run, sr[name], scale, player[name]))
        rows.append(r)
    return rows, {"runs": runs, "kicks": kicks, "sr": sr}


def corpus_eval():
    d = OUT / "asap"
    cases = sorted(d.glob("*.in.json")) if d.exists() else []
    if not cases:
        return [], None
    man = []
    for pi in cases:
        base = {"input": str(pi), "kind": "scenario"}
        for f in (0.5, 1.0):
            man.append({**base, "id": f"{pi.name}|tracker|{f}|1.0|256", "variant": "tracker", "follow": f})
        for v in ("free", "naive"):
            man.append({**base, "id": f"{pi.name}|{v}|0.5|1.0|256", "variant": v, "follow": 0.5})
    runs = drumeval(man, "asap")
    rows = []
    for rid, run in runs.items():
        name, v, f, scale, _ = parse_id(rid)
        t = json.loads((d / name.replace(".in.json", ".truth.json")).read_text())
        r = {"piece": t["id"], "variant": v, "follow": f}
        r.update(score.score_corpus(t, run))
        rows.append(r)
    src = json.loads((d / "SOURCE.json").read_text()) if (d / "SOURCE.json").exists() else None
    return rows, src


# ---------- aggregation and report ----------


def fmt(x, nd=1):
    if x is None or (isinstance(x, float) and math.isnan(x)):
        return "-"
    if x == math.inf:
        return "never"
    return f"{x:.{nd}f}"


def spread(vals, nd=1):
    v = [x for x in vals if x is not None and not (isinstance(x, float) and math.isnan(x))]
    if not v:
        return "-"
    med = float(np.median(v))
    lo, hi = float(np.min(v)), float(np.max(v))
    if lo == hi:
        return fmt(med, nd)
    return f"{fmt(med, nd)} [{fmt(lo, nd)}–{fmt(hi, nd)}]"


def select(rows, **kw):
    return [r for r in rows if all(r.get(k) == v for k, v in kw.items())]


METRICS = [
    ("async_med_ms", "async med ms", 1),
    ("async_p90_ms", "async p90 ms", 1),
    ("ibi_sd_ms", "IBI sd ms", 1),
    ("false_dropouts", "false drops", 0),
    ("octave_err_beats", "octave/phase err beats", 0),
]
SCEN_METRIC = {
    "settle": [("adapt_bars", "bars to adapt", 1)],
    "drift": [],
    "rush": [("rush_bend_pct", "rush bend %", 1), ("rush_max_async_ms", "rush max async ms", 0), ("rush_resettle_bars", "bars to resettle", 1)],
    "erratic": [("erratic_give_up_s", "give up s", 1), ("erratic_leak", "leak beats", 0), ("reentry_bars", "re-entry bars", 1), ("reentry_phase_ms", "re-entry phase ms", 0), ("reentry_wrong_beats", "wrong beats", 0)],
    "stop_restart": [("silence_give_up_s", "give up s", 1), ("silence_leak", "leak beats", 0), ("reentry_bars", "re-entry bars", 1), ("reentry_phase_ms", "re-entry phase ms", 0), ("reentry_downbeat_ok", "downbeat ok", 0)],
    "halftime": [("flip", "flip", 0)],
    "rubato": [("rubato_audible_frac", "audible in rubato", 2), ("reentry_bars", "re-entry bars", 1), ("reentry_phase_ms", "re-entry phase ms", 0)],
    "steady": [],
}


def scen_table(rows, split, variants):
    lines = []
    for sc in sim.SCENARIOS:
        extra = SCEN_METRIC[sc]
        cols = METRICS + extra
        lines.append(f"\n**{sc}** (σ 15 ms, Follow 0.5, correct prior; median [min–max] over {len(SPLITS[split])} seeds)\n")
        lines.append("| variant | " + " | ".join(c[1] for c in cols) + " |")
        lines.append("|---|" + "---|" * len(cols))
        for v in variants:
            rs = select(rows, split=split, scenario=sc, variant=v, sigma=15.0, scale=1.0, follow=0.5)
            if not rs:
                continue
            cells = []
            for k, _, nd in cols:
                vals = [float(r[k]) if isinstance(r.get(k), (bool, int, float)) else math.nan for r in rs]
                if k in ("false_dropouts", "octave_err_beats", "erratic_leak", "silence_leak", "reentry_wrong_beats"):
                    cells.append(f"{int(np.nansum(vals))} total")
                elif k in ("flip", "reentry_downbeat_ok"):
                    cells.append(f"{int(np.nansum(vals))}/{len(rs)}")
                else:
                    cells.append(spread(vals, nd))
            lines.append(f"| {v} | " + " | ".join(cells) + " |")
    return lines


def oracle_rows(rows, split, variant):
    return select(rows, split=split, variant=variant, sigma=15.0, scale=1.0, follow=0.5)


def write_report(all_rows, det, sess_rows, corpus_rows, corpus_src, splits, timings):
    L = ["# Tracker evaluation report", "", f"Generated by `eval/run.sh`. Splits: {', '.join(splits)}. Metric definitions: docs/eval.md.", ""]
    verdicts = {}
    L.append("## Oracle (round-1 targets; σ 15 ms, Follow 0.5, correct prior)\n")
    variants = ["tracker", "broken_gains", "broken_states", "free", "naive"]
    hdr = "| target | " + " | ".join(f"{v} ({s})" for s in splits for v in variants) + " |"
    L.append(hdr)
    L.append("|---|" + "---|" * (len(variants) * len(splits)))
    res = {(s, v): score.oracle(oracle_rows(all_rows, s, v)) for s in splits for v in variants if oracle_rows(all_rows, s, v)}
    for key, desc in score.TARGETS:
        cells = []
        for s in splits:
            for v in variants:
                r = res.get((s, v))
                if not r:
                    cells.append("-")
                    continue
                ok, det_s = r[key]
                cells.append(f"{'PASS' if ok else 'FAIL'} {det_s}")
        L.append(f"| {desc} | " + " | ".join(cells) + " |")
    for (s, v), r in res.items():
        verdicts[f"{s}/{v}"] = {k: {"pass": bool(ok), "detail": d} for k, (ok, d) in r.items()}
    L.append("")
    for s in splits:
        n_ok = det[s][1] - len(det[s][0])
        L.append(f"Block-size determinism ({s}): {n_ok}/{det[s][1]} runs at blocks 1/64/1000 identical to block 256." + (f" Differ: {det[s][0][:5]}" if det[s][0] else ""))
    L.append("")
    for s in splits:
        L.append(f"## Simulator, {s} seeds {SPLITS[s].start}–{SPLITS[s].stop - 1}")
        L += scen_table(all_rows, s, ["tracker", "free", "naive", "broken_gains", "broken_states"])
        L.append("")
        # Wrong priors.
        L.append(f"\n**Wrong host prior** (steady, σ 15; bars until right for 8 beats; median [min–max])\n")
        L.append("| variant | prior ×0.9 | prior ×1.1 |")
        L.append("|---|---|---|")
        for v, f in (("tracker", 0.0), ("tracker", 0.5), ("tracker", 1.0), ("free", 0.5), ("naive", 0.5)):
            cells = []
            for scale in (0.9, 1.1):
                rs = select(all_rows, split=s, scenario="steady", variant=v, follow=f, scale=scale)
                cells.append(spread([r["prior_adapt_bars"] for r in rs]))
            L.append(f"| {v}{' Follow ' + str(f) if v == 'tracker' else ''} | " + " | ".join(cells) + " |")
        # Sweeps.
        L.append(f"\n**Follow sweep** (σ 15; median over seeds)\n")
        L.append("| Follow | steady async med/p90 ms | settle bars to adapt | rush bend % | erratic give up s / re-entry bars | false drops (all) | flips |")
        L.append("|---|---|---|---|---|---|---|")
        for f in FOLLOWS:
            def med(sc, k):
                rs = select(all_rows, split=s, scenario=sc, variant="tracker", follow=f, sigma=15.0, scale=1.0)
                v = [float(r.get(k, math.nan)) for r in rs]
                return float(np.median(v)) if v else math.nan
            fd = sum(r.get("false_dropouts", 0) for r in select(all_rows, split=s, variant="tracker", follow=f, sigma=15.0, scale=1.0) if r["scenario"] in ("steady", "drift", "settle", "rush", "halftime"))
            fl = sum(bool(r.get("flip")) for r in select(all_rows, split=s, variant="tracker", follow=f, sigma=15.0, scale=1.0))
            L.append(f"| {f} | {fmt(med('steady','async_med_ms'))} / {fmt(med('steady','async_p90_ms'))} | {fmt(med('settle','adapt_bars'))} | {fmt(med('rush','rush_bend_pct'))} | {fmt(med('erratic','erratic_give_up_s'))} / {fmt(med('erratic','reentry_bars'))} | {fd} | {fl} |")
        L.append(f"\n**Jitter sweep** (steady and drift; async med / p90 ms, median over seeds)\n")
        L.append("| σ ms | tracker Follow 0.5 steady | drift | free steady | drift | naive steady | drift | tracker false drops (all scen.) |")
        L.append("|---|---|---|---|---|---|---|---|")
        for sg in SIGMAS:
            cells = []
            for v in ("tracker", "free", "naive"):
                for sc in ("steady", "drift"):
                    rs = select(all_rows, split=s, scenario=sc, variant=v, follow=0.5, sigma=float(sg), scale=1.0)
                    cells.append(f"{fmt(np.median([r['async_med_ms'] for r in rs]))} / {fmt(np.median([r['async_p90_ms'] for r in rs]))}")
            fd = sum(r.get("false_dropouts", 0) for r in select(all_rows, split=s, variant="tracker", follow=0.5, sigma=float(sg), scale=1.0) if r["scenario"] in ("steady", "drift", "settle", "rush", "halftime"))
            L.append(f"| {sg} | " + " | ".join(cells) + f" | {fd} |")
        L.append("")
    if sess_rows:
        L.append("## S's session log (truth: the logged round-0 kicks)\n")
        L.append("Kicks 'while playing' have one of S's notes within two beats before and after; elsewhere S had stopped (or only hit cue pads) and the tracker is meant to fall silent.\n")
        L.append("| variant | Follow | prior | plays with input | coverage all / while playing | right all / while playing | async med / p90 ms | bars to adapt med / max | Lost entries |")
        L.append("|---|---|---|---|---|---|---|---|---|")
        for r in sorted(sess_rows, key=lambda r: (r["log"], r["scale"], r["variant"] != "tracker", r["follow"])):
            L.append(f"| {r['variant']} | {r['follow']} | ×{r['scale']} | {r.get('plays','-')} | {fmt(r.get('coverage'),2)} / {fmt(r.get('coverage_playing'),2)} | {fmt(r.get('right_frac'),2)} / {fmt(r.get('right_playing'),2)} | {fmt(r.get('async_med_ms'))} / {fmt(r.get('async_p90_ms'))} | {fmt(r.get('adapt_bars_med'))} / {fmt(r.get('adapt_bars_max'))} | {r.get('lost_entries','-')} |")
        L.append("")
    if corpus_rows:
        L.append("## Public corpus: ASAP (classical piano, reported separately)\n")
        if corpus_src:
            L.append(f"Source: {corpus_src.get('url')} at commit {corpus_src.get('commit')}, archive sha256 {corpus_src.get('sha256')}. Licence {corpus_src.get('licence')}. {corpus_src.get('selection')}\n")
        L.append("| variant | Follow | pieces | coverage | right (≤ max(30 ms, 6% of the beat)) | async med / p90 ms | octave frac | Lost entries |")
        L.append("|---|---|---|---|---|---|---|---|")
        for v, f in (("tracker", 0.5), ("tracker", 1.0), ("free", 0.5), ("naive", 0.5)):
            rs = select(corpus_rows, variant=v, follow=f)
            if not rs:
                continue
            L.append(f"| {v} | {f} | {len(rs)} | {spread([r['coverage'] for r in rs], 2)} | {spread([r['right_frac'] for r in rs], 2)} | {spread([r['async_med_ms'] for r in rs])} / {spread([r['async_p90_ms'] for r in rs])} | {spread([r.get('octave_frac', math.nan) for r in rs], 2)} | {sum(r['lost_entries'] for r in rs)} |")
        L.append("")
    L.append("## Timings\n")
    for k, v in timings.items():
        L.append(f"- {k}: {v:.1f} s")
    (OUT / "report.md").write_text("\n".join(L) + "\n")
    return verdicts


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("--split", default="tune", choices=["tune", "heldout", "all"])
    ap.add_argument("--quick", action="store_true", help="3 seeds, Follow 0.5 only")
    ap.add_argument("--no-plots", action="store_true")
    ap.add_argument("--cfg", default="{}", help="tracker config overrides (JSON or @file), for tuning")
    a = ap.parse_args(argv)
    cfg = a.cfg
    if cfg.startswith("@"):
        cfg = Path(cfg[1:]).read_text()
    CFG_OVERRIDE.update(json.loads(cfg))
    cachedir(OUT)
    splits = ["tune", "heldout"] if a.split == "all" else [a.split]
    timings = {}
    all_rows, det = [], {}
    for s in splits:
        t0 = time.time()
        cases = sim_cases(s, a.quick)
        timings[f"simulate {s}"] = time.time() - t0
        t0 = time.time()
        runs = drumeval(sim_manifest(cases, a.quick), f"sim-{s}")
        timings[f"drumeval {s}"] = time.time() - t0
        t0 = time.time()
        rows, det_fail, n_det = score_sim_split(s, cases, runs)
        timings[f"score {s}"] = time.time() - t0
        all_rows += rows
        det[s] = (det_fail, n_det)
    t0 = time.time()
    sess_rows, sess = session_eval()
    corpus_rows, corpus_src = corpus_eval()
    timings["session + corpus"] = time.time() - t0
    verdicts = write_report(all_rows, det, sess_rows, corpus_rows, corpus_src, splits, timings)
    clean = lambda x: None if isinstance(x, float) and (math.isnan(x) or math.isinf(x)) else x  # noqa: E731
    (OUT / "results.json").write_text(
        json.dumps(
            {
                "oracle": verdicts,
                "determinism": {s: {"identical": det[s][1] - len(det[s][0]), "of": det[s][1], "differ": det[s][0]} for s in det},
                "sim": [{k: clean(v) for k, v in r.items()} for r in all_rows],
                "session": [{k: clean(v) for k, v in r.items()} for r in sess_rows],
                "corpus": [{k: clean(v) for k, v in r.items()} for r in corpus_rows],
                "corpus_source": corpus_src,
            },
            indent=1,
        )
    )
    if not a.no_plots:
        import plots

        plots.make(OUT, splits, all_rows, sess)
    # Exit status: the tracker must pass every target on every split scored, and each broken
    # tracker must fail at least one.
    bad = []
    for s in splits:
        tr = verdicts.get(f"{s}/tracker", {})
        bad += [f"{s}/tracker misses {k}" for k, v in tr.items() if not v["pass"]]
        for b in ("broken_gains", "broken_states"):
            vb = verdicts.get(f"{s}/{b}")
            if vb and all(v["pass"] for v in vb.values()):
                bad.append(f"{s}/{b} passes the oracle (the oracle is too weak)")
        if det[s][0]:
            bad.append(f"{s}: block-size determinism broken")
    print("report: eval/out/report.md")
    for b in bad:
        print("ORACLE:", b)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
