//! Wire subset of https://gitlab.freedesktop.org/monado/utilities/metrics/-/blob/main/proto/monado_metrics.proto
//! Unknown record kinds/fields are skipped by prost. Require a v1 header.
use crate::distribution;
use anyhow::{ensure, Context, Result};
use prost::Message;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    io::BufRead,
};

#[derive(Message)]
struct Record {
    #[prost(message, optional, tag = "1")]
    version: Option<Version>,
    #[prost(message, optional, tag = "2")]
    frame: Option<Frame>,
    #[prost(message, optional, tag = "3")]
    used: Option<Latch>,
    #[prost(message, optional, tag = "5")]
    gpu: Option<SystemGpu>,
}

#[derive(Message)]
struct Version {
    #[prost(uint32, tag = "1")]
    major: u32,
}

#[derive(Message)]
struct Frame {
    #[prost(int64, tag = "1")]
    session: i64,
    #[prost(int64, tag = "2")]
    id: i64,
    #[prost(uint64, tag = "5")]
    deadline: u64,
    #[prost(uint64, tag = "10")]
    wake: u64,
    #[prost(uint64, tag = "11")]
    begin: u64,
    #[prost(uint64, tag = "12")]
    submit: u64,
    #[prost(uint64, tag = "13")]
    done: u64,
    #[prost(bool, tag = "14")]
    discarded: bool,
}

#[derive(Message)]
struct Latch {
    #[prost(int64, tag = "1")]
    session: i64,
    #[prost(int64, tag = "2")]
    id: i64,
    #[prost(int64, tag = "3")]
    system: i64,
    #[prost(uint64, tag = "4")]
    time: u64,
}

#[derive(Message)]
struct SystemGpu {
    #[prost(int64, tag = "1")]
    system: i64,
    #[prost(uint64, tag = "2")]
    start: u64,
    #[prost(uint64, tag = "3")]
    end: u64,
}

fn next_record(input: &mut impl BufRead, buf: &mut Vec<u8>) -> Result<Record> {
    let mut prefix = [0; 10];
    for byte in &mut prefix {
        input
            .read_exact(std::slice::from_mut(byte))
            .context("truncated record length")?;
        if *byte < 128 {
            break;
        }
    }
    let len = prost::decode_length_delimiter(&prefix[..])?;
    ensure!(
        (1..=1024 * 1024).contains(&len),
        "invalid Monado record size {len}"
    );
    buf.resize(len, 0);
    input
        .read_exact(buf)
        .context("truncated record, close Monado to flush metrics")?;
    Ok(Record::decode(buf.as_slice())?)
}

#[derive(Default)]
struct Session {
    frames: BTreeMap<i64, Frame>,
    latches: Vec<Latch>,
}

fn ms(end: u64, start: u64) -> f64 {
    (i128::from(end) - i128::from(start)) as f64 / 1e6
}

pub fn analyze(
    mut input: impl BufRead,
    meta: &Value,
    session: Option<i64>,
    hz: f64,
) -> Result<Value> {
    let start = meta["start_monotonic_ns"]
        .as_u64()
        .context("missing capture start")?;
    let end = meta["end_monotonic_ns"]
        .as_u64()
        .context("missing capture end")?;
    ensure!(
        start < end && hz.is_finite() && hz > 0.,
        "invalid window or refresh rate"
    );
    let window = start..end;
    let mut buf = Vec::new();
    let header = next_record(&mut input, &mut buf)?;
    ensure!(
        header.version.is_some_and(|v| v.major == 1),
        "expected Monado v1 header"
    );
    let mut sessions = BTreeMap::<i64, Session>::new();
    let mut gpu = HashMap::new();
    while !input.fill_buf()?.is_empty() {
        let r = next_record(&mut input, &mut buf)?;
        ensure!(r.version.is_none(), "multiple metrics streams in one file");
        if let Some(f) = r.frame.filter(|f| !f.discarded) {
            let previous = sessions
                .entry(f.session)
                .or_default()
                .frames
                .insert(f.id, f);
            ensure!(previous.is_none(), "duplicate session frame ID");
        }
        if let Some(u) = r.used {
            sessions.entry(u.session).or_default().latches.push(u);
        }
        if let Some(g) = r.gpu.filter(|g| g.end >= g.start && g.start > 0) {
            gpu.insert(g.system, ms(g.end, g.start));
        }
    }
    let counts: BTreeMap<_, _> = sessions
        .iter()
        .map(|(id, s)| (*id, s.frames.len()))
        .collect();
    let sid = if let Some(id) = session {
        id
    } else {
        let active: Vec<_> = sessions
            .iter()
            .filter(|(_, s)| s.latches.iter().any(|u| window.contains(&u.time)))
            .map(|(id, _)| *id)
            .collect();
        ensure!(
            !active.is_empty(),
            "no latches in capture window, check recording and timestamps"
        );
        ensure!(
            active.len() == 1,
            "multiple rendering sessions {active:?}, select --session"
        );
        active[0]
    };
    let Session {
        frames,
        mut latches,
    } = sessions
        .remove(&sid)
        .context("session absent from stream")?;
    // Join before trimming. A frame may wake before the window or latch after it.
    let mut first = HashMap::new();
    latches.sort_unstable_by_key(|l| l.time);
    for u in &latches {
        first.entry(u.id).or_insert(u.time);
    }
    latches.retain(|l| window.contains(&l.time));
    let mut completed: Vec<_> = frames
        .values()
        .filter(|f| window.contains(&f.done))
        .collect();
    completed.sort_unstable_by_key(|f| f.done);
    let n = completed.len();
    ensure!(
        n >= 2 && latches.len() >= 2,
        "too few frames or latches for session {sid}"
    );
    let elapsed = ms(latches.last().unwrap().time, latches[0].time) / 1000.;
    let min_wake = completed.iter().map(|f| f.wake).min().unwrap();
    let max_wake = completed.iter().map(|f| f.wake).max().unwrap();
    ensure!(
        elapsed > 0. && min_wake > 0 && max_wake > min_wake,
        "invalid latch or wake span"
    );

    let mut longest = 0;
    let mut run = 0;
    let mut repeats = 0;
    let mut gaps = Vec::new();
    for pair in latches.windows(2) {
        let u = &pair[1];
        if u.id != pair[0].id {
            run = 0;
            continue;
        }
        repeats += 1;
        run += 1;
        longest = longest.max(run);
        // Diagnostic only. Completing a newer image doesn't prove it was
        // eligible for display or that changing the margin would rescue it.
        use std::ops::Bound::{Excluded, Unbounded};
        if let Some((_, next)) = frames.range((Excluded(u.id), Unbounded)).next() {
            gaps.push(ms(next.done, u.time));
        }
    }
    let transitions = latches.len() - 1;
    let stage =
        |measure: fn(&Frame) -> f64| distribution(completed.iter().map(|f| measure(f)).collect());
    let percent = |predicate: &dyn Fn(&Frame) -> bool| {
        100. * completed.iter().filter(|f| predicate(f)).count() as f64 / n as f64
    };
    let intervals = completed
        .windows(2)
        .map(|w| ms(w[1].done, w[0].done))
        .collect();
    let age = latches
        .iter()
        .filter_map(|u| frames.get(&u.id).map(|f| ms(u.time, f.wake)))
        .collect();
    let delay = completed
        .iter()
        .filter_map(|f| first.get(&f.id).map(|t| ms(*t, f.done)))
        .collect();
    let compositor = latches
        .iter()
        .filter_map(|l| gpu.get(&l.system).copied())
        .collect();
    Ok(json!({
        "label": meta["label"], "session_id": sid, "session_frame_counts": counts,
        "hardware": meta["hardware"], "gpu_pci": meta["gpu_pci"],
        "window_seconds": ms(end,start) / 1000., "refresh_hz": hz,
        "application_frames": n, "compositor_latches": latches.len(),
        "application_fps": (n-1) as f64 * 1000. / ms(max_wake,min_wake),
        "latches_per_second": transitions as f64 / elapsed,
        "fresh_frame_fps": (transitions-repeats) as f64 / elapsed,
        "reused_frame_percent": 100. * repeats as f64 / transitions as f64,
        "longest_consecutive_reused_latches": longest,
        "reused_latches": repeats,
        "reuse_newer_frame_already_done": gaps.iter().filter(|g| **g <= 0.).count(),
        "reuse_newer_frame_done_within_1ms_after": gaps.iter().filter(|g| **g > 0. && **g <= 1.).count(),
        "reuse_no_newer_frame_recorded": repeats - gaps.len(),
        "reuse_to_next_completion_ms": distribution(gaps),
        "frame_interval_ms": distribution(intervals),
        "wake_to_latch_ms": distribution(age),
        "completion_to_first_latch_ms": distribution(delay),
        "compositor_gpu_ms": distribution(compositor),
        "application_work_ms": stage(|f| ms(f.done,f.wake)),
        "wake_to_begin_ms": stage(|f| ms(f.begin,f.wake)),
        "begin_to_submit_ms": stage(|f| ms(f.submit,f.begin)),
        "submit_to_gpu_done_ms": stage(|f| ms(f.done,f.submit)),
        "gpu_done_lateness_ms": stage(|f| ms(f.done,f.deadline)),
        "completed_frames_never_latched_percent": percent(&|f| !first.contains_key(&f.id)),
        "work_over_refresh_budget_percent": percent(&|f| ms(f.done,f.wake) > 1000./hz),
        "predicted_gpu_deadline_late_percent": percent(&|f| f.done > f.deadline)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> Value {
        json!({"start_monotonic_ns":10_000_000,"end_monotonic_ns":50_000_000})
    }

    fn fixture() -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut push = |r: Record| r.encode_length_delimited(&mut bytes).unwrap();
        push(Record {
            version: Some(Version { major: 1 }),
            ..Default::default()
        });
        // Frame 1 completes before the window, frame 4 latches after it.
        for (id, done, discarded) in [(1, 9, false), (2, 15, true), (3, 21, false), (4, 38, false)]
        {
            push(Record {
                frame: Some(Frame {
                    session: 7,
                    id,
                    wake: (done - 8) * 1_000_000,
                    begin: (done - 7) * 1_000_000,
                    submit: (done - 2) * 1_000_000,
                    done: done * 1_000_000,
                    deadline: (done + 1) * 1_000_000,
                    discarded,
                }),
                ..Default::default()
            });
        }
        for (id, system) in [(1, 1), (1, 2), (3, 3), (3, 4), (4, 5)] {
            push(Record {
                used: Some(Latch {
                    session: 7,
                    id,
                    system,
                    time: system as u64 * 10_000_000,
                }),
                ..Default::default()
            });
        }
        push(Record {
            gpu: Some(SystemGpu {
                system: 2,
                start: 22_000_000,
                end: 22_500_000,
            }),
            ..Default::default()
        });
        bytes
    }

    #[test]
    fn joins_across_window_and_ignores_discarded_frames() {
        let v = analyze(&fixture()[..], &window(), None, 75.).unwrap();
        assert_eq!(v["application_frames"], 2);
        assert_eq!(v["compositor_latches"], 4);
        assert_eq!(v["longest_consecutive_reused_latches"], 1);
        assert_eq!(v["reused_latches"], 2);
        assert_eq!(v["reuse_newer_frame_already_done"], 1);
        assert_eq!(v["reuse_newer_frame_done_within_1ms_after"], 1);
        assert_eq!(v["wake_to_latch_ms"]["max"], 27.0);
        assert_eq!(v["completed_frames_never_latched_percent"], 0.0);
        assert_eq!(v["completion_to_first_latch_ms"]["max"], 12.0);
        assert_eq!(v["gpu_done_lateness_ms"]["p99"], -1.0);
        assert_eq!(v["compositor_gpu_ms"]["mean"], 0.5);
        assert!((v["fresh_frame_fps"].as_f64().unwrap() - 100. / 3.).abs() < 1e-8);
    }

    #[test]
    fn requires_explicit_session_for_concurrent_overlay() {
        let mut b = fixture();
        Record {
            used: Some(Latch {
                session: 42,
                time: 30_000_000,
                ..Default::default()
            }),
            ..Default::default()
        }
        .encode_length_delimited(&mut b)
        .unwrap();
        assert!(analyze(&b[..], &window(), None, 75.).is_err());
        assert!(analyze(&b[..], &window(), Some(7), 75.).is_ok());
        assert!(analyze(&b[..], &window(), Some(8), 75.).is_err());
    }

    #[test]
    fn malformed_or_truncated_inputs_fail() {
        let mut b = fixture();
        b.pop();
        assert!(analyze(&b[..], &window(), None, 75.).is_err());
        for tail in [vec![128], vec![255; 10], vec![0], vec![0xff, 0xff, 0x7f]] {
            let mut b = fixture();
            b.extend(tail);
            assert!(analyze(&b[..], &window(), None, 75.).is_err());
        }
        let mut invalid_version = fixture();
        invalid_version[4] = 2;
        assert!(analyze(&invalid_version[..], &window(), None, 75.).is_err());
        assert!(analyze(&fixture()[..], &window(), None, f64::NAN).is_err());
    }
}
