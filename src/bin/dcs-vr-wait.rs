//! Block until either UMU or Monado exits, including an independently started
//! compositor. The launcher remains the sole owner of cleanup and exit status.
use anyhow::{ensure, Context, Result};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    ensure!(args.len() == 2, "Usage: dcs-vr-wait UMU_PID MONADO_PID");
    let mut handles = Vec::new();
    for arg in args {
        let pid: libc::pid_t = arg.parse()?;
        ensure!(pid > 0, "expected a positive PID");
        // SAFETY: pidfd_open takes a PID and zero flags, returning a fresh fd.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
        if fd < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ESRCH) {
                return Ok(());
            }
            return Err(err).context("pidfd_open");
        }
        // SAFETY: no other owner of this descriptor exists.
        handles.push(unsafe { OwnedFd::from_raw_fd(fd as _) });
    }
    let mut events: Vec<_> = handles
        .iter()
        .map(|fd| libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    loop {
        // SAFETY: all handles and pollfd entries remain live until poll returns.
        if unsafe { libc::poll(events.as_mut_ptr(), events.len() as _, -1) } >= 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err).context("poll");
        }
    }
}
