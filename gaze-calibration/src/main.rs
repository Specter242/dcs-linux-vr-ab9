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

fn decode(packet: &[u8]) -> Option<Pair> {
    if packet.len() != 24 {
        return None;
    }
    let mut out = [[0.; 2]; 2];
    for (eye, bytes) in out.iter_mut().zip(packet.chunks_exact(12)) {
        let v: [f64; 3] = std::array::from_fn(|i| {
            f32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap()) as f64
        });
        // Reject either eye blinking. Never calibrate one channel against
        // an estimate filled in by the other or against a blended direction.
        if !v.iter().all(|n| (-0.25..=1.25).contains(n)) || v[2] > 0.35 {
            return None;
        }
        *eye = [(v[1] - 0.5) * 90., (v[0] - 0.5) * 90.];
    }
    Some(out)
}

#[derive(Default)]
struct Trial {
    start: Option<Instant>,
    last: Option<Instant>,
    first_sample: Option<Instant>,
    samples: Vec<Pair>,
    rows: Vec<Pair>,
    scatter: Vec<Point>,
    retries: usize,
}

impl Trial {
    fn reset(&mut self) {
        self.start = None;
        self.first_sample = None;
        self.samples.clear();
    }

    fn frame(&mut self, now: Instant, ready: bool, batch: &[Pair]) -> Result<Option<Point>> {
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
        if ms >= settle && !batch.is_empty() {
            self.first_sample.get_or_insert(now);
            // Limit one observation per displayed frame, even on packet bursts.
            self.samples.push(*batch.last().unwrap());
        }
        if ms >= settle + 850 {
            let valid = self
                .first_sample
                .is_some_and(|first| now.duration_since(first) >= Duration::from_millis(500))
                && !batch.is_empty();
            if let Some((pair, scatter)) = valid.then(|| fit::fixation(&self.samples)).flatten() {
                self.rows.push(pair);
                self.scatter.push(scatter);
                self.retries = 0;
                self.reset();
                eprintln!(
                    "Accepted target {} of {}",
                    self.rows.len(),
                    TRAIN.len() + CHECK.len()
                );
            } else if ms >= settle + 1400 {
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
    let mut trial = Trial::default();
    let mut batch = Vec::new();
    let mut packet = [0u8; 25];
    xr::run(|ready| {
        batch.clear();
        for _ in 0..256 {
            match rx.recv(&mut packet) {
                Ok(n) => {
                    if let Some(pair) = decode(&packet[..n]) {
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
    })?;
    let (mut report, profile) = fit::evaluate(&trial.rows)?;
    report["fixation_p90_radius_deg"] = serde_json::json!(trial.scatter);
    save(&dir.join("report.json"), &report)?;
    if let Some(profile) = profile {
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
    #[test]
    fn packet_layout_and_lids() {
        let mut buf = [0.25f32, 0.5, 0., 0.75, 0.25, 0.1]
            .map(f32::to_le_bytes)
            .concat();
        let p = decode(&buf).unwrap();
        assert_eq!(p, [[0., -22.5], [-22.5, 22.5]]);
        assert!(decode(&buf[..20]).is_none());
        for invalid in [0.7f32, f32::NAN] {
            buf[20..].copy_from_slice(&invalid.to_le_bytes());
            assert!(decode(&buf).is_none());
        }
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
                .frame(t + Duration::from_millis(ms), true, &[pair])
                .unwrap()
            else {
                break;
            };
            dot = p;
        }
        assert!(fit::evaluate(&trial.rows).unwrap().1.is_some());
    }
    #[test]
    fn focus_loss_and_no_data() {
        let mut trial = Trial::default();
        let t = Instant::now();
        for ms in (0..3000).step_by(20) {
            trial
                .frame(t + Duration::from_millis(ms), true, &[[fit::CENTER; 2]])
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
