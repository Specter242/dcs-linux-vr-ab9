"""Replay Baballonia's legacy positional recording on a local feature probe."""

from collections import deque
from io import BytesIO
from struct import Struct

import numpy as np
import onnxruntime as ort
from PIL import Image

# Baballonia.CaptureBin.IO.CaptureFrameHeader (packed, little-endian).
_HEADER = Struct("<16f3Q3I")
_GAZE = (1 << 30) | (1 << 20) | 1  # good data, version 1, gaze routine


def _plane(jpeg):
    with Image.open(BytesIO(jpeg)) as image:
        if image.format != "JPEG" or image.mode != "L" or image.size != (128, 128):
            raise ValueError("Expected a transformed 128x128 grayscale eye JPEG")
        pixels = np.asarray(image)
    # Match ImageCollector's OpenCV EqualizeHist. Pillow's equalize uses
    # a different histogram mapping. Reject completely flat captures.
    hist = np.bincount(pixels.ravel(), minlength=256)
    first = np.flatnonzero(hist)[0]
    count = pixels.size - hist[first]
    if not count:
        raise ValueError("Empty eye image")
    lut = np.cumsum(hist) - hist[first]
    lut = np.rint(lut.astype(np.float32) * np.float32(255.0 / count))
    return lut[pixels] * np.float32(1.0 / 255.0)


def _examples(path):
    history = deque(maxlen=4)
    previous = None
    with path.open("rb") as stream:
        while header := stream.read(_HEADER.size):
            if len(header) != _HEADER.size:
                raise ValueError("Truncated capture header")
            values = _HEADER.unpack(header)
            pitch, yaw, distance = values[:3]
            time, left, right, flags, n, m = values[16:]
            if max(n, m) > 1 << 20:
                raise ValueError("Oversized eye JPEG")
            data = stream.read(n + m)
            if len(data) != n + m:
                raise ValueError("Truncated eye JPEG")
            if previous is not None and not 20 <= time - previous <= 100:
                history.clear()
            previous = time
            # Old labels store lid *openness*. Do not concatenate temporal
            # windows across blink records, corrupt frames or clock gaps.
            if (
                flags & _GAZE != _GAZE
                or values[9:11] != (1.0, 1.0)
                or not 0 < distance < 100
                or not (abs(pitch) <= 45 and abs(yaw) <= 45)
                or max(abs(time - left), abs(time - right)) > 20
            ):
                history.clear()
                continue
            try:
                # FrameCollector already reversed the two camera halves.
                pair = (_plane(data[:n]), _plane(data[n:]))
            except (OSError, ValueError):
                history.clear()
                continue
            history.appendleft(pair)
            if len(history) == 4:
                # The original overlay's unified yaw is positive to the left.
                # Keep the newest frame's label, in OpenXR right/up degrees.
                yield (-yaw, pitch), np.stack([plane for pair in history for plane in pair])


def extract(path, probe):
    """Return chronological XY targets in degrees and [6 outputs, R106, L106].

    Leave at least three rows between training and validation splits so that
    their overlapping four-frame windows share no camera images.
    """
    options = ort.SessionOptions()
    options.intra_op_num_threads = 2
    options.inter_op_num_threads = 1
    session = ort.InferenceSession(str(probe), options, providers=["CPUExecutionProvider"])
    name = session.get_inputs()[0].name
    targets, features = [], []
    batch = []

    def flush():
        result = session.run(None, {name: np.stack(batch)})[0]
        if result.shape != (len(batch), 218) or not np.isfinite(result).all():
            raise ValueError("Invalid gaze probe output")
        features.append(result)
        batch.clear()

    for target, image in _examples(path):
        targets.append(target)
        batch.append(image)
        if len(batch) == 16:
            flush()
    if batch:
        flush()
    if not targets:
        raise ValueError("No complete gaze windows in recording")
    return np.asarray(targets, dtype=np.float32), np.concatenate(features)
