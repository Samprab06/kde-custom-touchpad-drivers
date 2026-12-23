//! The worker: owns the grabbed touchpad and the virtual touchpad, runs the router.
//!
//! Safety design (see the kit guide):
//! * The grab and all virtual devices belong to file descriptors of this process. Whatever way it
//!   ends (clean exit, panic, crash, kill -9, watchdog abort), the kernel closes them, which
//!   releases the grab and removes the virtual devices together with any key or contact they
//!   held. The physical touchpad then goes straight back to GNOME.
//! * Clean exits additionally lift every virtual contact first.
//! * Stops: Ctrl+C / SIGTERM / SIGHUP, the stop file written by stop.sh, the trial timer, the
//!   5-finger hold, and a watchdog that aborts the process if the loop stalls.
//! * After `SYN_DROPPED`, a resume from suspend, or a contact that stopped reporting, the router
//!   is reset (clone lifted) and input is ignored until the kernel reports no touch, so no
//!   gesture or pointer action runs on stale state.

use std::fs;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, Context, Result};
use evdev::uinput::VirtualDevice;
use evdev::{AbsoluteAxisCode, InputEvent, KeyCode};
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
use nix::sys::signal::{SigSet, Signal};
use nix::sys::signalfd::{SfdFlags, SignalFd};
use nix::time::{clock_gettime, ClockId};
use tpg_core::codes::{EV_SYN, SYN_REPORT};
use tpg_core::router::{Enabled, Out, Router, RouterConfig};
use tpg_core::{RawEvent, Tracker};

use super::desktop::{self, DeskCmd, Desktop};
use super::session::{drop_privileges, Session};
use super::volume::{self, VolCmd};
use super::{dev, Gesture, RunArgs, VolumeMode, WorkspaceArg};

pub const EXIT_OK: i32 = 0;
pub const EXIT_DEVICE_LOST: i32 = 75;

#[derive(Debug)]
enum Stop {
    Signal(String),
    Requested,
    Trial,
    Escape,
    DeviceLost(String),
    Error(String),
}

fn mono_us(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX) + 1_000_000
}

fn boot_minus_mono() -> Option<i64> {
    let b = clock_gettime(ClockId::CLOCK_BOOTTIME).ok()?;
    let m = clock_gettime(ClockId::CLOCK_MONOTONIC).ok()?;
    let ms = |t: nix::sys::time::TimeSpec| t.tv_sec() * 1000 + t.tv_nsec() / 1_000_000;
    Some(ms(b) - ms(m))
}

pub fn router_config(a: &RunArgs) -> RouterConfig {
    let mut c = RouterConfig {
        workspace: match a.workspace {
            WorkspaceArg::Native => tpg_core::router::WorkspaceMode::Native,
            WorkspaceArg::Shortcut => tpg_core::router::WorkspaceMode::Shortcut,
        },
        ..Default::default()
    };
    if let Some(ms) = a.settle_ms {
        c.settle_us = ms.clamp(20, 300) * 1000;
        c.settle_one_us = c.settle_one_us.min(c.settle_us);
    }
    if let Some(mm) = a.slop_mm {
        c.slop_mm = mm.clamp(0.3, 6.0);
    }
    if a.no_escape {
        c.escape_fingers = 0;
    }
    let mut e = Enabled::default();
    for g in &a.disable {
        match g {
            Gesture::Volume => e.volume = false,
            Gesture::Media => e.media = false,
            Gesture::Playpause => e.play_pause = false,
            Gesture::Middleclick => e.middle_click = false,
            Gesture::Workspace => e.workspace = false,
            Gesture::Overview => e.overview = false,
        }
    }
    if a.volume == VolumeMode::Off {
        e.volume = false;
    }
    if !desktop::is_gnome(&a.desktop) {
        // Generic input actions require no compositor APIs or guessed shortcuts.
        c.workspace = tpg_core::router::WorkspaceMode::Shortcut;
        e.workspace = false;
        e.overview = false;
    }
    c.enabled = e;
    c
}

struct Io {
    dry: bool,
    verbose: bool,
    clone: Option<VirtualDevice>,
    desk: Option<mpsc::Sender<DeskCmd>>,
    vol: Option<mpsc::Sender<VolCmd>>,
    volume_mode: VolumeMode,
    key_step: f64,
    key_sent: Option<(u64, f64)>,
    actions: u64,
    clone_frames: u64,
}

impl Io {
    fn write_clone(&mut self, ev: &[RawEvent]) -> std::io::Result<()> {
        self.clone_frames += 1;
        let Some(clone) = self.clone.as_mut() else {
            return Ok(());
        };
        let mut chunk = Vec::new();
        for e in ev {
            if e.kind == EV_SYN && e.code == SYN_REPORT {
                clone.emit(&chunk)?;
                chunk.clear();
            } else {
                chunk.push(InputEvent::new(e.kind, e.code, e.value));
            }
        }
        if !chunk.is_empty() {
            clone.emit(&chunk)?;
        }
        Ok(())
    }

    fn apply(&mut self, outs: Vec<Out>) -> Option<Stop> {
        let mut stop = None;
        for o in outs {
            match o {
                Out::Clone(ev) => {
                    if let Err(e) = self.write_clone(&ev) {
                        stop = Some(Stop::Error(format!("virtual touchpad write failed: {e}")));
                    }
                }
                Out::Action(a) => {
                    self.actions += 1;
                    if self.dry {
                        crate::log_info!("[dry-run] would perform {a:?}");
                    } else {
                        crate::log_info!("gesture: {a:?}");
                        if let Some(d) = &self.desk {
                            let _ = d.send(DeskCmd::Action(a));
                        }
                    }
                }
                Out::Volume {
                    gesture,
                    base,
                    level,
                } => {
                    if self.dry {
                        if self.verbose {
                            crate::log_info!("[dry-run] volume -> {:.1}%", level * 100.);
                        }
                        continue;
                    }
                    match self.volume_mode {
                        VolumeMode::Pipewire => {
                            if let Some(v) = &self.vol {
                                let _ = v.send(VolCmd::Set {
                                    gesture,
                                    base,
                                    level,
                                });
                            }
                        }
                        VolumeMode::Keys => {
                            let sent = match self.key_sent {
                                Some((g, s)) if g == gesture => s,
                                _ => base,
                            };
                            let diff = level - sent;
                            let n = (diff.abs() / self.key_step).floor();
                            if n >= 1. {
                                if let Some(d) = &self.desk {
                                    let _ = d.send(DeskCmd::VolumeKeys {
                                        up: diff > 0.,
                                        n: n as u32,
                                    });
                                }
                                let s = sent + diff.signum() * n * self.key_step;
                                self.key_sent = Some((gesture, s));
                            } else {
                                self.key_sent = Some((gesture, sent));
                            }
                        }
                        VolumeMode::Off => {}
                    }
                }
                Out::VolumeEnd { gesture } => {
                    if let Some(v) = &self.vol {
                        let _ = v.send(VolCmd::End { gesture });
                    } else if self.dry {
                        crate::log_info!("[dry-run] volume gesture {gesture} ended");
                    }
                }
                Out::SessionStart => {
                    if let Some(v) = &self.vol {
                        let _ = v.send(VolCmd::Refresh);
                    }
                }
                Out::Escape => {
                    stop = Some(Stop::Escape);
                }
                Out::Note(n) => {
                    if self.verbose {
                        crate::log_info!("{n}");
                    }
                }
            }
        }
        stop
    }
}

fn watchdog_grace_after_resume(
    previous_offset: Option<i64>,
    current_offset: Option<i64>,
    now_ms: u64,
    grace_until_ms: u64,
) -> u64 {
    if matches!((previous_offset, current_offset), (Some(before), Some(after))
        if after.saturating_sub(before) > 1_500)
    {
        now_ms.saturating_add(4_000)
    } else {
        grace_until_ms
    }
}

pub fn worker(a: &RunArgs) -> Result<i32> {
    let start = Instant::now();
    let euid_root = nix::unistd::Uid::effective().is_root();
    crate::log_info!(
        "tpgd {} worker starting{}",
        env!("CARGO_PKG_VERSION"),
        if a.dry_run {
            " in DRY-RUN mode (no grab, no virtual devices, no actions)"
        } else {
            ""
        }
    );
    if !a.dry_run && !euid_root {
        bail!("`tpgd run` needs root for the touchpad and /dev/uinput: use start.sh or sudo");
    }
    let session = match Session::resolve(a.user.as_deref()) {
        Ok(s) => Some(s),
        Err(e) if a.dry_run => {
            crate::log_warn!("no desktop session ({e:#}); dry run continues without it");
            None
        }
        Err(e) => return Err(e),
    };
    if let Some(s) = &session {
        crate::log_info!("session user {} (uid {})", s.name, s.uid);
        if !a.session_service && !s.bus_socket_ok() {
            crate::log_warn!(
                "no session bus socket at {}; desktop queries may fail",
                s.bus
            );
        }
    }

    let mut cfg = router_config(a);
    cfg.mappings = super::config::for_session(session.as_ref(), a.config.as_deref())?;
    if !cfg.mappings.native_pair() {
        cfg.workspace = tpg_core::router::WorkspaceMode::Shortcut;
    }
    // --- Touchpad ---
    let (path, mut pad) = dev::select(a.device.as_deref(), a.allow_external)?;
    let info = dev::pad_info(&path, &pad)?;
    crate::log_info!(
        "touchpad {} \"{}\" bus {} {:04x}:{:04x}, {:.0} x {:.0} mm{}, {} slots",
        path.display(),
        info.name,
        dev::bus_name(info.bus),
        info.vendor,
        info.product,
        info.geometry.width_mm(),
        info.geometry.height_mm(),
        if info.geometry.resolution_estimated() {
            " (estimated: no resolution)"
        } else {
            ""
        },
        info.slots
    );
    if info.slots < 4 {
        crate::log_warn!(
            "the pad tracks only {} contacts: 4-finger gestures cannot work",
            info.slots
        );
    }
    crate::log_info!(
        "calibrated predictor: tap <= {} ms, late finger <= {} ms, {:?}, {:?}",
        tpg_core::gesture::TAP_MAX_US / 1000,
        tpg_core::gesture::LATE_FINGER_US / 1000,
        tpg_core::gesture::VolumeCurve::WINDOWS,
        tpg_core::gesture::SwipeRule::WINDOWS
    );
    crate::log_info!(
        "router: settle {}/{} ms, slop {} mm, workspace {:?}, enabled {:?}",
        cfg.settle_one_us / 1000,
        cfg.settle_us / 1000,
        cfg.slop_mm,
        cfg.workspace,
        cfg.enabled
    );

    // GNOME shortcuts, read as the session user before the grab so the pad is never left
    // unserviced while helper commands run.
    let bindings = match (&session, a.dry_run) {
        (Some(_), false) if !desktop::is_gnome(&a.desktop) => {
            crate::log_info!("generic desktop: workspace and overview swipes disabled");
            Some(desktop::Bindings::default())
        }
        (Some(s), false) => {
            let b = desktop::read_bindings(s);
            crate::log_info!("GNOME shortcuts: {}", b.describe());
            for n in &b.notes {
                crate::log_warn!("{n}");
            }
            Some(b)
        }
        _ => None,
    };

    // --- Virtual devices and grab (root) ---
    let mut clone = None;
    let mut kbd = None;
    let mut mouse = None;
    if !a.dry_run {
        clone = Some(dev::create_clone(&pad, &info)?);
        kbd = Some(dev::create_keyboard()?);
        mouse = Some(dev::create_mouse()?);
        // Let udev and GNOME (libinput) pick up the virtual touchpad before input moves to it.
        std::thread::sleep(Duration::from_millis(300));
        // Grab between touches, so neither GNOME nor tpgd starts with a half-seen touch.
        for i in 0..50 {
            match pad.get_key_state() {
                Ok(k) if k.contains(KeyCode::BTN_TOUCH) => {
                    if i == 0 {
                        crate::log_info!("lift your fingers off the touchpad to start…");
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                _ => break,
            }
        }
        pad.grab().map_err(|e| {
            anyhow::anyhow!(
                "could not grab {} ({e}); another program (another tpgd?) holds it",
                path.display()
            )
        })?;
        crate::log_info!("touchpad grabbed; normal input now flows through \"tpgd virtual …\"");
    }
    nix::fcntl::fcntl(
        std::os::fd::AsRawFd::as_raw_fd(&pad),
        nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
    )
    .context("setting O_NONBLOCK")?;

    // --- Drop root ---
    if let Some(s) = &session {
        drop_privileges(s)?;
        if euid_root {
            crate::log_info!(
                "dropped root: now running as {} (non-dumpable, no_new_privs)",
                s.name
            );
        }
    } else if euid_root {
        // Dry run as root without a session: drop to nobody.
        let nobody = nix::unistd::User::from_name("nobody")?;
        if let Some(n) = nobody {
            let tmp = Session {
                name: n.name,
                uid: n.uid.as_raw(),
                gid: n.gid.as_raw(),
                home: n.dir,
                runtime: PathBuf::from("/nonexistent"),
                bus: String::new(),
            };
            drop_privileges(&tmp)?;
            crate::log_info!("dropped root to nobody");
        }
    }

    // --- Pid/stop files ($XDG_RUNTIME_DIR/tpgd, user-owned tmpfs) ---
    let trial_session = session.as_ref().filter(|_| !a.session_service);
    let stop_file = trial_session.map(|s| s.state_dir().join("stop"));
    let pid_file = trial_session.map(|s| s.state_dir().join("worker.pid"));
    if let Some(s) = trial_session {
        let d = s.state_dir();
        let _ = fs::create_dir_all(&d);
        let _ = fs::set_permissions(&d, std::os::unix::fs::PermissionsExt::from_mode(0o700));
        if let Some(sf) = &stop_file {
            let _ = fs::remove_file(sf);
        }
        if let Some(pf) = &pid_file {
            let _ = fs::write(pf, format!("{}\n", std::process::id()));
        }
    }

    // --- Signals (blocked before any thread starts, delivered through signalfd) ---
    let mut mask = SigSet::empty();
    for s in [
        Signal::SIGINT,
        Signal::SIGTERM,
        Signal::SIGHUP,
        Signal::SIGQUIT,
    ] {
        mask.add(s);
    }
    mask.thread_block().context("blocking signals")?;
    let sfd = SignalFd::with_flags(&mask, SfdFlags::SFD_NONBLOCK | SfdFlags::SFD_CLOEXEC)
        .context("signalfd")?;

    // --- Helper threads ---
    let mut threads: Vec<(&str, JoinHandle<()>)> = Vec::new();
    let vol_shared = Arc::new(volume::Shared::default());
    let mut vol_tx = None;
    let mut desk_tx = None;
    let mut key_step = 0.05;
    if let (Some(bindings), Some(s)) = (bindings, &session) {
        if let Some(step) = bindings.volume_step {
            key_step = (f64::from(step) / 100.).clamp(0.01, 0.25);
        }
        let (tx, rx) = mpsc::channel();
        let d = Desktop::new(
            kbd.take().expect("created"),
            mouse.take().expect("created"),
            s.clone(),
            bindings,
            !a.invert_workspace,
        );
        threads.push((
            "desktop",
            std::thread::Builder::new()
                .name("desktop".into())
                .spawn(move || desktop::run(d, rx))?,
        ));
        desk_tx = Some(tx);
        if a.volume == VolumeMode::Pipewire {
            match volume::detect_tool() {
                Some(tool) => {
                    let (tx, rx) = mpsc::channel();
                    let (s2, sh) = (s.clone(), vol_shared.clone());
                    let osd = desktop::is_gnome(&a.desktop) && !a.no_osd;
                    threads.push((
                        "volume",
                        std::thread::Builder::new()
                            .name("volume".into())
                            .spawn(move || volume::run(s2, tool, osd, sh, rx))?,
                    ));
                    vol_tx = Some(tx);
                }
                None => crate::log_warn!("neither wpctl nor pactl found: volume gestures disabled"),
            }
        } else if a.volume == VolumeMode::Keys {
            crate::log_info!(
                "volume via desktop volume keys, {:.0}% per step",
                key_step * 100.
            );
        }
    }

    // --- Watchdog ---
    let heartbeat = Arc::new(AtomicU64::new(0));
    let finishing = Arc::new(AtomicBool::new(false));
    {
        let hb = heartbeat.clone();
        let fin = finishing.clone();
        let wd_start = start;
        let mut boot_offset = boot_minus_mono();
        let mut grace_until_ms = 0;
        std::thread::Builder::new()
            .name("watchdog".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(500));
                let now = u64::try_from(wd_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                let current_offset = boot_minus_mono();
                grace_until_ms =
                    watchdog_grace_after_resume(boot_offset, current_offset, now, grace_until_ms);
                boot_offset = current_offset.or(boot_offset);
                let limit = if fin.load(Ordering::Relaxed) {
                    10_000
                } else {
                    4_000
                };
                let last = hb.load(Ordering::Relaxed);
                if last > 0 && now >= grace_until_ms && now.saturating_sub(last) > limit {
                    crate::log_error!(
                        "watchdog: main loop stalled for {} ms; aborting so the kernel releases \
                         the touchpad",
                        now - last
                    );
                    std::process::abort();
                }
            })?;
    }

    let mut io = Io {
        dry: a.dry_run,
        verbose: a.verbose,
        clone,
        desk: desk_tx,
        vol: vol_tx,
        volume_mode: a.volume,
        key_step,
        key_sent: None,
        actions: 0,
        clone_frames: 0,
    };
    let mut tracker = Tracker::new(info.geometry.clone(), info.slots);
    let mut router = Router::new(cfg, info.geometry.clone(), info.caps);
    let trial = a
        .trial_seconds()
        .map(|secs| start + Duration::from_secs(secs));
    if trial.is_some() {
        crate::log_info!(
            "trial: stops by itself in {} min {} s",
            a.trial_secs / 60,
            a.trial_secs % 60
        );
    }
    if a.session_service {
        crate::log_info!(
            "ready. Stop: systemctl --user stop tpgd-session.service or hold 5 fingers for 1 s"
        );
    } else {
        crate::log_info!(
            "ready. Stop: Ctrl+C here, ./stop.sh, or hold 5 fingers on the pad for 1 s{}",
            if a.no_escape { " (disabled)" } else { "" }
        );
    }

    let mut last_t = 0u64;
    let mut recovering: Option<(Instant, String)> = None;
    let mut last_event = Instant::now();
    let mut last_house = Instant::now();
    let mut last_status = Instant::now();
    let mut warned_minute = false;
    let mut bmm = boot_minus_mono();
    let mut resyncs = 0u32;
    let mut last_wait_note = Instant::now();
    let stop: Stop = 'main: loop {
        heartbeat.store(
            u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        let now = mono_us(start);
        let wait_ms = router
            .next_deadline()
            .map_or(100, |d| d.saturating_sub(now).div_ceil(1000).min(100));
        let (pad_rev, sig_rev) = {
            let mut fds = [
                PollFd::new(pad.as_fd(), PollFlags::POLLIN),
                PollFd::new(sfd.as_fd(), PollFlags::POLLIN),
            ];
            match poll(&mut fds, PollTimeout::from(wait_ms as u16)) {
                Ok(_) => (fds[0].revents(), fds[1].revents()),
                Err(nix::errno::Errno::EINTR) => (None, None),
                Err(e) => break 'main Stop::Error(format!("poll: {e}")),
            }
        };
        if sig_rev.is_some_and(|r| r.contains(PollFlags::POLLIN)) {
            if let Ok(Some(si)) = sfd.read_signal() {
                let name = Signal::try_from(si.ssi_signo as i32)
                    .map_or_else(|_| format!("signal {}", si.ssi_signo), |s| s.to_string());
                break 'main Stop::Signal(name);
            }
        }
        if let Some(r) = pad_rev {
            if r.intersects(PollFlags::POLLERR | PollFlags::POLLHUP | PollFlags::POLLNVAL) {
                break 'main Stop::DeviceLost(format!("poll reported {r:?}"));
            }
            if r.contains(PollFlags::POLLIN) {
                let real_now = SystemTime::now();
                let mono_now = mono_us(start);
                let events: Vec<InputEvent> = match pad.fetch_events() {
                    Ok(it) => it.collect(),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Vec::new(),
                    Err(e) if e.raw_os_error() == Some(nix::libc::ENODEV) => {
                        break 'main Stop::DeviceLost("device removed (ENODEV)".into());
                    }
                    Err(e) => break 'main Stop::DeviceLost(format!("read failed: {e}")),
                };
                if !events.is_empty() {
                    last_event = Instant::now();
                }
                for ev in events {
                    let age = real_now
                        .duration_since(ev.timestamp())
                        .unwrap_or_default()
                        .min(Duration::from_secs(1));
                    let age_us = u64::try_from(age.as_micros()).unwrap_or(0);
                    let t = mono_now.saturating_sub(age_us).max(last_t);
                    last_t = t;
                    let raw = RawEvent::new(t, ev.event_type().0, ev.code(), ev.value());
                    let frame = tracker.feed(raw);
                    if tracker.needs_resync() && recovering.is_none() {
                        let outs = router.reset();
                        if let Some(s) = io.apply(outs) {
                            break 'main s;
                        }
                        crate::log_warn!("events dropped by the kernel (SYN_DROPPED): resyncing");
                        recovering = Some((Instant::now(), "SYN_DROPPED".into()));
                        resyncs += 1;
                    }
                    if let (Some(f), None) = (frame, &recovering) {
                        let outs = router.frame(&f, vol_shared.level());
                        if let Some(s) = io.apply(outs) {
                            break 'main s;
                        }
                    }
                }
            }
        }
        // Timers.
        let now = mono_us(start);
        while let Some(d) = router.next_deadline().filter(|&d| d <= now) {
            let outs = router.tick(d.max(last_t));
            if let Some(s) = io.apply(outs) {
                break 'main s;
            }
            if router.next_deadline() == Some(d) {
                break; // deferred decision; try again next round
            }
        }

        // Housekeeping, about 10 times a second.
        if last_house.elapsed() < Duration::from_millis(100) {
            continue;
        }
        last_house = Instant::now();
        if let Some(sf) = &stop_file {
            if sf.exists() {
                let _ = fs::remove_file(sf);
                break 'main Stop::Requested;
            }
        }
        if let Some(t) = trial {
            let left = t.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break 'main Stop::Trial;
            }
            if left <= Duration::from_secs(60) && !warned_minute {
                warned_minute = true;
                crate::log_info!("trial ends in 1 minute");
            }
        }
        // Resume from suspend: CLOCK_BOOTTIME advanced while CLOCK_MONOTONIC did not.
        let b2 = boot_minus_mono();
        if let (Some(b0), Some(b1)) = (bmm, b2) {
            if b1 - b0 > 1500 && recovering.is_none() {
                let outs = router.reset();
                if let Some(s) = io.apply(outs) {
                    break 'main s;
                }
                crate::log_info!(
                    "resume from suspend detected ({} s asleep): resyncing",
                    (b1 - b0) / 1000
                );
                recovering = Some((Instant::now(), "resume".into()));
                resyncs += 1;
            }
        }
        bmm = b2;
        // A contact that stopped reporting: ask the kernel whether anything still touches.
        if recovering.is_none()
            && tracker.down_count() > 0
            && last_event.elapsed() > Duration::from_millis(2500)
        {
            last_event = Instant::now();
            if let Ok(keys) = pad.get_key_state() {
                if !keys.contains(KeyCode::BTN_TOUCH) {
                    let outs = router.reset();
                    if let Some(s) = io.apply(outs) {
                        break 'main s;
                    }
                    crate::log_warn!("stale contact (no touch per kernel): resyncing");
                    recovering = Some((Instant::now(), "stale contact".into()));
                    resyncs += 1;
                }
            }
        }
        if let Some((since, why)) = &recovering {
            match pad.get_key_state() {
                Ok(keys) if !keys.contains(KeyCode::BTN_TOUCH) => {
                    let slot = pad.get_abs_state().ok().and_then(|abs| {
                        usize::try_from(abs[AbsoluteAxisCode::ABS_MT_SLOT.0 as usize].value).ok()
                    });
                    tracker.clear_contacts(slot);
                    crate::log_info!(
                        "resynced after {why} ({} ms); touch input active again",
                        since.elapsed().as_millis()
                    );
                    recovering = None;
                }
                Ok(_) => {
                    if last_wait_note.elapsed() > Duration::from_secs(5) {
                        last_wait_note = Instant::now();
                        crate::log_info!("lift all fingers to finish the resync ({why})");
                    }
                }
                Err(e) => break 'main Stop::DeviceLost(format!("key state: {e}")),
            }
        }
        if last_status.elapsed() > Duration::from_secs(120) {
            last_status = Instant::now();
            let st = router.stats();
            crate::log_info!(
                "status: {} touch groups, {} gestures, {} actions, {} native swipes, {} resyncs",
                st.sessions,
                st.claims,
                io.actions,
                st.native_swipes,
                resyncs
            );
        }
    };

    // --- Cleanup ---
    finishing.store(true, Ordering::Relaxed);
    heartbeat.store(
        u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
    let outs = router.reset();
    let _ = io.apply(outs);
    if !a.dry_run {
        match pad.ungrab() {
            Ok(()) => crate::log_info!("touchpad released"),
            Err(e) => crate::log_warn!("ungrab: {e} (the kernel releases it when tpgd exits)"),
        }
    }
    drop(io.clone.take());
    if let Some(d) = io.desk.take() {
        let _ = d.send(DeskCmd::Quit);
    }
    if let Some(v) = io.vol.take() {
        let _ = v.send(VolCmd::Quit);
    }
    for (name, h) in threads {
        if h.join().is_err() {
            crate::log_warn!("{name} thread panicked");
        }
    }
    if let Some(pf) = &pid_file {
        let _ = fs::remove_file(pf);
    }
    let st = router.stats();
    crate::log_info!(
        "summary: {} touch groups, {} gestures claimed, {} passed to desktop, {} actions, \
         {} native swipes ({} commit / {} cancel / {} shortcut fallback), {} resyncs, \
         max {} contacts on the virtual pad",
        st.sessions,
        st.claims,
        st.releases,
        io.actions,
        st.native_swipes,
        st.native_commits,
        st.native_cancels,
        st.native_skipped,
        resyncs,
        st.max_clone_contacts
    );
    let code = match &stop {
        Stop::Signal(s) => {
            crate::log_info!("stopped by {s}");
            EXIT_OK
        }
        Stop::Requested => {
            crate::log_info!("stopped by stop.sh");
            EXIT_OK
        }
        Stop::Trial => {
            crate::log_info!("trial time is over; stopped (start again with a longer --trial)");
            EXIT_OK
        }
        Stop::Escape => {
            crate::log_info!("stopped by the 5-finger escape");
            EXIT_OK
        }
        Stop::DeviceLost(why) => {
            crate::log_warn!("touchpad lost: {why}");
            EXIT_DEVICE_LOST
        }
        Stop::Error(e) => {
            crate::log_error!("{e}");
            1
        }
    };
    Ok(code)
}

#[cfg(test)]
mod watchdog_tests {
    use super::watchdog_grace_after_resume;

    #[test]
    fn a_real_resume_grants_one_bounded_recovery_interval() {
        let previous = Some(10_000);
        let after = Some(1_113_000);
        let grace = watchdog_grace_after_resume(previous, after, 4_160, 0);
        assert_eq!(grace, 8_160);
        assert_eq!(
            watchdog_grace_after_resume(after, after, 4_660, grace),
            grace
        );
        assert_eq!(
            watchdog_grace_after_resume(after, None, 5_160, grace),
            grace
        );
        assert_eq!(
            watchdog_grace_after_resume(after, Some(1_113_002), 9_000, grace),
            grace
        );
    }
}
