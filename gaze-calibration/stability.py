"""Estimate sensitivity to translations of the camera crop, without saving images."""
from itertools import batched, islice
from pathlib import Path

import numpy as np

import legacy_data
import train_gaze as gaze


def _shift(batch, axis, pixels):
    # NCHW. Translate all four time steps and both eyes together; never wrap.
    size = batch.shape[axis]
    indices = np.clip(np.arange(size) - pixels, 0, size - 1)
    return np.take(batch, indices, axis=axis)


def learn(model_path: Path, capture: Path) -> tuple[np.ndarray, np.ndarray]:
    """Return two 107x107 second moments and held-out [before, after] probe rows.

    For an output projection w, w.T @ penalty @ w is the mean squared
    change in its logit. The intercept cancels in every feature difference.
    """
    # Count usable windows first so rejected records cannot move the split.
    # Re-decode rather than keeping an entire eye recording resident.
    total = sum(1 for _ in legacy_data._examples(capture))
    split = 3 * total // 4
    if split + 3 >= total:
        raise ValueError("Insufficient independent windows for shift validation")

    probe = gaze.session(gaze.probe_model(model_path))
    name = probe.get_inputs()[0].name

    def infer(batch):
        out = probe.run(None, {name: batch})[0]
        if out.shape != (len(batch), 218) or not np.isfinite(out).all():
            raise ValueError("Invalid gaze feature output")
        return out

    # Each input contains four consecutive frames. Purge the three
    # overlapping windows at the boundary, then take disjoint inputs.
    # Exhaust the training slice before iterating validation on this stream.
    images = (image for _, image in legacy_data._examples(capture))
    train = islice(images, 0, split, 8)
    held_out = islice(images, 3, total - split, 4)

    penalty = np.zeros((2, 107, 107), dtype=np.float64)
    validation = []
    count = 0
    for training, windows in ((True, train), (False, held_out)):
        for group in batched(windows, 16):
            batch = np.stack(group)
            before = infer(batch)
            for axis in (2, 3):
                for pixels in (-4, -2, 2, 4):
                    after = infer(_shift(batch, axis, pixels))
                    if training:
                        for eye in (0, 1):
                            delta = gaze.features(after, eye) - gaze.features(before, eye)
                            penalty[eye] += delta.T @ delta
                        count += len(batch)
                    else:
                        validation.append(np.stack((before, after)))
    if not count or not validation:
        raise ValueError("Missing alignment training or validation data")
    return penalty / count, np.concatenate(validation, axis=1)
