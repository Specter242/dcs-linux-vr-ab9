//! Short measurements on separate headset placements. Only the last run
//! asks for winks, so their aftereffects cannot contaminate the gaze grid.
use super::{
    receive, save, write_capture, Cue, Frame, Point, Target, Window, CUES, CYCLE, MAX_GAP, VALUES,
};
use crate::{
    adaptive::{Tracker, STARTUP},
    fit, xr,
};
use anyhow::{bail, ensure, Result};
use serde_json::json;
use std::{
    ffi::OsStr,
    hash::{BuildHasher, RandomState},
    net::UdpSocket,
    path::Path,
    time::{Duration, Instant},
};

// Append squint and widen, right then left, to each complete training frame.
pub(super) const WIDTH: usize = VALUES + 4;
const TRANSITION: Duration = Duration::from_millis(1500);
const RECOVERY: Duration = Duration::from_secs(20);
// Look away immediately after the last open cue. A tracker that keeps
// reporting the pre-wink center must miss all four off-center targets.
const POST: [Point; 5] = [[8., 0.], [0., -9.], [-8., 0.], [0., 8.], fit::CENTER];

struct Observation {
    ms: u64,
    frame: Frame,
    phase: &'static str,
    index: usize,
    scored: bool,
    estimate: serde_json::Value,
}

#[derive(Default)]
struct Timeline {
    origin: Option<Instant>,
    rows: Vec<Observation>,
    first: usize,
    tracker: Option<Tracker>,
}

impl Timeline {
    fn record(
        &mut self,
        now: Instant,
        phase: &'static str,
        index: usize,
        scored: bool,
        batch: &[Frame],
    ) -> Result<()> {
        let ms = now
            .duration_since(*self.origin.get_or_insert(now))
            .as_millis() as u64;
        // Startup frames are calibrated together after all three windows
        // pass. Validation then supplies only timestamps and features.
        let startup = phase == "grid" && index < STARTUP.len();
        for frame in batch {
            let estimate = match &mut self.tracker {
                Some(tracker) if !startup => tracker.step(ms, frame, false)?,
                _ => serde_json::Value::Null,
            };
            self.rows.push(Observation {
                ms,
                frame: frame.clone(),
                phase,
                index,
                scored,
                estimate,
            });
        }
        Ok(())
    }

    fn end_attempt(&mut self, accepted: bool) {
        // Replay includes discarded attempts for temporal continuity but
        // they cannot supply calibration samples or count toward accuracy.
        if !accepted {
            for sample in &mut self.rows[self.first..] {
                sample.scored = false;
            }
        }
        self.first = self.rows.len();
    }
}

fn targets() -> Vec<Point> {
    let mut locations = vec![
        [16, 12],
        [16, -17],
        [-16, 12],
        [-16, -17],
        [0, -9],
        [-8, 0],
        [8, 0],
    ];
    // A fresh per-run key breaks the association between pitch and elapsed
    // time. Save the actual order and reserve two centers for drift scoring.
    let seed = RandomState::new();
    locations.sort_by_key(|p| seed.hash_one(p));
    locations.insert(0, [0, 0]);
    locations.insert(5, [0, 0]);
    locations.push([0, 0]);
    locations.into_iter().map(|p| p.map(f64::from)).collect()
}

fn stable_fixation(frames: &[Frame]) -> bool {
    let open: Vec<fit::Pair> = frames
        .iter()
        .filter(|f| f[2] <= 0.35 && f[5] <= 0.35)
        .map(|f| [0, 3].map(|i| [f[i + 1], f[i]].map(|v| (v as f64 - 0.5) * 90.)))
        .collect();
    open.len() * 5 >= frames.len() * 3 && fit::fixation(&open).is_some()
}

#[derive(Default)]
struct Check {
    placement: u8,
    targets: Vec<Point>,
    grid: Vec<Window>,
    cues: Vec<Window>,
    transitions: Vec<Window>,
    post: Vec<Window>,
    timeline: Option<Timeline>,
    recovery: Window,
    last: Option<Instant>,
    window: Window,
    transition: Window,
    attempts: usize,
    discarded: usize,
}

impl Check {
    fn new(placement: u8) -> Self {
        Self {
            placement,
            targets: targets(),
            ..Self::default()
        }
    }

    fn adaptive(tracker: Tracker) -> Self {
        let mut check = Self::new(3);
        // Require a fresh movement before scoring the first validation point.
        if check.targets[1] == STARTUP[STARTUP.len() - 1] {
            check.targets.swap(1, 2);
        }
        check.targets.splice(..1, STARTUP);
        check.timeline = Some(Timeline {
            tracker: Some(tracker),
            ..Timeline::default()
        });
        check
    }

    fn target(&self) -> Option<Target> {
        if let Some(&[x, y]) = self.targets.get(self.grid.len()) {
            Some((x as f32, y as f32, Cue::Normal))
        } else if self.placement != 3 {
            None
        } else if self.cues.len() < CUES {
            Some((0., 0., CYCLE[self.cues.len() % CYCLE.len()]))
        } else if self.timeline.is_some() && self.post.len() < POST.len() {
            let [x, y] = POST[self.post.len()];
            Some((x as f32, y as f32, Cue::Normal))
        } else if self.recovery.frames.is_empty() {
            Some((0., 0., Cue::Normal))
        } else {
            None
        }
    }

    fn frame(&mut self, now: Instant, ready: bool, batch: Vec<Frame>) -> Result<Option<Target>> {
        let Some(target) = self.target() else {
            return Ok(None);
        };
        let grid = self.grid.len() < self.targets.len();
        let first = self.grid.is_empty();
        let gap = self
            .last
            .replace(now)
            .is_some_and(|t| now.duration_since(t) > MAX_GAP);
        if !ready || gap {
            // After a cue has been displayed there is no way to replay its
            // onset or reconstruct the missing part of its recovery.
            ensure!(grid, "lost tracking during wink or recovery");
            if let Some(timeline) = &mut self.timeline {
                timeline.end_attempt(false);
            }
            self.window = Window::default();
            if !ready {
                return Ok(Some((0., 0., Cue::Normal)));
            }
        }

        let start = *self.window.start.get_or_insert(now);
        let age = now.duration_since(start);
        let wink = target.2 != Cue::Normal;
        let post =
            self.timeline.is_some() && self.cues.len() == CUES && self.post.len() < POST.len();
        let (settle, length) = if first {
            (Duration::from_secs(2), Duration::from_secs(2))
        } else if post && self.post.len() == POST.len() - 1 {
            (Duration::from_millis(700), Duration::from_secs(2))
        } else if grid || post {
            (Duration::from_millis(700), Duration::from_millis(900))
        } else if wink {
            (TRANSITION, TRANSITION)
        } else {
            (Duration::ZERO, RECOVERY)
        };
        if let Some(timeline) = &mut self.timeline {
            let (phase, index) = if grid {
                ("grid", self.grid.len())
            } else if wink {
                ("cue", self.cues.len())
            } else if post {
                ("post", self.post.len())
            } else {
                ("recovery", 0)
            };
            // Packets drained on the frame that switches targets still
            // belong to the previous target, outside its scored interval.
            timeline.record(
                now,
                phase,
                index,
                (settle..settle + length).contains(&age),
                &batch,
            )?;
        }
        let Some(elapsed) = age.checked_sub(settle) else {
            if wink {
                self.transition.collect(age, batch, false);
            }
            return Ok(Some(target));
        };
        if elapsed < length {
            self.window.collect(elapsed, batch, false);
            return Ok(Some(target));
        }

        let window = std::mem::take(&mut self.window);
        if grid {
            let startup = self.timeline.is_some() && self.grid.len() < STARTUP.len();
            let accepted =
                window.covered(length) && (!(first || startup) || stable_fixation(&window.frames));
            if let Some(timeline) = &mut self.timeline {
                timeline.end_attempt(accepted);
            }
            if accepted {
                self.grid.push(window);
                self.attempts = 0;
                if startup && self.grid.len() == STARTUP.len() {
                    if let Some(tracker) = self.timeline.as_mut().and_then(|t| t.tracker.as_mut()) {
                        tracker.calibrate([
                            &self.grid[0].frames,
                            &self.grid[1].frames,
                            &self.grid[2].frames,
                        ])?;
                    }
                }
                eprintln!(
                    "Measured target {} of {}",
                    self.grid.len(),
                    self.targets.len()
                );
            } else {
                self.discarded += 1;
                self.attempts += 1;
                ensure!(
                    self.attempts < 3,
                    "target {} lacked continuous data or a stable startup fixation after three attempts",
                    self.grid.len() + 1
                );
                eprintln!("Repeating sparse target or unstable startup fixation");
            }
        } else if wink {
            ensure!(
                self.transition.covered(TRANSITION) && window.covered(length),
                "sparse data during wink cue {}",
                self.cues.len() + 1
            );
            self.transitions.push(std::mem::take(&mut self.transition));
            self.cues.push(window);
        } else if post {
            ensure!(
                window.covered(length),
                "sparse data during post-wink target {}",
                self.post.len() + 1
            );
            self.post.push(window);
        } else {
            ensure!(window.covered(length), "sparse data during wink recovery");
            self.recovery = window;
        }

        // Drain the old sample before presenting the new cue. Each timestamp
        // measures receipt at an XR frame, not camera exposure or display.
        let next = self.target();
        if let Some((_, _, cue)) = next {
            self.window.start = Some(now);
            if cue != Cue::Normal {
                eprintln!("Wink cue: {cue:?}");
            } else if self.cues.len() == CUES
                && (self.timeline.is_none() || self.post.len() == POST.len())
            {
                eprintln!("Keep looking at the center dot for 20 seconds");
            }
        }
        Ok(next)
    }

    fn finish(&self, dir: &Path, session: Result<()>) -> Result<()> {
        let mut report = json!({"placement":self.placement, "completed_targets":self.grid.len(),
            "completed_cues":self.cues.len(), "discarded_intervals":self.discarded});
        if let Err(error) = session.and_then(|_| {
            ensure!(self.target().is_none(), "incomplete headset placement");
            Ok(())
        }) {
            report["reason"] = json!(error.to_string());
            save(&dir.join("report.json"), &report)?;
            return Err(error);
        }
        fn frames(blocks: &[Window]) -> Vec<&Vec<Frame>> {
            blocks.iter().map(|b| &b.frames).collect()
        }
        fn times(blocks: &[Window]) -> Vec<&Vec<u64>> {
            blocks.iter().map(|b| &b.elapsed_ms).collect()
        }
        let mut data = json!({
                "placement":self.placement, "targets_deg":self.targets,
                "grid":frames(&self.grid), "grid_ms":times(&self.grid),
                "cues":frames(&self.cues), "cues_ms":times(&self.cues),
                "transitions":frames(&self.transitions), "transitions_ms":times(&self.transitions),
                "recovery":self.recovery.frames, "recovery_ms":self.recovery.elapsed_ms,
        });
        if let Some(timeline) = &self.timeline {
            data["startup_targets_deg"] = json!(STARTUP);
            data["post_targets_deg"] = json!(POST);
            data["post"] = json!(frames(&self.post));
            data["post_ms"] = json!(times(&self.post));
            data["timeline"] = serde_json::Value::Array(timeline.rows.iter().map(|row| json!({
                "ms":row.ms, "frame":row.frame, "estimate":row.estimate, "phase":row.phase, "index":row.index, "scored":row.scored,
            })).collect());
        }
        write_capture(dir, &data)?;
        save(&dir.join("report.json"), &report)
    }
}

pub(super) fn run(dir: &Path, rx: &UdpSocket, placement: &OsStr, adaptive: bool) -> Result<()> {
    let placement = match placement.to_str() {
        Some("1") => 1,
        Some("2") => 2,
        Some("3") => 3,
        _ => bail!("DCS_GAZE_RESEAT must be 1, 2 or 3"),
    };
    ensure!(
        !adaptive || placement == 3,
        "adaptive check requires DCS_GAZE_RESEAT=3"
    );
    let mut check = if adaptive {
        let path = dir
            .parent()
            .expect("output directory")
            .join("adaptive.json");
        Check::adaptive(Tracker::load(&path)?)
    } else {
        Check::new(placement)
    };
    let session = xr::run(|ready| {
        let batch = receive(rx, WIDTH)?;
        check.frame(Instant::now(), ready, batch)
    });
    check.finish(dir, session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::training::decode;
    use serde_json::Value;
    use std::{fs, os::unix::fs::PermissionsExt};

    fn sample(ms: u64) -> Frame {
        let mut f = vec![0.; WIDTH];
        f[..6].copy_from_slice(&[0.5, 0.6, 0.1, 0.6, 0.5, 0.1]);
        f[6] = ms as f32;
        f[VALUES..].copy_from_slice(&[0.1, 0.2, 0.3, 0.4]);
        f
    }

    #[test]
    fn requires_the_extended_stream_with_valid_expressions() {
        let original = sample(0);
        let mut bytes: Vec<_> = original.iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(decode(&bytes, WIDTH).unwrap(), original);
        assert!(decode(&bytes[..4 * VALUES], WIDTH).is_none());
        assert!(decode(&bytes, VALUES).is_none());
        bytes[4 * VALUES..4 * VALUES + 4].copy_from_slice(&f32::INFINITY.to_le_bytes());
        assert!(decode(&bytes, WIDTH).is_none());
    }

    #[test]
    fn checks_only_the_initial_center_for_stability() {
        let mut c = Check::new(1);
        let t = Instant::now();
        for ms in (0..=9600).step_by(20) {
            let mut s = sample(ms);
            if (4000..8000).contains(&ms) {
                if ms == 7000 {
                    s[2] = 0.9;
                } // ordinary blink
            } else if ms % 40 == 0 {
                s[0] = 0.7;
            }
            c.frame(t + Duration::from_millis(ms), true, vec![s])
                .unwrap();
        }
        assert_eq!(c.discarded, 1);
        assert_eq!(c.grid.len(), 2);
        assert_eq!(c.grid[0].frames[0][6], 6000.);
    }

    #[test]
    fn interruptions_cannot_masquerade_as_wink_onset() {
        let mut c = Check::new(3);
        c.grid.resize_with(10, Window::default);
        let t = Instant::now();
        c.frame(t, true, vec![]).unwrap();
        assert!(c
            .frame(t + Duration::from_millis(20), false, vec![])
            .is_err());
        assert!(c.frame(t + Duration::from_secs(1), true, vec![]).is_err());
    }

    #[test]
    fn adaptive_timeline_covers_retries_saccades_winks_and_recovery() {
        let mut check = Check::adaptive(Tracker::test_tracker());
        assert_eq!(check.targets.len(), 12);
        assert_eq!(&check.targets[..3], &STARTUP);
        assert_ne!(check.targets[2], check.targets[3]);
        assert_eq!(check.targets[7], fit::CENTER);
        assert_eq!(check.targets[11], fit::CENTER);
        let start = Instant::now();
        // Lose the first center attempt to a closed eye and the first
        // lateral attempt to scatter. Both must repeat before validation.
        let post_start = 4000 + 1600 + 21600 + 24000;
        let end = post_start + 4 * 1600 + 2700 + 20000;
        for ms in (0..=end).step_by(20) {
            let mut frame = sample(ms);
            let (x, y, _) = check.target().unwrap();
            frame[0] = 0.5 + (y - 3.) / 90.;
            frame[1] = 0.5 + x / 90.;
            frame[3] = 0.5 + y / 90.;
            frame[4] = frame[1];
            if ms < 4000 {
                frame[2] = 0.9;
            } else if (8000..9600).contains(&ms) && ms % 40 == 0 {
                frame[0] = 0.7;
            }
            let mut batch = vec![frame];
            if ms == 6200 {
                let mut second = batch[0].clone();
                second[6] = 6201.;
                batch.push(second); // received together
            }
            let result = check
                .frame(start + Duration::from_millis(ms), true, batch)
                .unwrap();
            if ms < 12800 {
                let index = if ms < 8000 {
                    0
                } else if ms < 11200 {
                    1
                } else {
                    2
                };
                let [x, y] = STARTUP[index];
                assert_eq!(result, Some((x as f32, y as f32, Cue::Normal)));
            }
            if (post_start..post_start + 9100).contains(&ms) {
                let index = ((ms - post_start) / 1600).min(4) as usize;
                let [x, y] = POST[index];
                assert_eq!(result, Some((x as f32, y as f32, Cue::Normal)));
            }
            assert_eq!(result.is_none(), ms == end);
        }
        assert_eq!(check.discarded, 2);
        assert_eq!(check.grid[1].frames[0][6], 10300.);
        assert_eq!(check.grid[2].frames[0][6], 11900.);
        assert_eq!(check.grid[3].frames[0][6], 13500.);
        let dir = std::env::temp_dir().join(format!("gaze-adaptive-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        check.finish(&dir, Ok(())).unwrap();
        let file = dir.join("training.json");
        let data: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(data["startup_targets_deg"], json!(STARTUP));
        assert_eq!(data["post_targets_deg"], json!(POST));
        assert_eq!(data["post_ms"][0][0], 0);
        assert_eq!(data["post_ms"][4][99], 1980);
        let rows = data["timeline"].as_array().unwrap();
        assert_eq!(rows.len(), end as usize / 20 + 2);
        assert_eq!(rows[310]["ms"], 6200);
        assert_eq!(rows[311]["ms"], 6200);
        assert_eq!(rows[311]["frame"][6], 6201.);
        assert!(rows
            .windows(2)
            .all(|p| p[0]["ms"].as_u64() <= p[1]["ms"].as_u64()));
        assert!(rows[..300].iter().all(|r| r["scored"] == false));
        assert_eq!(rows[300]["scored"], true);
        for row in rows {
            if row["phase"] == "grid" && row["index"].as_u64().unwrap() < 3 {
                assert!(row["estimate"].is_null());
            } else {
                let cal = &row["estimate"]["startup"];
                assert_eq!(cal["applied"], true);
                assert!(cal["right_weight"].as_f64().unwrap() < 0.5);
                assert!((cal["offset_deg"][0][1].as_f64().unwrap() + 3.).abs() < 0.001);
            }
        }
        for (phase, key, count) in [
            ("grid", "grid", 12),
            ("cue", "cues", 8),
            ("post", "post", 5),
            ("recovery", "recovery", 1),
        ] {
            for i in 0..count {
                let scored = rows
                    .iter()
                    .filter(|r| r["phase"] == phase && r["index"] == i && r["scored"] == true)
                    .map(|r| &r["frame"]);
                let block = if phase == "recovery" {
                    &data[key]
                } else {
                    &data[key][i]
                };
                assert!(scored.eq(block.as_array().unwrap().iter()));
            }
        }
        fs::remove_file(file).unwrap();
        fs::remove_file(dir.join("report.json")).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn records_three_placements_with_winks_only_after_all_grids() {
        for placement in 1..=3 {
            let mut c = Check::new(placement);
            assert_eq!(c.targets.len(), 10);
            for i in [0, 5, 9] {
                assert_eq!(c.targets[i], fit::CENTER);
            }
            for p in [
                [16., 12.],
                [16., -17.],
                [-16., 12.],
                [-16., -17.],
                [0., -9.],
                [-8., 0.],
                [8., 0.],
            ] {
                assert!(c.targets.contains(&p));
            }
            let t = Instant::now();
            let mut finished = None;
            for ms in (0..65000).step_by(20) {
                let result = c
                    .frame(t + Duration::from_millis(ms), true, vec![sample(ms)])
                    .unwrap();
                let Some((x, y, cue)) = result else {
                    finished = Some(ms);
                    break;
                };
                if ms < 18400 {
                    assert_eq!(cue, Cue::Normal);
                    assert_eq!([x as f64, y as f64], c.targets[c.grid.len()]);
                } else {
                    assert_eq!(placement, 3);
                    assert_eq!((x, y), (0., 0.));
                    let index = (ms - 18400) as usize / 3000;
                    assert_eq!(
                        cue,
                        if index < CUES {
                            CYCLE[index % 4]
                        } else {
                            Cue::Normal
                        }
                    );
                }
            }
            assert_eq!(finished, Some(if placement == 3 { 62400 } else { 18400 }));
            let dir = std::env::temp_dir()
                .join(format!("gaze-placement-{}-{placement}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            c.finish(&dir, Ok(())).unwrap();
            let file = dir.join("training.json");
            assert_eq!(
                fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let data: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            assert!(data.get("timeline").is_none());
            assert!(data.get("startup_targets_deg").is_none());
            assert!(data.get("post").is_none());
            assert_eq!(data["placement"], placement);
            assert_eq!(data["grid"][0].as_array().unwrap().len(), 100);
            assert_eq!(data["grid"][0][0][6], 2000.);
            assert_eq!(data["grid_ms"][0][0], 0);
            assert_eq!(data["grid_ms"][1][44], 880);
            let cues = if placement == 3 { 8 } else { 0 };
            for (name, count) in [("grid", 10), ("cues", cues), ("transitions", cues)] {
                let blocks = data[name].as_array().unwrap();
                assert_eq!(blocks.len(), count);
                for (i, block) in blocks.iter().enumerate() {
                    let rows = block.as_array().unwrap();
                    assert_eq!(
                        rows.len(),
                        data[format!("{name}_ms")][i].as_array().unwrap().len()
                    );
                    assert!(rows.iter().all(|f| f.as_array().unwrap().len() == WIDTH));
                }
            }
            if placement == 3 {
                assert_eq!(data["transitions"][0][0][6], 18420.);
                assert_eq!(data["transitions_ms"][0][0], 20);
                assert_eq!(data["cues"][0][0][6], 19900.);
                assert_eq!(data["cues_ms"][0][0], 0);
                assert_eq!(data["recovery"][0][6], 42420.);
                assert_eq!(data["recovery_ms"][998], 19980);
            } else {
                assert_eq!(data["recovery"], json!([]));
                assert_eq!(data["recovery_ms"], json!([]));
            }
            fs::remove_file(file).unwrap();
            fs::remove_file(dir.join("report.json")).unwrap();
            fs::remove_dir(dir).unwrap();
        }
    }
}
