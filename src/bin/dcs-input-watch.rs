//! Follow DCS controller creation records. Profile recovery stays in dcs-input-sync.
use anyhow::{ensure, Context, Result};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

fn creation(line: &str) -> Option<(&str, &str)> {
    let (_, record) = line.split_once("created [")?;
    let (device, id) = record.split_once("] with full id [")?;
    let (guid, _) = id
        .strip_prefix(device)?
        .strip_prefix(" {")?
        .split_once('}')?;
    let valid = guid.len() == 36
        && guid.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        });
    valid.then_some((device, guid))
}

#[derive(Default)]
struct Watch {
    devices: HashMap<String, String>,
    identity: (u64, u64),
    offset: u64,
    checkpoint: Vec<u8>,
    partial: Vec<u8>,
}

impl Watch {
    fn record(&mut self, out: &mut impl Write) -> io::Result<()> {
        let line = String::from_utf8_lossy(&self.partial);
        let Some((device, guid)) = creation(&line) else {
            return Ok(());
        };
        let Some(previous) = self.devices.get_mut(device) else {
            return Ok(());
        };
        if previous.as_str() != guid {
            guid.clone_into(previous);
            writeln!(out, "{device}\t{guid}")?;
        }
        Ok(())
    }

    fn scan(&mut self, path: &Path, out: &mut impl Write) -> io::Result<()> {
        let file = match File::open(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result?,
        };
        let meta = file.metadata()?;
        self.read_log(file, (meta.dev(), meta.ino()), meta.len(), out)
    }

    fn read_log(
        &mut self,
        mut file: impl Read + Seek,
        identity: (u64, u64),
        len: u64,
        out: &mut impl Write,
    ) -> io::Result<()> {
        // A truncate followed by rapid regrowth may leave the same inode and size.
        // Compare a small overlap before trusting the old cursor.
        let mut buf = [0; 16384];
        let overlap = self.checkpoint.len();
        if self.identity == identity && len >= self.offset {
            file.seek(SeekFrom::Start(self.offset - overlap as u64))?;
            if let Err(e) = file.read_exact(&mut buf[..overlap]) {
                if e.kind() == io::ErrorKind::UnexpectedEof {
                    return Ok(()); // Concurrent truncation. Retry on the next tick.
                }
                return Err(e);
            }
        }
        if self.identity != identity || len < self.offset || self.checkpoint != buf[..overlap] {
            file.rewind()?;
            self.identity = identity;
            self.offset = 0;
            self.checkpoint.clear();
            self.partial.clear();
        }
        // Snapshot the end so an active writer can't keep us from checking the PID.
        let mut input = file.take(len - self.offset);
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            self.offset += n as u64;
            self.checkpoint.extend_from_slice(&buf[..n]);
            self.checkpoint
                .drain(..self.checkpoint.len().saturating_sub(256));
            for part in buf[..n].split_inclusive(|&b| b == b'\n') {
                // Bound memory even for malformed logs without newlines.
                const LIMIT: usize = 65536;
                let available = LIMIT - self.partial.len();
                self.partial
                    .extend_from_slice(&part[..part.len().min(available)]);
                if part.last() != Some(&b'\n') {
                    continue;
                }
                if self.partial.len() < LIMIT {
                    self.record(out)?;
                }
                self.partial.clear();
            }
        }
    }
}

fn main() -> Result<()> {
    const USAGE: &str = "Usage: dcs-input-watch LOG PID DEVICE...";
    let mut args = std::env::args().skip(1);
    let path = args.next().context(USAGE)?;
    let pid: libc::pid_t = args.next().context(USAGE)?.parse().context(USAGE)?;
    let mut watch = Watch::default();
    for device in args {
        ensure!(
            !device.is_empty() && !device.contains(['\t', '\r', '\n']),
            USAGE
        );
        watch.devices.insert(device, String::new());
    }
    ensure!(pid > 0 && !watch.devices.is_empty(), USAGE);

    // SAFETY: pidfd_open takes a PID and flags and returns a new owned fd on success.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        return Err(error).context("pidfd_open");
    }
    // SAFETY: this is the sole owner of the successful result above.
    let pidfd = unsafe { OwnedFd::from_raw_fd(fd as _) };
    let mut pollfd = libc::pollfd {
        fd: pidfd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let log = Path::new(&path);
    watch
        .scan(log, &mut io::sink())
        .with_context(|| path.clone())?;
    let mut out = io::stdout().lock();
    loop {
        // SAFETY: pollfd is writable and live for the full poll call.
        match unsafe { libc::poll(&mut pollfd, 1, 3000) } {
            0 => watch.scan(log, &mut out).with_context(|| path.clone())?,
            -1 => {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error.into());
                }
            }
            _ => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const A: &str = "00000000-0000-0000-0000-00000000000a";
    const B: &str = "A0A0B0B0-1234-5678-9012-00000000000B";

    fn record(device: &str, guid: &str) -> String {
        format!("INPUT: created [{device}] with full id [{device} {{{guid}}}]\r\n")
    }

    fn scan(watch: &mut Watch, inode: u64, data: &[u8]) -> String {
        let mut out = Vec::new();
        watch
            .read_log(Cursor::new(data), (1, inode), data.len() as u64, &mut out)
            .unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn filters_and_deduplicates_across_partial_reads() {
        let mut watch = Watch::default();
        watch.devices.insert("Stick X".into(), String::new());
        let mut data = vec![0xff];
        data.extend(record("Other", A).as_bytes());
        data.extend(record("Stick X", A).as_bytes());
        data.pop();
        assert_eq!(scan(&mut watch, 1, &data), "");
        data.push(b'\n');
        data.extend(record("Stick X", A).as_bytes());
        data.extend(record("Stick X", B).as_bytes());
        assert_eq!(
            scan(&mut watch, 1, &data),
            format!("Stick X\t{A}\nStick X\t{B}\n")
        );
        assert_eq!(scan(&mut watch, 1, &data), "");
    }

    #[test]
    fn resets_cursor_but_keeps_guids_across_log_changes() {
        let mut watch = Watch::default();
        watch.devices.insert("Stick".into(), String::new());
        let first = record("Stick", A);
        let second = record("Stick", B);
        watch
            .read_log(
                Cursor::new(&first),
                (1, 1),
                first.len() as u64,
                &mut io::sink(),
            )
            .unwrap();
        assert_eq!(
            scan(&mut watch, 1, second.as_bytes()),
            format!("Stick\t{B}\n")
        );
        assert_eq!(scan(&mut watch, 2, second.as_bytes()), "");
        assert_eq!(scan(&mut watch, 2, b"short"), "");
        assert_eq!(
            scan(&mut watch, 2, first.as_bytes()),
            format!("Stick\t{A}\n")
        );
    }

    #[test]
    fn rejects_malformed_guids_and_mismatched_device_ids() {
        assert_eq!(creation(&record("Stick", &A.replace('-', "x"))), None);
        assert_eq!(creation(&record("Stick", &A.replace('a', "G"))), None);
        assert_eq!(
            creation(&record("Stick", A).replacen("Stick", "Pad", 1)),
            None
        );
    }
}
