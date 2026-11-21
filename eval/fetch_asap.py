"""Fetch the ASAP piano corpus and turn its steadiest pieces into drumeval cases.

ASAP (Foscarin et al., ISMIR 2020, https://github.com/fosfrancesco/asap-dataset) pairs
performance MIDI with annotated beats. Licence: CC BY-NC-SA 4.0, so it is used here for
evaluation only. Nothing from it is committed: the archive goes to eval/data/asap (git-ignored,
CACHEDIR.TAG) and the derived cases to eval/out/asap.

This is classical solo piano, not a groove: the left hand stands in for the bass (notes below
the split key) and timing is expressive. The steadiest x/4 performances are kept and cropped to
about two minutes. Results are reported separately from the simulator and S's session.

Run on the devbox:  uv run --no-project --python python3 python3 -I eval/fetch_asap.py
"""

from __future__ import annotations

import hashlib
import io
import json
import sys
import urllib.request
import zipfile
from pathlib import Path

import mido
import numpy as np

REPO = "fosfrancesco/asap-dataset"
COMMIT = "afc815c75c42e83a79c03feb6da8a35e77d4c6b8"
URL = f"https://github.com/{REPO}/archive/{COMMIT}.zip"
ROOT = Path(__file__).resolve().parent
DATA = ROOT / "data" / "asap"
OUT = ROOT / "out" / "asap"
SR = 48000
SPLIT = 60
CROP_S = 120.0
MIN_BEATS = 64
N_PIECES = 12
CACHEDIR_TAG = "Signature: 8a477f597d28d172789f06886806bc55\n# virtual-drummer: downloaded corpus, regenerable with eval/fetch_asap.py\n"


def tagged_dir(d: Path):
    d.mkdir(parents=True, exist_ok=True)
    (d / "CACHEDIR.TAG").write_text(CACHEDIR_TAG)


def fetch() -> tuple[Path, str]:
    tagged_dir(DATA)
    z = DATA / f"asap-{COMMIT[:12]}.zip"
    if not z.exists():
        print(f"asap: downloading {URL}")
        with urllib.request.urlopen(URL, timeout=120) as r, open(z.with_suffix(".part"), "wb") as f:
            while chunk := r.read(1 << 20):
                f.write(chunk)
        z.with_suffix(".part").rename(z)
    h = hashlib.sha256(z.read_bytes()).hexdigest()
    return z, h


def parse_annotations(text: str):
    """[(t, is_downbeat)] and whether every time signature is 2/4 or 4/4."""
    beats, ok = [], True
    for line in text.splitlines():
        parts = line.strip().split("\t")
        if len(parts) < 3:
            continue
        t = float(parts[0])
        lab = parts[2].split(",")
        down = lab[0] == "db"
        if len(lab) > 1 and lab[1] and lab[1] not in ("2/4", "4/4"):
            ok = False
        if lab[0] in ("b", "db"):
            beats.append((t, down))
    return beats, ok


def note_onsets(mid_bytes: bytes):
    m = mido.MidiFile(file=io.BytesIO(mid_bytes))
    t, out = 0.0, []
    for msg in m:  # merged tracks, delta times in seconds
        t += msg.time
        if msg.type == "note_on" and msg.velocity > 0:
            out.append((t, msg.note, msg.velocity / 127.0))
    return out


def main() -> int:
    z, sha = fetch()
    cands = []
    with zipfile.ZipFile(z) as zf:
        names = set(zf.namelist())
        for n in sorted(names):
            if not n.endswith("_annotations.txt") or n.endswith("midi_score_annotations.txt"):
                continue
            mid = n[: -len("_annotations.txt")] + ".mid"
            if mid not in names:
                continue
            beats, ok = parse_annotations(zf.read(n).decode("utf-8", "replace"))
            if not ok or len(beats) < MIN_BEATS:
                continue
            downs = [i for i, (_, d) in enumerate(beats) if d]
            if not downs:
                continue
            i0 = downs[0]
            t0 = beats[i0][0]
            crop = [b for b in beats[i0:] if b[0] <= t0 + CROP_S]
            if len(crop) < MIN_BEATS:
                continue
            ibi = np.diff([b[0] for b in crop])
            if np.any(ibi <= 0):
                continue
            cv = float(np.std(ibi) / np.mean(ibi))
            bpm = 60.0 / float(np.median(ibi))
            if not 60 <= bpm <= 200:
                continue
            piece = "/".join(n.split("/")[1:-1])
            cands.append((cv, piece, n, mid, crop, bpm))
        # One performance per piece: the steadiest.
        best = {}
        for c in sorted(cands):
            best.setdefault(c[1], c)
        chosen = sorted(best.values())[:N_PIECES]

        tagged_dir(OUT)
        for f in OUT.glob("*.json"):
            f.unlink()
        sel = []
        for k, (cv, piece, n, mid, crop, bpm) in enumerate(chosen):
            notes = note_onsets(zf.read(mid))
            t0, t1 = crop[0][0], crop[-1][0] + 0.5
            onsets = [
                [int(round(t * SR)), "b" if key < SPLIT else "p", key, round(v, 3)]
                for (t, key, v) in notes
                if t0 - 0.05 <= t <= t1
            ]
            # Bar positions from the downbeat labels.
            beats, pos = [], 0
            for i, (t, d) in enumerate(crop):
                if d:
                    pos = 0
                P = crop[i + 1][0] - t if i + 1 < len(crop) else crop[i][0] - crop[i - 1][0]
                beats.append([round(t, 6), pos, round(P, 6), "play", 1, "normal"])
                pos += 1
            cid = f"asap{k:02d}"
            inp = {
                "sr": SR,
                # The host prior is the piece's median tempo, latched on the first downbeat.
                "prior": {"tempo": round(bpm, 3), "bar_phase": 0.0, "bar_beats": 4},
                "start_sample": int(round(t0 * SR)),
                "end_sample": int(round(t1 * SR)),
                "mode": "prior",
                "onsets": onsets,
            }
            truth = {"id": f"{cid} {piece}", "scenario": "asap", "sr": SR, "style": "classical", "tempo": bpm, "beats": beats, "events": []}
            (OUT / f"{cid}.in.json").write_text(json.dumps(inp))
            (OUT / f"{cid}.truth.json").write_text(json.dumps(truth))
            sel.append({"case": cid, "piece": piece, "performance": n.split("/")[-1][: -len("_annotations.txt")], "ibi_cv": round(cv, 4), "bpm": round(bpm, 1), "beats": len(crop)})
    src = {
        "dataset": "ASAP (Aligned Scores and Performances)",
        "repo": f"https://github.com/{REPO}",
        "commit": COMMIT,
        "url": URL,
        "sha256": sha,
        "licence": "CC BY-NC-SA 4.0 (evaluation only; not redistributed)",
        "selection": f"x/4 performances with >= {MIN_BEATS} beats in the first {CROP_S:.0f} s from the first downbeat, steadiest per piece by IBI CV, lowest {N_PIECES}",
        "candidates": len(cands),
        "pieces": sel,
    }
    (OUT / "SOURCE.json").write_text(json.dumps(src, indent=1))
    print(f"asap: {len(cands)} candidates, wrote {len(sel)} cases to {OUT} (sha256 {sha[:16]}...)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
