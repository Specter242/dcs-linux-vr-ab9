"""Test panel comparison rollback against the installed quality helper, offline."""
from pathlib import Path
import os
import runpy
import tempfile
import unittest

if "XDG_RUNTIME_DIR" not in os.environ or any(
    not (Path.home()/".local/bin"/name).is_file() for name in ("dcs-gaze-session", "dcs-vr-quality")
):
    raise unittest.SkipTest("Requires the local DCS quality and gaze tools")
panel = runpy.run_path(str(Path(__file__).with_name("dcs-panel-test")))
example = """["graphics"] = {
    ["AA"] = "TAA",
    ["Upscaling"] = "FSR",
    ["Scaling"] = 0.8,
    ["anisotropy"] = 8,
    ["textures"] = 2,
},
["miscellaneous"] = {}
"""


class Panel(unittest.TestCase):
    def test_restore_after_failure(self):
        for mode in ("fsr", "native"):
            with tempfile.TemporaryDirectory() as directory:
                folder = Path(directory)
                path = folder / "options.lua"
                path.write_text(example)
                with self.assertRaises(RuntimeError):
                    with panel["graphics"](path, mode, folder):
                        self.assertEqual(panel["current"](path.read_text()), panel["settings"](mode))
                        raise RuntimeError("simulated game failure")
                self.assertEqual(path.read_text(), example)
                self.assertEqual((folder/"options-before.lua").read_text(), example)

    def test_preserve_new_changes(self):
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory)
            path = folder / "options.lua"
            path.write_text(example)
            with panel["graphics"](path, "native", folder):
                path.write_text(path.read_text().replace("TAA", "MSAA").replace(" = 4,", " = 3,"))
            self.assertEqual(path.read_text(), example.replace("TAA", "MSAA").replace(" = 8,", " = 3,"))

    def test_reject_duplicates(self):
        with self.assertRaises(ValueError):
            panel["current"](example.replace('["textures"]','["anisotropy"]'))
