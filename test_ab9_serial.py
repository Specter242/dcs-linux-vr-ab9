"""AB9 serial tests using synthetic frames only."""
import unittest
from contextlib import redirect_stdout, redirect_stderr
from io import StringIO
from pathlib import Path
from unittest.mock import patch

import ab9_control as control
import ab9_profile as profile
import moza


class SerialTests(unittest.TestCase):
    def setUp(self):
        self.write = self.enterContext(patch("ab9_control.os.write", side_effect=lambda fd, b: len(b)))
        self.read = self.enterContext(patch("ab9_control.os.read"))
        self.wait = self.enterContext(patch("ab9_control.select.select", return_value=([3], [], [])))
        self.query = control.Query("test", (209, 0), 0, 1)
        self.reply = moza.frame(158, 0x21, [209, 0], b"\x07")

    def test_fragmented_reply_after_noise(self):
        self.read.side_effect = [
            b"noise" + self.reply[:-1] + b"\x00",
            moza.frame(159, 0x21, [209, 0], b"\x07"),
            moza.frame(158, 0x12, [209, 0], b"\x07"),
            moza.frame(158, 0x21, [209, 1], b"\x07"),
            moza.frame(158, 0x21, [209, 0], b"\x01\x02") + self.reply[:2],
            self.reply[2:-1], self.reply[-1:],
        ]
        self.assertEqual(control.read_value(3, self.query), 7)
        self.write.assert_called_once_with(3, moza.frame(30, 0x12, [209, 0], b""))

    def test_one_deadline_despite_interrupted_reads(self):
        self.read.side_effect = [BlockingIOError(), self.reply[:-1]]
        with patch("ab9_control.time.monotonic", side_effect=[0, 0, .3, .46]):
            self.assertIsNone(control.read_value(3, self.query))
        self.assertAlmostEqual(self.wait.call_args.args[3], .15)

    def test_no_ack_fails_closed(self):
        self.wait.return_value = ([], [], [])
        with self.assertRaisesRegex(RuntimeError, "no acknowledgement"):
            profile.write_setting(3, profile.SETTINGS[0], 1)
        self.write.assert_called_once()

    def test_empty_ack_is_valid(self):
        self.read.return_value = moza.frame(159, 0x21, [], b"")
        profile.write_setting(3, profile.SETTINGS[0], 1)
        self.wait.assert_called_once()

    def test_short_write_and_disconnect(self):
        self.write.side_effect = [1, 7]
        with self.assertRaisesRegex(OSError, "short"):
            control.read_value(3, self.query)
        self.read.return_value = b""
        with self.assertRaisesRegex(OSError, "disconnected"):
            control.read_value(3, self.query)

    def test_full_switch_and_failed_verification(self):
        params = {s.key: s.maximum for s in profile.SETTINGS}
        preset = profile.Profile("test", Path("test.preset"), {
            "name": "test", "vehicles": "test", "device_params": params,
        })
        target = profile.profile_values(preset, "native")
        torque = "bacic_max_torque"
        current = {s.command_ids: s.encode(target[s.key]) for s in profile.SETTINGS}
        current[(0x86,)] = b"\x00\x01"
        current[(0xA9,)] = b"\x00\x5f"
        changed = [s for s in profile.SETTINGS if s.key != torque][:33]
        writes = []

        def respond(fd, request):
            body = request[4:-1]
            cmd = tuple(body[:1]) if tuple(body[:1]) in current else tuple(body[:2])
            if request[2] == 30:
                self.read.return_value = moza.frame(158, 0x21, cmd, current[cmd])
            else:
                self.assertEqual(request[2], 31)
                writes.append(body)
                if cmd in current and not fail:
                    current[cmd] = body[len(cmd):]
                self.read.return_value = moza.frame(159, 0x21, [], b"")
            return len(request)

        self.write.side_effect = respond
        self.enterContext(patch.object(control, "find_port", return_value="synthetic"))
        self.enterContext(patch.object(moza, "PORT", None))
        self.enterContext(patch.object(moza, "open_port", return_value=3))
        self.enterContext(patch("ab9_profile.os.close"))
        self.enterContext(redirect_stdout(StringIO()))
        self.enterContext(redirect_stderr(StringIO()))
        for fail in (False, True):
            writes.clear()
            for s in changed:
                current[s.command_ids] = s.encode(s.minimum)
            if fail:
                with self.assertRaisesRegex(RuntimeError, "verification failed"):
                    profile.apply_profile(preset, "native", True)
                self.assertNotIn(b"\xde\x00\x00", writes)
            else:
                profile.apply_profile(preset, "native", True)
                self.assertEqual(self.write.call_count, 127)
                self.assertEqual(writes[-2:], [b"\xe1\x17\x01", b"\xde\x00\x00"])
            self.assertEqual(writes[0], b"\xde\x00\x01")
            self.assertEqual(current[(0xA9,)], b"\x00\x5f")
