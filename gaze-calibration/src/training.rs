//! Capture model outputs and embeddings from fixation intervals. The first
//! six floats stay in raw tracker order (vertical, horizontal, closure) × 2.
//! No camera images enter this process.
mod reseat;

use crate::{
    fit::{Point, CHECK, TRAIN},
    lids, save,
    xr::{self, Cue},
};
use anyhow::{bail, ensure, Result};
use serde_json::json;
use std::{
    fs::OpenOptions,
    io::{BufWriter, ErrorKind, Write},
    net::UdpSocket,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant},
};

const VALUES: usize = 6 + 212;
const GRID: usize = TRAIN.len() + CHECK.len();
const CYCLE: [Cue; 4] = [
    Cue::CloseLeft,
    Cue::BothOpen,
    Cue::CloseRight,
    Cue::BothOpen,
];
const CUES: usize = 2 * CYCLE.len();
const MAX_GAP: Duration = Duration::from_millis(200);
type Frame = Vec<f32>;
type Target = (f32, f32, Cue);

fn decode(packet: &[u8], width: usize) -> Option<Frame> {
    if packet.len() != width * 4 {
        return None;
    }
    let values: Frame = packet
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes(chunk.try_into().unwrap()))
        .collect();
    (values[..6]
        .iter()
        .chain(&values[VALUES..])
        .all(|v| (-0.25..=1.25).contains(v))
        && values[6..VALUES].iter().all(|v| v.is_finite()))
    .then_some(values)
}

fn receive(rx: &UdpSocket, width: usize) -> Result<Vec<Frame>> {
    let mut batch = Vec::new();
    // The extra byte ensures an oversized or truncated packet fails decoding.
    let mut packet = [0u8; reseat::WIDTH * 4 + 1];
    for _ in 0..256 {
        match rx.recv(&mut packet) {
            Ok(n) => {
                if let Some(frame) = decode(&packet[..n], width) {
                    if !batch.contains(&frame) {
                        batch.push(frame);
                    }
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(batch),
            Err(e) => return Err(e.into()),
        }
    }
    bail!("training stream overflow, cannot time-align queued samples")
}

#[derive(Default)]
struct Window {
    start: Option<Instant>,
    frames: Vec<Frame>,
    elapsed_ms: Vec<u64>,
    batches: usize,
    last_sample: Duration,
    max_gap: Duration,
}

impl Window {
    // A burst may contain several genuine camera frames but constitutes
    // just one timing observation. Include gaps at both ends of the window.
    fn collect(&mut self, elapsed: Duration, mut batch: Vec<Frame>, truncate: bool) {
        if batch.is_empty() {
            return;
        }
        self.max_gap = self.max_gap.max(elapsed - self.last_sample);
        self.last_sample = elapsed;
        self.batches += 1;
        if truncate {
            for frame in &mut batch {
                frame.truncate(6);
            }
        }
        self.elapsed_ms
            .extend(std::iter::repeat_n(elapsed.as_millis() as u64, batch.len()));
        self.frames.append(&mut batch);
    }

    fn covered(&self, length: Duration) -> bool {
        self.batches >= 15 && self.max_gap.max(length - self.last_sample) <= MAX_GAP
    }
}

fn write_capture(dir: &Path, data: &serde_json::Value) -> Result<()> {
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(dir.join("training.json"))?;
    let mut out = BufWriter::new(file);
    serde_json::to_writer(&mut out, data)?;
    out.flush()?;
    out.get_ref().sync_all()?;
    Ok(())
}

#[derive(Default)]
struct Capture {
    skip_winks: bool,
    grid: Vec<Vec<Frame>>,
    cues: Vec<Vec<Frame>>,
    window: Window,
    last: Option<Instant>,
    retries: usize,
    discarded: usize,
}

impl Capture {
    fn target(&self) -> Option<Target> {
        if let Some([x, y]) = TRAIN.into_iter().chain(CHECK).nth(self.grid.len()) {
            Some((x as f32, y as f32, Cue::Normal))
        } else if !self.skip_winks && self.cues.len() < CUES {
            Some((0., 0., CYCLE[self.cues.len() % CYCLE.len()]))
        } else {
            None
        }
    }

    fn frame(&mut self, now: Instant, ready: bool, batch: Vec<Frame>) -> Result<Option<Target>> {
        let Some(target) = self.target() else {
            return Ok(None);
        };
        let gap = self
            .last
            .replace(now)
            .is_some_and(|t| now.duration_since(t) > MAX_GAP);
        if !ready || gap {
            self.window = Window::default();
        }
        if !ready {
            return Ok(Some((0., 0., Cue::Normal)));
        }
        let wink = target.2 != Cue::Normal;
        let start = *self.window.start.get_or_insert_with(|| {
            if wink {
                eprintln!("Wink cue: {:?}", target.2);
            }
            now
        });
        let settle = match (wink, self.grid.is_empty()) {
            (true, _) => 1500,
            (false, true) => 4000,
            (false, false) => 700,
        };
        let Some(elapsed) = now
            .duration_since(start)
            .checked_sub(Duration::from_millis(settle))
        else {
            return Ok(Some(target));
        };
        let length = Duration::from_millis(if wink { 1500 } else { 900 });
        if elapsed < length {
            self.window.collect(elapsed, batch, wink);
            return Ok(Some(target));
        }

        let window = std::mem::take(&mut self.window);
        if !window.covered(length) {
            self.retries += 1;
            self.discarded += 1;
            ensure!(
                self.retries < 3,
                "insufficient continuous training data after three attempts"
            );
            eprintln!("Repeating training interval after sparse samples");
        } else {
            self.retries = 0;
            if wink {
                self.cues.push(window.frames);
            } else {
                self.grid.push(window.frames);
                eprintln!("Measured target {} of {GRID}", self.grid.len());
            }
        }
        // The next target is presented on this frame. Start its settle clock
        // immediately but do not carry over any packets from its predecessor.
        self.frame(now, true, Vec::new())
    }

    fn finish(&self, dir: &Path, session: Result<()>) -> Result<()> {
        let mut report = json!({"completed_targets":self.grid.len(),"completed_cues":self.cues.len(),
            "discarded_sparse_intervals":self.discarded});
        if let Err(error) = session.and_then(|_| {
            ensure!(
                self.grid.len() == GRID
                    && self.cues.len() == if self.skip_winks { 0 } else { CUES },
                "incomplete training session"
            );
            Ok(())
        }) {
            report["reason"] = json!(error.to_string());
            save(&dir.join("report.json"), &report)?;
            return Err(error);
        }

        let closure = |f: &Frame| [f[2] as f64, f[5] as f64];
        let grid: Vec<Point> = self.grid.iter().flatten().map(closure).collect();
        let cues: Vec<Vec<Point>> = self
            .cues
            .iter()
            .map(|block| block.iter().map(closure).collect())
            .collect();
        report["lids"] = if self.skip_winks {
            json!({"accepted":false, "skipped":true, "reason":"winks deferred to final pass"})
        } else {
            lids::learn(&grid, &cues)
        };

        let targets: Vec<Point> = TRAIN.into_iter().chain(CHECK).collect();
        write_capture(
            dir,
            &json!({"targets_deg":targets,"training_targets":TRAIN.len(),
            "grid":self.grid,"cues":self.cues}),
        )?;
        save(&dir.join("report.json"), &report)?;
        if report["lids"]["accepted"] == true {
            save(&dir.join("lid-candidate.json"), &report["lids"]["profile"])?;
            println!("Wink profile saved for review. Active settings unchanged.");
        } else {
            println!("No wink profile saved. {}", report["lids"]["reason"]);
        }
        Ok(())
    }
}

pub fn run(dir: &Path) -> Result<()> {
    ensure!(
        std::env::var_os("DCS_GAZE_DIAGNOSTIC").as_deref() != Some(std::ffi::OsStr::new("1")),
        "training capture and diagnostic-only mode are mutually exclusive"
    );
    let rx = UdpSocket::bind("127.0.0.1:19021")?;
    rx.set_nonblocking(true)?;
    let adaptive =
        std::env::var_os("DCS_GAZE_ADAPTIVE").as_deref() == Some(std::ffi::OsStr::new("1"));
    if let Some(placement) = std::env::var_os("DCS_GAZE_RESEAT") {
        return reseat::run(dir, &rx, &placement, adaptive);
    }
    ensure!(!adaptive, "adaptive check requires DCS_GAZE_RESEAT=3");
    let mut capture = Capture {
        skip_winks: std::env::var_os("DCS_GAZE_SKIP_WINKS").as_deref()
            == Some(std::ffi::OsStr::new("1")),
        ..Capture::default()
    };
    let session = xr::run(|ready| {
        let batch = receive(&rx, VALUES)?;
        capture.frame(Instant::now(), ready, batch)
    });
    capture.finish(dir, session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::{fs, os::unix::fs::PermissionsExt};

    fn sample(cue: Cue) -> Frame {
        let mut frame = vec![-7.; VALUES];
        frame[..6].copy_from_slice(&[0.5, 0.25, 0.05, 0.75, 0.5, 0.15]);
        match cue {
            Cue::CloseLeft => frame[5] = 0.55,
            Cue::CloseRight => frame[2] = 0.30,
            _ => {}
        }
        frame
    }

    #[test]
    fn exact_packets_only_and_burst_duplicates_removed() {
        let s = sample(Cue::Normal);
        let mut packet: Vec<_> = s.iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(decode(&packet, VALUES).unwrap(), s);
        assert!(decode(&packet[..24], VALUES).is_none());
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_nonblocking(true).unwrap();
        let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
        tx.connect(rx.local_addr().unwrap()).unwrap();
        tx.send(&packet).unwrap();
        tx.send(&packet).unwrap();
        packet.extend([0; 4]);
        tx.send(&packet).unwrap();
        packet.truncate(VALUES * 4);
        packet[24..28].copy_from_slice(&f32::NAN.to_le_bytes());
        tx.send(&packet).unwrap();
        packet[24..28].copy_from_slice(&5f32.to_le_bytes());
        tx.send(&packet).unwrap();
        packet[..4].copy_from_slice(&3f32.to_le_bytes());
        tx.send(&packet).unwrap();
        let frames = receive(&rx, VALUES).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0], s);
        assert_eq!(frames[1][6], 5.);
    }

    #[test]
    fn interrupted_or_sparse_intervals_do_not_advance() {
        let mut c = Capture::default();
        let t = Instant::now();
        let data = sample(Cue::Normal);
        for ms in (0..4600).step_by(20) {
            c.frame(t + Duration::from_millis(ms), true, vec![data.clone()])
                .unwrap();
        }
        assert_eq!(c.window.frames.len(), 30);
        c.frame(t + Duration::from_millis(4600), false, vec![])
            .unwrap();
        assert!(c.window.frames.is_empty());
        let mut stopped = false;
        for ms in (4620..21000).step_by(20) {
            // Enough packets but from too few bursts, separated by 300ms.
            let batch = if ms % 300 == 0 {
                vec![data.clone(); 20]
            } else {
                vec![]
            };
            if c.frame(t + Duration::from_millis(ms), true, batch).is_err() {
                stopped = true;
                break;
            }
        }
        assert!(stopped);
        assert!(c.grid.is_empty());
        assert_eq!(c.discarded, 3);
    }

    #[test]
    fn records_settled_grid_and_two_prompt_cycles_privately() {
        let mut capture = Capture::default();
        let t = Instant::now();
        let mut cue = Cue::Normal;
        let mut finished = None;
        for ms in (0..90000).step_by(20) {
            let mut s = sample(cue);
            s[6] = ms as f32;
            // Retain even a blink, so the classifier can count false closures.
            if ms == 4020 {
                s[2] = 0.90;
                s[5] = 0.91;
            }
            let target = capture
                .frame(t + Duration::from_millis(ms), true, vec![s])
                .unwrap();
            let Some((x, y, next)) = target else {
                finished = Some(ms);
                break;
            };
            if next == Cue::Normal {
                let [u, v] = TRAIN
                    .into_iter()
                    .chain(CHECK)
                    .nth(capture.grid.len())
                    .unwrap();
                assert_eq!((x, y), (u as f32, v as f32));
            } else {
                assert_eq!((x, y), (0., 0.));
                assert_eq!(next, CYCLE[capture.cues.len() % 4]);
            }
            cue = next;
        }
        assert_eq!(finished, Some(86500));
        assert_eq!(capture.grid[0][0][6], 4000.);
        assert_eq!(capture.grid[0][1][2], 0.90);
        assert_eq!(capture.grid[1][0][6], 5600.);
        let dir = std::env::temp_dir().join(format!("gaze-training-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        capture.finish(&dir, Ok(())).unwrap();
        let read = |name: &str| {
            let path = dir.join(name);
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            fs::remove_file(path).unwrap();
            value
        };
        let output = read("training.json");
        assert_eq!(output["training_targets"], 25);
        assert_eq!(output["targets_deg"].as_array().unwrap().len(), 37);
        for (name, count, length, width) in [("grid", 37, 45, 218), ("cues", 8, 75, 6)] {
            let blocks = output[name].as_array().unwrap();
            assert_eq!(blocks.len(), count);
            for b in blocks {
                let rows = b.as_array().unwrap();
                assert_eq!(rows.len(), length);
                assert!(rows.iter().all(|f| f.as_array().unwrap().len() == width));
            }
        }
        let report = read("report.json");
        assert_eq!(report["completed_targets"], 37);
        assert_eq!(report["completed_cues"], 8);
        assert_eq!(report["lids"]["accepted"], true);
        assert_eq!(report["lids"]["profile"], read("lid-candidate.json"));

        // A failed validation still preserves independent gaze training data.
        for f in &mut capture.cues[4] {
            f[5] = 0.15;
        }
        capture.finish(&dir, Ok(())).unwrap();
        assert_eq!(read("report.json")["lids"]["accepted"], false);
        assert!(!dir.join("lid-candidate.json").exists());
        fs::remove_file(dir.join("training.json")).unwrap();

        // The first pass in a paired run must end on the final center.
        capture.skip_winks = true;
        capture.cues.clear();
        assert!(capture.target().is_none());
        capture.finish(&dir, Ok(())).unwrap();
        assert_eq!(read("report.json")["lids"]["skipped"], true);
        assert_eq!(read("training.json")["cues"], json!([]));
        assert!(!dir.join("lid-candidate.json").exists());

        // An interrupted XR session writes only the failure report.
        assert!(capture
            .finish(&dir, Err(anyhow::anyhow!("XR stop")))
            .is_err());
        assert_eq!(read("report.json")["reason"], "XR stop");
        fs::remove_dir(dir).unwrap();
    }
}
