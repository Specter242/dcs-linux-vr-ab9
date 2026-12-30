//! Learn closure hysteresis in model order. Each cycle consists of close left,
//! open both, close right, open both. Only the first cycle sets thresholds.
use crate::fit::{percentile, Point};
use serde_json::{json, Value};

fn quantile(frames: &[Point], slot: usize, p: f64) -> f64 {
    percentile(frames.iter().map(|s| s[slot]).collect(), p)
}

struct Thresholds {
    close: Point,
    reopen: Point,
}

impl Thresholds {
    // The tracker casts JSON limits to float before comparing packet values.
    fn update(&self, state: &mut [bool; 2], frame: Point) {
        for (i, closed) in state.iter_mut().enumerate() {
            let value = frame[i] as f32;
            *closed = value >= self.close[i] as f32 || (*closed && value > self.reopen[i] as f32);
        }
    }

    fn score(&self, cycle: &[Vec<Point>], left: usize) -> (bool, Vec<Value>) {
        let mut state = [false; 2];
        let mut passed = true;
        let mut metrics = Vec::new();
        for (cue, frames) in cycle.iter().enumerate() {
            let expected = match cue {
                0 => Some(left),
                2 => Some(1 - left),
                _ => None,
            };
            let mut closed = [0; 2];
            let mut decisive = [0; 2];
            let mut matched = 0;
            for &frame in frames {
                self.update(&mut state, frame);
                for i in 0..2 {
                    closed[i] += usize::from(state[i]);
                    // A single spike followed by a long run in the hysteresis
                    // band must not count as a convincing sustained wink.
                    let clear = if expected == Some(i) {
                        frame[i] >= self.close[i]
                    } else {
                        frame[i] <= self.reopen[i]
                    };
                    decisive[i] += usize::from(clear);
                }
                if (0..2).all(|i| state[i] == (expected == Some(i))) {
                    matched += 1;
                }
            }
            let n = frames.len();
            let valid = matched * 100 >= n * 85
                && (0..2).all(|i| {
                    decisive[i] * 100 >= n * 60
                        && (expected == Some(i) || closed[i] * 100 <= n * 10)
                });
            passed &= valid;
            metrics.push(json!({
                "frames":n, "expected_closed_channel":expected.map(|i|i+1),
                "closed_frames":closed, "decisive_frames":decisive,
                "matched_frames":matched, "passed":valid
            }));
        }
        (passed, metrics)
    }
}

pub fn learn(grid: &[Point], cues: &[Vec<Point>]) -> Value {
    let mut metrics = json!({
        "grid_frames":grid.len(),
        "cue_frames":cues.iter().map(Vec::len).collect::<Vec<_>>()
    });
    let reject = |reason: &str, metrics: Value| json!({"accepted":false, "reason":reason, "metrics":metrics});
    if grid.len() < 60 || cues.len() != 8 || cues.iter().any(|c| c.len() < 15) {
        return reject("insufficient open-grid or wink frames", metrics);
    }
    if !grid
        .iter()
        .chain(cues.iter().flatten())
        .flatten()
        .all(|v| (-0.25..=1.25).contains(v))
    {
        return reject("invalid closure score", metrics);
    }

    let (train, test) = cues.split_at(4);
    // Compare each slot with itself across prompts. Absolute lid scores
    // can differ considerably between eyes even when both are open.
    let left_response: Point =
        std::array::from_fn(|i| quantile(&train[0], i, 0.5) - quantile(&train[2], i, 0.5));
    metrics["left_minus_right_median"] = json!(left_response);
    let left = match left_response {
        [a, b] if a > 0. && b < 0. => 0,
        [a, b] if a < 0. && b > 0. => 1,
        _ => return reject("wink prompts did not identify distinct channels", metrics),
    };
    let mut thresholds = Thresholds {
        close: [0.; 2],
        reopen: [0.; 2],
    };
    let mut separable = true;
    let mut limits = vec![];
    for i in 0..2 {
        let cue = if i == left { 0 } else { 2 };
        // Include the opposite wink, which can partially squint the open eye.
        // Quantiles keep occasional blinks out of the open baseline.
        let grid_open = quantile(grid, i, 0.90);
        let open = train
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != cue)
            .map(|(_, frames)| quantile(frames, i, 0.80))
            .fold(grid_open, f64::max);
        let shut = quantile(&train[cue], i, 0.25);
        let gap = shut - open;
        limits.push(json!({"grid_p90":grid_open, "open_upper":open, "closed_p25":shut}));
        let close = (open + 0.65 * gap).clamp(0.115, 0.90);
        let reopen = (open + 0.20 * gap).clamp(0.08, close - 0.032);
        separable &= gap >= 0.05 && reopen >= open && close < shut;
        thresholds.close[i] = close;
        thresholds.reopen[i] = reopen;
    }
    metrics["channels"] = json!(limits);
    if !separable {
        return reject("open and closed scores lack separation", metrics);
    }

    // Ordinary bilateral blinks are expected during the grid. Limit the
    // fraction of open-grid frames that would switch to monocular tracking.
    let mut state = [false; 2];
    let mut unilateral = 0;
    let mut bilateral = 0;
    for &frame in grid {
        thresholds.update(&mut state, frame);
        unilateral += usize::from(state[0] != state[1]);
        bilateral += usize::from(state[0] && state[1]);
    }
    metrics["grid_unilateral_frames"] = json!(unilateral);
    metrics["grid_bilateral_frames"] = json!(bilateral);
    let (trained, training) = thresholds.score(train, left);
    let (validated, validation) = thresholds.score(test, left);
    metrics["training"] = json!(training);
    metrics["validation"] = json!(validation);
    if unilateral * 100 > grid.len() * 5 || (unilateral + bilateral) * 100 > grid.len() * 15 {
        return reject("excessive closures during open-grid tracking", metrics);
    }
    if !trained || !validated {
        return reject(
            "closure classification failed on individual frames",
            metrics,
        );
    }
    json!({"accepted":true,"metrics":metrics,"profile":{
        "version":1,"left_channel":left+1,
        "close":thresholds.close,"reopen":thresholds.reopen
    }})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Vec<Point>, Vec<Vec<Point>>) {
        // Deliberately different ranges, with the left eye in the second slot.
        let mut grid = vec![[0.04, 0.16]; 200];
        grid[5..10].fill([0.95, 0.95]);
        let cues = [[0.08, 0.58], [0.06, 0.17], [0.30, 0.22], [0.09, 0.15]]
            .into_iter()
            .cycle()
            .take(8)
            .map(|p| vec![p; 40])
            .collect();
        (grid, cues)
    }

    #[test]
    fn reversed_slots_and_ordinary_blinks() {
        let (grid, mut cues) = fixture();
        cues[4][3] = [0.08, 0.40]; // remains closed inside the hysteresis band
        let report = learn(&grid, &cues);
        assert_eq!(report["accepted"], true, "{report}");
        let profile = &report["profile"];
        assert_eq!(profile["left_channel"], 2);
        assert_eq!(report["metrics"]["validation"][0]["matched_frames"], 40);
        assert_eq!(report["metrics"]["grid_bilateral_frames"], 5);
        for i in 0..2 {
            let close = profile["close"][i].as_f64().unwrap();
            let reopen = profile["reopen"][i].as_f64().unwrap();
            assert!(reopen >= 0.08 && reopen + 0.03 <= close && close <= 0.90);
        }
        cues[4].fill([0.08, 0.55]);
        assert_eq!(learn(&grid, &cues)["profile"], *profile);
    }

    #[test]
    fn rejects_missing_invalid_or_ambiguous_data() {
        let (grid, mut cues) = fixture();
        assert_eq!(learn(&grid, &cues[..7])["accepted"], false);
        assert_eq!(learn(&grid[..2], &cues)["accepted"], false);
        cues[7][1][0] = f64::NAN;
        assert_eq!(learn(&grid, &cues)["accepted"], false);
        cues[7][1][0] = 0.05;
        cues[2].fill([0.11, 0.18]);
        assert_eq!(learn(&grid, &cues)["accepted"], false);
        cues[2] = cues[0].clone();
        assert_eq!(learn(&grid, &cues)["accepted"], false);
    }

    #[test]
    fn rejects_holdout_misses_false_closures_and_sticky_states() {
        for (cue, frame) in [
            (4, [0.05, 0.15]),
            (5, [0.05, 0.55]),
            (6, [0.31, 0.55]),
            (7, [0.19, 0.15]),
        ] {
            let (grid, mut cues) = fixture();
            cues[cue][..12].fill(frame);
            let report = learn(&grid, &cues);
            assert_eq!(report["accepted"], false, "{report}");
            assert!(report.get("profile").is_none());
        }
        let (mut grid, cues) = fixture();
        grid[20..34].fill([0.5, 0.15]);
        assert_eq!(learn(&grid, &cues)["accepted"], false);
    }
}
