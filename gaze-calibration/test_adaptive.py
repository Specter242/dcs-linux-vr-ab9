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


def capture(startup=False):
    timeline = []
    initial = a.STARTUP if startup else [(0, 0)]
    targets = initial + a.quick.TARGETS[:4] + [(0, 0)] + a.quick.TARGETS[4:] + [(0, 0)]
    grid = [[] for _ in targets]
    for phase, positions in (("grid", targets), ("cue", [(0, 0)]*8),
                             ("post", a.POST), ("recovery", [(0, 0)])):
        for i, (x, y) in enumerate(positions):
            frame = [.5+y/90, .5+x/90, .05]*2 + [0.]*216
            if startup:
                frame[0] += 2/90  # persistent right-eye pitch bias
                if phase == "grid" and i == 0:
                    timeline.append(dict(ms=0, phase=phase, index=i, scored=False,
                                         frame=[1.]*222, estimate=None))
            if phase == "cue" and i % 2 == 0:
                frame[5 if i % 4 == 0 else 2] = .8
            for _ in range(500 if phase == "recovery" else 50):
                if phase == "grid":
                    grid[i].append(frame)
                timeline.append(dict(ms=40*len(timeline), phase=phase, index=i, scored=True,
                                     frame=frame, estimate=None))
    return dict(timeline=timeline, targets_deg=targets, post_targets_deg=a.POST,
                grid=grid, cues=[[]]*8, **({"startup_targets_deg": a.STARTUP} if startup else {}))


def prepare(run, data):
    model = run/"adaptive.json"
    a.quick.save(model, fixture())
    a.quick.save(run/"session.json", dict(model_verified=True, adaptive_sha256=g.sha(model),
               source_sha256="model", camera_sha256="cam", calibrator_sha256=g.sha(BINARY),
               tracker_sha256="fast", capture_sha256="module"))
    blocks, rows = a.split_startup(data)
    for row, out in zip(rows, a.replay(BINARY, model, rows, False, blocks), strict=True):
        row["estimate"] = out
    (run/"result").mkdir()
    file = run/"result/training.json"
    a.quick.save(file, data)
    return file


class StartupWindows(unittest.TestCase):
    def test_retries_and_validation_are_excluded_from_startup(self):
        data = capture(True)
        blocks, rows = a.split_startup(data)
        self.assertEqual([len(b) for b in blocks], [50, 50, 50])
        self.assertEqual(rows[0]["index"], 3)
        with self.assertRaises(ValueError):
            a.replay(None, None, rows, True, blocks)
        data["timeline"][0]["scored"] = True
        with self.assertRaises(ValueError):
            a.split_startup(data)

    def test_missing_or_mislabeled_windows_are_rejected(self):
        data = capture(True)
        data["targets_deg"][1:3] = reversed(data["targets_deg"][1:3])
        with self.assertRaises(ValueError):
            a.split_startup(data)
        data = capture(True)
        data["timeline"] = data["timeline"][:-500]
        with self.assertRaises(ValueError):
            a.split_startup(data)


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
            data = capture()
            file = prepare(run, data)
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
            data["timeline"][-1]["estimate"]["xy"][0] = 10
            file.write_text(json.dumps(data))
            with self.assertRaises(AssertionError):
                a.score(run, BINARY)

    def test_startup_replayed_separately_from_nine_validation_targets(self):
        with tempfile.TemporaryDirectory() as d:
            run = Path(d)
            data = capture(True)
            file = prepare(run, data)
            a.score(run, BINARY)
            report = a.read(run/"adaptive-report.json")
            self.assertTrue(report["startup"]["applied"])
            self.assertNotIn("with_recenter", report)
            for key in ("live", "without_startup"):
                self.assertEqual(len(report[key]["grid"]["targets"]), 9)
            self.assertLess(report["live"]["grid"]["errors_deg"]["adaptive"][0],
                            report["without_startup"]["grid"]["errors_deg"]["adaptive"][0])
            data["timeline"][-1]["estimate"]["startup"]["right_weight"] += .1
            file.write_text(json.dumps(data))
            with self.assertRaisesRegex(ValueError, "Startup changed"):
                a.score(run, BINARY)

    def test_missed_side_target_reports_fallback_without_calibration_errors(self):
        with tempfile.TemporaryDirectory() as d:
            run = Path(d)
            data = capture(True)
            for frame in data["grid"][1]:
                frame[1] = frame[4] = .5
            prepare(run, data)
            a.score(run, BINARY)
            result = a.read(run/"adaptive-report.json")["startup"]
            self.assertFalse(result["applied"])
            self.assertIsNone(result["error_deg"])
            self.assertEqual(result["right_weight"], .5)
            self.assertEqual(result["offset_deg"], [[0., 0.], [0., 0.]])
