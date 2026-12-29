//! External Linux sampler and Monado v1 timing analyzer. No OpenXR layer or DCS hook.
mod capture;
mod metrics;

use anyhow::{ensure, Context, Result};
use clap::Parser;
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io::{BufReader, Write},
    path::PathBuf,
};

#[derive(Parser)]
#[command(version, about)]
/// Measure application cadence and fresh VR frames at the Monado compositor.
enum Command {
    /// List AMD GPUs. PCI addresses are stable across DRM card renumbering.
    Devices,
    /// Sample a running process and its GPU once per second.
    Capture {
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        pid: u32,
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(2..=86400))]
        seconds: u32,
        #[arg(long)]
        label: String,
        /// Select a GPU explicitly (e.g. 0000:03:00.0).
        #[arg(long)]
        pci: Option<String>,
        #[arg(long)]
        output: PathBuf,
    },
    /// Report per-minute timing for each rendering session without a separate capture.
    Timeline {
        #[arg(long)]
        metrics: PathBuf,
        #[arg(long, default_value_t = 75.0)]
        hz: f64,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Analyze a flushed XRT_METRICS_FILE over a captured monotonic time window.
    Analyze {
        #[arg(long)]
        metrics: PathBuf,
        #[arg(long)]
        capture: PathBuf,
        /// Required if multiple sessions latch frames during the capture.
        #[arg(long)]
        session: Option<i64>,
        #[arg(long, default_value_t = 75.0)]
        hz: f64,
        #[arg(long)]
        output: Option<PathBuf>,
    },
}

fn distribution(mut values: Vec<f64>) -> Value {
    if values.is_empty() {
        return Value::Null;
    }
    values.sort_unstable_by(f64::total_cmp);
    let count = values.len();
    let percentile = |p: usize| values[(count * p).div_ceil(100) - 1];
    json!({
        "mean": values.iter().sum::<f64>() / count as f64,
        "p50": percentile(50), "p95": percentile(95), "p99": percentile(99),
        "max": values[count-1]
    })
}

fn main() -> Result<()> {
    let (result, output) = match Command::parse() {
        Command::Devices => (capture::devices()?, None),
        Command::Capture {
            pid,
            seconds,
            label,
            pci,
            output,
        } => {
            ensure!(
                !output.try_exists()?,
                "output already exists: {}",
                output.display()
            );
            (
                capture::capture(pid, seconds, &label, pci.as_deref())?,
                Some(output),
            )
        }
        Command::Timeline {
            metrics,
            hz,
            output,
        } => {
            let file = File::open(&metrics).with_context(|| metrics.display().to_string())?;
            (metrics::timeline(BufReader::new(file), hz)?, output)
        }
        Command::Analyze {
            metrics,
            capture,
            session,
            hz,
            output,
        } => {
            let meta = serde_json::from_reader(
                File::open(&capture).with_context(|| capture.display().to_string())?,
            )?;
            let file = File::open(&metrics).with_context(|| metrics.display().to_string())?;
            (
                metrics::analyze(BufReader::new(file), &meta, session, hz)?,
                output,
            )
        }
    };
    let text = serde_json::to_string_pretty(&result)?;
    if let Some(path) = output {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .with_context(|| path.display().to_string())?;
        writeln!(file, "{text}")?;
    } else {
        println!("{text}");
    }
    Ok(())
}
