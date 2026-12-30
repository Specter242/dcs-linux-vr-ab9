"""Train before a refit, then score a new recording without adapting to it."""
import argparse
import hashlib
import json
import os
from pathlib import Path

import numpy as np

import train_gaze as g


def read_session(path, model, base, *, diagnostic_gaps=False):
    meta = json.loads((path / "session.json").read_text())
    g.require(meta["model_verified"] and meta["personalize"] and not meta["diagnostic_only"]
              and meta["source_sha256"] == g.sha(model) and meta["passes"] in (1, 2),
              "Expected a verified personalization session using the current source model")
    blocks = []
    for name in ("result", "result-2")[:meta["passes"]]:
        targets, grid = g.read_pass(path / name, base, diagnostic_gaps=diagnostic_gaps)
        blocks.append((targets, grid, g.sha(path / name / "training.json")))
    return meta["camera_sha256"], blocks


def center_span(centers):
    """Largest pairwise displacement in degrees within a recording, per eye."""
    return np.linalg.norm(centers[:, None] - centers[None, :], axis=-1).max(axis=(0, 1))


def raw_span(grid):
    return center_span(np.array([np.median(g.raw_angles(grid[j]), axis=0)
                                 for j in (0, 25, 36)]))


def fit_stable(base, targets, grids, shift_penalty):
    """Penalize motion within a fixation, across camera shifts and at repeated centers."""
    g.require(len(grids) >= 2, "At least two recordings are needed")
    # Inter-pass offsets are expected. Drift during a pass can instead teach
    # the solver to flatten the response in the direction of the target sweep.
    for i, grid in enumerate(grids, 1):
        span = raw_span(grid)
        g.require(np.all(span <= 2), f"Recording {i} exceeds 2 degrees of center drift "
                  f"(right {span[0]:.2f}, left {span[1]:.2f})")
    initial = g.coefficients(base).T
    weights = []
    for eye in range(2):
        # One vote per training location per pass. The within-block scatter
        # matrix uses per-frame features, independent of the camera cadence.
        samples = [[g.features(b, eye) for b in grid[:25]] for grid in grids]
        means = np.array([[x.mean(axis=0) for x in row] for row in samples])
        x = means.mean(axis=0)
        goal = 2 * np.arctanh(targets[:25, ::-1]/45) * [1, -1 if eye == 0 else 1]
        residual = goal - x @ initial
        mx, my = x.mean(axis=0), residual.mean(axis=0)
        gram = (x - mx).T @ (x - mx)
        g.require(np.trace(gram) > 1e-8, "Constant training features")

        # These penalties act on the new head, not just its difference from
        # the original. All deltas have zero intercept. Never feed the ten
        # off-center check locations into the solver.
        across = (means - x).reshape(-1, x.shape[1])
        variation = across.T @ across / len(grids)
        for row in samples:
            for block in row:
                variation += np.cov(block.T) / len(grids)
        centers = np.stack([g.features(grid[j], eye).mean(axis=0)
                            for grid in grids for j in (0, 25, 36)])
        centers -= centers.mean(axis=0)
        variation += (12 / len(grids)) * centers.T @ centers
        variation += 4 * len(x) * shift_penalty[eye]
        # Keep a ridge prior on the original gaze projection.
        system = gram + variation + np.eye(len(mx)) * (0.003 * np.trace(gram))
        update = np.linalg.solve(system, (x-mx).T @ (residual-my) - variation @ initial)
        update[-1] += my - mx @ update
        weights.append((initial + update).T)
    result = np.asarray(weights, dtype=np.float32)
    g.require(np.isfinite(result).all(), "Nonfinite gaze head")
    return result


def shift_scores(validation, weights):
    original, moved = validation
    delta = g.angles(moved, weights) - g.angles(original, weights)
    error = np.linalg.norm(delta, axis=2)
    return np.percentile(error, [50, 90], axis=0).T


def prepare(model, destination, history, capture):
    import stability
    base, _ = g.load(model)
    records = [read_session(path, model, base) for path in history]
    g.require(records and len({camera for camera, _ in records}) == 1, "Camera mismatch")
    data = [entry for _, blocks in records for entry in blocks]
    source = [digest for _, _, digest in data]
    g.require(len(set(source)) == len(data), "Repeated training recording")
    targets = data[0][0]
    g.require(all(np.array_equal(targets, t) for t, _, _ in data), "Incompatible targets")
    grids = [grid for _, grid, _ in data]
    penalty, validation = stability.learn(model, capture)
    weights = fit_stable(base, targets, grids, penalty)
    old = shift_scores(validation, [g.coefficients(base)] * 2)
    new = shift_scores(validation, weights)
    # These recordings are development data. Center returns contribute to
    # the invariance loss, so report only the remaining ten check locations.
    replay = []
    for grid in grids:
        blocks = grid[26:36]
        lids = np.array([np.median(b[:, [2, 5]], axis=0) for b in blocks])
        predicted = np.array([np.median(g.angles(b, weights), axis=0) for b in blocks])
        original = np.array([np.median(g.raw_angles(b), axis=0) for b in blocks])
        replay.append(dict(original_deg=g.errors(original, targets[26:36], lids).tolist(),
                           trained_deg=g.errors(predicted, targets[26:36], lids).tolist()))
    report = dict(version=1, source_sha256=g.sha(model), camera_sha256=records[0][0],
                  training_sha256=source, targets_deg=targets.tolist(), replay=replay,
                  original_shift_deg=old.tolist(), trained_shift_deg=new.tolist(),
                  shift_pairs=len(validation[0]), shift_passed=bool(np.all(new <= old)),
                  weights=weights.tolist())
    # Verify runtime compatibility without writing a usable model until an
    # independent capture passes every validation check.
    g.export(model, weights)
    g.write(destination / "frozen.json", json.dumps(report, allow_nan=False, indent=2).encode())
    print("Training finished. A new headset fit is required for validation.")


def load_frozen(path, model, camera):
    obj = json.loads(path.read_text())
    g.require(obj["version"] == 1 and obj["source_sha256"] == g.sha(model)
              and obj["camera_sha256"] == camera, "Source model or camera changed")
    weights = np.asarray(obj["weights"], dtype=np.float32)
    g.require(weights.shape == (2, 2, 107) and np.isfinite(weights).all(), "Invalid weights")
    return obj, weights


def validate(model, run, frozen):
    base, _ = g.load(model)
    camera, data = read_session(run, model, base, diagnostic_gaps=True)
    obj, weights = load_frozen(frozen, model, camera)
    checks = []
    seen = set(obj["training_sha256"])
    for targets, grid, digest in data:
        g.require(digest not in seen, "Validation must use an independent recording")
        seen.add(digest)
        g.require(np.array_equal(targets, obj["targets_deg"]), "Target grid changed")
        checks.append(g.evaluate(targets, grid, weights, 0))
    passed = obj["shift_passed"] and all(check["accepted"] for check in checks)
    report = dict(accepted=passed, checks=checks, frozen_sha256=g.sha(frozen),
                  shift_passed=obj["shift_passed"], source_sha256=g.sha(model))
    if passed:
        blob = g.export(model, weights)
        report["candidate_sha256"] = hashlib.sha256(blob).hexdigest()
        g.write(run / "gaze-candidate.onnx", blob)
    g.write(run / "gaze-report.json", json.dumps(report, allow_nan=False, indent=2).encode())
    print("Refit passed. Candidate saved for review." if passed else
          "Refit validation failed. No candidate saved.")


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("model", type=Path)
    parser.add_argument("destination", type=Path)
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--history", type=Path, nargs="+")
    group.add_argument("--verify", type=Path)
    parser.add_argument("--capture", type=Path)
    args = parser.parse_args()
    if args.verify:
        validate(args.model, args.destination, args.verify)
    else:
        g.require(args.capture is not None, "Supply the legacy gaze recording")
        prepare(args.model, args.destination, args.history, args.capture)
