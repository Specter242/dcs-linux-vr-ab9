//! Prompted closure checks are never training samples. Identify the closed
//! model slot from the measured lids, not the camera's presumed wiring.
use crate::{
    fit::{self, Pair},
    median_closure,
    xr::Cue,
    Sample,
};
use serde_json::{json, Value};
use std::time::Instant;

const CUES: [Cue; 4] = [
    Cue::CloseLeft,
    Cue::BothOpen,
    Cue::CloseRight,
    Cue::BothOpen,
];

#[derive(Default)]
pub struct Checks {
    start: Option<Instant>,
    frames: Vec<(u128, Sample)>,
    results: Vec<Observation>,
}

struct Observation {
    closed: Option<usize>,
    median: Option<Pair>,
    report: Value,
}

impl Checks {
    pub fn reset(&mut self) {
        self.start = None;
        self.frames.clear();
    }

    pub fn frame(&mut self, now: Instant, ready: bool, sample: Option<&Sample>) -> Option<Cue> {
        let cue = *CUES.get(self.results.len())?;
        if !ready || self.start.is_none() {
            self.reset();
            if ready {
                self.start = Some(now);
                eprintln!("Wink cue: {cue:?}");
            }
            return Some(cue);
        }
        let ms = now.duration_since(self.start.unwrap()).as_millis();
        if ms >= 1500 {
            if let Some(sample) = sample {
                self.frames.push((ms, *sample));
            }
        }
        if ms < 3000 {
            return Some(cue);
        }
        self.results.push(self.measure(cue));
        self.reset();
        self.frame(now, true, None)
    }

    fn measure(&self, cue: Cue) -> Observation {
        let lids: Vec<_> = self.frames.iter().map(|(_, s)| s.closure).collect();
        let median_lids = median_closure(&lids);
        let closed = median_lids.and_then(|c| (0..2).find(|&i| c[i] >= 0.65 && c[1 - i] <= 0.35));
        let mut angles = vec![];
        let mut first = None;
        let mut last = 0;
        for (ms, s) in &self.frames {
            let matches = if cue == Cue::BothOpen {
                s.closure.iter().all(|c| *c <= 0.35)
            } else {
                closed.is_some_and(|i| s.closure[i] >= 0.65 && s.closure[1 - i] <= 0.35)
            };
            if matches {
                first.get_or_insert(*ms);
                last = *ms;
                angles.push(s.angles);
            }
        }
        let stats = fit::summarize(&angles);
        let stable = angles.len() * 5 >= self.frames.len() * 3
            && first.is_some_and(|t| last - t >= 500)
            && stats.is_some_and(|(_, r)| (0..2).all(|i| Some(i) == closed || r[i] <= 3.));
        let median = stats.filter(|_| stable).map(|(pair, _)| pair);
        let report = json!({"cue":format!("{cue:?}"),"closed_channel":closed.map(|i|i+1),
            "median_closure":median_lids,"frames":self.frames.len(),"matching_frames":angles.len(),
            "stable":stable,"median_deg":stats.map(|(pair,_)|pair),
            "p90_radius_deg":stats.map(|(_,r)|r)});
        Observation {
            closed,
            median,
            report,
        }
    }

    pub fn report(&self, rows: &[Pair]) -> Value {
        let mut report = json!({"passed":false, "observations":self.results.iter().map(|o|&o.report).collect::<Vec<_>>()});
        let [left, open1, right, open2] = self.results.as_slice() else {
            report["reason"] = json!("incomplete closure check");
            return report;
        };
        let (Some(l), Some(r)) = (left.closed, right.closed) else {
            report["reason"] = json!("could not distinguish a closed eye");
            return report;
        };
        if l == r {
            report["reason"] = json!("both cues closed the same channel");
            return report;
        }
        report["left_channel"] = json!(l + 1);
        report["right_channel"] = json!(r + 1);
        let (Some(a), Some(b), Some(c), Some(d)) =
            (left.median, open1.median, right.median, open2.median)
        else {
            report["reason"] = json!("unstable or insufficient visible-eye samples");
            return report;
        };
        let Some(maps) = fit::plausible_maps(rows) else {
            report["reason"] = json!("no usable correction");
            return report;
        };
        // The wink guard copies the visible angle into both slots. Compare
        // it to the same eye after reopening and to the known center.
        let mut passed = true;
        for (name, i, wink, open) in [("left_open", l, c, d), ("right_open", r, a, b)] {
            let p = fit::apply(maps[i], wink[i]);
            let q = fit::apply(maps[i], open[i]);
            let shift = fit::distance(p, q);
            let error = fit::distance(p, fit::CENTER);
            report[name] = json!({"raw_error_deg":fit::distance(wink[i],fit::CENTER),
                "corrected_error_deg":error,"shift_deg":shift,"reopened_error_deg":fit::distance(q,fit::CENTER)});
            passed &= shift <= 2. && error <= 3. && fit::distance(q, fit::CENTER) <= 3.;
        }
        report["passed"] = json!(passed);
        if !passed {
            report["reason"] = json!("visible eye shifted or missed center");
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn run(closed: [Option<usize>; 2], shift: f64) -> Value {
        let mut checks = Checks::default();
        let t = Instant::now();
        for n in 0..=600 {
            let mut s = Sample {
                angles: [[2., 1.], [-1., 3.]],
                closure: [0.1, 0.2],
            };
            let current = match n {
                0..=150 => closed[0],
                301..=450 => closed[1],
                _ => None,
            };
            if let Some(i) = current {
                s.closure[i] = 0.9;
                // A wildly unstable *closed* channel must not contribute.
                s.angles[i] = [if n % 2 == 0 { 20. } else { -20. }, -15.];
                s.angles[1 - i][0] += shift;
            }
            let cue = checks.frame(t + Duration::from_millis(n * 20), true, Some(&s));
            assert_eq!(cue, CUES.get(n as usize / 150).copied());
        }
        let rows: Vec<_> = fit::TRAIN
            .iter()
            .map(|[x, y]| [[x + 2., y + 1.], [x - 1., y + 3.]])
            .collect();
        checks.report(&rows)
    }

    #[test]
    fn identifies_reversed_channels_and_excludes_closed_angles() {
        let r = run([Some(1), Some(0)], 0.);
        assert_eq!(r["passed"], true);
        assert_eq!(r["left_channel"], 2);
        assert_eq!(r["right_channel"], 1);
        assert!(r["left_open"]["corrected_error_deg"].as_f64().unwrap() < 1e-6);
    }

    #[test]
    fn rejects_same_eye_missing_wink_shift_and_lost_focus() {
        for closed in [[None, Some(0)], [Some(0), Some(0)]] {
            assert_eq!(run(closed, 0.)["passed"], false);
        }
        assert_eq!(run([Some(0), Some(1)], 2.5)["passed"], false);
        let mut checks = Checks::default();
        let t = Instant::now();
        checks.frame(t, true, None);
        checks.frame(t + Duration::from_secs(2), false, None);
        assert_eq!(
            checks.frame(t + Duration::from_secs(4), true, None),
            Some(Cue::CloseLeft)
        );
        assert_eq!(checks.report(&[])["passed"], false);
    }
}
