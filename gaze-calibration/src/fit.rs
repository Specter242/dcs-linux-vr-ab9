//! Fit an affine map per model channel. A fixation has one vote regardless of
//! packet rate. Validation uses different locations, plus repeated center checks.
use anyhow::{ensure, Result};
use serde_json::{json, Value};

pub type Point = [f64; 2];
pub type Pair = [Point; 2];
type Map = [[f64; 3]; 2];
const IDENTITY: Map = [[0., 1., 0.], [0., 0., 1.]];
pub const CENTER: Point = [0., 0.];
pub const TRAIN: [Point; 9] = [
    CENTER,
    [-16., 0.],
    [-16., 11.],
    [0., 11.],
    [16., 11.],
    [16., 0.],
    [16., -11.],
    [0., -11.],
    [-16., -11.],
];
pub const CHECK: [Point; 10] = [
    CENTER,
    [8., 6.],
    [-8., 6.],
    [-8., -6.],
    [8., -6.],
    [0., -8.],
    [-12., 0.],
    [0., 8.],
    [12., 0.],
    CENTER,
];

pub fn distance(a: Point, b: Point) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn percentile(mut v: Vec<f64>, p: f64) -> f64 {
    v.sort_unstable_by(f64::total_cmp);
    if p == 0.5 {
        return (v[(v.len() - 1) / 2] + v[v.len() / 2]) / 2.;
    }
    v[(v.len() as f64 * p).ceil() as usize - 1]
}

pub fn fixation(samples: &[Pair]) -> Option<(Pair, Point)> {
    summarize(samples).filter(|(_, spreads)| spreads.iter().all(|s| *s <= 3.0))
}

// Keep both radii for the failure report, even when one exceeds the gate.
pub fn summarize(samples: &[Pair]) -> Option<(Pair, Point)> {
    if samples.len() < 15 {
        return None;
    }
    let mut out = [[0.; 2]; 2];
    let mut scatter = [0.; 2];
    for (eye, center) in out.iter_mut().enumerate() {
        for (axis, value) in center.iter_mut().enumerate() {
            *value = percentile(samples.iter().map(|s| s[eye][axis]).collect(), 0.5);
        }
        let spread = percentile(
            samples.iter().map(|s| distance(s[eye], *center)).collect(),
            0.9,
        );
        scatter[eye] = spread;
        if !spread.is_finite() {
            return None;
        }
    }
    Some((out, scatter))
}

fn apply(m: Map, [x, y]: Point) -> Point {
    m.map(|[a, b, c]| a + b * x + c * y)
}

fn fit(samples: &[Pair], eye: usize) -> Result<Map> {
    // Center the inputs so the intercept drops out of the 2x2 normal equations.
    // The target grid has zero mean on each axis.
    let mean: Point = std::array::from_fn(|k| {
        samples.iter().map(|s| s[eye][k]).sum::<f64>() / samples.len() as f64
    });
    let mut xx = 0.;
    let mut yy = 0.;
    let mut xy = 0.;
    let mut rhs = [[0.; 2]; 2];
    for (s, t) in samples.iter().zip(TRAIN) {
        let x = s[eye][0] - mean[0];
        let y = s[eye][1] - mean[1];
        xx += x * x;
        yy += y * y;
        xy += x * y;
        for k in 0..2 {
            rhs[k][0] += x * t[k];
            rhs[k][1] += y * t[k];
        }
    }
    let det = xx * yy - xy * xy;
    ensure!(
        det.is_finite() && det > 1.0,
        "channel {} lacks independent horizontal and vertical motion",
        eye + 1
    );
    let m = rhs.map(|[u, v]| {
        let b = (u * yy - v * xy) / det;
        let c = (v * xx - u * xy) / det;
        [-mean[0] * b - mean[1] * c, b, c]
    });
    for (k, row) in m.iter().enumerate() {
        let plausible =
            row[0].abs() <= 8. && (0.65..=1.35).contains(&row[1 + k]) && row[2 - k].abs() <= 0.30;
        ensure!(plausible,
            "channel {} needs an implausible correction. Check model axes, headset fit and target visibility", eye+1);
    }
    Ok(m)
}

// The receiver averages gaze directions. This midpoint approximates its
// unsmoothed center for small binocular disparities during steady fixation.
fn scores(rows: &[Pair], maps: [Map; 2]) -> [[f64; 3]; 3] {
    std::array::from_fn(|k| {
        let errors: Vec<f64> = rows
            .iter()
            .zip(CHECK)
            .map(|(s, t)| {
                let a = apply(maps[0], s[0]);
                let b = apply(maps[1], s[1]);
                let p = match k {
                    0 => a,
                    1 => b,
                    _ => [(a[0] + b[0]) / 2., (a[1] + b[1]) / 2.],
                };
                distance(p, t)
            })
            .collect();
        [
            percentile(errors.clone(), 0.5),
            percentile(errors.clone(), 0.9),
            percentile(errors, 1.),
        ]
    })
}

pub fn evaluate(rows: &[Pair]) -> Result<(Value, Option<Value>)> {
    ensure!(
        rows.len() == TRAIN.len() + CHECK.len()
            && rows.iter().flatten().flatten().all(|x| x.is_finite()),
        "incomplete or invalid calibration"
    );
    let (train, check) = rows.split_at(TRAIN.len());
    let drift: [f64; 2] = std::array::from_fn(|k| {
        let centers = [train[0][k], check[0][k], check.last().unwrap()[k]];
        centers
            .iter()
            .flat_map(|a| centers.iter().map(move |b| distance(*a, *b)))
            .fold(0., f64::max)
    });
    let raw = scores(check, [IDENTITY; 2]);
    let mut report = json!({
        "accepted":false, "center_span_deg":drift, "raw_deg":raw,
        "center_offsets_deg":[train[0], check[0], check.last().unwrap()],
    });
    let maps = match [fit(train, 0), fit(train, 1)] {
        [Ok(a), Ok(b)] => [a, b],
        [Err(e), _] | [_, Err(e)] => {
            report["reason"] = json!(e.to_string());
            return Ok((report, None));
        }
    };
    let corrected = scores(check, maps);
    report["corrected_deg"] = json!(corrected);
    let reason = if drift.iter().any(|d| *d > 2.) {
        "center moved over 2 degrees; a static profile cannot reliably correct this"
    } else if corrected.iter().any(|s| s[1] > 3. || s[2] > 5.) {
        "validation residuals too large"
    } else if (0..3)
        .any(|k| corrected[k][0] > raw[k][0] + 0.15 || corrected[k][1] > raw[k][1] + 0.15)
    {
        "validation regressed on at least one channel or the combined estimate"
    } else if corrected[2][0] + 0.25 > raw[2][0] {
        "combined median improvement below 0.25 degrees"
    } else {
        report["accepted"] = json!(true);
        return Ok((
            report,
            Some(json!({"version":1,"eyes":maps.map(|m|json!({"x":m[0],"y":m[1]}))})),
        ));
    };
    report["reason"] = json!(reason);
    Ok((report, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn trial() -> Vec<Pair> {
        TRAIN
            .into_iter()
            .chain(CHECK)
            .map(|[x, y]| [[x * 0.9 + y * 0.08 + 3., y * 1.05 - 2.], [x - 1., y - 2.]])
            .collect()
    }
    #[test]
    fn recovers_separate_maps() {
        let (report, p) = evaluate(&trial()).unwrap();
        assert_eq!(p.unwrap()["version"], 1);
        for s in report["corrected_deg"].as_array().unwrap() {
            assert!(s[2].as_f64().unwrap() < 1e-6);
        }
    }
    #[test]
    fn rejection_cases() {
        let unchanged: Vec<_> = TRAIN.into_iter().chain(CHECK).map(|p| [p, p]).collect();
        assert!(evaluate(&unchanged).unwrap().1.is_none());
        let mut rows = trial();
        rows.last_mut().unwrap()[0][0] += 2.2;
        assert!(evaluate(&rows).unwrap().0["reason"]
            .as_str()
            .unwrap()
            .contains("center moved"));
        let mut rows = trial();
        rows[TRAIN.len() + 2][1][1] += 12.;
        assert!(evaluate(&rows).unwrap().1.is_none());
        for s in &mut rows {
            s[0][1] = s[0][0]
        }
        assert!(evaluate(&rows).unwrap().1.is_none());
        assert!(evaluate(&rows[1..]).is_err());
        assert!(evaluate(
            &trial()
                .into_iter()
                .map(|mut s| {
                    s[0][0] *= -1.;
                    s
                })
                .collect::<Vec<_>>()
        )
        .unwrap()
        .1
        .is_none());
    }
    #[test]
    fn robust_to_isolated_outliers() {
        let mut s = [[[0., 0.]; 2]; 20];
        assert!(fixation(&s[..14]).is_none());
        s[0][1][0] = 30.;
        assert_eq!(fixation(&s), Some(([CENTER; 2], CENTER)));
        let bad = s[0];
        s[1..5].fill(bad);
        assert!(fixation(&s).is_none());
    }
}
