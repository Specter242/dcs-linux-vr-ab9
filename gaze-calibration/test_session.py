"""Offline series integrity checks with a simulated first placement."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import os
import json
import runpy

with patch.dict(os.environ, XDG_RUNTIME_DIR=tempfile.gettempdir()):
    launcher = runpy.run_path(str(Path(__file__).with_name("run-calibration")))
inputs = launcher["quick_inputs"]
sha = launcher["digest"]


class Series(unittest.TestCase):
    def test_mixing_recordings(self):
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp)
            model = folder / "model"
            camera = folder / "camera"
            for name in ["model", "camera", "Baballonia.dll", launcher["CAM_MODULE"]]:
                (folder / name).write_bytes(name.encode())
            path = folder / "candidates.json"
            cfg = dict(version=1, diagnostic_only=True, source_sha256=sha(model),
                       camera_sha256=sha(camera))
            path.write_text(json.dumps(cfg))
            with patch.dict(inputs.__globals__, FAST=folder, PROGRAM=model, QUICK=model,
                            TRAINER=model, CAMERAS={"fast": camera}, model_path=lambda: model):
                _, versions, previous = inputs(folder, 1, "fast")
                self.assertFalse(previous)
                with self.assertRaises(FileNotFoundError):
                    inputs(folder, 2, "fast")
                capture = folder / "training.json"
                capture.write_text("{}")
                record = dict(versions=versions, sha256=sha(capture), result=temp)
                (folder / "placement-1.json").write_text(json.dumps(record))
                self.assertEqual(inputs(folder, 2, "fast")[2], [folder])
                with self.assertRaises(SystemExit):
                    inputs(folder, 1, "fast")
                for f in (capture, folder/"Baballonia.dll", model, camera, path):
                    before = f.read_bytes()
                    f.write_bytes(before + b" ")
                    with self.assertRaises(SystemExit):
                        inputs(folder, 2, "fast")
                    f.write_bytes(before)
