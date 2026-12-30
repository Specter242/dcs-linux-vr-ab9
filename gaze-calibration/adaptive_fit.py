"""Experimental binocular gaze residuals and expected errors. No profile activation."""
import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path

import numpy as np

import quick
import reseat
import train_gaze as g


@dataclass
class Fixation:
    frames: np.ndarray
    target: np.ndarray
    weight: float
    session: str  # all trials in a session stay together for error cross-fitting


def inputs(frames, fill):
    if frames.shape[1] == 218:
        # Older captures have no squint or widen outputs. Impute only
        # from the training portion of the current split.
        frames = np.column_stack((frames, np.tile(fill, (len(frames), 1))))
    g.require(frames.shape[1] == 222 and np.isfinite(frames).all(), "Bad features")
    return np.column_stack((frames, np.ones(len(frames))))


def predict(frames, params):
    """Return raw plus residual in XY degrees, and unclamped expected radial errors."""
    x = inputs(frames, params["legacy_fill"])
    delta = x @ np.asarray(params["weights"]).reshape(4, 223).T
    return (g.raw_angles(frames) + delta.reshape(-1, 2, 2),
            x @ np.asarray(params["errors"]).T)


def design(samples):
    # Each fixation votes once, irrespective of exposure rate. Avoid inflating
    # rare expression signals by giving very small channels a scale floor.
    ext = [s for s in samples if s.frames.shape[1] == 222]
    g.require(ext, "No expression channels available")
    fill = np.average([s.frames[:, 218:].mean(axis=0) for s in ext], axis=0,
                      weights=[s.weight for s in ext])
    x = np.concatenate([inputs(s.frames, fill)[:, :-1] for s in samples])
    y = np.concatenate([np.tile(s.target, (len(s.frames), 1)) for s in samples])
    m = np.concatenate([np.full(len(s.frames), s.weight / len(s.frames)) for s in samples])
    return x, y, m / m.sum(), fill


def ridge(x, y, mass, strength):
    mx, my = mass @ x, mass @ y
    scale = 1 / np.sqrt(.01 + np.sqrt(mass @ (x-mx)**2))
    z = (x-mx) * scale
    gram = (z.T * mass) @ z
    prior = np.trace(gram) * strength
    g.require(prior > 0, "Constant tracking features")
    coeff = np.linalg.solve(gram + np.eye(222)*prior, (z.T * mass) @ (y-my))
    # Collapse centering and scaling into one dot product per output.
    slope = coeff.T * scale
    return np.column_stack((slope, my-slope@mx))


def projection(x, y, mass):
    residual = y[:, None, :] - g.raw_angles(x)
    return ridge(x, residual.reshape(-1, 4), mass, .001).reshape(2, 2, 223)


def fit(samples):
    x, y, mass, fill = design(samples)
    # Predict errors from out-of-session residuals, never from the same
    # predictions used to solve for the gaze weights. Refit the imputation
    # step too. Each outer validation placement is absent from this function.
    labels = np.empty((len(x), 2))
    groups = np.repeat([s.session for s in samples], [len(s.frames) for s in samples])
    for key in np.unique(groups):
        a, b, m, inner_fill = design([s for s in samples if s.session != key])
        coef = projection(a, b, m)
        test = np.concatenate([inputs(s.frames, inner_fill) for s in samples if s.session == key])
        delta = test @ coef.reshape(4, 223).T
        pred = g.raw_angles(test) + delta.reshape(-1, 2, 2)
        labels[groups == key] = np.linalg.norm(pred - y[groups == key, None], axis=2)
    # Stronger shrinkage for the noisy error labels. Keep the raw forecasts
    # for validation, leaving any weighting and clamping to the consumer.
    return dict(weights=projection(x, y, mass).tolist(),
                errors=ridge(x, labels, mass, .02).tolist(), legacy_fill=fill.tolist())


def read_quick(series, source, camera, base):
    cfg = series / "candidates.json"
    info = json.loads(cfg.read_text())
    g.require(info["version"] == 1 and info["diagnostic_only"] is True
              and info["source_sha256"] == source and info["camera_sha256"] == camera,
              "Quick series source or camera mismatch")
    original = [g.coefficients(base)] * 2
    groups, recovery, hashes = [], [], []
    seen = set()
    versions = None
    for n in range(1, 4):
        ref = json.loads((series / f"placement-{n}.json").read_text())
        path = Path(ref["result"])
        digest = g.sha(path / "training.json")
        m = json.loads((path.parent / "session.json").read_text())
        v = ref["versions"]
        g.require(m["model_verified"] and m["personalize"] and not m["diagnostic_only"]
                  and m["source_sha256"] == source and m["camera_sha256"] == camera
                  and m["placement"] == n and m["passes"] == 1
                  and m["capture_sha256"] == v["capture"] and m["tracker_sha256"] == v["tracker"]
                  and m["calibrator_sha256"] == v["program"] and v["candidates"] == g.sha(cfg)
                  and digest == ref["sha256"] and (versions is None or versions == v),
                  "Unverified or mismatched placement")
        versions = v
        hashes.append(digest)
        index, t, grid, _, _, post = quick.read(path, original)
        signature = hashlib.sha256(np.concatenate(grid).tobytes()).digest()
        g.require(signature not in seen, "Repeated placement data")
        seen.add(signature)
        blocks, _ = quick.filter_grid(grid, t)
        g.require(index == n and len(blocks) == 10, "Incomplete placement")
        # Roughly match the mass of a full grid with ten short targets.
        groups.append([Fixation(f, t[j], 2.5, str(n)) for j, f in blocks.items()])
        if post is not None:
            # The wearer confirmed center fixation in this recovery only.
            # No labels are assigned during wink cues or their transitions.
            frames, ms = post
            for start in range(0, 20000, 2000):
                window = frames[(ms >= start) & (ms < start+2000)]
                valid = window[(window[:, [2, 5]] <= .35).all(axis=1)]
                g.require(len(valid) >= max(15, len(window)*.6), "Sparse recovery")
                recovery.append(Fixation(valid, np.zeros(2), .25, str(n)))
    return groups, recovery, hashes


def read_legacy(model, base, first, reseated):
    camera, earlier = reseat.read_session(first, model, base, diagnostic_gaps=True)
    other, later = reseat.read_session(reseated, model, base, diagnostic_gaps=True)
    g.require(camera == other and len(earlier) == 2 and len(later) == 1,
              "Expected two earlier passes and one subsequent refit with the same camera")
    train, checks, hashes = [], [], []
    for i, (targets, grid, digest) in enumerate(earlier + later):
        g.require(np.array_equal(targets, earlier[0][0]), "Legacy grid changed")
        hashes.append(digest)
        # Both earlier passes belong to one session. Retain the displaced
        # pass as a reduced-weight stress example only in this experiment.
        group = "earlier" if i < 2 else "later"
        for j, f in enumerate(grid):
            if f is None:
                g.require(j < 25, "Missing legacy validation target or center")
                continue
            sample = Fixation(f, targets[j], .5 if i == 1 else 1., group)
            (checks if 26 <= j < 36 else train).append(sample)
    return camera, train, checks, hashes


def evaluate(pairs):
    rows, targets, lids, errors, estimates = [], [], [], [], []
    for sample, params in pairs:
        p, expected = predict(sample.frames, params)
        rows.append(np.median(p, axis=0))
        targets.append(sample.target)
        lids.append(np.median(sample.frames[:, [2, 5]], axis=0))
        errors.append(np.linalg.norm(p-sample.target, axis=2).mean(axis=0))
        estimates.append(expected.mean(axis=0))
    metrics = g.errors(np.array(rows), np.array(targets), np.array(lids))
    return dict(target_count=len(rows), errors_deg=metrics.tolist(),
                observed_mean_deg=np.mean(errors, axis=0).tolist(),
                forecast_mean_deg=np.mean(estimates, axis=0).tolist(),
                forecast_mae_deg=np.mean(np.abs(np.array(errors)-estimates), axis=0).tolist())


def train(legacy, checks, placements, recovery):
    pooled = legacy + sum(placements, []) + recovery
    folds, held = [], []
    for i, placement in enumerate(placements, 1):
        params = fit([s for s in pooled if s.session != str(i)])
        folds.append(params)
        # Match quick.py's nine scored targets, excluding the startup point.
        held.extend((s, params) for s in placement[1:])
    result = fit(pooled)
    result["folds"] = folds
    result["validation"] = dict(quick=evaluate(held),
                                off_grid=evaluate([(s, result) for s in checks]),
                                recovery=evaluate([(s, folds[2]) for s in recovery]))
    return result


def main(model, series, first, reseated, output):
    base, _ = g.load(model)
    source = g.sha(model)
    camera, legacy, checks, old = read_legacy(model, base, first, reseated)
    groups, recovery, new = read_quick(series, source, camera, base)
    g.require(len(set(old+new)) == 6, "Duplicate capture")
    result = train(legacy, checks, groups, recovery)
    result.update(version=1, diagnostic_only=True, accepted=False,
                  source_sha256=source, camera_sha256=camera, training_sha256=old+new,
                  errors_layout="right, left, combined rows. Median, p90, worst columns.")
    quick.save(output, result)
    print(json.dumps(result["validation"]))


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("model", "series", "first", "reseated", "output"):
        parser.add_argument(name, type=Path)
    main(**vars(parser.parse_args()))
