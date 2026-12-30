//! Evidence for asymmetric recovery after a sustained wink. An eye can
//! track motion smoothly while reporting the wrong absolute angle.
use super::{Pair, Point};

#[derive(Default)]
pub(super) struct Recovery {
    baseline_lids: Point,
    baseline_pitch: f64,
    observed_ms: u64,
    monocular: Option<(usize, u64)>,
    last_wink: Option<u64>,
    pitch: f64,
    lid_change: Point,
}

#[derive(Default)]
pub(super) struct Adjustment {
    // Signed preference for the right eye, in [-1, 1].
    pub preference: f64,
    // Pitch adjustment per eye. Never adapt horizontal vergence.
    pub pitch: Point,
}

impl Recovery {
    pub fn update(
        &mut self,
        ms: u64,
        dt: u64,
        closed: [bool; 2],
        lids: Point,
        eyes: Pair,
    ) -> Adjustment {
        // Short blinks neither arm the correction nor restart its lifetime.
        if closed[0] != closed[1] {
            let eye = usize::from(closed[1]);
            match self.monocular {
                Some((i, start)) if i == eye => {
                    if ms - start >= 300 && self.observed_ms >= 300 {
                        self.last_wink = Some(ms);
                    }
                }
                _ => self.monocular = Some((eye, ms)),
            }
        } else {
            self.monocular = None;
        }
        if closed.contains(&true) {
            return Adjustment::default();
        }
        let diff = eyes[1][1] - eyes[0][1];
        let age = self.last_wink.map(|t| ms - t);
        let Some(age) = age.filter(|&t| t < 45_000) else {
            // Learn the normal mismatch for this headset fit. Rate limit
            // outliers at the leading edge of a blink or a fast glance.
            let alpha = 1. - (-(dt as f64) / 600.).exp();
            if self.observed_ms == 0 {
                self.baseline_lids = lids;
                self.baseline_pitch = diff.clamp(-6., 6.);
            } else {
                for (base, lid) in self.baseline_lids.iter_mut().zip(lids) {
                    *base += alpha * (lid - *base).clamp(-0.08, 0.08);
                }
                self.baseline_pitch += alpha * (diff.clamp(-6., 6.) - self.baseline_pitch);
            }
            self.observed_ms += dt;
            self.pitch = 0.;
            self.lid_change = [0.; 2];
            return Adjustment::default();
        };

        // Freeze the pre-wink baseline across repeated winks. Compare only
        // increases in closure so opening one eye wider can't penalize its peer.
        let extra: Point =
            std::array::from_fn(|i| (lids[i] - self.baseline_lids[i]).clamp(0., 0.2));
        let alpha = 1. - (-(dt as f64) / 220.).exp();
        for (filtered, sample) in self.lid_change.iter_mut().zip(extra) {
            *filtered += alpha * (sample - *filtered);
        }
        let delta = (diff - self.baseline_pitch).clamp(-6., 6.);
        self.pitch += alpha * (delta - self.pitch);

        // Require both signals. Reject a stale offset immediately when
        // the eyes agree or cross. Never move one eye past the other.
        let aligned = (diff * self.pitch.signum()).clamp(0., self.pitch.abs());
        let mismatch = ((aligned - 1.) / 2.).clamp(0., 1.);
        // If both lids have shifted, neither eye is a reliable reference.
        // Fade out if even the better eye moves 3–6 percentage points
        // above its normal closure. Small shared changes count only once.
        let [right, left] = self.lid_change;
        let shared = left.min(right).max(extra[0].min(extra[1]));
        let reference = ((0.06 - shared) / 0.03).clamp(0., 1.);
        let asymmetry = (((left - right).abs() - 0.015) / 0.045).clamp(0., 1.);
        let fade = ((45_000 - age) as f64 / 15_000.).min(1.);
        let preference = (left - right).signum() * asymmetry * mismatch * reference * fade;
        let shift = aligned.copysign(self.pitch);
        Adjustment {
            preference,
            pitch: [shift * (-preference).max(0.), -shift * preference.max(0.)],
        }
    }
}
