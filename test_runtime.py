"""Linux integration tests for release binaries, without launching DCS or touching inputs."""
import ctypes
import os
from pathlib import Path
import select
import subprocess
import tempfile
import unittest

BIN = Path(__file__).resolve().parent / "target/release"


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
