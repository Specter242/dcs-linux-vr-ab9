"""Run diagnostic capture/replay checks with synthetic private inputs."""
import json
import os
from pathlib import Path
import tempfile
import unittest

import adaptive as a
import train_gaze as g

BINARY = Path(os.environ.get("DCS_GAZE_BINARY", Path(__file__).parent/"target/release/dcs-gaze-calibrate"))


def fixture():
    row = [0.0]*223
    r, l = row.copy(), row.copy()
    r[2] = l[5] = 1.
    return dict(version=1, diagnostic_only=True, accepted=False,
                binary_sha256=g.sha(BINARY), source_sha256="model", camera_sha256="cam",
                training_sha256=[], versions=dict(tracker="fast", capture="module"),
                gaze=dict(weights=[[row, row]]*2, errors=[row, row]),
                wink=dict(wink_weights=[r, l], recovery_weights=row))


def capture():
    timeline = []
    targets = [(0, 0)] + a.quick.TARGETS[:4] + [(0, 0)] + a.quick.TARGETS[4:] + [(0, 0)]
    for phase, positions in (("grid", targets), ("cue", [(0, 0)]*8),
                             ("post", a.POST), ("recovery", [(0, 0)])):
        for i, (x, y) in enumerate(positions):
            frame = [.5+y/90, .5+x/90, .05]*2 + [0.]*216
            if phase == "cue" and i % 2 == 0:
                frame[5 if i % 4 == 0 else 2] = .8
            for _ in range(500 if phase == "recovery" else 50):
                timeline.append(dict(ms=40*len(timeline), phase=phase, index=i, scored=True, frame=frame))
    return dict(timeline=timeline, targets_deg=targets, post_targets_deg=a.POST,
                grid=[[]]*10, cues=[[]]*8)


@unittest.skipUnless(BINARY.exists(), "build the Rust release calibrator first")
class Adaptive(unittest.TestCase):
    def test_targets_never_drive_predictions(self):
        with tempfile.TemporaryDirectory() as d:
            model = Path(d)/"adaptive.json"
            a.quick.save(model, fixture())
            rows = capture()["timeline"][:200]
            original = a.replay(BINARY, model, rows, False)
            for r in rows:
                r.update(index=888, phase="cue", scored=False)
            self.assertEqual(original, a.replay(BINARY, model, rows, False))

    def test_shadow_and_replay_match(self):
        with tempfile.TemporaryDirectory() as d:
            run = Path(d)
            model = run/"adaptive.json"
            a.quick.save(model, fixture())
            a.quick.save(run/"session.json", dict(model_verified=True, adaptive_sha256=g.sha(model),
                       source_sha256="model", camera_sha256="cam", calibrator_sha256=g.sha(BINARY),
                       tracker_sha256="fast", capture_sha256="module"))
            data = capture()
            rows = data["timeline"]
            for row, out in zip(rows, a.replay(BINARY, model, rows, False), strict=True):
                row["estimate"] = out
            (run/"result").mkdir()
            file = run/"result/training.json"
            a.quick.save(file, data)
            a.score(run, BINARY)
            report = a.read(run/"adaptive-report.json")
            self.assertFalse(report["accepted"])
            self.assertEqual(report["live"]["post"]["errors_deg"]["adaptive"], [0.,0.,0.])
            self.assertEqual(len(report["live"]["recovery"]["two_second_windows"]), 10)
            last = report["live"]["recovery"]["two_second_windows"][-1]
            self.assertEqual(last["unaligned_error_deg"], [0., 0.])
            self.assertEqual(last["median_right_weight"], .5)
            self.assertEqual(last["median_recovery_preference"], 0.)
            self.assertEqual(last["median_recovery_pitch_deg"], [0., 0.])
            self.assertTrue(report["with_recenter"]["center_applied"])
            self.assertFalse(report["live"]["center_applied"])
            rows[-1]["estimate"]["xy"][0] = 10
            file.write_text(json.dumps(data))
            with self.assertRaises(AssertionError):
                a.score(run, BINARY)
