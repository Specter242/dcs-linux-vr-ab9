//! Sample Linux counters on the same monotonic clock as Monado.
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const SECOND: u64 = 1_000_000_000;

struct Gpu {
    pci: String,
    device: PathBuf,
}

fn number(path: &Path) -> Option<i64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn gpus() -> Result<Vec<Gpu>> {
    let mut cards = Vec::new();
    for entry in fs::read_dir("/sys/class/drm")? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(index) = name.to_str().and_then(|s| s.strip_prefix("card")) else {
            continue;
        };
        let device = entry.path().join("device");
        if index.parse::<u32>().is_err() || !device.join("gpu_busy_percent").exists() {
            continue;
        }
        if fs::read_to_string(device.join("vendor"))?.trim() != "0x1002" {
            continue;
        }
        let pci = device
            .canonicalize()?
            .file_name()
            .context("missing PCI address")?
            .to_string_lossy()
            .into_owned();
        cards.push(Gpu { pci, device });
    }
    cards.sort_by(|a, b| a.pci.cmp(&b.pci));
    Ok(cards)
}

pub fn devices() -> Result<Value> {
    let mut list = Vec::new();
    for gpu in gpus()? {
        list.push(json!({
            "pci": gpu.pci,
            "card": gpu.device.parent().and_then(Path::file_name).and_then(|s| s.to_str()),
            "device_id": fs::read_to_string(gpu.device.join("device"))?.trim(),
            "vram_total_bytes": number(&gpu.device.join("mem_info_vram_total")),
        }));
    }
    Ok(Value::Array(list))
}

fn drm_pci(info: &str) -> Option<&str> {
    info.lines()
        .find_map(|line| line.strip_prefix("drm-pdev:").map(str::trim))
}

fn process_gpus(process: &Path) -> Result<BTreeSet<String>> {
    let mut addresses = BTreeSet::new();
    for entry in
        fs::read_dir(process.join("fdinfo")).context("cannot inspect DRM fds, use --pci")?
    {
        let entry = entry?;
        // Avoid reading unrelated fdinfo (e.g. large epoll watch lists).
        let Ok(target) = fs::read_link(process.join("fd").join(entry.file_name())) else {
            continue;
        };
        if !target.starts_with("/dev/dri") {
            continue;
        }
        let Ok(info) = fs::read_to_string(entry.path()) else {
            continue;
        };
        if let Some(pci) = drm_pci(&info) {
            addresses.insert(pci.to_owned());
        }
    }
    Ok(addresses)
}

fn select<'a>(cards: &'a [Gpu], pci: Option<&str>, in_use: &BTreeSet<String>) -> Result<&'a Gpu> {
    ensure!(!cards.is_empty(), "no AMD GPU counters found");
    let addr = match pci {
        Some(addr) => addr,
        None if in_use.len() == 1 => in_use.first().unwrap(),
        None if in_use.is_empty() && cards.len() == 1 => return Ok(&cards[0]),
        None => anyhow::bail!("ambiguous GPU, use devices and specify --pci"),
    };
    cards
        .iter()
        .find(|gpu| gpu.pci.eq_ignore_ascii_case(addr))
        .with_context(|| format!("no AMD GPU counters for PCI device {addr}"))
}

struct Stats {
    ticks: u64,
    start: u64,
    pages: u64,
}

fn parse_stat(stat: &str) -> Result<Stats> {
    // comm (field 2) may contain spaces and right parentheses.
    let mut fields = stat
        .rsplit_once(')')
        .context("invalid process stat")?
        .1
        .split_whitespace();
    let state = fields.next().context("no process state")?;
    ensure!(!matches!(state, "Z" | "X" | "x"), "captured process exited");
    let mut field = |skip| -> Result<u64> {
        Ok(fields
            .nth(skip)
            .context("truncated process stat")?
            .parse()?)
    };
    let ticks = field(10)? + field(0)?; // 14, 15: utime, stime
    let start = field(6)?; // 22: starttime
    let pages = field(1)?; // 24: rss
    Ok(Stats {
        ticks,
        start,
        pages,
    })
}

fn now_ns() -> Result<u64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts points to writable storage for a timespec.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(ts.tv_sec as u64 * SECOND + ts.tv_nsec as u64)
}

fn wait_until(deadline: u64) -> Result<()> {
    let ts = libc::timespec {
        tv_sec: (deadline / SECOND) as _,
        tv_nsec: (deadline % SECOND) as _,
    };
    loop {
        // SAFETY: ts lives across the call. Absolute waits ignore remaining time.
        let error = unsafe {
            libc::clock_nanosleep(
                libc::CLOCK_MONOTONIC,
                libc::TIMER_ABSTIME,
                &ts,
                std::ptr::null_mut(),
            )
        };
        match error {
            0 => return Ok(()),
            libc::EINTR => continue,
            _ => return Err(std::io::Error::from_raw_os_error(error).into()),
        }
    }
}

pub fn capture(pid: u32, seconds: u32, label: &str, pci: Option<&str>) -> Result<Value> {
    ensure!(seconds >= 2, "capture requires at least two seconds");
    let process = PathBuf::from(format!("/proc/{pid}"));
    let stats = || -> Result<Stats> {
        parse_stat(
            &fs::read_to_string(process.join("stat"))
                .with_context(|| format!("cannot read stats for PID {pid}"))?,
        )
    };
    let identity = stats()?.start;
    let cards = gpus()?;
    let in_use = if pci.is_some() {
        BTreeSet::new()
    } else {
        process_gpus(&process)?
    };
    let gpu = select(&cards, pci, &in_use)?;
    let device = &gpu.device;
    let hw = fs::read_dir(device.join("hwmon"))
        .context("missing AMD hwmon directory")?
        .flatten()
        .map(|e| e.path())
        .find(|p| fs::read_to_string(p.join("name")).is_ok_and(|s| s.trim() == "amdgpu"))
        .context("no amdgpu sensors")?;
    let sensors = [
        ("gpu_busy_percent", device.join("gpu_busy_percent")),
        ("vram_bytes", device.join("mem_info_vram_used")),
        ("vram_total_bytes", device.join("mem_info_vram_total")),
        ("gtt_bytes", device.join("mem_info_gtt_used")),
        ("power_microwatts", hw.join("power1_average")),
        ("junction_millicelsius", hw.join("temp2_input")),
        ("gpu_clock_hz", hw.join("freq1_input")),
    ];
    // SAFETY: sysconf takes only a selector and returns -1 on error.
    let (hz, page) = unsafe {
        (
            libc::sysconf(libc::_SC_CLK_TCK),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    ensure!(
        hz > 0 && page > 0,
        "invalid system clock tick rate or page size"
    );
    let mut samples = Vec::new();
    let mut previous = stats()?;
    ensure!(previous.start == identity, "PID {pid} was reused");
    let start = now_ns()?;
    let mut last = start;
    for offset in 1..=seconds {
        let deadline = start + u64::from(offset) * SECOND;
        wait_until(deadline)?;
        let now = now_ns()?;
        ensure!(
            now < deadline + SECOND,
            "missed a sample interval, retry capture"
        );
        let current = stats()?;
        ensure!(
            current.start == identity && current.ticks >= previous.ticks,
            "PID {pid} changed"
        );
        let cpu = (current.ticks - previous.ticks) as f64 * 100.0 * SECOND as f64
            / hz as f64
            / (now - last) as f64;
        let mut sample = json!({
            "monotonic_ns": now,
            "dcs_cpu_one_core_percent": cpu,
            "dcs_rss_bytes": current.pages * page as u64,
        });
        for (name, file) in &sensors {
            sample[*name] = json!(number(file));
        }
        samples.push(sample);
        previous = current;
        last = now;
    }
    let mut hardware = json!({});
    for name in sensors
        .iter()
        .map(|s| s.0)
        .chain(["dcs_cpu_one_core_percent", "dcs_rss_bytes"])
    {
        hardware[name] =
            crate::distribution(samples.iter().filter_map(|s| s[name].as_f64()).collect());
    }
    Ok(json!({
        "label": label, "pid": pid, "gpu_pci": gpu.pci, "samples": samples,
        "start_monotonic_ns": start, "end_monotonic_ns": last, "hardware": hardware,
        "mission_before": null, "mission_after": null,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_gpu_selection_requires_evidence() {
        let dgpu = "0000:03:00.0";
        let igpu = "0000:0f:00.0";
        let cards = [igpu, dgpu].map(|pci| Gpu {
            pci: pci.into(),
            device: PathBuf::new(),
        });
        let mut used = BTreeSet::new();
        assert!(select(&cards, None, &used).is_err());
        let info = "pos:\t0\ndrm-driver:\tamdgpu\ndrm-pdev:\t0000:03:00.0\n";
        used.insert(drm_pci(info).unwrap().to_owned());
        assert_eq!(select(&cards, None, &used).unwrap().pci, dgpu);
        used.insert(igpu.into());
        assert!(select(&cards, None, &used).is_err());
        assert_eq!(select(&cards, Some(dgpu), &used).unwrap().pci, dgpu);
        assert!(select(&cards, Some("0000:01:00.0"), &used).is_err());
    }

    #[test]
    fn stat_handles_parentheses_and_dead_processes() {
        let stat = "3 (DCS) MT) S 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24";
        let s = parse_stat(stat).unwrap();
        assert_eq!((s.ticks, s.start, s.pages), (29, 22, 24));
        assert!(parse_stat(&stat.replace(" S ", " Z ")).is_err());
        assert!(parse_stat("3 (exited) S").is_err());
    }
}
