//! Volume backend thread: PipeWire through `wpctl` (or `pactl`), as the session user.
//!
//! The input loop never waits for it. Commands are coalesced: only the newest target is applied,
//! one helper process at a time, so updates run as fast as the helper allows (typically every
//! 3–10 ms) without queueing up lag. The baseline is re-read whenever fingers start landing, so a
//! gesture continues from the real level (keyboard changes included) instead of jumping.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tpg_core::volume::{parse_pactl_mute, parse_pactl_volume, parse_wpctl, Rebase};

use super::session::{have, Session};

#[derive(Debug)]
pub enum VolCmd {
    Refresh,
    Set { gesture: u64, base: f64, level: f64 },
    End { gesture: u64 },
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Wpctl,
    Pactl,
}

/// Latest known level, shared with the input loop (f64 bits).
#[derive(Default)]
pub struct Shared {
    pub level_bits: AtomicU64,
    pub known: AtomicBool,
}

impl Shared {
    pub fn level(&self) -> f64 {
        if self.known.load(Ordering::Relaxed) {
            f64::from_bits(self.level_bits.load(Ordering::Relaxed))
        } else {
            0.5
        }
    }
    fn store(&self, v: f64) {
        self.level_bits.store(v.to_bits(), Ordering::Relaxed);
        self.known.store(true, Ordering::Relaxed);
    }
}

pub fn detect_tool() -> Option<Tool> {
    if have("wpctl") {
        Some(Tool::Wpctl)
    } else if have("pactl") {
        Some(Tool::Pactl)
    } else {
        None
    }
}

const T_GET: Duration = Duration::from_millis(800);
const T_SET: Duration = Duration::from_millis(800);

pub fn read(s: &Session, tool: Tool) -> Option<(f64, bool)> {
    match tool {
        Tool::Wpctl => {
            let (ok, out, _) = s
                .run("wpctl", &["get-volume", "@DEFAULT_AUDIO_SINK@"], T_GET)
                .ok()?;
            ok.then(|| parse_wpctl(&out)).flatten()
        }
        Tool::Pactl => {
            let (ok, out, _) = s
                .run("pactl", &["get-sink-volume", "@DEFAULT_SINK@"], T_GET)
                .ok()?;
            let v = ok.then(|| parse_pactl_volume(&out)).flatten()?;
            let (_, m, _) = s
                .run("pactl", &["get-sink-mute", "@DEFAULT_SINK@"], T_GET)
                .ok()?;
            Some((v, parse_pactl_mute(&m).unwrap_or(false)))
        }
    }
}

fn write(s: &Session, tool: Tool, v: f64) -> bool {
    let r = match tool {
        Tool::Wpctl => {
            let a = format!("{v:.4}");
            s.run("wpctl", &["set-volume", "@DEFAULT_AUDIO_SINK@", &a], T_SET)
        }
        Tool::Pactl => {
            let a = format!("{:.2}%", v * 100.);
            s.run("pactl", &["set-sink-volume", "@DEFAULT_SINK@", &a], T_SET)
        }
    };
    r.is_ok_and(|(ok, _, _)| ok)
}

fn unmute(s: &Session, tool: Tool) {
    let _ = match tool {
        Tool::Wpctl => s.run("wpctl", &["set-mute", "@DEFAULT_AUDIO_SINK@", "0"], T_SET),
        Tool::Pactl => s.run("pactl", &["set-sink-mute", "@DEFAULT_SINK@", "0"], T_SET),
    };
}

/// GNOME's volume bar through `org.gnome.Shell.ShowOSD`. GNOME 41+ normally refuses callers
/// other than its own settings daemon; the first refusal disables further attempts.
struct Osd {
    enabled: bool,
    child: Option<std::process::Child>,
    last: Option<Instant>,
}

impl Osd {
    fn show(&mut self, s: &Session, level: f64) {
        if !self.enabled {
            return;
        }
        if let Some(c) = self.child.as_mut() {
            match c.try_wait() {
                Ok(None) => return, // previous call still running: skip this frame
                Ok(Some(st)) => {
                    self.child = None;
                    if !st.success() {
                        self.enabled = false;
                        crate::log_warn!(
                            "GNOME Shell did not accept ShowOSD (normal on GNOME 41+); volume \
                             changes continue without the on-screen bar"
                        );
                        return;
                    }
                }
                Err(_) => self.child = None,
            }
        }
        if self
            .last
            .is_some_and(|l| l.elapsed() < Duration::from_millis(60))
        {
            return;
        }
        let icon = if level <= 0.0 {
            "audio-volume-muted-symbolic"
        } else if level < 0.34 {
            "audio-volume-low-symbolic"
        } else if level < 0.67 {
            "audio-volume-medium-symbolic"
        } else {
            "audio-volume-high-symbolic"
        };
        let arg = format!("{{'icon': <'{icon}'>, 'level': <{level:.4}>}}");
        let mut c = s.cmd("gdbus");
        c.args([
            "call",
            "--session",
            "--dest",
            "org.gnome.Shell",
            "--object-path",
            "/org/gnome/Shell",
            "--method",
            "org.gnome.Shell.ShowOSD",
            &arg,
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
        match c.spawn() {
            Ok(ch) => self.child = Some(ch),
            Err(_) => self.enabled = false,
        }
        self.last = Some(Instant::now());
    }
}

pub fn run(s: Session, tool: Tool, osd: bool, shared: Arc<Shared>, rx: Receiver<VolCmd>) {
    let mut rebase = Rebase::default();
    let mut fresh: Option<f64> = None;
    let mut muted = false;
    let mut osd = Osd {
        enabled: osd,
        child: None,
        last: None,
    };
    let mut first_level: Option<(u64, f64)> = None;
    let mut applied = 0u64;
    let mut failures = 0u32;
    if let Some((v, m)) = read(&s, tool) {
        shared.store(v);
        muted = m;
        crate::log_info!(
            "volume: {tool:?} reports {:.0}%{}",
            v * 100.,
            if m { " (muted)" } else { "" }
        );
    } else {
        crate::log_warn!("volume: could not read the default sink with {tool:?}");
    }
    loop {
        let first = match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(c) => c,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // Coalesce everything already queued.
        let mut refresh = false;
        let mut set: Option<(u64, f64, f64)> = None;
        let mut ends = Vec::new();
        let mut quit = false;
        for c in std::iter::once(first).chain(rx.try_iter()) {
            match c {
                VolCmd::Refresh => refresh = true,
                VolCmd::Set {
                    gesture,
                    base,
                    level,
                } => set = Some((gesture, base, level)),
                VolCmd::End { gesture } => ends.push(gesture),
                VolCmd::Quit => quit = true,
            }
        }
        if refresh {
            if let Some((v, m)) = read(&s, tool) {
                shared.store(v);
                fresh = Some(v);
                muted = m;
            }
        }
        if let Some((gesture, base, level)) = set {
            let is_new = first_level.map_or(true, |(fg, _)| fg != gesture);
            let f = if is_new { fresh.take() } else { None };
            if let Some(target) = rebase.target(gesture, base, level, f) {
                if muted && target > base {
                    unmute(&s, tool);
                    muted = false;
                }
                if write(&s, tool, target) {
                    shared.store(target);
                    applied += 1;
                    failures = 0;
                    osd.show(&s, target);
                } else {
                    failures += 1;
                    if failures == 3 {
                        crate::log_warn!("volume: {tool:?} failed 3 times in a row");
                    }
                }
                if is_new {
                    first_level = Some((gesture, target));
                    crate::log_info!("volume gesture {gesture}: from {:.0}%", base * 100.);
                }
            }
        }
        for g in ends {
            if first_level.is_some_and(|(fg, _)| fg == g) {
                crate::log_info!(
                    "volume gesture {g}: ended at {:.1}% ({applied} updates so far)",
                    shared.level() * 100.
                );
            }
        }
        if quit {
            break;
        }
    }
}
