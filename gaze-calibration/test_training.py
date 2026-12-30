"""Exercise the installed model offline. No camera, tracker, or user settings writes."""
import json
import os
from pathlib import Path
import tempfile
import unittest

import numpy as np

import train_gaze as g


class Training(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.path = Path(os.environ["DCS_TEST_MODEL"])
        cls.base = g.load(cls.path)[0]
        cls.w = g.coefficients(cls.base)
        cls.targets = np.array([[0., 0.]] + [[x, y] for y in (-17, -9, 0, 5, 12)
                                             for x in (-16, -8, 0, 8, 16) if x or y]
                               + [[0., 0.]] + [[x, y] for y in (-13, 7)
                                                for x in (-14, -6, 1, 6, 14)] + [[0., 0.]])

    def simulate(self, shift):
        # Invert just the output projection for a synthetic, known angular bias.
        x = np.zeros((len(self.targets), 218))
        for i in range(2):
            xy = (self.targets + shift).copy()
            if i == 0:
                xy[:, 0] *= -1
            logits = 2 * np.arctanh(xy[:, ::-1]/45)
            x[:, 6+106*i:112+106*i] = (logits-self.w[:, -1]) @ np.linalg.pinv(self.w[:, :-1].T)
        x[:, [1, 0, 4, 3]] = np.tile((self.targets+shift)/90+0.5, 2)
        return x

    def test_lid_weighting(self):
        points = np.array([[[10., 10.], [0., 0.]]])
        result = g.errors(points, np.zeros((1, 2)), np.array([[0., 0.35]]))
        self.assertAlmostEqual(result[2, 0], np.hypot(6.75, 10/1.65))

    def test_expression_probe(self):
        probe = g.probe_model(self.path, expressions=True)
        g.verify_probe(self.base, probe, expressions=True)
        with self.assertRaises(ValueError):
            g.verify_probe(self.base, probe)

    def test_probe_and_export(self):
        g.verify_probe(self.base, g.probe_model(self.path))
        x = self.simulate([2, -3])
        w = g.fit(self.base, self.targets[:25], x[:25])
        self.assertLess(np.max(np.abs(g.angles(x, w)-self.targets[:, None, :])), 1.)
        self.assertTrue(g.export(self.path, w))
        x[:, 0] += 0.1
        with self.assertRaises(AssertionError):
            g.fit(self.base, self.targets, x)

    def test_held_out_session(self):
        for opposite in [False, True]:
            with tempfile.TemporaryDirectory() as d:
                run = Path(d)
                meta = dict(model_verified=True, source_sha256=g.sha(self.path), passes=2)
                (run / "session.json").write_text(json.dumps(meta))
                for second in (False, True):
                    path = run / ("result-2" if second else "result")
                    path.mkdir()
                    frames = self.simulate([-3, 2] if second and opposite else [2, -3])
                    capture = dict(targets_deg=self.targets.tolist(), training_targets=25,
                                   grid=[[row.tolist()]*18 for row in frames])
                    (path / "training.json").write_text(json.dumps(capture))
                g.train(self.path, run)
                report = json.loads((run / "gaze-report.json").read_text())
                self.assertTrue(report["checks"][0]["accepted"])
                self.assertEqual(report["accepted"], not opposite)
                self.assertEqual((run / "gaze-candidate.onnx").exists(), not opposite)
                meta["source_sha256"] = "wrong"
                (run / "session.json").write_text(json.dumps(meta))
                with self.assertRaises(ValueError):
                    g.train(self.path, run)

    def test_reject_drift_before_training(self):
        with tempfile.TemporaryDirectory() as d:
            run = Path(d)
            meta = dict(model_verified=True, source_sha256=g.sha(self.path), passes=1)
            (run / "session.json").write_text(json.dumps(meta))
            (run / "result").mkdir()
            frames = self.simulate([0, 0])
            frames[-1] = self.simulate([0, 3])[-1]
            data = dict(targets_deg=self.targets.tolist(), training_targets=25,
                        grid=[[row.tolist()]*16 for row in frames])
            (run / "result/training.json").write_text(json.dumps(data))
            with self.assertRaisesRegex(ValueError, "center drift"):
                g.train(self.path, run)
            self.assertFalse((run / "gaze-candidate.onnx").exists())

    def test_no_gain_and_center_drift(self):
        for shift in (0, 6):
            x = self.simulate([0, 0])
            x[-1] = self.simulate([0, shift])[-1]
            blocks = [np.tile(row, (20, 1)) for row in x]
            result = g.evaluate(self.targets, blocks, [self.w, self.w], 25)
            self.assertFalse(result["accepted"])
            if shift:
                self.assertIn("center span exceeds 2 degrees", result["reasons"])


if __name__ == "__main__":
    unittest.main()
