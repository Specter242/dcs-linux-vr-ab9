"""Synthetic capture and replay tests. No camera or personal model needed."""
import json
import tempfile
import unittest
from pathlib import Path

import numpy as np

import wink_fit as wf


def capture(n, *, recovery=True):
    # Lids are ambiguous on down-gaze. Distinct per-eye activations carry
    # closure, and an optional separate feature marks post-wink distortion.
    def window(ms, cue=None, down=False):
        row = np.zeros(wf.WIDTH)
        row[1] = .5 + n * .01
        row[[2, 5]] = .35 if down else .1
        if cue is not None:
            row[10] = 2 if recovery and cue % 2 else 0
            if cue % 4 == 0:
                row[112] = 3
            elif cue % 4 == 2:
                row[6] = 3
        return [row.tolist() for _ in ms]

    targets = [(0, 0), (8, 0), (16, 12), (16, -17), (0, -9),
               (0, 0), (-16, 12), (-16, -17), (-8, 0), (0, 0)]
    times = [list(range(0, d, 60)) for d in [2000] + [900]*9]
    grid = [window(ms, down=y < 0) for ms, (_, y) in zip(times, targets)]
    cms = [list(range(0, 1500, 100)) for _ in range(8 if n == 3 else 0)]
    cues = [window(ms, i) for i, ms in enumerate(cms)]
    rms = list(range(0, 20000, 200)) if n == 3 else []
    return dict(placement=n, targets_deg=targets, grid_ms=times, grid=grid,
                cues=cues, cues_ms=cms, transitions=[window(ms) for ms in cms],
                transitions_ms=cms, recovery_ms=rms, recovery=window(rms, 7))


def records(**kwargs):
    return [wf.recording(capture(i, **kwargs), i) for i in (1, 2, 3)]


class WinkFit(unittest.TestCase):
    def test_original_units_order_and_independence(self):
        data = records()
        result = wf.evaluate(data)
        weights = np.array(result["wink_weights"])
        self.assertEqual(weights.shape, (2, 223))
        self.assertEqual(len(result["recovery_weights"]), 223)
        for f, expected in zip(data[2]["cues"][4:], wf.LABELS):
            score = weights @ np.r_[f[0], 1]
            self.assertEqual((score >= .5).astype(int).tolist(), expected)
        for i in (0, 1):
            other = 1 - i
            ix = np.r_[3*other:3*other+3, 6+106*other:112+106*other, 218+2*other:220+2*other]
            self.assertTrue((weights[i, ix] == 0).all())
        self.assertEqual(result["metrics"]["grid"][0]["downward"]["above_threshold"], [0, 0, 0])

    def test_holdouts_never_change_weights(self):
        data = records()
        first = wf.evaluate(data)
        for f in [*data[2]["cues"][4:], *data[2]["transitions"], data[2]["recovery"],
                  *data[0]["grid"], *data[1]["grid"]]:
            f[:, 6] += .15
            f[:, 10] -= .03
        second = wf.evaluate(data)
        for name in ("wink_weights", "recovery_weights"):
            self.assertEqual(first[name], second[name])
        with self.assertRaisesRegex(ValueError, "only the first"):
            wf.fit(data[2]["grid"], data[2]["cues"])

    def test_failure_is_not_a_reason_to_fit_on_holdouts(self):
        data = records()
        data[2]["cues"][4][:] = data[2]["cues"][5]
        with self.assertRaisesRegex(ValueError, "prompt 5"):
            wf.evaluate(data)
        data = records()
        data[0]["grid"][3][:, 112] = 3
        with self.assertRaisesRegex(ValueError, "placement 1 downward"):
            wf.evaluate(data)
        self.assertNotIn("recovery_weights", wf.evaluate(records(recovery=False)))

    def test_malformed_inputs(self):
        for key, bad in (("grid", [0.] * 218), ("cues", [float("nan")] * 222),
                         ("transitions", [1e30] * 222)):
            d = capture(3)
            d[key][0][0] = bad
            with self.assertRaises(ValueError):
                wf.recording(d, 3)
        d = capture(3)
        d["recovery_ms"][3] += 400
        with self.assertRaises(ValueError):
            wf.recording(d, 3)

    def test_private_export_verifies_recording_integrity(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            cfg = dict(version=1, diagnostic_only=True, source_sha256="source", camera_sha256="camera")
            candidates = root / "candidates.json"
            candidates.write_text(json.dumps(cfg))
            versions = dict(candidates=wf.digest(candidates.read_bytes()), tracker="a",
                            capture="b", program="c")
            for i in (1, 2, 3):
                path = root / str(i) / "result"
                path.mkdir(parents=True)
                session = dict(cfg, diagnostic_only=False, model_verified=True, personalize=True,
                               passes=1, placement=i, tracker_sha256="a", capture_sha256="b",
                               calibrator_sha256="c")
                (path.parent / "session.json").write_text(json.dumps(session))
                source = path / "training.json"
                source.write_text(json.dumps(capture(i)))
                row = dict(result=str(path), versions=versions, sha256=wf.digest(source.read_bytes()))
                (root / f"placement-{i}.json").write_text(json.dumps(row))
            output = root / "test.json"
            wf.export(root, output)
            self.assertEqual(output.stat().st_mode & 0o077, 0)
            self.assertEqual(json.loads(output.read_text())["source_sha256"], "source")
            with self.assertRaises(FileExistsError):
                wf.export(root, output)
            source.write_text(source.read_text() + "\n")
            with self.assertRaisesRegex(ValueError, "Changed recording"):
                wf.load(root)


if __name__ == "__main__":
    unittest.main()
