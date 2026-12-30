//! Per-wear calibration. Each fixation carries one vote, regardless of
//! packet rate or duration. Only these three declared points supply labels.
use super::{distance, fixation, translate, Pair, Point, Tracker, N};
use anyhow::{ensure, Result};
use serde_json::{json, Value};

pub const STARTUP: [Point; 3] = [[0., 0.], [-8., 0.], [8., 0.]];

pub(super) struct Calibration {
    pub right_weight: Option<f64>,
    pub report: Value,
}

impl Tracker {
    pub fn calibrate(&mut self, windows: [&[Vec<f32>]; 3]) -> Result<()> {
        ensure!(
            self.history.time.is_none() && self.startup.is_none() && self.anchored.is_none(),
            "startup must precede all tracking"
        );
        let mut residuals = [Pair::default(); 3];
        let mut usable = true;
        for (i, frames) in windows.into_iter().enumerate() {
            ensure!((1..=1024).contains(&frames.len()), "invalid startup window");
            let mut samples = Vec::with_capacity(frames.len());
            for f in frames {
                ensure!(
                    f.len() == N && f.iter().all(|v| v.is_finite()),
                    "bad startup frame"
                );
                if self.model.open(f) {
                    samples.push(self.model.predict(f));
                }
            }
            if samples.len() * 5 < frames.len() * 3 {
                usable = false;
            }
            if let Some((eyes, _)) = fixation(&samples) {
                residuals[i] = eyes.map(|eye| translate(eye, STARTUP[i], -1.));
            } else {
                usable = false;
            }
        }

        // A missed side target must not turn into a calibration. A translation
        // can remove a consistent bias, but not a reversed or flattened span.
        let mut offset = Pair::default();
        let mut error = [0.; 2];
        for i in 0..2 {
            for pair in residuals {
                offset[i] = translate(offset[i], pair[i], 1. / 3.);
                error[i] += distance(pair[i], [0.; 2]) / 3.;
            }
            usable &= offset[i].iter().all(|v| v.abs() <= 8.)
                && residuals
                    .iter()
                    .all(|pair| distance(pair[i], offset[i]) <= 4.);
        }
        // Measure error before correction. A large consistent bias can be
        // corrected, so keep the prior soft and let frame quality override it.
        let mut right_weight = 0.5;
        if usable {
            self.offset = offset;
            let [r, l] = error.map(|e| 1. / (1. + (e / 2.5).powi(2)));
            right_weight = (r / (r + l)).clamp(0.30, 0.70);
        }
        self.startup = Some(Calibration {
            right_weight: usable.then_some(right_weight),
            report: json!({"applied":usable, "offset_deg":self.offset,
                "error_deg":usable.then_some(error), "right_weight":right_weight}),
        });
        Ok(())
    }
}
