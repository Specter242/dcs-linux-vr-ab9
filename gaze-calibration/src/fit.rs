//! Fit a regularized quadratic map per model channel. A fixation has one vote regardless of
//! packet rate. Validation uses different locations, plus repeated center checks.
use anyhow::{ensure, Result};
use serde_json::{json, Value};

pub type Point = [f64; 2];
pub type Pair = [Point; 2];
pub type Map = [[f64; 6]; 2];
const IDENTITY: Map = [[0., 1., 0., 0., 0., 0.], [0., 0., 1., 0., 0., 0.]];
pub const CENTER: Point = [0., 0.];
// Start at center, then sweep across the panel and peripheral sightlines.
// The two lower validation points are inside the training grid.
pub const TRAIN: [Point; 25] = [
    CENTER,
    [-8., 0.],
    [-16., 0.],
    [-16., 5.],
    [-16., 12.],
    [-8., 12.],
    [0., 12.],
    [8., 12.],
    [16., 12.],
    [16., 5.],
    [8., 5.],
    [0., 5.],
    [-8., 5.],
    [8., 0.],
    [16., 0.],
    [16., -9.],
    [8., -9.],
    [0., -9.],
    [-8., -9.],
    [-16., -9.],
    [-16., -17.],
    [-8., -17.],
    [0., -17.],
    [8., -17.],
    [16., -17.],
];
pub const CHECK: [Point; 12] = [
    CENTER,
    [8., 6.],
    [-8., 6.],
    [-8., -6.],
    [8., -6.],
    [0., -8.],
    [-12., 0.],
    [0., 8.],
    [12., 0.],
    [11., -17.],
    [-11., -17.],
    CENTER,
];

pub fn distance(a: Point, b: Point) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

pub fn percentile(mut v: Vec<f64>, p: f64) -> f64 {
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

// Keep curvature bounded outside the grid. The tracker adapter implements
// the same equation in double precision before converting back to [0,1].
fn basis([x, y]: Point) -> [f64; 6] {
    let u = (x / 20.).clamp(-1., 1.);
    let v = (y / 20.).clamp(-1., 1.);
    [1., x / 20., y / 20., u * u, u * v, v * v]
}

pub fn apply(m: Map, p: Point) -> Point {
    let [_, _, _, xx, xy, yy] = basis(p);
    m.map(|[a, b, c, d, e, f]| {
        (a + b * p[0] + c * p[1] + d * xx + e * xy + f * yy).clamp(-45., 45.)
    })
}

// Solve for both axes with the same pivoted system. Scale inputs to
// roughly unit range. Penalize only curvature, preserving pure offsets,
// scale and rotation exactly. One reweighting limits isolated bad targets.
fn fit(samples: &[Pair], targets: &[Point], eye: usize) -> Result<Map> {
    ensure!(
        samples.len() == targets.len() && samples.len() >= 9,
        "insufficient training data"
    );
    let mut map = IDENTITY;
    for pass in 0..2 {
        let mut system = [[0.; 8]; 6];
        for (s, t) in samples.iter().zip(targets) {
            let p = s[eye];
            let w = if pass == 0 {
                1.
            } else {
                2.0 / distance(apply(map, p), *t).max(2.)
            };
            let z = basis(p);
            for (i, row) in system.iter_mut().enumerate() {
                for j in 0..6 {
                    row[j] += w * z[i] * z[j];
                }
                for k in 0..2 {
                    row[6 + k] += w * z[i] * t[k];
                }
            }
        }
        for (i, row) in system.iter_mut().enumerate().skip(3) {
            row[i] += 0.15;
        }
        for col in 0..6 {
            let best = (col..6)
                .max_by(|&a, &b| system[a][col].abs().total_cmp(&system[b][col].abs()))
                .unwrap();
            system.swap(col, best);
            let pivot = system[col][col];
            ensure!(
                pivot.is_finite() && pivot.abs() > 1e-7,
                "channel {} lacks independent horizontal and vertical motion",
                eye + 1
            );
            for val in &mut system[col] {
                *val /= pivot;
            }
            let pivot_row = system[col];
            for (i, row) in system.iter_mut().enumerate() {
                if i == col {
                    continue;
                }
                let scale = row[col];
                for (value, term) in row.iter_mut().zip(pivot_row) {
                    *value -= scale * term;
                }
            }
        }
        map = std::array::from_fn(|k| {
            std::array::from_fn(|j| system[j][6 + k] / if j == 1 || j == 2 { 20. } else { 1. })
        });
    }
    Ok(map)
}

fn plausible(map: &Map) -> bool {
    map.iter().enumerate().all(|(k, row)| {
        // A monotone main axis even at the extremes of the clipped basis.
        let min_slope = row[k + 1] - (2. * row[3 + 2 * k].abs() + row[4].abs()) / 20.;
        row[0].abs() <= 8.
            && (0.65..=1.35).contains(&row[k + 1])
            && row[2 - k].abs() <= 0.30
            && row[3..].iter().all(|v| v.abs() <= 6.)
            && row[3..].iter().map(|v| v.abs()).sum::<f64>() <= 8.
            && min_slope >= 0.25
    })
}

fn solve(rows: &[Pair]) -> [Result<Map>; 2] {
    let train = &rows[..TRAIN.len()];
    [fit(train, &TRAIN, 0), fit(train, &TRAIN, 1)]
}

pub fn plausible_maps(rows: &[Pair]) -> Option<[Map; 2]> {
    if rows.len() < TRAIN.len() {
        return None;
    }
    let [a, b] = solve(rows);
    let maps = [a.ok()?, b.ok()?];
    maps.iter().all(plausible).then_some(maps)
}

fn coefficients(fits: &[Result<Map>; 2]) -> Value {
    // Keep an independently solvable channel even if its peer is singular.
    json!(fits
        .each_ref()
        .map(|fit| fit.as_ref().ok().map(|m| json!({"x":m[0],"y":m[1]}))))
}

/// Partial diagnostic only. A complete validation is required for a profile.
pub fn fitted_coefficients(rows: &[Pair]) -> Value {
    if rows.len() < TRAIN.len() {
        return Value::Null;
    }
    coefficients(&solve(rows))
}

// Baballonia shares an openness-weighted pitch. Each yaw blends toward the
// other eye in proportion to its own closure. Stabilization preserves their
// mean, which approximates the receiver's direction at steady fixation.
fn combined(a: Point, b: Point, [ca, cb]: Point) -> Point {
    let wa = 1. - ca;
    let wb = 1. - cb;
    let yaw = ((wa + cb) * a[0] + (wb + ca) * b[0]) / 2.;
    let pitch = (wa * a[1] + wb * b[1]) / (wa + wb);
    [yaw, pitch]
}

fn scores(rows: &[Pair], closures: &[Point], maps: [Map; 2]) -> [[f64; 3]; 3] {
    std::array::from_fn(|k| {
        let errors: Vec<f64> = rows
            .iter()
            .zip(closures)
            .zip(CHECK)
            .map(|((s, closure), t)| {
                let a = apply(maps[0], s[0]);
                let b = apply(maps[1], s[1]);
                let p = match k {
                    0 => a,
                    1 => b,
                    _ => combined(a, b, *closure),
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

pub fn evaluate(rows: &[Pair], closures: &[Point]) -> Result<(Value, Option<Value>)> {
    ensure!(
        rows.len() == TRAIN.len() + CHECK.len()
            && closures.len() == rows.len()
            && closures
                .iter()
                .flatten()
                .all(|c| (-0.25..=0.35).contains(c))
            && rows.iter().flatten().flatten().all(|x| x.is_finite()),
        "incomplete or invalid calibration"
    );
    let (train, check) = rows.split_at(TRAIN.len());
    let check_closures = &closures[TRAIN.len()..];
    let drift: [f64; 2] = std::array::from_fn(|k| {
        let centers = [train[0][k], check[0][k], check.last().unwrap()[k]];
        centers
            .iter()
            .flat_map(|a| centers.iter().map(move |b| distance(*a, *b)))
            .fold(0., f64::max)
    });
    let raw = scores(check, check_closures, [IDENTITY; 2]);
    let fits = solve(train);
    let coefficients = coefficients(&fits);
    let mut report = json!({
        "accepted":false, "center_span_deg":drift, "raw_deg":raw,
        "center_offsets_deg":[train[0], check[0], check.last().unwrap()],
        "fitted_coefficients":coefficients,
    });
    let maps = match fits {
        [Ok(a), Ok(b)] => [a, b],
        [Err(e), _] | [_, Err(e)] => {
            report["reason"] = json!(e.to_string());
            return Ok((report, None));
        }
    };
    if let Some(eye) = maps.iter().position(|m| !plausible(m)) {
        report["reason"] = json!(format!(
            "channel {} needs an implausible correction. Check model axes, headset fit and target visibility", eye+1
        ));
        return Ok((report, None));
    }
    let corrected = scores(check, check_closures, maps);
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
        return Ok((report, Some(json!({"version":2,"eyes":coefficients}))));
    };
    report["reason"] = json!(reason);
    Ok((report, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    const OPEN: [Point; TRAIN.len() + CHECK.len()] = [[0.; 2]; TRAIN.len() + CHECK.len()];

    fn trial() -> Vec<Pair> {
        TRAIN
            .into_iter()
            .chain(CHECK)
            .map(|[x, y]| [[x * 0.9 + y * 0.08 + 3., y * 1.05 - 2.], [x - 1., y - 2.]])
            .collect()
    }
    #[test]
    fn nonlinear_maps_generalize_to_unseen_targets() {
        assert!(CHECK.iter().all(|p| *p == CENTER || !TRAIN.contains(p)));
        let rows: Vec<_> = TRAIN
            .into_iter()
            .chain(CHECK)
            .map(|[x, y]| {
                [
                    [x + 2. + 0.005 * y * y, y + 1.5 - 0.003 * x * x],
                    [x + 3. - 0.004 * x * y, y + 1.],
                ]
            })
            .collect();
        let (report, profile) = evaluate(&rows, &OPEN).unwrap();
        assert!(profile.is_some(), "{report}");
        for s in report["corrected_deg"].as_array().unwrap() {
            assert!(s[2].as_f64().unwrap() < 0.5, "{s}");
        }
        let mut outlier = rows;
        outlier[6][0][0] += 10.;
        let m = plausible_maps(&outlier).unwrap();
        assert!(distance(apply(m[0], [2., 1.5]), CENTER) < 0.5);
    }

    #[test]
    fn limits_curvature_and_extrapolation() {
        let mut m = IDENTITY;
        m[0][3] = 2.;
        m[0][4] = -1.;
        m[0][5] = 3.;
        assert_eq!(apply(m, [30., -25.]), [36., -25.]);
        assert_eq!(apply(m, [60., -60.]), [45., -45.]);
        assert!(plausible(&m));
        m[0][5] = 6.;
        assert!(!plausible(&m));
        m[0] = [0., 0.7, 0., 6., 0., 0.];
        assert!(!plausible(&m));
    }

    #[test]
    fn recovers_separate_maps() {
        let rows = trial();
        let (report, p) = evaluate(&rows, &OPEN).unwrap();
        let profile = p.unwrap();
        assert_eq!(profile["version"], 2);
        assert_eq!(profile["eyes"], report["fitted_coefficients"]);
        assert!(fitted_coefficients(&rows[..TRAIN.len() - 1]).is_null());
        assert_eq!(
            profile["eyes"],
            fitted_coefficients(&rows[..TRAIN.len() + 1])
        );
        for s in report["corrected_deg"].as_array().unwrap() {
            assert!(s[2].as_f64().unwrap() < 1e-6);
        }
    }
    #[test]
    fn lid_weight_changes_both_axes_in_model_slot_order() {
        let a = [10., 10.];
        let b = [0., 0.];
        let p = combined(a, b, [0., 0.35]);
        assert!((p[0] - 6.75).abs() < 1e-9);
        assert!((p[1] - 10. / 1.65).abs() < 1e-9);
        assert_eq!(p, combined(b, a, [0.35, 0.]));
        let rows: Vec<_> = TRAIN
            .into_iter()
            .chain(CHECK)
            .map(|[x, y]| [[x + 5., y], [x - 5., y]])
            .collect();
        // Opposite yaw errors cancel with equal lids. At unequal closure
        // the correction also helps the combined validation estimate.
        assert!(evaluate(&rows, &OPEN).unwrap().1.is_none());
        let mut closures = OPEN;
        closures[TRAIN.len()..].fill([0., 0.35]);
        let (report, profile) = evaluate(&rows, &closures).unwrap();
        assert!((report["raw_deg"][2][0].as_f64().unwrap() - 1.75).abs() < 1e-9);
        assert!(profile.is_some());
        assert!(evaluate(&rows, &closures[1..]).is_err());
        closures[0][0] = f64::NAN;
        assert!(evaluate(&rows, &closures).is_err());
    }

    #[test]
    fn retains_solvable_channel_and_rejected_coefficients() {
        let mut rows = trial();
        for row in &mut rows {
            row[0][1] = row[0][0];
            row[1][0] *= -1.;
        }
        let (report, profile) = evaluate(&rows, &OPEN).unwrap();
        assert!(profile.is_none());
        assert!(report["fitted_coefficients"][0].is_null());
        assert!(report["fitted_coefficients"][1]["x"][1].as_f64().unwrap() < 0.);

        let mut rows = trial();
        for row in &mut rows {
            row[0][0] *= -1.;
        }
        let (report, profile) = evaluate(&rows, &OPEN).unwrap();
        assert!(profile.is_none());
        assert!(report["fitted_coefficients"][0]["x"][1].as_f64().unwrap() < 0.);
        assert!(report["reason"].as_str().unwrap().contains("implausible"));
    }

    #[test]
    fn rejection_cases() {
        let unchanged: Vec<_> = TRAIN.into_iter().chain(CHECK).map(|p| [p, p]).collect();
        assert!(evaluate(&unchanged, &OPEN).unwrap().1.is_none());
        let mut rows = trial();
        rows.last_mut().unwrap()[0][0] += 2.2;
        assert!(evaluate(&rows, &OPEN).unwrap().0["reason"]
            .as_str()
            .unwrap()
            .contains("center moved"));
        let mut rows = trial();
        let lower = CHECK.iter().position(|p| p[1] == -17.).unwrap();
        rows[TRAIN.len() + lower][1][1] += 12.;
        assert!(evaluate(&rows, &OPEN).unwrap().1.is_none());
        assert!(evaluate(&rows[1..], &OPEN[1..]).is_err());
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
