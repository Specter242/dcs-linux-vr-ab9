"""Test alignment learning and the separation of training from verification."""
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import numpy as np

import reseat
import test_training as fixture
import train_gaze as g


class Refit(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        fixture.Training.setUpClass()
        cls.example = fixture.Training()

    def capture(self, d, shift):
        d.mkdir()
        meta = dict(source_sha256=g.sha(self.example.path), model_verified=True,
                    passes=1, camera_sha256="fast", personalize=True, diagnostic_only=False)
        (d / "session.json").write_text(json.dumps(meta))
        (d / "result").mkdir()
        frames = self.example.simulate(shift)
        data = dict(training_targets=25, targets_deg=self.example.targets.tolist(),
                    grid=[[row.tolist()]*16 for row in frames])
        (d / "result/training.json").write_text(json.dumps(data))
        return d

    def test_shift_learning_excludes_check_points(self):
        bases = self.example.base
        a = self.example.simulate([1., 2.])
        b = self.example.simulate([1., 3.])
        grids = [[np.tile(x, (16, 1)) for x in m] for m in [a, b]]
        penalty = np.zeros((2, 107, 107))
        fixed = reseat.fit_stable(bases, self.example.targets, grids, penalty)
        for grid in grids:
            for block in grid[26:36]:
                block[:, 6:] += 500.
        np.testing.assert_array_equal(fixed, reseat.fit_stable(
            bases, self.example.targets, grids, penalty))
        with self.assertRaises(ValueError):
            reseat.fit_stable(bases, self.example.targets, grids[:1], penalty)

    def test_independent_validation(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            model = self.example.path
            a = self.capture(root / "a", [2., -3.])
            b = self.capture(root / "b", [2.1, -2.9])
            near = self.capture(root / "near", [2.2, -3.1])
            far = self.capture(root / "far", [-6., 7.])
            validation = np.stack([self.example.simulate([2., -3.])]*2)
            with patch("stability.learn", return_value=(np.zeros((2, 107, 107)), validation)):
                with self.assertRaises(ValueError):
                    reseat.prepare(model, root, [a, a], None)
                reseat.prepare(model, root, [a, b], None)
            frozen = root / "frozen.json"
            checksum = g.sha(frozen)
            with self.assertRaises(ValueError):
                reseat.validate(model, a, frozen)
            with self.assertRaises(ValueError):
                reseat.load_frozen(frozen, model, "different camera")
            # Even a near-perfect fit cannot pass with a missing target.
            for idx in (24, 25):
                gap = self.capture(root / f"gap-{idx}", [2., -3.])
                path = gap / "result/training.json"
                capture = json.loads(path.read_text())
                for row in capture["grid"][idx]:
                    row[5] = 0.9
                path.write_text(json.dumps(capture))
                with self.assertRaises(ValueError):
                    g.read_pass(gap / "result", self.example.base)
                reseat.validate(model, gap, frozen)
                result = json.loads((gap / "gaze-report.json").read_text())
                self.assertFalse(result["accepted"])
                self.assertFalse((gap / "gaze-candidate.onnx").exists())
                self.assertEqual(result["checks"][0]["missing_targets"], [idx+1])
                self.assertEqual(result["checks"][0]["evaluated_targets"], 36 if idx == 24 else 0)
            for run, expected in [(near, True), (far, False)]:
                reseat.validate(model, run, frozen)
                result = json.loads((run / "gaze-report.json").read_text())
                self.assertEqual(result["accepted"], expected)
                self.assertEqual(result["checks"][0]["evaluated_targets"], 37)
                self.assertEqual((run / "gaze-candidate.onnx").exists(), expected)
                self.assertEqual(g.sha(frozen), checksum)

    def test_rejects_mid_pass_drift_even_when_the_last_center_recovers(self):
        def grid(shift):
            return [np.tile(x, (16, 1)) for x in self.example.simulate(shift)]
        a, b = grid([0., 0.]), grid([0., 6.])
        penalty = np.zeros((2, 107, 107))
        # A stable change between placements is allowed.
        reseat.fit_stable(self.example.base, self.example.targets, [a, b], penalty)
        b[25] = grid([0., 1.])[25]
        with self.assertRaisesRegex(ValueError, "Recording 2 exceeds"):
            reseat.fit_stable(self.example.base, self.example.targets, [a, b], penalty)


if __name__ == "__main__":
    unittest.main()
