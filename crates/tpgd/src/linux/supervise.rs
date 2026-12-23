//! `tpgd run`: a tiny root supervisor around the worker.
//!
//! The worker drops root right after opening the devices, so it cannot reopen the touchpad if it
//! disappears (e.g. re-enumerated on resume). The supervisor keeps root only to restart it in
//! that case (at most 5 times). Login services also recover from up to three abnormal worker
//! exits. The supervisor enforces the trial deadline and relays shutdown signals.

use std::os::fd::AsFd;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
use nix::sys::signal::{kill, SigSet, Signal};
use nix::sys::signalfd::{SfdFlags, SignalFd};
use nix::unistd::Pid;

use super::daemon::EXIT_DEVICE_LOST;
use super::RunArgs;

pub fn supervise(a: &RunArgs) -> Result<i32> {
    let exe = std::env::current_exe().context("locating the tpgd binary")?;
    let mut mask = SigSet::empty();
    for s in [
        Signal::SIGINT,
        Signal::SIGTERM,
        Signal::SIGHUP,
        Signal::SIGQUIT,
    ] {
        mask.add(s);
    }
    mask.thread_block()?;
    let sfd = SignalFd::with_flags(&mask, SfdFlags::SFD_NONBLOCK | SfdFlags::SFD_CLOEXEC)?;
    let start = Instant::now();
    let deadline = a
        .trial_seconds()
        .map(|secs| start + Duration::from_secs(secs));
    let mut device_restarts = 0u32;
    let mut crash_restarts = 0u32;
    loop {
        if sfd.read_signal()?.is_some() {
            return Ok(0);
        }
        let remaining = deadline.map(|d| d.saturating_duration_since(Instant::now()).as_secs());
        if remaining == Some(0) {
            return Ok(0);
        }
        let mut cmd = Command::new(&exe);
        cmd.arg("worker").args(a.to_args(remaining));
        let mut child = cmd.spawn().context("starting the worker")?;
        let pid = Pid::from_raw(i32::try_from(child.id()).unwrap_or(i32::MAX));
        let mut stopping: Option<Instant> = None;
        let mut killed = false;
        let status = loop {
            let mut fds = [PollFd::new(sfd.as_fd(), PollFlags::POLLIN)];
            let _ = poll(&mut fds, PollTimeout::from(200u16));
            let readable = fds[0]
                .revents()
                .is_some_and(|r| r.contains(PollFlags::POLLIN));
            if readable && matches!(sfd.read_signal(), Ok(Some(_))) {
                if stopping.is_none() {
                    stopping = Some(Instant::now());
                }
                let _ = kill(pid, Signal::SIGTERM);
            }
            if let Some(st) = child.try_wait()? {
                break st;
            }
            // Trial deadline, with grace for the worker's own clean stop.
            if let Some(d) = deadline {
                if Instant::now() > d + Duration::from_secs(5) && stopping.is_none() {
                    crate::log_warn!("supervisor: trial deadline passed; stopping the worker");
                    stopping = Some(Instant::now());
                    let _ = kill(pid, Signal::SIGTERM);
                }
            }
            if let Some(s) = stopping {
                if s.elapsed() > Duration::from_secs(6) && !killed {
                    crate::log_warn!("supervisor: worker did not stop in 6 s; killing it");
                    let _ = kill(pid, Signal::SIGKILL);
                    killed = true;
                }
            }
        };
        if stopping.is_some() {
            return Ok(status.code().unwrap_or(0));
        }
        match status.code() {
            Some(EXIT_DEVICE_LOST) if device_restarts < 5 => {
                device_restarts += 1;
                crate::log_warn!(
                    "supervisor: restarting the worker in 1 s (device recovery {device_restarts}/5)"
                );
                if stop_during_retry(&sfd, 1000)? {
                    return Ok(0);
                }
            }
            Some(c) => return Ok(c),
            None if a.session_service && crash_restarts < 3 => {
                crash_restarts += 1;
                crate::log_warn!(
                    "worker ended abnormally ({status}); restarting in 2 s ({crash_restarts}/3)"
                );
                if stop_during_retry(&sfd, 2000)? {
                    return Ok(0);
                }
            }
            None => {
                crate::log_error!(
                    "worker ended abnormally ({status}); the kernel has released the touchpad. \
                     Not restarting."
                );
                return Ok(1);
            }
        }
    }
}

fn stop_during_retry(sfd: &SignalFd, delay_ms: u16) -> Result<bool> {
    let mut fds = [PollFd::new(sfd.as_fd(), PollFlags::POLLIN)];
    match poll(&mut fds, PollTimeout::from(delay_ms)) {
        Ok(_) | Err(nix::errno::Errno::EINTR) => Ok(sfd.read_signal()?.is_some()),
        Err(error) => Err(error.into()),
    }
}
