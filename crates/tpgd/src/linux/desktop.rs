//! Desktop actions through a virtual keyboard and mouse, using the user's own GNOME shortcuts.
//!
//! Runs in its own thread so key timing and the occasional `gdbus`/`gsettings` call never delay
//! touch input. Every key press is paired with its release; anything still held is released on
//! exit (and by the kernel if the process dies).

use std::collections::BTreeSet;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use evdev::uinput::VirtualDevice;
use evdev::InputEvent;
use tpg_core::codes::{BTN_MIDDLE, EV_KEY};
use tpg_core::gesture::Action;
use tpg_core::keys::{self, parse_strv, pick, Chord};

use super::session::Session;

/// XDG_CURRENT_DESKTOP is a colon-separated list, e.g. ubuntu:GNOME.
pub fn is_gnome(name: &str) -> bool {
    name.split(':')
        .any(|part| part.eq_ignore_ascii_case("GNOME"))
}

#[derive(Debug)]
pub enum DeskCmd {
    Action(Action),
    /// Volume-key mode: press VOLUMEUP (`up`) or VOLUMEDOWN `n` times.
    VolumeKeys {
        up: bool,
        n: u32,
    },
    Quit,
}

#[derive(Clone, Debug, Default)]
pub struct Bindings {
    pub ws_left: Option<Chord>,
    pub ws_right: Option<Chord>,
    pub overview: Option<Chord>,
    pub show_desktop: Option<Chord>,
    pub volume_step: Option<u32>,
    pub notes: Vec<String>,
}

fn gget(s: &Session, schema: &str, key: &str) -> Option<String> {
    s.run(
        "gsettings",
        &["get", schema, key],
        Duration::from_millis(1500),
    )
    .ok()
    .and_then(|(ok, out, _)| ok.then_some(out))
}

fn default_chord(text: &str) -> Option<Chord> {
    keys::parse_accel(text)
}

/// Read the session's shortcuts (as the user). Falls back to GNOME defaults.
pub fn read_bindings(s: &Session) -> Bindings {
    let mut b = Bindings::default();
    let wm = "org.gnome.desktop.wm.keybindings";
    let get_list = |key: &str| gget(s, wm, key).map(|o| parse_strv(&o));
    match get_list("switch-to-workspace-left") {
        Some(l) => b.ws_left = pick(&l),
        None => b
            .notes
            .push("gsettings unavailable: using GNOME default shortcuts".into()),
    }
    if let Some(l) = get_list("switch-to-workspace-right") {
        b.ws_right = pick(&l);
    }
    b.ws_left = b.ws_left.or_else(|| default_chord("<Super>Page_Up"));
    b.ws_right = b.ws_right.or_else(|| default_chord("<Super>Page_Down"));
    // Overview: the overlay key (Super tap) is layout independent; else toggle-overview.
    let overlay = gget(s, "org.gnome.mutter", "overlay-key").map(|o| parse_strv(&o));
    b.overview = overlay
        .and_then(|l| pick(&l))
        .or_else(|| {
            gget(s, "org.gnome.shell.keybindings", "toggle-overview")
                .map(|o| parse_strv(&o))
                .and_then(|l| pick(&l))
        })
        .or_else(|| default_chord("Super_L"));
    b.show_desktop = get_list("show-desktop").and_then(|l| pick(&l));
    if b.show_desktop.is_none() {
        b.notes.push(
            "show-desktop has no shortcut in GNOME (the default): 4-finger down will only close \
             the overview. tpgd never changes GNOME settings; bind one yourself in Settings > \
             Keyboard if you want it."
                .into(),
        );
    }
    b.volume_step = gget(
        s,
        "org.gnome.settings-daemon.plugins.media-keys",
        "volume-step",
    )
    .and_then(|o| o.split_whitespace().last().and_then(|v| v.parse().ok()));
    b
}

fn chord_text(c: &Option<Chord>) -> String {
    c.as_ref().map_or("(none)".into(), |c| c.text.clone())
}

impl Bindings {
    pub fn describe(&self) -> String {
        format!(
            "workspace left {} / right {}, overview {}, show desktop {}",
            chord_text(&self.ws_left),
            chord_text(&self.ws_right),
            chord_text(&self.overview),
            chord_text(&self.show_desktop)
        )
    }
}

pub struct Desktop {
    pub kbd: VirtualDevice,
    pub mouse: VirtualDevice,
    pub session: Session,
    pub bindings: Bindings,
    /// true: fingers left → workspace to the right (content follows fingers, like Windows).
    pub natural: bool,
    held: BTreeSet<u16>,
}

const GAP: Duration = Duration::from_millis(8);

impl Desktop {
    pub fn new(
        kbd: VirtualDevice,
        mouse: VirtualDevice,
        session: Session,
        bindings: Bindings,
        natural: bool,
    ) -> Self {
        Self {
            kbd,
            mouse,
            session,
            bindings,
            natural,
            held: BTreeSet::new(),
        }
    }

    fn key(&mut self, code: u16, down: bool) {
        let ev = [InputEvent::new(EV_KEY, code, i32::from(down))];
        match self.kbd.emit(&ev) {
            Ok(()) => {
                if down {
                    self.held.insert(code);
                } else {
                    self.held.remove(&code);
                }
            }
            Err(e) => crate::log_warn!("virtual keyboard write failed: {e}"),
        }
    }

    fn tap_key(&mut self, code: u16) {
        self.key(code, true);
        std::thread::sleep(GAP);
        self.key(code, false);
    }

    fn chord(&mut self, c: &Chord) {
        for &m in &c.mods {
            self.key(m, true);
            std::thread::sleep(GAP);
        }
        self.tap_key(c.key);
        for &m in c.mods.iter().rev() {
            std::thread::sleep(GAP);
            self.key(m, false);
        }
    }

    fn middle_click(&mut self) {
        let down = [InputEvent::new(EV_KEY, BTN_MIDDLE, 1)];
        let up = [InputEvent::new(EV_KEY, BTN_MIDDLE, 0)];
        if let Err(e) = self.mouse.emit(&down) {
            crate::log_warn!("virtual mouse write failed: {e}");
            return;
        }
        std::thread::sleep(Duration::from_millis(12));
        if let Err(e) = self.mouse.emit(&up) {
            crate::log_warn!("virtual mouse write failed: {e}");
        }
    }

    /// GNOME's overview state, if GNOME Shell answers.
    fn overview_active(&self) -> Option<bool> {
        let (ok, out, _) = self
            .session
            .run(
                "gdbus",
                &[
                    "call",
                    "--session",
                    "--dest",
                    "org.gnome.Shell",
                    "--object-path",
                    "/org/gnome/Shell",
                    "--method",
                    "org.freedesktop.DBus.Properties.Get",
                    "org.gnome.Shell",
                    "OverviewActive",
                ],
                Duration::from_millis(500),
            )
            .ok()?;
        if !ok {
            return None;
        }
        if out.contains("true") {
            Some(true)
        } else if out.contains("false") {
            Some(false)
        } else {
            None
        }
    }

    pub fn act(&mut self, a: Action) {
        match a {
            Action::MiddleClick => self.middle_click(),
            Action::PlayPause => self.tap_key(keys::KEY_PLAYPAUSE),
            Action::Next => self.tap_key(keys::KEY_NEXTSONG),
            Action::Previous => self.tap_key(keys::KEY_PREVIOUSSONG),
            Action::WorkspaceLeft | Action::WorkspaceRight => {
                let fingers_left = a == Action::WorkspaceLeft;
                let go_right = fingers_left == self.natural;
                let c = if go_right {
                    self.bindings.ws_right.clone()
                } else {
                    self.bindings.ws_left.clone()
                };
                if let Some(c) = c {
                    self.chord(&c);
                }
            }
            Action::Overview => {
                if self.overview_active() != Some(true) {
                    if let Some(c) = self.bindings.overview.clone() {
                        self.chord(&c);
                    }
                }
            }
            Action::ShowDesktop => {
                if self.overview_active() == Some(true) {
                    if let Some(c) = self.bindings.overview.clone() {
                        self.chord(&c);
                    }
                } else if let Some(c) = self.bindings.show_desktop.clone() {
                    self.chord(&c);
                } else {
                    crate::log_info!("show desktop: no GNOME shortcut bound, nothing to do");
                }
            }
            Action::Volume(_) => {}
        }
    }

    pub fn release_all(&mut self) {
        let held: Vec<u16> = self.held.iter().copied().collect();
        for k in held.into_iter().rev() {
            self.key(k, false);
        }
    }
}

pub fn run(mut d: Desktop, rx: Receiver<DeskCmd>) {
    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(DeskCmd::Action(a)) => d.act(a),
            Ok(DeskCmd::VolumeKeys { up, n }) => {
                let k = if up {
                    keys::KEY_VOLUMEUP
                } else {
                    keys::KEY_VOLUMEDOWN
                };
                for _ in 0..n.min(20) {
                    d.tap_key(k);
                }
            }
            Ok(DeskCmd::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    d.release_all();
}
