"""Fit personal linear wink scores for offline replay of a three-placement series.

Use raw 222-value probe frames in capture order. A dot product with the last
coefficient as intercept gives a score, not a probability. The optional third
head detects resemblance to the two open prompts following the training winks.
It cannot establish physical headset motion or how far gaze should be moved.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path

import numpy as np

WIDTH = 222
THRESHOLD = .5
# Score columns are right, left. Prompt order is left, open, right, open.
LABELS = [[0, 1], [0, 0], [1, 0], [0, 0]]


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def recording(data, placement):
    require(data["placement"] == placement, "Unexpected placement")
    targets = np.asarray(data["targets_deg"], dtype=float)
    expected = [(0, 0)] * 3 + [(x, y) for x in (-16, 16) for y in (12, -17)]
    expected += [(-8, 0), (8, 0), (0, -9)]
    require(targets.shape == (10, 2) and sorted(map(tuple, targets)) == sorted(expected)
            and (targets[[0, 5, 9]] == 0).all(), "Wrong target grid")

    def check(rows, times, duration):
        f = np.asarray(rows, dtype=float)
        ms = np.asarray(times, dtype=float)
        require(f.ndim == 2 and f.shape[1] == WIDTH and np.isfinite(f).all()
                and np.max(np.abs(f), initial=0) < 1024 and ms.shape == (len(f),)
                and np.unique(ms).size >= 15 and (np.diff(ms) >= 0).all()
                and (ms >= 0).all() and (ms < duration).all()
                and np.diff(np.r_[0, ms, duration]).max() <= 201, "Invalid probe window")
        return f

    def blocks(name, durations):
        frames, times = data[name], data[name + "_ms"]
        require(len(frames) == len(times) == len(durations), "Wrong number of " + name)
        return [check(f, t, d) for f, t, d in zip(frames, times, durations)]

    grid = blocks("grid", [2000] + [900] * 9)
    durations = [1500] * (8 if placement == 3 else 0)
    cues = blocks("cues", durations)
    transitions = blocks("transitions", durations)
    recovery = None
    if placement == 3:
        recovery = check(data["recovery"], data["recovery_ms"], 20000)
    else:
        require(not data["recovery"] and not data["recovery_ms"], "Unexpected recovery")
    return dict(grid=grid, targets=targets, cues=cues, transitions=transitions, recovery=recovery)


def load(series):
    candidates = (series / "candidates.json").read_bytes()
    cfg = json.loads(candidates)
    require(cfg["version"] == 1 and cfg["diagnostic_only"] is True, "Unexpected comparison")
    records, hashes, grids = [], [], set()
    for n in (1, 2, 3):
        row = json.loads((series / f"placement-{n}.json").read_text())
        if n == 1:
            versions = row["versions"]
        require(row["versions"] == versions and versions["candidates"] == digest(candidates),
                "Mixed capture versions")
        folder = Path(row["result"])
        meta = json.loads((folder.parent / "session.json").read_text())
        require(meta["placement"] == n and meta["model_verified"] and meta["personalize"]
                and not meta["diagnostic_only"] and meta["passes"] == 1
                and meta["source_sha256"] == cfg["source_sha256"]
                and meta["camera_sha256"] == cfg["camera_sha256"]
                and meta["tracker_sha256"] == versions["tracker"]
                and meta["capture_sha256"] == versions["capture"]
                and meta["calibrator_sha256"] == versions["program"], "Invalid session")
        raw = (folder / "training.json").read_bytes()
        require(digest(raw) == row["sha256"], "Changed recording")
        hashes.append(row["sha256"])
        rec = recording(json.loads(raw), n)
        grids.add(digest(np.concatenate(rec["grid"]).tobytes()))
        records.append(rec)
    require(len(grids) == 3, "Repeated placement data")
    return records, dict(source_sha256=cfg["source_sha256"], camera_sha256=cfg["camera_sha256"],
                         versions=versions, training_sha256=hashes)


def linear(positive, negatives, columns):
    # Equal class mass. Within a class, weight each group then each prompt
    # equally, so more camera packets do not make one prompt more important.
    groups = [positive, *negatives]
    mass = [.5] + [.5 / len(negatives)] * len(negatives)
    weights = np.concatenate([np.full(len(b), m / len(group) / len(b))
                              for group, m in zip(groups, mass) for b in group])
    labels = np.zeros(len(weights))
    labels[:sum(map(len, positive))] = 1.
    # Put normalized outputs on roughly the scale of the hidden activations.
    # Fixed multipliers avoid dividing by near-zero expression variance.
    scale = np.ones(WIDTH)
    scale[:6] = 10
    scale[218:] = 50
    x = np.concatenate([b for group in groups for b in group])[:, columns] * scale[columns]
    mean = weights @ x
    x -= mean
    covariance = x.T @ (weights[:, None] * x)
    penalty = .01 * np.trace(covariance)
    require(penalty > 1e-10, "No signal variation")
    w = np.linalg.solve(covariance + penalty * np.eye(len(columns)), x.T @ (weights * (labels - .5)))
    result = np.zeros(WIDTH + 1, dtype=np.float32)
    result[columns] = w * scale[columns]
    result[-1] = .5 - mean @ w
    require(np.isfinite(result).all(), "Invalid coefficients")
    return result


def fit(grid, cycle):
    require(len(cycle) == 4, "Use only the first four settled prompts")
    heads = []
    for eye, closed in enumerate((2, 0)):
        # A wink must be identifiable from that eye alone. Never infer
        # closure from the other eye turning or moving during a wink.
        cols = np.r_[3*eye:3*eye+3, 6+106*eye:112+106*eye, 218+2*eye:220+2*eye]
        other = [frames for j, frames in enumerate(cycle) if j != closed]
        heads.append(linear([cycle[closed]], [other, grid], cols))
    heads.append(linear([cycle[1], cycle[3]], [grid], np.arange(WIDTH)))
    return np.array(heads)


def evaluate(records):
    require(len(records) == 3, "Expected all three placements")
    last = records[-1]
    heads = fit(last["grid"], last["cues"][:4])

    def scores(f):
        return f.astype(np.float32) @ heads[:, :-1].T + heads[:, -1]

    def stats(s):
        return dict(frames=len(s), above_threshold=(s >= THRESHOLD).sum(axis=0).tolist(),
                    median=np.median(s, axis=0).tolist(), maximum=np.max(s, axis=0).tolist())

    # Cycle 2, transitions, recovery and the first two grids are evaluation
    # data only. A failed check rejects the fit, never adjusts its threshold.
    controls = []
    recovery_ok = True
    for i, record in enumerate(records):
        row = dict(placement=i+1, used_for_fit=i == 2)
        down = record["targets"][:, 1] < 0
        for name, flags in (("downward", down), ("other", ~down)):
            s = scores(np.concatenate([b for b, keep in zip(record["grid"], flags) if keep]))
            row[name] = stats(s)
            require((s[:, :2] < THRESHOLD).all(), f"Unexpected closure in placement {i+1} {name}")
            recovery_ok &= bool((s[:, 2] < THRESHOLD).all())
        controls.append(row)

    cycles = []
    for i, f in enumerate(last["cues"]):
        s = scores(f)
        expected = LABELS[i % 4]
        matches = ((s[:, :2] >= THRESHOLD) == expected).all(axis=1)
        require(matches.mean() >= .9, f"Closure validation failed for prompt {i+1}")
        if i % 2:
            recovery_ok &= bool((s[:, 2] >= THRESHOLD).mean() >= .9)
        cycles.append(dict(expected=expected, matched=int(matches.sum()), **stats(s)))

    recovery = scores(last["recovery"])
    metrics = dict(grid=controls, training_cycle=cycles[:4], withheld_cycle=cycles[4:],
                   transitions=[stats(scores(b)) for b in last["transitions"]],
                   recovery=stats(recovery))
    result = dict(version=1, experimental=True, threshold=THRESHOLD,
                  score_order=["right", "left", "post_wink_proxy"],
                  wink_weights=heads[:2].tolist(), metrics=metrics)
    if recovery_ok:
        result["recovery_weights"] = heads[2].tolist()
    return result


def export(series, output):
    records, provenance = load(series)
    result = dict(**evaluate(records), **provenance)
    blob = json.dumps(result, allow_nan=False, indent=2).encode()
    with open(output, "xb", opener=lambda p, flags: os.open(p, flags, 0o600)) as dest:
        dest.write(blob)
    held = result["metrics"]["withheld_cycle"]
    print("Held-out prompted frames matched:", [f"{b['matched']}/{b['frames']}" for b in held])
    print("Post-wink proxy exported:", "recovery_weights" in result)
    print("Only one placement included winks. No in-flight validation or live changes.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("series", type=Path)
    parser.add_argument("output_json", type=Path)
    args = parser.parse_args()
    export(args.series, args.output_json)
