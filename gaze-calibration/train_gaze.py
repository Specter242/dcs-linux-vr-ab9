"""Local final-layer training for Baballonia's four-frame Beyond gaze model."""
import argparse
import hashlib
import json
import os
from pathlib import Path

import numpy as np
import onnx
import onnxruntime as ort
from onnx import helper, numpy_helper

# Output order in Baballonia's inference runner. The right tower flips yaw.
SLOTS = [0, 1, 2, 6, 7, 8]
EYES = ["right", "left"]
WEIGHT = "tower.gaze.fc_gaze.weight"
BIAS = "tower.gaze.fc_gaze.bias"


def require(ok, message):
    if not ok:
        raise ValueError(message)


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def write(path, data):
    with path.open("xb") as f:
        f.write(data)


def load(path):
    model = onnx.load(path, load_external_data=False)
    names = json.loads({p.key: p.value for p in model.metadata_props}["blendshape_names"])
    require([names[i] for i in SLOTS] == [eye+"Eye"+axis for eye in EYES
                                         for axis in ("Y", "X", "Lid")],
            "Unrecognized output order")
    nodes = {n.output[0]: n for n in model.graph.node}
    heads = [nodes[f"/gaze/fc_gaze{suffix}/Gemm_output_0"] for suffix in ("_1", "")]
    for n in heads:
        require(n.op_type == "Gemm" and list(n.input)[1:] == [WEIGHT, BIAS]
                and any(a.name == "transB" and a.i == 1 for a in n.attribute),
                "Expected the shared 106-feature gaze head")
    return model, heads


def session(model):
    options = ort.SessionOptions()
    options.intra_op_num_threads = 1
    options.inter_op_num_threads = 1
    return ort.InferenceSession(model.SerializeToString(), options, providers=["CPUExecutionProvider"])


def expression_slots(model):
    names = json.loads({p.key: p.value for p in model.metadata_props}["blendshape_names"])
    requested = [eye+"Eye"+shape for eye in EYES for shape in ("Squint", "Widen")]
    require(all(names.count(key) == 1 for key in requested), "Missing or ambiguous wink outputs")
    return [names.index(key) for key in requested]


def probe_model(path, *, expressions=False):
    model, heads = load(path)
    graph = model.graph
    # The isolated collector expects six raw angles/lids followed by both
    # gaze embeddings in the very same packet. No images or extra inference.
    graph.initializer.append(numpy_helper.from_array(np.asarray(SLOTS, dtype=np.int64), "dcs_slots"))
    parts = ["dcs_raw", *(n.input[0] for n in heads)]
    if expressions:
        indices = np.asarray(expression_slots(model), dtype=np.int64)
        graph.initializer.append(numpy_helper.from_array(indices, "dcs_lid_slots"))
        graph.node.append(helper.make_node("Gather", [graph.output[0].name, "dcs_lid_slots"],
                                           ["dcs_lids"], axis=1))
        parts.append("dcs_lids")
    graph.node.extend([
        helper.make_node("Gather", [graph.output[0].name, "dcs_slots"], ["dcs_raw"], axis=1),
        helper.make_node("Concat", parts, ["training"], axis=1)
    ])
    del graph.output[:]
    graph.output.append(helper.make_tensor_value_info("training", onnx.TensorProto.FLOAT,
                                                     ["batch_size", 222 if expressions else 218]))
    # Suppress named-output remapping on this temporary graph only.
    del model.metadata_props[:]
    onnx.checker.check_model(model)
    return model


def coefficients(model):
    initial = {v.name: numpy_helper.to_array(v) for v in model.graph.initializer}
    return np.column_stack((initial[WEIGHT], initial[BIAS])).astype(np.float64)


def features(frames, eye):
    return np.column_stack((frames[:, 6+106*eye:112+106*eye], np.ones(len(frames))))


def angles(frames, weights):
    result = []
    for i in range(2):
        logits = features(frames, i) @ weights[i].T
        xy = 45 * np.tanh(logits[:, ::-1] / 2)
        if i == 0:
            xy[:, 0] *= -1
        result.append(xy)
    return np.stack(result, axis=1)


def raw_angles(frames):
    return (frames[:, [1, 0, 4, 3]].reshape(-1, 2, 2)-0.5)*90


def verify_probe(base, probe, *, expressions=False):
    original = session(base)
    tapped = session(probe)
    weights = [coefficients(base)] * 2
    for x in inputs():
        expected = original.run(None, {"input": x})[0]
        data = tapped.run(None, {"input": x})[0]
        np.testing.assert_allclose(data[:, :6], expected[:, SLOTS], atol=2e-6)
        require(data.shape == (1, 222 if expressions else 218), "Wrong probe frame width")
        if expressions:
            np.testing.assert_allclose(data[:, 218:], expected[:, expression_slots(base)], atol=2e-6)
        np.testing.assert_allclose(angles(data, weights), raw_angles(data), atol=0.0001)


def inputs():
    rng = np.random.default_rng(28)
    for _ in range(3):
        yield rng.random((1, 8, 128, 128), dtype=np.float32)


def fit(base, targets, frames, sample_weight=None):
    """Solve a ridge update to the original gaze logits for each eye separately."""
    initial = coefficients(base)
    weights = [initial, initial]
    require(len(frames) >= 25 and np.isfinite(frames).all(), "Incomplete gaze features")
    require(np.max(np.abs(targets)) < 45, "Target outside model range")
    # Also catches wrong tower ordering and accidental use of another model.
    np.testing.assert_allclose(angles(frames, weights), raw_angles(frames), atol=0.001)
    mass = np.ones(len(frames)) if sample_weight is None else sample_weight
    mass = mass / mass.sum()
    result = []
    for i in range(2):
        x = features(frames, i)
        goal = targets[:, ::-1].astype(float) / 45
        if i == 0:
            goal[:, 1] *= -1
        residual = 2 * np.arctanh(goal) - x @ initial.T
        # Centering avoids penalizing a constant angular bias. Scale the
        # penalty by total feature variance, independent of camera cadence.
        mx = mass @ x[:, :-1]
        my = mass @ residual
        centered = x[:, :-1] - mx
        cov = (centered.T * mass) @ centered
        require(np.trace(cov) > 1e-8, "No gaze feature variation")
        penalty = 0.015 * np.trace(cov)
        delta = np.linalg.solve(cov + penalty * np.eye(106),
                                (centered.T * mass) @ (residual - my))
        result.append(initial + np.vstack((delta, my - mx @ delta)).T)
    return np.array(result, dtype=np.float32)


def export(path, weights):
    model, heads = load(path)
    for node, w, eye in zip(heads, weights, EYES):
        for k, value in enumerate((w[:, :-1], w[:, -1]), 1):
            name = f"dcs_{eye}_{k}"
            model.graph.initializer.append(numpy_helper.from_array(value, name))
            node.input[k] = name
    for tensor in list(model.graph.initializer):
        if tensor.name in (WEIGHT, BIAS):
            model.graph.initializer.remove(tensor)
    onnx.checker.check_model(model)
    # Verify exported graph, including original output order and all non-gaze
    # channels. Never add the diagnostic feature output to a deployment graph.
    old = session(load(path)[0])
    probe = session(probe_model(path))
    new = session(model)
    for x in inputs():
        raw = old.run(None, {"input": x})[0]
        features_in = probe.run(None, {"input": x})[0]
        changed = new.run(None, {"input": x})[0]
        np.testing.assert_allclose(raw[:, [2, 3, 4, 5, 8, 9, 10, 11]],
                                   changed[:, [2, 3, 4, 5, 8, 9, 10, 11]], atol=1e-5)
        np.testing.assert_allclose(raw_angles(changed[:, SLOTS]),
                                   angles(features_in, weights), atol=0.0001)
    return model.SerializeToString()


def errors(predictions, targets, lids):
    # Mirror the tracker's steady-state blend before temporal smoothing.
    # Rows: right, left, combined. Columns: median, p90, worst.
    a, b = predictions.transpose(1, 0, 2)
    c, d = lids.T
    yaw = ((1-c+d)*a[:, 0] + (1-d+c)*b[:, 0]) / 2
    pitch = ((1-c)*a[:, 1] + (1-d)*b[:, 1]) / (2-c-d)
    pts = np.stack((a, b, np.column_stack((yaw, pitch))), axis=1)
    distance = np.linalg.norm(pts - targets[:, None, :], axis=2)
    return np.stack([np.median(distance, axis=0),
                     np.quantile(distance, 0.9, axis=0, method="inverted_cdf"),
                     distance.max(axis=0)], axis=1)


def legacy(model, capture, dest):
    from legacy_data import extract
    base, _ = load(model)
    probe = probe_model(model)
    verify_probe(base, probe)
    path = dest / "probe.onnx"
    write(path, probe.SerializeToString())
    try:
        targets, frames = extract(capture, path)
    finally:
        path.unlink()
    split = int(len(frames) * 0.75)
    require(len(frames) - split >= 50, "Too few examples")
    weights = fit(base, targets[:split], frames[:split])
    # Purge three frames between splits because each window includes 4 frames.
    x, y = frames[split+3:], targets[split+3:]
    raw = errors(raw_angles(x), y, x[:, [2, 5]])
    trained = errors(angles(x, weights), y, x[:, [2, 5]])
    report = dict(source_sha256=sha(model), training=split, evaluation=len(x),
                  raw_deg=raw.tolist(), retrained_deg=trained.tolist(),
                  accepted=False, reason="Historical data already used by the base model. Offline only.")
    write(dest / "historical-only.onnx", export(model, weights))
    write(dest / "report.json", json.dumps(report, indent=2).encode())
    print(json.dumps(report))


def read_pass(folder, base, *, diagnostic_gaps=False):
    capture = json.loads((folder / "training.json").read_text())
    targets = np.asarray(capture["targets_deg"], dtype=float)
    n = capture["training_targets"]
    require(n == 25 and targets.shape == (37, 2) and len(capture["grid"]) == 37
            and np.isfinite(targets).all() and np.max(np.abs(targets)) <= 20
            and np.all(targets[[0, n, -1]] == 0), "Unexpected target grid")
    grid = []
    for block in capture["grid"]:
        frames = np.asarray(block, dtype=float)
        require(frames.ndim == 2 and frames.shape[1] == 218 and np.isfinite(frames).all(),
                "Invalid gaze block")
        # Keep this independent of wink training. Use identical frames to
        # evaluate original and updated heads. Never fit on the cue windows.
        opened = frames[(frames[:, [2, 5]] <= 0.35).all(axis=1)]
        if len(opened) < max(15, 0.6 * len(frames)):
            require(diagnostic_gaps, "Insufficient open-eye coverage")
            # Keep this target's place so refit validation can report exactly
            # what was missed. Never use these data to fit or approve a model.
            grid.append(None)
            continue
        np.testing.assert_allclose(angles(opened, [coefficients(base)] * 2),
                                   raw_angles(opened), atol=0.001)
        grid.append(opened)
    return targets, grid


def center_span(centers):
    """Largest pairwise displacement in degrees within a recording, per eye."""
    return np.linalg.norm(centers[:, None] - centers[None, :], axis=-1).max(axis=(0, 1))


def raw_span(grid):
    return center_span(np.array([np.median(raw_angles(grid[j]), axis=0)
                                 for j in (0, 25, 36)]))


def evaluate(targets, grid, weights, start):
    missing = [i+1 for i, block in enumerate(grid) if block is None]
    reasons = ["insufficient open-eye coverage"] if missing else []
    if missing:
        require(start == 0, "Incomplete grid outside refit validation")
        if any(i in missing for i in (1, 26, 37)):
            return dict(accepted=False, reasons=reasons, evaluated_targets=0,
                        missing_targets=missing)
        targets = targets[[block is not None for block in grid]]
        grid = [block for block in grid if block is not None]
    center_indices = np.flatnonzero((targets == 0).all(axis=1))
    require(len(center_indices) == 3, "Expected three center readings")
    lids = np.array([np.median(b[:, [2, 5]], axis=0) for b in grid[start:]])

    def summarize(predict):
        estimates, scatter = [], []
        for block in grid:
            pred = predict(block)
            center = np.median(pred, axis=0)
            estimates.append(center)
            scatter.append(np.quantile(np.linalg.norm(pred-center, axis=2), 0.90,
                                       axis=0, method="inverted_cdf"))
        centers = np.asarray(estimates)[center_indices]
        span = center_span(centers)
        return (errors(np.asarray(estimates)[start:], targets[start:], lids),
                span, np.asarray(scatter))
    before, drift, noise = summarize(raw_angles)
    after, new_drift, new_noise = summarize(lambda f: angles(f, weights))
    if np.any(new_drift > 2):
        reasons.append("center span exceeds 2 degrees")
    if np.any(after[:, 1] > 3) or np.any(after[:, 2] > 5):
        reasons.append("held-out errors exceed limits")
    if np.any(after[:, :2] > before[:, :2] + 0.15) or after[2, 0] + 0.25 > before[2, 0]:
        reasons.append("insufficient improvement or regression")
    if np.any(np.quantile(new_noise, .90, axis=0) > 3) or np.any(
            np.median(new_noise, axis=0) > np.median(noise, axis=0) + 0.15):
        reasons.append("unstable fixation estimates")
    return dict(accepted=not reasons, reasons=reasons, evaluated_targets=len(grid)-start,
                missing_targets=missing,
                raw_deg=before.tolist(), retrained_deg=after.tolist(),
                center_span_deg=drift.tolist(), retrained_center_span_deg=new_drift.tolist(),
                fixation_p90_deg=new_noise.tolist())


def train(path, run):
    metadata = json.loads((run / "session.json").read_text())
    require(metadata["model_verified"] and metadata["source_sha256"] == sha(path)
            and metadata["passes"] in (1, 2), "Training model or session mismatch")
    base, _ = load(path)
    targets, grid = read_pass(run / "result", base)
    require(np.all(raw_span(grid) <= 2), "Training recording exceeds 2 degrees of center drift")
    # Each target gets equal weight regardless of delivered frame count.
    x = np.concatenate(grid[:25])
    y = np.repeat(targets[:25], [len(b) for b in grid[:25]], axis=0)
    mass = np.concatenate([np.full(len(b), 1/len(b)) for b in grid[:25]])
    weights = fit(base, y, x, mass)
    checks = [evaluate(targets, grid, weights, 25)]
    if metadata["passes"] == 2:
        second, more = read_pass(run / "result-2", base)
        require(np.array_equal(targets, second), "Second target grid differs")
        checks.append(evaluate(second, more, weights, 0))
    accepted = all(item["accepted"] for item in checks)
    report = dict(source_sha256=metadata["source_sha256"], training_examples=len(x),
                  accepted=accepted, checks=checks)
    if accepted:
        data = export(path, weights)
        report["candidate_sha256"] = hashlib.sha256(data).hexdigest()
        write(run / "gaze-candidate.onnx", data)
    write(run / "gaze-report.json", json.dumps(report, indent=2, allow_nan=False).encode())
    print("Gaze candidate saved for review." if accepted else "Gaze checks failed. No model saved.")


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["probe", "probe-quick", "train", "legacy"])
    parser.add_argument("model", type=Path)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--capture", type=Path)
    args = parser.parse_args()
    if args.action in ("probe", "probe-quick"):
        extra = args.action == "probe-quick"
        probe = probe_model(args.model, expressions=extra)
        verify_probe(load(args.model)[0], probe, expressions=extra)
        write(args.directory / "probe.onnx", probe.SerializeToString())
    elif args.action == "train":
        try:
            train(args.model, args.directory)
        except (ValueError, AssertionError, np.linalg.LinAlgError) as error:
            reason = str(error).splitlines()
            detail = next((line for line in reason if line), "Feature verification failed")
            write(args.directory / "gaze-report.json",
                  json.dumps(dict(accepted=False, reason=detail)).encode())
            print(f"Gaze training rejected. {detail}")
    else:
        require(args.capture is not None, "Specify the historical gaze.bin")
        legacy(args.model, args.capture, args.directory)


if __name__ == "__main__":
    main()
