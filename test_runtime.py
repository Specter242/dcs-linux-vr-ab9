"""Linux integration tests for release binaries, without launching DCS or touching inputs."""
import ctypes
import json
import os
from pathlib import Path
import select
import subprocess
import tempfile
import unittest

BIN = Path(__file__).resolve().parent / "target/release"


class Recorder(unittest.TestCase):
    def setUp(self):
        home = tempfile.TemporaryDirectory()
        self.addCleanup(home.cleanup)
        self.home = Path(home.name)
        self.bin = self.home / ".local/bin"
        self.bin.mkdir(parents=True)
        self.env = dict(HOME=home.name, PATH=f"{self.bin}:/usr/bin:/bin")
        self.stub("pgrep", "exit 1")
        self.stub("dcs-linux", "exit 1")
        self.stub("dcs-input-sync", "exit 1")
        self.stub("dcs-vr", """printf '%s\\n' "$@" > "$HOME/args"
            printf '%s' "$U_PACING_APP_MIN_MARGIN_MS" > "$HOME/margin"
            exit 32""")
        self.stub("dcs-vr-metrics", """test "$1" = timeline && test "$4" = --output || exit 1
            echo '[{"wake_to_latch_ms":{"mean":18.75,"p99":31.25}}]' > "$5" """)

    def stub(self, name, body):
        path = self.bin / name
        path.write_text("#!/bin/sh\n" + body + "\n")
        path.chmod(0o755)

    def record(self, *args):
        return subprocess.run([Path(__file__).with_name("dcs-vr-record"), *args],
                              env=self.env, capture_output=True, text=True, timeout=5)

    def test_runway(self):
        proc = self.record("--runway", "5")
        self.assertEqual(proc.returncode, 32, proc.stderr)
        self.assertIn("Click Fly", proc.stdout)
        self.assertIn("18.75", proc.stdout)
        self.assertIn("31.25", proc.stdout)
        self.assertEqual((self.home / "args").read_text().splitlines(), [
            "--mission", r"Z:\mnt\dcs\Program Files\Eagle Dynamics\DCS World\Mods\aircraft"
            r"\AH-64D\Missions\Quickstart\AH-64D_IA_CAUC_Runway Start.miz"])
        self.assertEqual((self.home / "margin").read_text(), "5")
        overrides = json.loads(next(self.home.rglob("overrides.json")).read_text())
        self.assertEqual(overrides["U_PACING_APP_MIN_MARGIN_MS"], "5")

    def test_passthrough_preserves_environment(self):
        self.env["U_PACING_APP_MIN_MARGIN_MS"] = "3"
        proc = self.record("--mission", "another mission.miz")
        self.assertEqual(proc.returncode, 32, proc.stderr)
        self.assertEqual((self.home / "args").read_text(), "--mission\nanother mission.miz\n")
        self.assertEqual((self.home / "margin").read_text(), "3")

    def test_refuse_invalid_or_busy(self):
        self.assertEqual(self.record("--runway", "3.5").returncode, 2)
        self.assertEqual(self.record("--runway", "5", "--extra").returncode, 2)
        self.stub("pgrep", "exit 0")
        self.assertEqual(self.record("--runway").returncode, 1)
        self.assertFalse((self.home / "args").exists())


class Runtime(unittest.TestCase):
    def child(self, *args):
        proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0)
        self.addCleanup(proc.__exit__, None, None, None)
        self.addCleanup(lambda: proc.kill() if proc.poll() is None else None)
        return proc

    def test_either_process_exit_wakes_waiter(self):
        for index in (0, 1):
            children = [self.child("cat"), self.child("cat")]
            waiter = self.child(BIN / "dcs-vr-wait", *(str(p.pid) for p in children))
            self.assertIsNone(waiter.poll())
            children[index].stdin.close()
            self.assertEqual(waiter.wait(timeout=5), 0)
            self.assertIsNone(children[1-index].poll())
            children[1-index].stdin.close()

    def test_watcher_only_emits_new_device_ids(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory) / "dcs.log"
            old = "12345678-1234-1234-1234-123456789abc"
            new = "ffffffff-1234-1234-1234-123456789abc"
            line = f"INPUT: created [Stick] with full id [Stick {{{old}}}]\n"
            log.write_text(line)
            libc = ctypes.CDLL(None)
            events = libc.inotify_init1(os.O_CLOEXEC)
            self.assertGreaterEqual(events, 0)
            self.addCleanup(os.close, events)
            # IN_CLOSE_NOWRITE signals that the silent initial scan finished.
            self.assertGreaterEqual(libc.inotify_add_watch(events, os.fsencode(log), 0x10), 0)
            game = self.child("cat")
            watcher = self.child(BIN / "dcs-input-watch", log, str(game.pid), "Stick")
            self.assertTrue(select.select([events], [], [], 5)[0])
            with log.open("a") as stream:
                stream.write(line + line.replace(old, new))
            self.assertTrue(select.select([watcher.stdout], [], [], 7)[0])
            self.assertEqual(watcher.stdout.readline(), f"Stick\t{new}\n".encode())
            game.stdin.close()
            self.assertEqual(watcher.wait(timeout=5), 0)
            self.assertEqual(watcher.stdout.read(), b"")


if __name__ == "__main__":
    unittest.main()
