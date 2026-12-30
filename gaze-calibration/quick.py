"""Compare fixed gaze estimators across short headset placements, offline only."""
import argparse
import hashlib
import json
import os
from pathlib import Path

import numpy as np

import reseat
import train_gaze as g

TARGETS = [(16, 12), (16, -17), (-16, 12), (-16, -17), (0, -9), (-8, 0), (8, 0)]
CENTERS = (0, 5, 9)
SIGNALS = {"lid": (2, 5), "squint": (218, 220), "widen": (219, 221)}


def save(path, data):
    g.write(path, json.dumps(data, allow_nan=False, indent=2).encode())


def prepare(model, first_session, frozen, destination):
    """Freeze all comparisons before seeing any short recordings."""
    base, _ = g.load(model)
    meta = json.loads((first_session / "session.json").read_text())
    g.require(meta["model_verified"] and meta["personalize"] and not meta["diagnostic_only"]
              and meta["source_sha256"] == g.sha(model), "Invalid first session")
    camera = meta["camera_sha256"]
    _, previous = reseat.load_frozen(frozen, model, camera)
    path = first_session / "result"
    targets, grid = g.read_pass(path, base)
    # Replay the historical first-pass fit for comparison only, even when
    # the original session failed a drift check. Never export this model.
    count = [len(block) for block in grid[:25]]
    weights = g.fit(base, np.repeat(targets[:25], count, axis=0), np.concatenate(grid[:25]),
                    np.concatenate([np.full(n, 1/n) for n in count]))
    span = reseat.raw_span(grid)
    save(destination, dict(version=1, diagnostic_only=True, source_sha256=g.sha(model),
                           camera_sha256=camera, first_sha256=g.sha(path / "training.json"),
                           first_span_deg=span.tolist(), first_drift=bool(np.any(span > 2)),
                           frozen_sha256=g.sha(frozen), first=weights.tolist(),
                           frozen=previous.tolist()))


def block(rows, times, duration, original):
    f, ms = np.asarray(rows, dtype=float), np.asarray(times, dtype=float)
    g.require(f.ndim == 2 and f.shape[1] == 222 and np.isfinite(f).all()
              and ms.shape == (len(f),) and np.unique(ms).size >= 15
              and (ms >= 0).all() and (ms < duration).all()
              and (np.diff(ms) >= 0).all() and np.diff(np.r_[0, ms, duration]).max() <= 201,
              "Invalid or sparse short recording")
    np.testing.assert_allclose(g.angles(f, original), g.raw_angles(f), atol=0.001)
    return f, ms


def read(path, original):
    capture = json.loads((path / "training.json").read_text())
    placement = capture["placement"]
    targets = np.asarray(capture["targets_deg"], dtype=float)
    g.require(placement in (1, 2, 3) and targets.shape == (10, 2)
              and sorted(map(tuple, targets)) == sorted(TARGETS + [(0, 0)] * 3)
              and (targets[list(CENTERS)] == 0).all(), "Unexpected placement or target grid")

    def blocks(name, durations):
        frames, times = capture[name], capture[name + "_ms"]
        g.require(len(frames) == len(times) == len(durations), "Wrong number of " + name)
        return [block(f, t, d, original) for f, t, d in zip(frames, times, durations)]

    grid = [f for f, _ in blocks("grid", [2000] + [900] * 9)]
    durations = [1500] * (8 if placement == 3 else 0)
    cues, transitions = blocks("cues", durations), blocks("transitions", durations)
    if placement == 3:
        recovery = block(capture["recovery"], capture["recovery_ms"], 20000, original)
    else:
        g.require(not capture["recovery"] and not capture["recovery_ms"], "Unexpected recovery")
        recovery = None
    return placement, targets, grid, cues, transitions, recovery


def expression_checks(grid, targets, cues, transitions, recovery):
    """Test each existing output alone. Prompt labels are not measured eyelid states."""
    center = np.median(g.raw_angles(grid[-1]), axis=0)

    def summary(f):
        return dict(frames=len(f), raw_change_deg=(np.median(g.raw_angles(f), axis=0)
                                                  - center).tolist(),
                    **{name: np.median(f[:, slots], axis=0).tolist()
                       for name, slots in SIGNALS.items()})

    def slices(data, step, end):
        rows, ms = data
        return [summary(rows[(ms >= t) & (ms < t + step)]) for t in range(0, end, step)]

    # Choose a threshold on the first cycle only. The opposite wink also
    # counts as an open-eye challenge. Report each cue, avoiding a pooled
    # success rate that would reward always guessing "open".
    challenge = {}
    downward = np.concatenate([f for f, t in zip(grid, targets) if t[1] < 0])
    for eye, closed in enumerate((2, 0)):
        signals = {}
        for name, slots in SIGNALS.items():
            slot = slots[eye]
            train = [f[:, slot] for f, _ in cues[:4]]
            a = np.median(train[closed])
            opened = np.delete([np.median(x) for x in train], closed)
            direction = 1 if a >= np.median(opened) else -1
            edge = np.max(opened * direction)
            gap = a * direction - edge
            result = dict(median_gap=float(gap))
            if gap > 0:
                boundary = (edge + a * direction) / 2

                def rate(f):
                    return float(np.mean(f[:, slot] * direction >= boundary))

                result.update(higher_when_closed=direction > 0, threshold=float(boundary * direction),
                              cycle2_closed_fractions=[rate(f) for f, _ in cues[4:]],
                              downward_grid_closed_fraction=rate(downward))
            signals[name] = result
        challenge[g.EYES[eye]] = signals
    return dict(prompts=["close_left", "open", "close_right", "open"] * 2,
                settled=[summary(f) for f, _ in cues], single_signal_checks=challenge,
                transition_500ms=[slices(data, 500, 1500) for data in transitions],
                recovery_2s=slices(recovery, 2000, 20000))


def filter_grid(grid, targets):
    opened, stats = {}, []
    for i, (frames, target) in enumerate(zip(grid, targets)):
        lids = frames[:, [2, 5]]
        mask = (lids <= .35).all(axis=1)
        if mask.sum() >= max(15, len(frames) * .6):
            opened[i] = frames[mask]
        # A high lid estimate when looking down is ambiguous. Keep each
        # target visible in the report even when excluded from scoring.
        stats.append(dict(target_deg=target.tolist(), frames=len(mask), usable=i in opened,
                          paired_open_fraction=float(mask.mean()),
                          lid_median=np.median(lids, axis=0).tolist(),
                          lid_p90=np.quantile(lids, .9, axis=0).tolist(),
                          bilateral_high_frames=int(((lids >= .65).all(axis=1)).sum())))
    return opened, stats


def summarize(samples):
    if not samples:
        return None
    points, targets, lids = map(np.asarray, zip(*samples))
    errors = g.errors(points, targets, lids)
    return dict(target_count=len(samples), errors_deg=errors.tolist(),
                exceeds_limits=[name for name, row in zip([*g.EYES, "combined"], errors)
                                if row[1] > 3 or row[2] > 5])


def compare(weights, opened, targets, pooled):
    reasons, estimates, spreads = [], {}, {}
    for i, f in opened.items():
        p = g.raw_angles(f) if weights is None else g.angles(f, weights)
        estimates[i] = np.median(p, axis=0)
        spreads[i] = np.quantile(np.linalg.norm(p-estimates[i], axis=2), .9, axis=0,
                                 method="inverted_cdf")
    if len(opened) < len(targets):
        reasons.append("insufficient open-eye coverage")
    span = None
    if all(i in opened for i in CENTERS):
        span = reseat.center_span(np.array([estimates[i] for i in CENTERS])).tolist()
        if max(span) > 2:
            reasons.append("center drift exceeds 2 degrees")
    if any(np.any(v > 3) for v in spreads.values()):
        reasons.append("fixation spread exceeds 3 degrees")
    before, after = [], []
    offset = estimates.get(0)
    if offset is None:
        reasons.append("missing initial center")
    elif np.any(np.abs(offset) > 8):
        reasons.append("center offset exceeds 8 degrees")
    per_target = {}
    for i, f in opened.items():
        if i == 0:
            continue  # The point that defines the correction never scores itself.
        lids = np.median(f[:, [2, 5]], axis=0)
        before.append((estimates[i], targets[i], lids))
        per_target[i+1] = dict(before=(estimates[i] - targets[i]).tolist())
        if offset is not None:
            adjusted = np.clip(estimates[i] - offset, -45, 45)
            after.append((adjusted, targets[i], lids))
            per_target[i+1]["after"] = (adjusted - targets[i]).tolist()
    pooled["before"].extend(before)
    pooled["after"].extend(after)
    return dict(before=summarize(before), after=summarize(after), warnings=reasons,
                subtract_deg=None if offset is None else offset.tolist(), center_span_deg=span,
                per_eye_residuals_deg=per_target,
                center_usable=bool(offset is not None and np.max(spreads[0]) <= 3
                                   and np.max(np.abs(offset)) <= 8),
                fixation_p90_deg={i+1: v.tolist() for i, v in spreads.items()})


def score(model, candidates, folders, output):
    cfg = json.loads(candidates.read_text())
    g.require(cfg["version"] == 1 and cfg["diagnostic_only"] and cfg["source_sha256"] == g.sha(model),
              "Wrong candidate set or eye model")
    models = dict(original=[g.coefficients(g.load(model)[0])] * 2)
    for name in ("first", "frozen"):
        w = np.asarray(cfg[name], dtype=float)
        g.require(w.shape == (2, 2, 107) and np.isfinite(w).all(), "Invalid comparison weights")
        models[name] = w
    pooled = {name: dict(before=[], after=[]) for name in models}
    placements, seen = {}, set()
    g.require(1 <= len(folders) <= 3, "Supply one to three placements")
    for folder in folders:
        n, targets, grid, cues, transitions, recovery = read(folder, models["original"])
        # Changing a placement number or reserializing a capture isn't a new fit.
        digest = hashlib.sha256(np.concatenate(grid).tobytes()).hexdigest()
        g.require(n not in placements and digest not in seen, "Duplicate placement or recording")
        seen.add(digest)
        opened, stats = filter_grid(grid, targets)
        row = dict(grid=stats, sha256=g.sha(folder / "training.json"), models={})
        for name, weights in models.items():
            row["models"][name] = compare(None if name == "original" else weights,
                                          opened, targets, pooled[name])
        if cues:
            row["winks"] = expression_checks(grid, targets, cues, transitions, recovery)
        placements[n] = row
    aggregate = {name: {key: summarize(samples) for key, samples in pair.items()}
                 for name, pair in pooled.items()}
    for name in models:
        aggregate[name]["rejected_centers"] = [
            i for i, r in placements.items() if not r["models"][name]["center_usable"]]
    save(output, dict(diagnostic_only=True, accepted=False, placements=placements,
                      candidates_sha256=g.sha(candidates), first_span_deg=cfg["first_span_deg"],
                      first_drift=cfg["first_drift"], three_placements=len(seen) == 3,
                      errors_layout="rows right, left, combined; columns median, p90, worst",
                      aggregate=aggregate))
    print(f"Scored {len(seen)}/3 placements offline. No profile or model approved.")
    for name, pair in aggregate.items():
        after = pair["after"]
        flagged = [i for i, r in placements.items() if r["models"][name]["warnings"]]
        if after:
            p90 = np.asarray(after["errors_deg"])[:, 1].round(2).tolist()
            print(f"{name}: {after['target_count']} targets, simulated recenter p90 degrees "
                  f"(right, left, combined) {p90}, placement warnings {flagged}, "
                  f"rejected centers {pair['rejected_centers']}")
        else:
            print(f"{name}: no center-corrected scores")


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True)
    sub = commands.add_parser("prepare")
    sub.set_defaults(func=prepare)
    for field in ("model", "first_session", "frozen", "destination"):
        sub.add_argument(field, type=Path)
    sub = commands.add_parser("score")
    sub.set_defaults(func=score)
    sub.add_argument("model", type=Path)
    sub.add_argument("candidates", type=Path)
    sub.add_argument("folders", type=Path, nargs="+")
    sub.add_argument("--output", required=True, type=Path)
    args = vars(parser.parse_args())
    args.pop("func")(**args)
