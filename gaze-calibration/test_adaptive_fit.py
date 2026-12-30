"""Offline tests for a compact predictor and subject-specific evaluation splits."""
import unittest

import numpy as np

import adaptive_fit as fit


def fixtures():
    rng = np.random.default_rng(11)

    def generate(group, count, width):
        samples = []
        for _ in range(count):
            p = rng.uniform(-12, 12, 2)
            rows = np.zeros((18, width))
            for i, bias in enumerate(([2., -3.], [1., 4.])):
                rows[:, [1+3*i, 3*i]] = .5 + (p+bias)/90
            rows[:, 6:8] = p / 10
            if width > 218:
                rows[:, 218:] = rng.uniform(.001, .002, (len(rows), 4))
            samples.append(fit.Fixation(rows, p, 1., group))
        return samples

    legacy = generate("A", 12, 218) + generate("B", 12, 218)
    placements = [generate(str(n), 10, 222) for n in range(1, 4)]
    return legacy, generate("A", 5, 218), placements, generate("3", 2, 222)


class Adaptive(unittest.TestCase):
    def test_compact_dot_product_order_and_offsets(self):
        legacy, checks, placements, _ = fixtures()
        params = fit.fit(legacy + sum(placements, []))
        f = placements[1][4].frames[0]
        xy, error = fit.predict(f[None, :], params)
        self.assertEqual(np.shape(params["weights"]), (2, 2, 223))
        self.assertEqual(np.shape(params["errors"]), (2, 223))

        def dot(row):
            return row[-1] + sum(v * c for v, c in zip(f, row))

        for eye in (0, 1):
            for axis in (0, 1):
                raw = (f[eye*3+1-axis]-.5)*90
                self.assertAlmostEqual(xy[0, eye, axis],
                                       raw+dot(params["weights"][eye][axis]))
            self.assertAlmostEqual(error[0, eye], dot(params["errors"][eye]))
        self.assertLess(np.max(np.abs(xy[0] - placements[1][4].target)), .0001)
        self.assertLess(np.max(np.abs(error)), .0001)
        x, _ = fit.predict(checks[1].frames, params)
        np.testing.assert_allclose(x[0, 1], checks[1].target, atol=.0001)

    def test_holdout_has_no_influence_on_its_fold_or_expression_fill(self):
        legacy, checks, placements, recovery = fixtures()
        base = fit.train(legacy, checks, placements, recovery)
        self.assertEqual(len(base["folds"]), 3)
        self.assertEqual(base["validation"]["quick"]["target_count"], 27)
        for s in placements[2] + recovery:
            s.frames[:, 218:] += .25
            s.target += [5., 9.]
        changed = fit.train(legacy, checks, placements, recovery)
        self.assertEqual(base["folds"][2], changed["folds"][2])
        self.assertNotEqual(base["weights"], changed["weights"])
        self.assertNotEqual(base["errors"], changed["errors"])
        self.assertGreater(changed["validation"]["recovery"]["errors_deg"][2][0], 10)

    def test_off_grid_never_trains_the_final_predictor(self):
        legacy, checks, placements, recovery = fixtures()
        baseline = fit.train(legacy, checks, placements, recovery)
        for s in checks:
            s.target += 20.
        changed = fit.train(legacy, checks, placements, recovery)
        for key in ("weights", "errors", "folds"):
            self.assertEqual(baseline[key], changed[key])
        self.assertGreater(changed["validation"]["off_grid"]["errors_deg"][2][0], 20)

    def test_no_expression_input_or_nonfinite_frame(self):
        legacy, _, placements, _ = fixtures()
        with self.assertRaisesRegex(ValueError, "expression"):
            fit.fit(legacy)
        placements[1][0].frames[0, 17] = np.nan
        with self.assertRaisesRegex(ValueError, "Bad features"):
            fit.fit(legacy + sum(placements, []))


if __name__ == "__main__":
    unittest.main()
