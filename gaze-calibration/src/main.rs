mod fit;
mod xr;

use anyhow::{ensure, Context, Result};
use fit::{Pair, Point, CHECK, TRAIN};
use std::{
    fs::OpenOptions,
    io::{ErrorKind, Write},
    net::UdpSocket,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Counts {
    packets: usize,
    closed: [usize; 2],
}

struct Sample {
    angles: Pair,
    closure: Point,
}

fn median_closure(samples: &[Point]) -> Option<Point> {
    (!samples.is_empty()).then(|| {
        std::array::from_fn(|i| fit::percentile(samples.iter().map(|v| v[i]).collect(), 0.5))
    })
}

fn decode(packet: &[u8], counts: &mut Counts) -> Option<Sample> {
    counts.packets += 1;
    if packet.len() != 24 {
        return None;
    }
    let mut out = [[0.; 2]; 2];
    let mut closure = [0.; 2];
    for (i, (eye, bytes)) in out.iter_mut().zip(packet.chunks_exact(12)).enumerate() {
        let v: [f64; 3] = std::array::from_fn(|i| {
            f32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap()) as f64
        });
        // Reject either eye blinking. Never calibrate one channel against
        // an estimate filled in by the other or against a blended direction.
        if !v.iter().all(|n| (-0.25..=1.25).contains(n)) {
            return None;
        }
        if v[2] > 0.35 {
            counts.closed[i] += 1;
        }
        closure[i] = v[2];
        *eye = [(v[1] - 0.5) * 90., (v[0] - 0.5) * 90.];
    }
    Some(Sample {
        angles: out,
        closure,
    })
}

#[derive(Default)]
struct Trial {
    diagnostic: bool,
    start: Option<Instant>,
    last: Option<Instant>,
    first_sample: Option<Instant>,
    samples: Vec<Pair>,
    // Retain the closure distribution even for frames excluded as blinks.
    all_lids: Vec<Point>,
    usable_lids: Vec<Point>,
    closure_medians: Vec<Point>,
    usable_medians: Vec<Point>,
    rows: Vec<Pair>,
    scatter: Vec<Point>,
    retries: usize,
    counts: Counts,
    failures: Vec<serde_json::Value>,
}

impl Trial {
    fn reset(&mut self) {
        self.start = None;
        self.first_sample = None;
        self.samples.clear();
        self.all_lids.clear();
        self.usable_lids.clear();
        self.counts = Counts::default();
    }

    fn frame(&mut self, now: Instant, ready: bool, batch: &[Sample]) -> Result<Option<Point>> {
        if !ready
            || self
                .last
                .is_some_and(|t| now.duration_since(t) > Duration::from_millis(200))
        {
            self.reset();
        }
        self.last = Some(now);
        if !ready {
            return Ok(Some(fit::CENTER));
        }
        let start = *self.start.get_or_insert(now);
        let ms = now.duration_since(start).as_millis();
        let settle = if self.rows.is_empty() { 2200 } else { 700 };
        // Use the newest observation per frame. Never substitute an earlier
        // open eye reading for a newer blink in the same packet burst.
        let mut usable = false;
        if let Some(sample) = batch.last().filter(|_| ms >= settle) {
            self.all_lids.push(sample.closure);
            if sample.closure.iter().all(|&lid| lid <= 0.35) {
                self.first_sample.get_or_insert(now);
                self.samples.push(sample.angles);
                self.usable_lids.push(sample.closure);
                usable = true;
            }
        }
        if ms >= settle + 850 {
            let valid = self
                .first_sample
                .is_some_and(|first| now.duration_since(first) >= Duration::from_millis(500))
                && usable;
            if let Some((pair, scatter)) = valid
                .then(|| {
                    if self.diagnostic {
                        fit::summarize(&self.samples)
                    } else {
                        fit::fixation(&self.samples)
                    }
                })
                .flatten()
            {
                self.closure_medians
                    .push(median_closure(&self.all_lids).context("missing lid data")?);
                self.usable_medians
                    .push(median_closure(&self.usable_lids).context("missing open-eye data")?);
                self.rows.push(pair);
                self.scatter.push(scatter);
                self.retries = 0;
                self.reset();
                eprintln!(
                    "Measured target {} of {}",
                    self.rows.len(),
                    TRAIN.len() + CHECK.len()
                );
            } else if ms >= settle + 1400 {
                self.failures.push(serde_json::json!({
                    "target":self.rows.len()+1,
                    "packets_including_settle":self.counts.packets,
                    "closure_flags_including_settle":self.counts.closed,
                    "usable_frames":self.samples.len(),
                    "median_closure":median_closure(&self.all_lids),
                    "median_deg":fit::summarize(&self.samples).map(|(point,_)|point),
                    "p90_radius_deg":fit::summarize(&self.samples).map(|(_,r)|r)
                }));
                self.retries += 1;
                ensure!(
                    self.retries < 3,
                    "target {} lacked stable open-eye data on three attempts",
                    self.rows.len() + 1
                );
                self.reset();
            }
        }
        Ok(TRAIN.into_iter().chain(CHECK).nth(self.rows.len()))
    }
}

fn save(path: &Path, value: &serde_json::Value) -> Result<()> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    serde_json::to_writer_pretty(&file, value)?;
    writeln!(file)?;
    file.sync_all()?;
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let dir = args
        .next()
        .context("Usage: dcs-gaze-calibrate NEW_OUTPUT_DIRECTORY")?;
    ensure!(args.next().is_none(), "expected a single output directory");
    let dir = Path::new(&dir);
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(dir)
        .context("choose a new output directory")?;
    let rx = UdpSocket::bind("127.0.0.1:19021")?;
    rx.set_nonblocking(true)?;
    let mut trial = Trial {
        diagnostic: std::env::var_os("DCS_GAZE_DIAGNOSTIC").as_deref()
            == Some(std::ffi::OsStr::new("1")),
        ..Trial::default()
    };
    let mut batch = Vec::new();
    let mut packet = [0u8; 25];
    let session = xr::run(|ready| {
        batch.clear();
        for _ in 0..256 {
            match rx.recv(&mut packet) {
                Ok(n) => {
                    if let Some(pair) = decode(&packet[..n], &mut trial.counts) {
                        batch.push(pair)
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(trial
            .frame(Instant::now(), ready, &batch)?
            .map(|[x, y]| (x as f32, y as f32)))
    });
    finish(dir, &trial, session)
}

fn finish(dir: &Path, trial: &Trial, session: Result<()>) -> Result<()> {
    let result = session.and_then(|_| fit::evaluate(&trial.rows, &trial.usable_medians));
    let mut report = match &result {
        Ok((report, _)) => report.clone(),
        Err(error) => serde_json::json!({
            "accepted":false, "reason":error.to_string(),
            "fitted_coefficients":fit::fitted_coefficients(&trial.rows),
        }),
    };
    let targets: Vec<_> = TRAIN
        .into_iter()
        .chain(CHECK)
        .take(trial.rows.len())
        .collect();
    report["diagnostic_only"] = trial.diagnostic.into();
    if trial.diagnostic {
        report["accepted"] = false.into();
        if report.get("reason").is_none() {
            report["reason"] = "diagnostic run only".into();
        }
    }
    report["completed_targets"] = trial.rows.len().into();
    report["targets_deg"] = serde_json::json!(targets);
    report["median_deg"] = serde_json::json!(trial.rows);
    report["median_closure"] = serde_json::json!(trial.closure_medians);
    report["usable_median_closure"] = serde_json::json!(trial.usable_medians);
    report["failed_attempts"] = serde_json::json!(trial.failures);
    report["fixation_p90_radius_deg"] = serde_json::json!(trial.scatter);
    save(&dir.join("report.json"), &report)?;
    let (_, profile) = result?;
    if let Some(profile) = profile.filter(|_| !trial.diagnostic) {
        save(&dir.join("candidate.json"), &profile)?;
        println!("Candidate saved for review. Active settings unchanged.");
    } else {
        println!("No candidate saved. {}", report["reason"]);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn open(angles: Pair) -> Sample {
        Sample {
            angles,
            closure: [0.1, 0.2],
        }
    }
    #[test]
    fn packet_layout_and_lids() {
        let mut buf = [0.25f32, 0.5, 0., 0.75, 0.25, 0.1]
            .map(f32::to_le_bytes)
            .concat();
        let mut counts = Counts::default();
        let p = decode(&buf, &mut counts).unwrap();
        assert_eq!(p.angles, [[0., -22.5], [-22.5, 22.5]]);
        assert!(decode(&buf[..20], &mut counts).is_none());
        for invalid in [0.7f32, f32::NAN] {
            buf[20..].copy_from_slice(&invalid.to_le_bytes());
            assert_eq!(decode(&buf, &mut counts).is_none(), invalid.is_nan());
        }
        assert_eq!(counts.closed, [0, 1]);
    }
    #[test]
    fn unstable_channel_produces_only_diagnostics() {
        let t = Instant::now();
        let mut trial = Trial::default();
        let failure = (0..2000)
            .find_map(|n| {
                let noisy = if n % 2 == 0 { -6. } else { 6. };
                trial
                    .frame(
                        t + Duration::from_millis(n * 16),
                        true,
                        &[open([fit::CENTER, [noisy, 0.]])],
                    )
                    .err()
            })
            .unwrap();
        let dir = std::env::temp_dir().join(format!("gaze-report-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        assert!(finish(&dir, &trial, Err(failure)).is_err());
        let file = dir.join("report.json");
        let report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(!dir.join("candidate.json").exists());
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert_eq!(report["accepted"], false);
        let attempts = report["failed_attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 3);
        assert!(attempts.iter().all(
            |a| a["p90_radius_deg"][0] == 0.0 && a["p90_radius_deg"][1].as_f64().unwrap() > 3.0
        ));
    }
    #[test]
    fn rejected_closures_remain_visible() {
        let t = Instant::now();
        let mut trial = Trial::default();
        for n in 0..240 {
            let shut = Sample {
                angles: [fit::CENTER; 2],
                closure: [0.6, 0.1],
            };
            trial
                .frame(
                    t + Duration::from_millis(n * 16),
                    true,
                    &[open([fit::CENTER; 2]), shut],
                )
                .unwrap();
        }
        assert!(trial.rows.is_empty());
        assert_eq!(
            trial.failures[0]["median_closure"],
            serde_json::json!([0.6, 0.1])
        );
        assert_eq!(trial.failures[0]["usable_frames"], 0);
    }
    #[test]
    fn diagnostic_never_activates_a_fit() {
        let mut trial = Trial {
            diagnostic: true,
            ..Trial::default()
        };
        let t = Instant::now();
        let mut dot = fit::CENTER;
        for n in 0..3200 {
            let [x, y] = dot;
            let jitter = match n % 5 {
                0 => 6.,
                1 => -6.,
                _ => 0.,
            };
            let pair = [[x + 2. + jitter, y], [x + 2., y]];
            let Some(next) = trial
                .frame(t + Duration::from_millis(n * 16), true, &[open(pair)])
                .unwrap()
            else {
                break;
            };
            dot = next;
        }
        assert!(fit::evaluate(&trial.rows, &trial.usable_medians)
            .unwrap()
            .1
            .is_some());
        assert!(trial.scatter.iter().all(|s| s[0] > 3.));
        let dir = std::env::temp_dir().join(format!("gaze-diag-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        finish(&dir, &trial, Ok(())).unwrap();
        assert!(!dir.join("candidate.json").exists());
        let path = dir.join("report.json");
        let data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(data["accepted"], false);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn synthetic_session() {
        let t = Instant::now();
        let mut trial = Trial::default();
        let mut dot = fit::CENTER;
        for ms in (0..45_000).step_by(16) {
            let [x, y] = dot;
            let pair = [[x + 3., y + 1.], [x - 1., y + 1.]];
            let Some(p) = trial
                .frame(t + Duration::from_millis(ms), true, &[open(pair)])
                .unwrap()
            else {
                break;
            };
            dot = p;
        }
        assert!(fit::evaluate(&trial.rows, &trial.usable_medians)
            .unwrap()
            .1
            .is_some());
    }
    #[test]
    fn focus_loss_and_no_data() {
        let mut trial = Trial::default();
        let t = Instant::now();
        for ms in (0..3000).step_by(20) {
            trial
                .frame(
                    t + Duration::from_millis(ms),
                    true,
                    &[open([fit::CENTER; 2])],
                )
                .unwrap();
        }
        trial
            .frame(t + Duration::from_millis(3000), false, &[])
            .unwrap();
        assert!(trial.samples.is_empty());
        assert!((3001..20000).step_by(20).any(|ms| trial
            .frame(t + Duration::from_millis(ms), true, &[])
            .is_err()));
    }
}
