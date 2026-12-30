"""Synthetic checks for offline crop-shift learning."""
import unittest
from unittest.mock import Mock, patch
from pathlib import Path

import numpy as np

import stability


class Stability(unittest.TestCase):
    def test_edge_replication_across_all_planes(self):
        batch = np.arange(2*8*6*6).reshape(2, 8, 6, 6)
        for axis in (2, 3):
            for pixels, indices in ((2, [0, 0, 0, 1, 2, 3]), (-4, [4, 5, 5, 5, 5, 5])):
                np.testing.assert_array_equal(stability._shift(batch, axis, pixels),
                                              np.take(batch, indices, axis=axis))

    def test_disjoint_windows_and_exact_second_moments(self):
        # A probe that reports the window number plus a linear image ramp.
        # The ramp changes only for horizontal shifts, with an eye-specific gain.
        def inputs(path):
            for index in range(192):
                batch = np.zeros((8, 10, 10), dtype=np.float32)
                batch[0] = index
                batch[1] = np.arange(10) * (index + 1)
                yield (0, 0), batch

        def run(_outputs, feed):
            batch = feed["input"]
            self.assertLessEqual(len(batch), 16)
            out = np.zeros((len(batch), 218), dtype=np.float32)
            out[:, 0] = batch[:, 0, 0, 0]
            out[:, 6] = batch[:, 1, 5, 5]
            out[:, 7] = -out[:, 6]
            out[:, 112] = 2 * out[:, 6]
            return [out]

        probe = Mock()
        probe.get_inputs.return_value = [Mock()]
        probe.get_inputs.return_value[0].name = "input"
        probe.run.side_effect = run
        with patch.object(stability.legacy_data, "_examples", inputs), \
                patch.object(stability.gaze, "probe_model"), \
                patch.object(stability.gaze, "session", return_value=probe):
            penalty, validation = stability.learn(Path("model"), Path("capture"))
        # (4² + 2² + 2² + 4²) / 8 = 5 for the horizontal component.
        scale = 5 * np.mean((np.arange(0, 144, 8) + 1)**2)
        expected = np.zeros((2, 107, 107))
        expected[0, :2, :2] = [[scale, -scale], [-scale, scale]]
        expected[1, 0, 0] = 4 * scale
        np.testing.assert_allclose(penalty, expected)
        self.assertEqual(validation.shape, (2, 12 * 8, 218))
        np.testing.assert_array_equal(validation[0, :, 0], validation[1, :, 0])
        np.testing.assert_array_equal(np.sort(validation[0, :, 0]), np.repeat(np.arange(147, 192, 4), 8))

    def test_short_capture_rejected(self):
        with patch.object(stability.legacy_data, "_examples", return_value=[]):
            with self.assertRaises(ValueError):
                stability.learn(Path("model"), Path("empty"))


if __name__ == "__main__":
    unittest.main()
