"""Freeze and replay the experimental Rust estimator. Never export a runtime profile."""
import argparse
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile

import numpy as np

import quick
import train_gaze as g

PACK = struct.Struct("<QB222f")
POST = [[8, 0], [0, -9], [-8, 0], [0, 8], [0, 0]]


def read(path):
    return json.loads(path.read_text())


def history(data):
    """Reconstruct only recorded intervals. Missing settle gaps reset temporal state."""
    tick = 0
    rows = []

    def extend(name, i, frames, ticks, length, scored=True):
        nonlocal tick
        for frame, ms in zip(frames, ticks, strict=True):
            rows.append(dict(ms=tick + ms, phase=name, index=i, scored=scored, frame=frame))
        tick += length

    for i, f in enumerate(data["grid"]):
        if i:
            tick += 700
        extend("grid", i, f, data["grid_ms"][i], 900 if i else 2000)
    for i, f in enumerate(data["cues"]):
        extend("cue", i, data["transitions"][i], data["transitions_ms"][i], 1500, False)
        extend("cue", i, f, data["cues_ms"][i], 1500)
    if data["recovery"]:
        extend("recovery", 0, data["recovery"], data["recovery_ms"], 20000)
    return rows


def anchor(row):
    return row["phase"] == "grid" and row["index"] == 0


def replay(binary, model, rows, center):
    payload = b"".join(PACK.pack(r["ms"], int(center and anchor(r)), *r["frame"]) for r in rows)
    proc = subprocess.run([binary, "--replay-adaptive", model], input=payload,
                          stdout=subprocess.PIPE, check=True, timeout=30)
    out = [json.loads(s) for s in proc.stdout.splitlines()]
    g.require(len(out) == len(rows), "Lost replay frames")
    return out


def stats(errors):
    e = np.asarray(errors)
    g.require(e.size and np.isfinite(e).all(), "Missing or invalid error samples")
    return np.quantile(e, [.5, .9, 1.], method="inverted_cdf").round(3).tolist()


def summary(pairs):
    # One vote per fixation, including downward targets. False closures
    # and held samples contribute their actual output and cannot vanish.
    return {k: stats([p[k] for p in pairs]) for k in ("original", "adaptive", "right", "left")}


def evaluate(data, rows, output):
    frames = np.array([r["frame"] for r in rows])
    raw = g.raw_angles(frames)
    a, b = raw.transpose(1, 0, 2)
    c, d = frames[:, [2, 5]].T
    yaw = ((1-c+d)*a[:, 0]+(1-d+c)*b[:, 0])/2
    pitch = np.divide((1-c)*a[:, 1]+(1-d)*b[:, 1], 2-c-d,
                      where=(2-c-d) > 1e-4, out=(a[:, 1]+b[:, 1])/2)
    original = np.column_stack((yaw, pitch))
    xy = np.array([v["xy"] for v in output])
    per_eye = np.array([v["eyes"] for v in output])
    unaligned = np.array([v["unaligned"] for v in output])
    right_weight = np.array([v["right_weight"] for v in output])
    pitch_shift = np.array([v["recovery_pitch"] for v in output])
    preference = np.array([v["recovery_preference"] for v in output])
    closed = np.array([v["closed"] for v in output])
    held = np.array([v["held"] for v in output])
    recovered = np.array([v["recovering"] for v in output])
    times = np.array([r["ms"] for r in rows])
    groups = {}
    for j, row in enumerate(rows):
        if row["scored"]:
            groups.setdefault((row["phase"], row["index"]), []).append(j)

    def measure(idx, goal):
        def residual(x):
            return float(np.linalg.norm(np.median(x[idx], axis=0)-goal))
        return dict(target=goal, samples=len(idx), original=residual(original),
                    adaptive=residual(xy), right=residual(per_eye[:, 0]), left=residual(per_eye[:, 1]),
                    unaligned_error_deg=[residual(unaligned[:, eye]) for eye in range(2)],
                    median_right_weight=float(np.median(right_weight[idx])),
                    median_recovery_preference=float(np.median(preference[idx])),
                    median_recovery_pitch_deg=np.median(pitch_shift[idx], axis=0).tolist(),
                    estimate=np.median(xy[idx], axis=0).tolist(),
                    closed_fraction=closed[idx].mean(axis=0).tolist(),
                    held_fraction=float(held[idx].mean()),
                    recovery_fraction=float(recovered[idx].mean()),
                    frame_error_deg=stats(np.linalg.norm(xy[idx]-goal, axis=1)))

    report = {}
    for name, key in (("grid", "targets_deg"), ("post", "post_targets_deg")):
        if key not in data:
            continue
        pairs = [measure(groups[name, j], t) for j, t in enumerate(data[key])
                 if not (name == "grid" and j == 0)]
        report[name] = dict(errors_deg=summary(pairs), targets=pairs)
    report["center_applied"] = output[-1]["anchored"] is True
    if ("cue", 0) in groups:
        cues = []
        for i in range(8):
            idx = groups["cue", i]
            expected = [i % 4 == 2, i % 4 == 0]
            row = measure(idx, [0, 0])
            row.update(expected=expected, match_fraction=float((closed[idx] == expected).all(1).mean()))
            cues.append(row)
        report["cues"] = cues
        idx = np.array(groups["recovery", 0])
        elapsed = times[idx] - times[idx[0]]
        bins = [measure(idx[(elapsed >= t) & (elapsed < t+2000)], [0, 0])
                for t in range(0, 20000, 2000)]
        report["recovery"] = dict(errors_deg=summary(bins), two_second_windows=bins)
    return report


def freeze(gaze, wink, series, output, binary):
    fit, lids = read(gaze), read(wink)
    for key in ("source_sha256", "camera_sha256"):
        g.require(fit[key] == lids[key], "Tracker provenance mismatch")
    g.require(fit["diagnostic_only"] and not fit["accepted"] and lids["experimental"]
              and fit["training_sha256"][-3:] == lids["training_sha256"]
              and len(fit["folds"]) == 3, "Unmatched recordings")
    model = dict(version=1, diagnostic_only=True, accepted=False,
                 gaze={k: fit[k] for k in ("weights", "errors")},
                 wink={k: lids[k] for k in ("wink_weights", "recovery_weights")},
                 source_sha256=fit["source_sha256"], camera_sha256=fit["camera_sha256"],
                 training_sha256=fit["training_sha256"], versions=lids["versions"],
                 binary_sha256=g.sha(binary))
    report = dict(diagnostic_only=True, accepted=False, error_columns=["median", "p90", "worst"],
                  placements={}, gaze_validation=fit["validation"])
    with tempfile.TemporaryDirectory(dir=output) as directory:
        for n, fold in enumerate(fit["folds"], 1):
            ref = read(series / f"placement-{n}.json")
            path = Path(ref["result"]) / "training.json"
            g.require(g.sha(path) == lids["training_sha256"][n-1], "Changed recording")
            data = read(path)
            rows = history(data)
            record = {}
            for kind, params in (("gaze_holdout", fold), ("development", model["gaze"])):
                file = Path(directory) / f"{kind}-{n}.json"
                quick.save(file, dict(model, gaze=params))
                for center in (False, True):
                    out = replay(binary, file, rows, center)
                    key = kind + ("_recenter" if center else "")
                    record[key] = evaluate(data, rows, out)
            report["placements"][n] = record
    # The closure heads have seen placement 3. Only the gaze regression is
    # leave-one-placement-out. Report the later prospective trial separately.
    for kind in record:
        values = summary([t for p in report["placements"].values() for t in p[kind]["grid"]["targets"]])
        report[kind] = values
        print(kind, values)
    quick.save(output / "development.json", report)
    quick.save(output / "adaptive.json", model)


def score(run, binary):
    model = run / "adaptive.json"
    cfg, meta = read(model), read(run / "session.json")
    file = run / "result/training.json"
    g.require(meta["model_verified"] and meta["adaptive_sha256"] == g.sha(model)
              and meta["source_sha256"] == cfg["source_sha256"]
              and meta["camera_sha256"] == cfg["camera_sha256"]
              and cfg["binary_sha256"] == meta["calibrator_sha256"] == g.sha(binary)
              and meta["tracker_sha256"] == cfg["versions"]["tracker"]
              and meta["capture_sha256"] == cfg["versions"]["capture"]
              and g.sha(file) not in cfg["training_sha256"], "Invalid validation inputs")
    data = read(file)
    g.require(data["post_targets_deg"] == POST and len(data["grid"]) == 10
              and len(data["cues"]) == 8, "Incomplete adaptive run")
    rows = data["timeline"]
    g.require(all(r["estimate"] is not None for r in rows), "Missing live estimates")
    live = [r["estimate"] for r in rows]
    replayed = replay(binary, model, rows, False)
    for key in ("xy", "eyes", "closed", "confidence", "held", "recovering", "right_weight",
                "unaligned", "recovery_preference", "recovery_pitch"):
        np.testing.assert_allclose([v[key] for v in replayed], [v[key] for v in live], atol=1e-5)
    calibrated = [r for r in rows if not anchor(r) or r["scored"]]
    report = dict(diagnostic_only=True, accepted=False, model_sha256=g.sha(model),
                  training_sha256=g.sha(file), error_columns=["median", "p90", "worst"],
                  live=evaluate(data, rows, live),
                  with_recenter=evaluate(data, calibrated, replay(binary, model, calibrated, True)))
    quick.save(run / "adaptive-report.json", report)
    for key in ("grid", "post", "recovery"):
        print(key, report["live"][key]["errors_deg"])
    print("Diagnostic only. No settings or tracking profile activated.")


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(required=True)
    for func, fields in ((freeze, ["gaze", "wink", "series", "output", "binary"]),
                         (score, ["run", "binary"])):
        command = sub.add_parser(func.__name__)
        command.set_defaults(func=func)
        for name in fields:
            command.add_argument(name, type=Path)
    options = vars(parser.parse_args())
    options.pop("func")(**options)
