"""Short checks use synthetic placements and the selected model, no live input."""
import json
import tempfile
import unittest
from pathlib import Path

import numpy as np

import quick
import test_training as fixture
import train_gaze as g


class Quick(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        fixture.Training.setUpClass()
        cls.example = fixture.Training()
        cls.model = cls.example.path

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        model_id = g.sha(self.model)
        quick.save(self.root / "session.json", dict(source_sha256=model_id, model_verified=True,
                   camera_sha256="camera", personalize=True, diagnostic_only=False))
        first = self.root / "result"
        first.mkdir()
        original = self.example.simulate([2., -3.])
        quick.save(first / "training.json", dict(training_targets=25,
                   targets_deg=self.example.targets.tolist(),
                   grid=[[frame.tolist()] * 16 for frame in original]))
        frozen = self.root / "frozen.json"
        quick.save(frozen, dict(version=1, source_sha256=model_id, camera_sha256="camera",
                               weights=[self.example.w.tolist()] * 2))
        self.candidates = self.root / "candidates.json"
        quick.prepare(self.model, self.root, frozen, self.candidates)

    def capture(self, n, shift, *, bad=False):
        folder = self.root / str(n)
        folder.mkdir()
        off = quick.TARGETS[::-1]
        targets = [(0, 0)] + off[:4] + [(0, 0)] + off[4:] + [(0, 0)]
        frames = self.example.simulate(shift)
        lookup = dict(zip(map(tuple, self.example.targets), frames.tolist()))
        grid_ms = [list(range(0, d, 50)) for d in [2000] + [900]*9]
        grid = [[lookup[t] + [0., 1., 0., 1.] for _ in ms] for t, ms in zip(targets, grid_ms)]
        if bad:
            for f in grid[targets.index((16, -17))]:
                f[5] = 0.41  # High left lid estimate when looking down
            for f in grid[5]:
                f[5] = f[2] = 0.90
        cues, recovery, recovery_ms = [], [], []
        if n == 3:
            for j in range(8):
                row = grid[0][0].copy()
                if j % 2 == 0:
                    eye = int(j % 4 == 0)
                    row[218+2*eye] = 1.
                    row[219+2*eye] = 0.
                cues.append([row] * 30)
            recovery_ms = list(range(0, 20000, 100))
            recovery = [grid[0][0]] * len(recovery_ms)
        times = [list(range(0, 1500, 50))] * len(cues)
        quick.save(folder / "training.json", dict(placement=n, targets_deg=targets, grid=grid,
                   grid_ms=grid_ms, cues=cues, cues_ms=times, transitions=cues,
                   transitions_ms=times, recovery=recovery, recovery_ms=recovery_ms))
        return folder

    def score(self, *folders):
        path = self.root / "report.json"
        quick.score(self.model, self.candidates, folders, path)
        return json.loads(path.read_text())

    def test_offline_only(self):
        folders = [self.capture(i, [i, -i]) for i in (1, 2, 3)]
        report = self.score(*folders)
        self.assertFalse(report["accepted"])
        self.assertTrue(report["diagnostic_only"])
        self.assertTrue(report["three_placements"])
        self.assertFalse(list(self.root.rglob("*.onnx")))
        self.assertEqual(set(report["aggregate"]), {"original", "first", "frozen"})
        original = report["aggregate"]["original"]
        self.assertEqual(original["before"]["target_count"], 27)
        self.assertEqual(original["after"]["target_count"], 27)
        self.assertEqual(len(original["before"]["exceeds_limits"]), 3)
        self.assertLess(np.max(original["after"]["errors_deg"]), .001)
        last = report["placements"]["3"]["winks"]
        self.assertEqual(len(last["recovery_2s"]), 10)
        self.assertEqual(len(last["transition_500ms"][0]), 3)
        for eye, expected in (("left", [1, 0, 0, 0]), ("right", [0, 0, 1, 0])):
            checks = last["single_signal_checks"][eye]
            for signal in ("squint", "widen"):
                self.assertEqual(checks[signal]["cycle2_closed_fractions"], expected)
            self.assertNotIn("threshold", checks["lid"])

    def test_missing_targets_and_out_of_bounds_offset_flagged(self):
        result = self.score(self.capture(2, [9., 0.], bad=True))
        self.assertFalse(result["three_placements"])
        second = result["placements"]["2"]
        self.assertNotIn("winks", second)
        self.assertEqual(second["grid"][5]["bilateral_high_frames"], 18)
        raw = second["models"]["original"]
        self.assertEqual(raw["after"]["target_count"], 7)
        self.assertFalse(raw["center_usable"])
        self.assertEqual(result["aggregate"]["original"]["rejected_centers"], [2])
        self.assertIsNone(raw["center_span_deg"])
        self.assertIn("insufficient open-eye coverage", raw["warnings"])
        self.assertIn("center offset exceeds 8 degrees", raw["warnings"])

    def test_never_uses_a_later_center_for_replay(self):
        folder = self.capture(1, [-1., 2.])
        path = folder / "training.json"
        data = json.loads(path.read_text())
        for frame in data["grid"][0]:
            frame[2] = 0.9
        path.write_text(json.dumps(data))
        report = self.score(folder)
        for model in report["aggregate"].values():
            self.assertEqual(model["before"]["target_count"], 9)
            self.assertIsNone(model["after"])
            self.assertEqual(model["rejected_centers"], [1])

    def test_excludes_copied_data_and_sparse_samples(self):
        a, b = [self.capture(i, [2., 2.]) for i in (1, 2)]
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            self.score(a, b)
        path = b / "training.json"
        data = json.loads(path.read_text())
        data["grid_ms"][1] = [0] * len(data["grid_ms"][1])
        path.write_text(json.dumps(data))
        with self.assertRaisesRegex(ValueError, "sparse"):
            self.score(b)


if __name__ == "__main__":
    unittest.main()
