//! Causal, diagnostic-only gaze estimates. The tracker sees one feature vector,
//! its receipt time and an optional startup calibration. Validation targets,
//! wink prompts and future samples are never inputs.
use crate::fit::{distance, fixation, percentile, Pair, Point};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

mod recovery;
mod startup;
pub use startup::STARTUP;

const N: usize = 222;
const HOLD_MS: u64 = 120;
const GAP_MS: u64 = 200;

struct Linear(Vec<f64>);

impl Linear {
    fn read(value: &Value) -> Result<Self> {
        let row: Vec<f64> = serde_json::from_value(value.clone())?;
        ensure!(
            row.len() == N + 1 && row.iter().all(|v| v.is_finite() && v.abs() < 1e7),
            "invalid regression coefficients"
        );
        Ok(Self(row))
    }
    fn eval(&self, f: &[f32]) -> f64 {
        self.0
            .iter()
            .zip(f)
            .fold(self.0[N], |sum, (w, x)| sum + w * f64::from(*x))
    }
}

struct Model {
    correction: [[Linear; 2]; 2],
    error: [Linear; 2],
    wink: [Linear; 2],
    recovery: Linear,
}

impl Model {
    fn predict(&self, f: &[f32]) -> Pair {
        // Estimate the full correction from camera features for every frame.
        // Clamp extrapolation. Never infer center from a stationary eye.
        std::array::from_fn(|eye| {
            std::array::from_fn(|axis| {
                let raw = (f64::from(f[3 * eye + 1 - axis]) - 0.5) * 90.;
                (raw + self.correction[eye][axis].eval(f).clamp(-25., 25.)).clamp(-45., 45.)
            })
        })
    }

    fn open(&self, f: &[f32]) -> bool {
        f[2] <= 0.35 && f[5] <= 0.35 && self.wink.iter().all(|w| w.eval(f) < 0.5)
    }

    fn read(v: &Value) -> Result<Self> {
        ensure!(
            v["version"] == 1 && v["diagnostic_only"] == true,
            "expected a diagnostic model"
        );
        let pair = |p: &Value| -> Result<[Linear; 2]> {
            ensure!(
                p.as_array().is_some_and(|a| a.len() == 2),
                "expected two channels"
            );
            Ok([Linear::read(&p[0])?, Linear::read(&p[1])?])
        };
        let w = &v["gaze"]["weights"];
        ensure!(
            w.as_array().is_some_and(|a| a.len() == 2),
            "expected two eyes"
        );
        Ok(Self {
            correction: [pair(&w[0])?, pair(&w[1])?],
            error: pair(&v["gaze"]["errors"])?,
            wink: pair(&v["wink"]["wink_weights"])?,
            recovery: Linear::read(&v["wink"]["recovery_weights"])?,
        })
    }
}

#[derive(Default)]
struct History {
    time: Option<u64>,
    closed: [bool; 2],
    onset: Option<u64>,
    reopened: Option<u64>,
    bilateral: Option<u64>,
    last: Option<Point>,
    reference: Option<(Pair, Point)>,
    relative: Point,
    recovery: recovery::Recovery,
    recent: VecDeque<(u64, Point)>,
}

impl History {
    // The lid classifier can cross its threshold after the gaze estimate
    // starts to move. Only rewind to an actually observed stable fixation.
    // This look-back never delays the ordinary open-eye stream.
    fn before_wink(&self, ms: u64) -> Option<Point> {
        let points: Vec<_> = self
            .recent
            .iter()
            .filter(|(at, _)| (100..=250).contains(&(ms - at)))
            .map(|(_, p)| *p)
            .collect();
        if points.len() < 4 {
            return None;
        }
        let center =
            std::array::from_fn(|axis| percentile(points.iter().map(|p| p[axis]).collect(), 0.5));
        let stable = points
            .iter()
            .filter(|&&p| distance(p, center) <= 2.)
            .count();
        (stable * 3 >= points.len() * 2).then_some(center)
    }

    fn observe(&mut self, ms: u64, point: Point) {
        while self.recent.len() >= 48 || self.recent.front().is_some_and(|(t, _)| ms - t > 250) {
            self.recent.pop_front();
        }
        if self.recent.back().is_none_or(|(t, _)| ms > *t) {
            self.recent.push_back((ms, point));
        }
    }
}

pub struct Tracker {
    model: Model,
    offset: Pair,
    history: History,
    initial: Vec<Pair>,
    count: usize,
    anchored: Option<bool>,
    startup: Option<startup::Calibration>,
}

fn translate(a: Point, delta: Point, scale: f64) -> Point {
    std::array::from_fn(|j| a[j] + scale * delta[j])
}

fn mix(a: Point, b: Point, right: f64) -> Point {
    std::array::from_fn(|j| right * a[j] + (1. - right) * b[j])
}

impl Tracker {
    pub fn load(path: &Path) -> Result<Self> {
        let data = std::fs::read(path)?;
        ensure!(data.len() < 4_000_000, "oversized model");
        Self::new(&serde_json::from_slice(&data)?)
    }

    fn new(v: &Value) -> Result<Self> {
        Ok(Self {
            model: Model::read(v)?,
            history: History::default(),
            offset: Pair::default(),
            initial: Vec::with_capacity(160),
            count: 0,
            anchored: None,
            startup: None,
        })
    }

    fn finish_center(&mut self) {
        self.anchored = Some(false);
        if self.initial.len() * 5 >= self.count * 3 {
            if let Some((center, _)) = fixation(&self.initial) {
                if center.iter().flatten().all(|v| v.abs() <= 8.) {
                    self.offset = center;
                    self.anchored = Some(true);
                }
            }
        }
        self.initial.clear();
        self.history = History::default();
    }

    pub fn step(&mut self, ms: u64, f: &[f32], center: bool) -> Result<Value> {
        ensure!(
            f.len() == N && f.iter().all(|v| v.is_finite()),
            "invalid feature frame"
        );
        ensure!(
            self.history.time.is_none_or(|t| t <= ms),
            "time moved backwards"
        );
        if !center && self.count > 0 && self.anchored.is_none() {
            self.finish_center();
        }
        if self.history.time.is_some_and(|t| ms - t > GAP_MS) {
            self.history = History::default();
            if self.anchored.is_none() {
                self.initial.clear();
                self.count = 0;
            }
        }
        let predicted = self.model.predict(f);
        let wink = self.model.wink.each_ref().map(|w| w.eval(f));
        if center {
            ensure!(
                self.anchored.is_none() && self.startup.is_none() && self.count < 1024,
                "unexpected center request"
            );
            self.count += 1;
            if f[2] <= 0.35 && f[5] <= 0.35 && wink.iter().all(|&v| v < 0.5) {
                self.initial.push(predicted);
            }
        }
        let h = &mut self.history;
        let dt = h.time.map_or(0, |t| ms - t);
        h.time = Some(ms);
        let mut eyes: Pair = std::array::from_fn(|i| translate(predicted[i], self.offset[i], -1.));
        let strength = self.model.recovery.eval(f);
        let error = self
            .model
            .error
            .each_ref()
            .map(|w| w.eval(f).clamp(0.5, 15.));
        for i in 0..2 {
            h.closed[i] = wink[i] >= if h.closed[i] { 0.40 } else { 0.55 } || f[3 * i + 2] >= 0.65;
        }
        let closing = h.closed.iter().any(|&x| x);
        if closing {
            if h.onset.is_none() {
                h.last = h.before_wink(ms).or(h.last);
                h.recent.clear();
            }
            h.onset.get_or_insert(ms);
            if h.closed == [true, true] {
                h.bilateral = Some(ms);
                h.reference = None;
            }
            h.reopened = None;
            h.relative = [0.; 2];
        } else if h.onset.take().is_some() {
            h.reopened = Some(ms);
            h.bilateral = None;
            h.reference = None;
        }
        let recovery_age = h.reopened.map(|t| ms - t);
        let recovering =
            recovery_age.is_some_and(|age| age < 180 || (age <= 25000 && strength >= 0.5));
        let mut adjustment = h
            .recovery
            .update(ms, dt, h.closed, [f[2].into(), f[5].into()], eyes);
        let mut prior = [1., 1.];
        if let Some(right) = self.startup.as_ref().and_then(|cal| cal.right_weight) {
            // Preserve the scale of the stronger confidence and leave a lone
            // open eye alone. A rejected calibration keeps legacy behavior.
            if !closing {
                prior = [right, 1. - right].map(|p| p / right.max(1. - right));
            }
            // Eyelid asymmetry can point to the wrong eye on a new fit.
            // Suppress both the weight penalty and pitch shift together
            // when they conflict with the measured startup errors.
            let agreement = (right - 0.5) * adjustment.preference.signum();
            let gain = (0.5 + agreement * 10.).clamp(0., 1.);
            adjustment.preference *= gain;
            adjustment.pitch = adjustment.pitch.map(|v| v * gain);
        }
        let confidence: Point = std::array::from_fn(|i| {
            if h.closed[i] {
                0.
            } else {
                // The two eyes can agree on a large post-wink error.
                // Confidence is a relative score, never a probability.
                let reliability = if recovering || closing { 0.25 } else { 1. };
                let penalty = if i == 0 {
                    -adjustment.preference
                } else {
                    adjustment.preference
                };
                prior[i] * reliability * (1. - 0.85 * penalty.max(0.))
                    / (1. + (error[i] / 3.).powi(2))
            }
        });
        let weight = match h.closed {
            [true, false] => 0.,
            [false, true] => 1.,
            [true, true] => 0.5,
            _ => (confidence[0] / (confidence[0] + confidence[1])).clamp(0.12, 0.88),
        };
        // Estimate only slow *relative* misalignment between eyes. Common
        // motion passes through immediately. Keep vergence out of the yaw axis.
        let unaligned = eyes;
        if !closing && !recovering {
            let diff = (eyes[0][1] - eyes[1][1]).clamp(-6., 6.);
            h.relative[1] += (diff - h.relative[1]) * (1. - (-(dt as f64) / 600.).exp());
            // Adjust only the less reliable channel, without injecting
            // a discontinuity when the forecast ordering changes.
            let slow = h.relative[1] * (1. - adjustment.preference.abs());
            eyes[0][1] -= slow * (1. - 2. * weight).max(0.);
            eyes[1][1] += slow * (2. * weight - 1.).max(0.);
        }
        for (eye, shift) in eyes.iter_mut().zip(adjustment.pitch) {
            eye[1] += shift;
        }
        let direct = mix(eyes[0], eyes[1], weight);
        let mut output = direct;
        let mut held = false;
        if let (Some(start), Some(last)) = (h.onset, h.last) {
            // Both eyes may briefly disappear during a wink. Do not use
            // the first partially open frame as the new motion origin.
            // The extra settling period is bounded from the original onset.
            let settling = h.closed != [true, true]
                && ms - start < 300
                && h.bilateral.is_some_and(|at| ms - at < 150);
            if ms - start < HOLD_MS || settling {
                output = last;
                held = true;
            } else if h.closed != [true, true] {
                // The open eye also jumps during a wink. Track its relative
                // motion after the short hold instead of copying its angle.
                let (origin, anchor) = *h.reference.get_or_insert((eyes, last));
                let i = usize::from(h.closed[0]);
                output = translate(anchor, translate(eyes[i], origin[i], -1.), 1.);
            } else {
                // With neither eye available, report zero confidence. Avoid
                // following a closed-eye estimate or pinning a stale point.
                output = mix(last, [0.; 2], (-(dt as f64) / 180.).exp());
                h.reference = None;
            }
        }
        // Limit a transient release jump without blocking sustained motion.
        if recovery_age.is_some_and(|age| age < 150) {
            if let Some(last) = h.last {
                let limit = dt as f64 * 0.20;
                let jump = distance(output, last);
                if jump > limit {
                    output = mix(output, last, limit / jump);
                }
            }
        }
        output = output.map(|x| x.clamp(-45., 45.));
        if !closing {
            h.observe(ms, output);
        }
        h.last = Some(output);
        let mut result = json!({"eyes":eyes,"unaligned":unaligned,"recovery_preference":adjustment.preference,
            "recovery_pitch":adjustment.pitch,"xy":output,"confidence":confidence,"right_weight":weight,
            "closed":h.closed,"held":held,"recovering":recovering,"anchored":self.anchored,
            "error":error,"wink":wink,"recovery_score":strength});
        if let Some(cal) = &self.startup {
            result["startup"] = cal.report.clone();
        }
        Ok(result)
    }
}

// Optional startup prefix (flags 2, 3, 4 in order) precedes ordinary
// tracking (0). The legacy center experiment (1) is mutually exclusive.
// Every record carries a timestamp and 222 float32 features.
pub fn replay(path: &Path) -> Result<()> {
    let mut tracker = Tracker::load(path)?;
    let mut reader = BufReader::new(std::io::stdin().lock());
    let mut writer = BufWriter::new(std::io::stdout().lock());
    let mut buf = [0u8; 9 + 4 * N];
    let mut frame = [0f32; N];
    let mut blocks: Vec<Vec<Vec<f32>>> = Vec::new();
    while reader.read(&mut buf[..1])? != 0 {
        reader
            .read_exact(&mut buf[1..])
            .context("truncated replay")?;
        let ms = u64::from_le_bytes(buf[..8].try_into()?);

        for (v, b) in frame.iter_mut().zip(buf[9..].chunks_exact(4)) {
            *v = f32::from_le_bytes(b.try_into()?);
        }
        if buf[8] >= 2 {
            let index = usize::from(buf[8] - 2);
            ensure!(
                tracker.history.time.is_none()
                    && index < STARTUP.len()
                    && (index == blocks.len() || index + 1 == blocks.len()),
                "invalid startup order"
            );
            if index == blocks.len() {
                blocks.push(Vec::new());
            }
            ensure!(blocks[index].len() < 1024, "oversized startup block");
            blocks[index].push(frame.to_vec());
            continue;
        }
        if !blocks.is_empty() {
            ensure!(blocks.len() == STARTUP.len(), "incomplete startup");
            tracker.calibrate([&blocks[0], &blocks[1], &blocks[2]])?;
            blocks.clear();
        }
        serde_json::to_writer(&mut writer, &tracker.step(ms, &frame, buf[8] == 1)?)?;
        writeln!(writer)?;
    }
    ensure!(blocks.is_empty(), "startup without tracking frames");
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn test_model() -> Value {
        let zero = vec![0.; N + 1];
        let mut lid = [zero.clone(), zero.clone()];
        lid[0][2] = 1.;
        lid[1][5] = 1.;
        let mut x = zero.clone();
        x[6] = -1.;
        let mut e = zero.clone();
        e[7] = 1.;
        json!({"version":1,"diagnostic_only":true,
            "gaze":{"weights":[[x,zero],[zero,zero]],"errors":[e,zero]},
            "wink":{"wink_weights":lid,"recovery_weights":zero}})
    }
    impl Tracker {
        pub(crate) fn test_tracker() -> Self {
            let mut model = test_model();
            model["gaze"]["weights"][0][0][6] = json!(0.);
            Self::new(&model).unwrap()
        }
    }

    fn sample(x: f32) -> [f32; N] {
        let mut f = [0.; N];
        f[0] = 0.5;
        f[1] = 0.5 + x / 90.;
        f[3] = f[0];
        f[4] = f[1];
        f
    }
    fn biased(x: f32, weaker: usize) -> Vec<f32> {
        let mut f = sample(x);
        f[3 * weaker] -= 4. / 90.;
        f[3 * weaker + 1] += 2. / 90.;
        f.to_vec()
    }

    #[test]
    fn startup_measures_either_eye_and_vetoes_a_conflicting_lid_signal() {
        for weaker in 0..2 {
            let mut t = Tracker::new(&test_model()).unwrap();
            let blocks = STARTUP.map(|[x, _]| vec![biased(x as f32, weaker); 35]);
            t.calibrate(blocks.each_ref().map(Vec::as_slice)).unwrap();
            let mut f = biased(10., weaker);
            for ms in (0..1000).step_by(20) {
                let v = t.step(ms, &f, false).unwrap();
                assert_eq!(v["startup"]["applied"], true);
                assert!(v["confidence"][weaker].as_f64() < v["confidence"][1 - weaker].as_f64());
                assert!((v["xy"][0].as_f64().unwrap() - 10.).abs() < 0.001);
                assert!(v["xy"][1].as_f64().unwrap().abs() < 0.001);
            }
            // The more accurate eye shows more lid closure on reopening.
            // Do not let that alone shift it toward the previously biased eye.
            let lid = 3 * (1 - weaker) + 2;
            f[lid] = 1.;
            for ms in (1000..1600).step_by(20) {
                let v = t.step(ms, &f, false).unwrap();
                assert_eq!(v["confidence"][1 - weaker], 0.);
            }
            f[lid] = 0.12;
            f[3 * weaker] -= 5. / 90.;
            for ms in (1600..3000).step_by(20) {
                let v = t.step(ms, &f, false).unwrap();
                assert_eq!(v["recovery_preference"], 0.);
                assert_eq!(v["recovery_pitch"], json!([0., 0.]));
            }
            assert!(t.calibrate(blocks.each_ref().map(Vec::as_slice)).is_err());
            assert!(t.step(3000, &f, true).is_err());
        }
    }

    #[test]
    fn inadequate_startup_falls_back_without_a_partial_offset() {
        for fault in 0..4 {
            let mut t = Tracker::new(&test_model()).unwrap();
            let mut blocks = STARTUP.map(|[x, _]| vec![biased(x as f32, 1); 30]);
            match fault {
                0 => blocks.swap(1, 2),
                1 => blocks[0].truncate(14),
                2 => blocks[2].iter_mut().take(16).for_each(|f| f[2] = 0.9),
                _ => blocks[1].iter_mut().step_by(2).for_each(|f| f[4] += 0.2),
            }
            t.calibrate(blocks.each_ref().map(Vec::as_slice)).unwrap();
            assert_eq!(t.offset, Pair::default());
            let mut baseline = Tracker::new(&test_model()).unwrap();
            for ms in (0..1200).step_by(20) {
                let f = biased(-6., 1);
                let mut v = t.step(ms, &f, false).unwrap();
                assert_eq!(v["startup"]["applied"], false);
                v.as_object_mut().unwrap().remove("startup");
                assert_eq!(v, baseline.step(ms, &f, false).unwrap());
            }
        }
    }

    #[test]
    fn static_glance_does_not_become_center_and_low_quality_eye_loses_weight() {
        let mut t = Tracker::new(&test_model()).unwrap();
        for i in 0..100 {
            t.step(20 * i, &sample(3.), true).unwrap();
        }
        for i in 100..500 {
            let mut f = sample(11.);
            f[6] = 1.;
            f[7] = 12.;
            let v = t.step(20 * i, &f, false).unwrap();
            assert_eq!(v["anchored"], true);
            assert!(v["right_weight"].as_f64().unwrap() < 0.2);
            assert!((v["xy"][0].as_f64().unwrap() - 8.).abs() < 0.25);
        }
    }
    #[test]
    fn hold_is_bounded_and_motion_resumes() {
        let mut t = Tracker::new(&test_model()).unwrap();
        t.step(0, &sample(4.), false).unwrap();
        let mut f = sample(23.);
        f[2] = 0.8;
        for ms in [10, 60, 120, 130, 140] {
            let v = t.step(ms, &f, false).unwrap();
            assert_eq!(v["held"], ms < 130);
            assert!((v["xy"][0].as_f64().unwrap() - 4.).abs() < 0.001);
        }
        f[4] += 0.1;
        let v = t.step(165, &f, false).unwrap();
        assert!((v["xy"][0].as_f64().unwrap() - 13.).abs() < 0.001);
        let v = t.step(180, &sample(0.), false).unwrap();
        assert_eq!(v["recovering"], true);
        let v = t.step(390, &sample(-8.), false).unwrap();
        assert_eq!(v["recovering"], false);
        assert!((v["xy"][0].as_f64().unwrap() + 8.).abs() < 0.001);
        assert!(t.step(380, &f, false).is_err());
    }
    #[test]
    fn rewind_requires_a_stable_pre_wink_history() {
        let mut t = Tracker::new(&test_model()).unwrap();
        for ms in (0..200).step_by(20) {
            t.step(ms, &sample(5.), false).unwrap();
        }
        t.step(200, &sample(12.), false).unwrap();
        let mut wink = sample(18.);
        wink[5] = 1.;
        let v = t.step(240, &wink, false).unwrap();
        assert!((v["xy"][0].as_f64().unwrap() - 5.).abs() < 0.01);
        let mut history = History::default();
        for i in 0..10 {
            history.observe(i * 20, [3. * i as f64, 0.]);
        }
        assert!(history.before_wink(200).is_none());
    }

    #[test]
    fn brief_bilateral_blink_does_not_become_monocular_motion_origin() {
        let mut t = Tracker::new(&test_model()).unwrap();
        t.step(0, &sample(1.), false).unwrap();
        let mut wink = sample(20.);
        wink[5] = 1.;
        t.step(10, &wink, false).unwrap();
        wink[2] = 1.;
        t.step(115, &wink, false).unwrap();
        wink[2] = 0.1;
        assert_eq!(t.step(150, &wink, false).unwrap()["held"], true);
        wink[1] = 0.5;
        let settled = t.step(300, &wink, false).unwrap();
        assert_eq!(settled["held"], false);
        assert!((settled["xy"][0].as_f64().unwrap() - 1.).abs() < 0.01);
    }

    fn after_closure(closure: Point, duration: u64) -> Tracker {
        let mut t = Tracker::new(&test_model()).unwrap();
        let mut f = sample(6.);
        for ms in (0..1000).step_by(20) {
            t.step(ms, &f, false).unwrap();
        }
        f[2] = closure[0] as f32;
        f[5] = closure[1] as f32;
        for ms in (1000..1000 + duration).step_by(20) {
            t.step(ms, &f, false).unwrap();
        }
        t
    }

    #[test]
    fn either_eye_can_recover_first_and_shared_motion_passes_through() {
        for suspect in [0, 1] {
            for pitch in [-5., 5.] {
                let mut t = after_closure([0., 1.], 600);
                let mut f = sample(6.);
                f[3 * suspect] += pitch / 90.;
                f[3 * suspect + 2] = 0.12;
                for ms in (1600..3000).step_by(20) {
                    t.step(ms, &f, false).unwrap();
                }
                let v = t.step(3000, &f, false).unwrap();
                assert!(v["confidence"][suspect].as_f64() < v["confidence"][1 - suspect].as_f64());
                assert!(v["unaligned"][suspect][1].as_f64().unwrap().abs() > 4.9);
                assert!(v["xy"][1].as_f64().unwrap().abs() < 0.1);
                assert_eq!(v["recovery_pitch"][1 - suspect], 0.);
                assert_eq!(t.step(3000, &f, false).unwrap(), v);
                f[0] += 0.1;
                f[3] += 0.1;
                f[1] -= 0.2;
                f[4] -= 0.2;
                let moved = t.step(3020, &f, false).unwrap();
                assert!((moved["xy"][1].as_f64().unwrap() - 9.).abs() < 0.1);
                assert!((moved["xy"][0].as_f64().unwrap() + 12.).abs() < 0.1);
                let agreed = t.step(3040, &sample(6.), false).unwrap();
                assert_eq!(agreed["recovery_preference"], 0.);
                let reset = t.step(3241, &f, false).unwrap();
                assert_eq!(reset["right_weight"], 0.5);
                assert_eq!(reset["recovery_pitch"], json!([0., 0.]));
            }
        }
    }

    #[test]
    fn recovery_needs_sustained_wink_and_independent_evidence() {
        for (closure, duration, lids, offset) in [
            ([0., 1.], 120, [0., 0.1], 5.),
            ([1., 1.], 600, [0., 0.1], 5.),
            ([0., 1.], 600, [0., 0.], 5.),
            ([1., 0.], 600, [0.1, 0.16], 5.),
            ([0., 1.], 600, [0., 0.1], 0.),
        ] {
            let mut t = after_closure(closure, duration);
            let mut f = sample(4.);
            f[2] = lids[0];
            f[5] = lids[1];
            f[3] += offset / 90.;
            f[1] += 0.05;
            f[4] -= 0.05;
            for ms in (1000 + duration..3000).step_by(20) {
                let v = t.step(ms, &f, false).unwrap();
                assert_eq!(v["right_weight"], 0.5);
                assert_eq!(v["recovery_preference"], 0.);
                assert_eq!(v["eyes"][0][0], v["unaligned"][0][0]);
                assert_eq!(v["eyes"][1][0], v["unaligned"][1][0]);
            }
        }
    }

    #[test]
    fn correction_expires_even_with_short_blinks() {
        let mut t = after_closure([1., 0.], 600);
        let mut f = sample(3.);
        f[0] += 0.06;
        f[2] = 0.1;
        for ms in (1600..47000).step_by(100) {
            f[2] = if ms == 30000 { 1. } else { 0.1 };
            let v = t.step(ms, &f, false).unwrap();
            let p = v["recovery_preference"].as_f64().unwrap();
            match ms {
                5000 => assert!(p < -0.9),
                40000 => assert!((-0.6..-0.3).contains(&p)),
                46800 => assert_eq!(p, 0.),
                _ => {}
            }
        }
    }

    #[test]
    fn bad_anchor_and_malformed_inputs() {
        let mut v = test_model();
        let mut t = Tracker::new(&v).unwrap();
        for i in 0..100 {
            t.step(i * 20, &sample(10.), true).unwrap();
        }
        assert_eq!(t.step(2000, &sample(1.), false).unwrap()["anchored"], false);
        assert!(t.step(2001, &[f32::NAN; N], false).is_err());
        assert!(t.step(2002, &[0.; N - 1], false).is_err());
        v["gaze"]["weights"][0][0] = json!([0]);
        assert!(Tracker::new(&v).is_err());
    }
}
