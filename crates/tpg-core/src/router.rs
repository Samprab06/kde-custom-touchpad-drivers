//! Session router: the daemon's decision layer between the grabbed touchpad and the virtual one.
//!
//! Every physical contact gets a role:
//!
//! * **Pending**: just landed. Held back (the clone does not see it yet) until the settle window
//!   decides. If a group of pending contacts reaches 3 fingers, the group is *claimed* for the
//!   calibrated [`Predictor`] and never reaches the clone. Otherwise the contacts are *released*
//!   to the clone when one moves past the slop, a contact lifts (quick tap), the pad is clicked,
//!   or the window expires. Released contacts start at their landing point and catch up over a
//!   few frames, so pointer travel is not lost.
//! * **Presented**: shown on the virtual touchpad (normal pointing, scrolling, pinching, clicking
//!   and libinput's palm/thumb handling). At most `max_passthrough` (2) at a time, so GNOME never
//!   sees 3+ fingers from ordinary input and its own 3-finger gestures cannot fire by accident.
//! * **Gesture**: claimed; fed to the predictor (volume, media, taps, desktop swipes).
//! * **Ignored**: palms, extra fingers beyond the cap, fingers of a finished gesture.
//!
//! Four-finger horizontal swipes can be shown to GNOME as a synthetic **3-finger** swipe
//! ([`WorkspaceMode::Native`]) so the workspace animation follows the fingers. GNOME then decides
//! commit/cancel from progress and velocity; to keep the *Windows* decision, the router ends the
//! presentation with a short synthetic tail: a quick push in the swipe direction when the
//! calibrated rule commits, or a return toward the start (never past it) when it cancels.
//! [`WorkspaceMode::Shortcut`] instead reports the calibrated action at lift.
//!
//! Pure: no I/O, time comes from the caller. The emitter guarantees the clone never keeps a
//! stale contact, tool bit or button.

use crate::emitter::{Emitter, EmitterCaps, OutContact, OutState};
use crate::geometry::Geometry;
use crate::gesture::{Action, Mappings, Predictor};
use crate::tracker::{ContactState, Frame, RawEvent};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceMode {
    /// Present the swipe to GNOME as 3 fingers (animated, follows the fingers).
    Native,
    /// Report `WorkspaceLeft`/`WorkspaceRight` at lift (keyboard shortcut in the daemon).
    Shortcut,
}

/// Which gestures produce output. Disabled gestures are still recognised (so their touches stay
/// away from the clone) but do nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Enabled {
    pub volume: bool,
    pub media: bool,
    pub play_pause: bool,
    pub middle_click: bool,
    pub workspace: bool,
    pub overview: bool,
}

impl Default for Enabled {
    fn default() -> Self {
        Self {
            volume: true,
            media: true,
            play_pause: true,
            middle_click: true,
            workspace: true,
            overview: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RouterConfig {
    /// Settle window while only one finger is down (µs since it landed).
    pub settle_one_us: u64,
    /// Settle window for two fingers (µs since the first landed).
    pub settle_us: u64,
    /// A pending finger that moves this far is released at once (mm).
    pub slop_mm: f64,
    /// Frames over which a released contact catches up from its landing point.
    pub catchup_frames: u32,
    /// Most contacts shown on the clone from ordinary input.
    pub max_passthrough: usize,
    pub workspace: WorkspaceMode,
    /// A presented contact may be lifted from the clone for a native swipe only if it has been
    /// down this long (a shorter one could turn into a libinput tap).
    pub rest_min_us: u64,
    /// Interval between synthetic tail frames (µs).
    pub tail_frame_us: u64,
    /// Frames in a synthetic tail.
    pub tail_frames: u32,
    /// Extra travel of a commit tail (mm).
    pub commit_tail_mm: f64,
    /// Fraction of the presented travel left after a cancel tail (0 = back to the start).
    pub cancel_keep: f64,
    /// Fingers that, held for `escape_hold_us`, request an emergency stop. 0 disables.
    pub escape_fingers: usize,
    pub escape_hold_us: u64,
    pub enabled: Enabled,
    pub mappings: Mappings,
}

impl Default for RouterConfig {
    /// Settle window and slop from `analysis/settle_stats.py`: of 276 recorded 3/4-finger
    /// gestures, the 2nd finger landed within 57 ms, the 3rd within 83 ms, and earlier fingers
    /// moved at most 1.37 mm before the 3rd landed. 100 ms / 1.5 mm loses none of them.
    fn default() -> Self {
        Self {
            settle_one_us: 70_000,
            settle_us: 100_000,
            slop_mm: 1.5,
            catchup_frames: 4,
            max_passthrough: 2,
            workspace: WorkspaceMode::Native,
            rest_min_us: 300_000,
            tail_frame_us: 8_000,
            tail_frames: 4,
            commit_tail_mm: 12.0,
            cancel_keep: 0.3,
            escape_fingers: 5,
            escape_hold_us: 800_000,
            enabled: Enabled::default(),
            mappings: Mappings::default(),
        }
    }
}

/// What the daemon must do.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    /// Events for the virtual touchpad, terminated by `SYN_REPORT`.
    Clone(Vec<RawEvent>),
    /// A discrete action (never `Volume`).
    Action(Action),
    /// Set the volume. `base` is the level the gesture latched; `level` the calibrated target.
    Volume { gesture: u64, base: f64, level: f64 },
    /// The volume gesture ended.
    VolumeEnd { gesture: u64 },
    /// A new group of fingers started landing; a gesture may follow (refresh the volume
    /// baseline now, before any gesture latches it).
    SessionStart,
    /// The emergency-stop gesture was held.
    Escape,
    /// Diagnostic line.
    Note(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RouterStats {
    pub sessions: u64,
    pub claims: u64,
    pub releases: u64,
    pub taps_presented: u64,
    pub native_swipes: u64,
    pub native_commits: u64,
    pub native_cancels: u64,
    pub native_skipped: u64,
    pub max_clone_contacts: usize,
    pub resets: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Pending,
    Presented,
    Gesture,
    Ignored,
}

#[derive(Clone, Debug)]
struct Phys {
    slot: usize,
    id: i32,
    role: Role,
    land_t: u64,
    land_mm: (f64, f64),
    land_raw: (i32, i32),
    mm: (f64, f64),
    raw: (i32, i32),
    pressure: Option<i32>,
    major: Option<i32>,
    palm: bool,
    key: u64,
    lag: (i32, i32),
    lag_left: u32,
}

#[derive(Clone, Debug)]
struct NativeFinger {
    key: u64,
    lock_raw: (i32, i32),
    pressure: Option<i32>,
    major: Option<i32>,
}

#[derive(Clone, Debug)]
struct Tail {
    /// Presented offsets (mm from origin) still to show; `None` = lift.
    steps: VecDeque<Option<f64>>,
    next_t: u64,
}

#[derive(Clone, Debug)]
struct Native {
    fingers: Vec<NativeFinger>,
    origin_x: f64,
    dir: f64,
    d_lock: f64,
    lag: f64,
    lag_step: f64,
    offset: f64,
    tail: Option<Tail>,
}

type Snapshot = (u64, Vec<(i32, f64, f64)>, bool);

pub struct Router {
    cfg: RouterConfig,
    geom: Geometry,
    emitter: Emitter,
    phys: Vec<Phys>,
    group_start: Option<u64>,
    group_frames: Vec<Snapshot>,
    pred: Predictor,
    gesture_active: bool,
    gesture_seq: u64,
    volume_live: bool,
    native: Option<Native>,
    shortcut_only: bool,
    button: bool,
    next_key: u64,
    now: u64,
    escape_since: Option<u64>,
    escaped: bool,
    stats: RouterStats,
}

impl Router {
    pub fn new(cfg: RouterConfig, geom: Geometry, caps: EmitterCaps) -> Self {
        Self {
            cfg,
            geom,
            emitter: Emitter::new(caps),
            phys: Vec::new(),
            group_start: None,
            group_frames: Vec::new(),
            pred: Predictor::default(),
            gesture_active: false,
            gesture_seq: 0,
            volume_live: false,
            native: None,
            shortcut_only: false,
            button: false,
            next_key: 1,
            now: 0,
            escape_since: None,
            escaped: false,
            stats: RouterStats::default(),
        }
    }

    pub fn config(&self) -> &RouterConfig {
        &self.cfg
    }
    pub fn stats(&self) -> &RouterStats {
        &self.stats
    }
    /// Contacts the clone shows right now.
    pub fn clone_contacts(&self) -> usize {
        self.emitter.active()
    }
    /// True while a synthetic 3-finger swipe is on the clone.
    pub fn native_active(&self) -> bool {
        self.native.is_some()
    }
    /// True when no physical contact, pending decision, gesture or tail is outstanding.
    pub fn is_idle(&self) -> bool {
        self.phys.is_empty()
            && self.group_start.is_none()
            && !self.gesture_active
            && self.native.is_none()
    }
    /// The clone shows nothing (no contact, button or tool bit).
    pub fn clone_idle(&self) -> bool {
        self.emitter.is_idle()
    }

    fn key(&mut self) -> u64 {
        self.next_key += 1;
        self.next_key
    }

    /// Next time [`Router::tick`] must run, if any.
    pub fn next_deadline(&self) -> Option<u64> {
        let tail = self
            .native
            .as_ref()
            .and_then(|n| n.tail.as_ref())
            .map(|t| t.next_t);
        let group = self.group_start.map(|s| s + self.window());
        match (tail, group) {
            // A release waits for the tail to finish; don't spin on its expired deadline.
            (Some(t), _) => Some(t),
            (None, g) => g,
        }
    }

    fn members(&self) -> usize {
        self.phys
            .iter()
            .filter(|p| p.role == Role::Pending && !p.palm)
            .count()
    }

    fn window(&self) -> u64 {
        if self.members() <= 1 {
            self.cfg.settle_one_us
        } else {
            self.cfg.settle_us
        }
    }

    /// Lift everything on the clone and forget all state (shutdown, resync, resume).
    pub fn reset(&mut self) -> Vec<Out> {
        let mut out = Vec::new();
        if self.volume_live {
            out.push(Out::VolumeEnd {
                gesture: self.gesture_seq,
            });
        }
        self.phys.clear();
        self.group_start = None;
        self.group_frames.clear();
        self.pred = Predictor::default();
        self.gesture_active = false;
        self.volume_live = false;
        self.native = None;
        self.shortcut_only = false;
        self.button = false;
        self.escape_since = None;
        self.stats.resets += 1;
        let ev = self.emitter.release_all();
        if !ev.is_empty() {
            out.push(Out::Clone(ev));
        }
        out
    }

    /// Run timers (settle window, synthetic tail) due at `now`.
    pub fn tick(&mut self, now: u64) -> Vec<Out> {
        self.now = self.now.max(now);
        let mut out = Vec::new();
        let mut changed = false;
        let mut lift = false;
        let step = self.cfg.tail_frame_us;
        if let Some(n) = self.native.as_mut() {
            if let Some(tail) = n.tail.as_mut() {
                // One tail frame per tick keeps real time between tail frames.
                if tail.next_t <= self.now {
                    match tail.steps.pop_front() {
                        Some(Some(off)) => {
                            n.offset = off;
                            tail.next_t += step;
                            changed = true;
                        }
                        _ => lift = true,
                    }
                }
            }
        }
        if lift {
            self.native = None;
            changed = true;
            out.push(Out::Note("native swipe: tail done, lifted".into()));
        }
        if changed {
            self.emit(&mut out);
        }
        if self.native.is_none() {
            if let Some(start) = self.group_start {
                if self.now >= start + self.window() {
                    self.release(&[], &mut out);
                    self.emit(&mut out);
                }
            }
        }
        out
    }

    /// Process one physical frame. `volume` is the current system level (0..1), used only when a
    /// gesture latches its baseline.
    pub fn frame(&mut self, f: &Frame, volume: f64) -> Vec<Out> {
        let t = f.time_us;
        self.now = self.now.max(t);
        let mut out = Vec::new();
        // Catch-up progresses one step per physical frame.
        for p in &mut self.phys {
            p.lag_left = p.lag_left.saturating_sub(1);
        }
        let mut ended: Vec<Phys> = Vec::new();
        let mut new_group = false;
        for c in &f.contacts {
            let idx = self
                .phys
                .iter()
                .position(|p| p.slot == c.slot && p.id == c.tracking_id);
            match c.state {
                ContactState::Ended => {
                    if let Some(i) = idx {
                        let mut p = self.phys.remove(i);
                        p.mm = (c.x_mm, c.y_mm);
                        p.raw = (c.raw_x, c.raw_y);
                        ended.push(p);
                    }
                }
                ContactState::Began | ContactState::Active if idx.is_none() => {
                    let palm = c.is_palm();
                    let role = if palm {
                        Role::Ignored
                    } else if self.gesture_active {
                        Role::Gesture
                    } else {
                        Role::Pending
                    };
                    if role == Role::Pending && self.group_start.is_none() {
                        self.group_start = Some(t);
                        self.group_frames.clear();
                        new_group = true;
                    }
                    self.phys.push(Phys {
                        slot: c.slot,
                        id: c.tracking_id,
                        role,
                        land_t: t,
                        land_mm: (c.x_mm, c.y_mm),
                        land_raw: (c.raw_x, c.raw_y),
                        mm: (c.x_mm, c.y_mm),
                        raw: (c.raw_x, c.raw_y),
                        pressure: c.pressure,
                        major: c.touch_major,
                        palm,
                        key: 0,
                        lag: (0, 0),
                        lag_left: 0,
                    });
                }
                _ => {
                    let p = &mut self.phys[idx.expect("checked")];
                    p.mm = (c.x_mm, c.y_mm);
                    p.raw = (c.raw_x, c.raw_y);
                    p.pressure = c.pressure;
                    p.major = c.touch_major;
                    if c.is_palm() && !p.palm {
                        p.palm = true;
                        if p.role == Role::Pending {
                            p.role = Role::Ignored;
                        }
                    } else if !c.is_palm() && p.palm && p.role == Role::Presented {
                        p.palm = false;
                    }
                }
            }
        }
        if new_group {
            self.stats.sessions += 1;
            out.push(Out::SessionStart);
        }
        self.button = f.button_left;
        let cancel =
            f.resynced || f.button_left || usize::from(f.tool_finger_count) > f.down().count();

        // Pending group: claim, release or keep waiting.
        let mut fed = false;
        if let Some(start) = self.group_start {
            let pts = self.points(Role::Pending);
            self.group_frames.push((t, pts, cancel));
            let members = self.members();
            let ended_pending: Vec<Phys> = ended
                .iter()
                .filter(|p| p.role == Role::Pending)
                .cloned()
                .collect();
            let moved = self.phys.iter().any(|p| {
                p.role == Role::Pending
                    && (p.mm.0 - p.land_mm.0).hypot(p.mm.1 - p.land_mm.1) > self.cfg.slop_mm
            });
            if members >= 3 && ended_pending.is_empty() && !self.gesture_active {
                self.claim(volume, &mut out);
                fed = true;
            } else if members == 0 && ended_pending.is_empty() {
                self.group_start = None;
                self.group_frames.clear();
            } else if (!ended_pending.is_empty()
                || f.button_left
                || moved
                || t >= start + self.window())
                && self.native.is_none()
            {
                self.release(&ended_pending, &mut out);
            }
        }

        // Claimed gesture.
        if self.gesture_active && !fed {
            let pts = self.points(Role::Gesture);
            if let Some(a) = self
                .pred
                .step_mapped(t, &pts, volume, cancel, &self.cfg.mappings)
            {
                self.act(a, &mut out);
            }
            if pts.is_empty() {
                self.end_gesture(&mut out);
            }
        }
        self.native_update(t, &mut out);

        // Emergency stop: N fingers held.
        let fingers = self.phys.iter().filter(|p| !p.palm).count();
        if self.cfg.escape_fingers > 0 && fingers >= self.cfg.escape_fingers {
            let since = *self.escape_since.get_or_insert(t);
            if !self.escaped && t.saturating_sub(since) >= self.cfg.escape_hold_us {
                self.escaped = true;
                out.push(Out::Escape);
            }
        } else {
            self.escape_since = None;
        }
        self.emit(&mut out);
        out
    }

    fn points(&self, role: Role) -> Vec<(i32, f64, f64)> {
        self.phys
            .iter()
            .filter(|p| p.role == role && !p.palm)
            .map(|p| (p.id, p.mm.0, p.mm.1))
            .collect()
    }

    fn claim(&mut self, volume: f64, out: &mut Vec<Out>) {
        self.gesture_active = true;
        self.gesture_seq += 1;
        self.volume_live = false;
        self.shortcut_only = false;
        self.pred = Predictor::default();
        for p in &mut self.phys {
            if p.role == Role::Pending {
                p.role = Role::Gesture;
            }
        }
        self.stats.claims += 1;
        out.push(Out::Note(format!(
            "claim gesture #{} ({} fingers)",
            self.gesture_seq,
            self.points(Role::Gesture).len()
        )));
        let frames = std::mem::take(&mut self.group_frames);
        self.group_start = None;
        for (t, pts, cancel) in frames {
            if let Some(a) = self
                .pred
                .step_mapped(t, &pts, volume, cancel, &self.cfg.mappings)
            {
                self.act(a, out);
            }
        }
    }

    fn release(&mut self, ended_pending: &[Phys], out: &mut Vec<Out>) {
        let cap = self.cfg.max_passthrough;
        let mut presented = self
            .phys
            .iter()
            .filter(|p| p.role == Role::Presented)
            .count();
        // A pending finger that already lifted is shown as a complete quick tap.
        let mut taps = Vec::new();
        for p in ended_pending.iter().filter(|p| !p.palm) {
            if presented + taps.len() < cap {
                taps.push(OutContact {
                    key: self.key(),
                    x: p.raw.0,
                    y: p.raw.1,
                    pressure: p.pressure,
                    touch_major: p.major,
                    palm: false,
                });
            }
        }
        let mut order: Vec<usize> = (0..self.phys.len())
            .filter(|&i| self.phys[i].role == Role::Pending)
            .collect();
        order.sort_by_key(|&i| self.phys[i].land_t);
        let n = self.cfg.catchup_frames;
        for i in order {
            let k = self.key();
            let p = &mut self.phys[i];
            if !p.palm && presented < cap {
                p.role = Role::Presented;
                p.key = k;
                p.lag = (p.raw.0 - p.land_raw.0, p.raw.1 - p.land_raw.1);
                p.lag_left = if p.lag == (0, 0) { 0 } else { n };
                presented += 1;
            } else {
                p.role = Role::Ignored;
            }
        }
        self.group_start = None;
        self.group_frames.clear();
        self.stats.releases += 1;
        if !taps.is_empty() {
            self.stats.taps_presented += 1;
            let mut want = self.desired();
            want.contacts.extend(taps);
            let ev = self.emitter.update(&want);
            if !ev.is_empty() {
                out.push(Out::Clone(ev));
            }
        }
    }

    fn act(&mut self, a: Action, out: &mut Vec<Out>) {
        let e = self.cfg.enabled;
        match a {
            Action::Volume(level) => {
                if e.volume {
                    self.volume_live = true;
                    out.push(Out::Volume {
                        gesture: self.gesture_seq,
                        base: self.pred.latched_volume(),
                        level,
                    });
                }
            }
            Action::WorkspaceLeft | Action::WorkspaceRight => {
                if !e.workspace {
                    return;
                }
                if self.native.as_ref().is_some_and(|n| n.tail.is_none()) {
                    self.start_tail(true, out);
                } else {
                    out.push(Out::Action(a));
                }
            }
            Action::MiddleClick if e.middle_click => out.push(Out::Action(a)),
            Action::PlayPause if e.play_pause => out.push(Out::Action(a)),
            Action::Previous | Action::Next if e.media => out.push(Out::Action(a)),
            Action::Overview | Action::ShowDesktop if e.overview => out.push(Out::Action(a)),
            _ => {}
        }
    }

    fn end_gesture(&mut self, out: &mut Vec<Out>) {
        self.gesture_active = false;
        if self.volume_live {
            self.volume_live = false;
            out.push(Out::VolumeEnd {
                gesture: self.gesture_seq,
            });
        }
        for p in &mut self.phys {
            if p.role == Role::Gesture {
                p.role = Role::Ignored;
            }
        }
    }

    fn native_update(&mut self, _t: u64, out: &mut Vec<Out>) {
        // Locked swipe decided (lift) without a commit: cancel tail.
        if self
            .native
            .as_ref()
            .is_some_and(|n| n.tail.is_none() && self.pred.locked_swipe().is_none())
        {
            self.start_tail(false, out);
        }
        // Start presenting a locked 4-finger horizontal swipe.
        if self.native.is_none()
            && self.gesture_active
            && !self.shortcut_only
            && self.cfg.workspace == WorkspaceMode::Native
            && self.cfg.enabled.workspace
            && self.cfg.mappings.native_pair()
        {
            if let Some(origin_x) = self.pred.locked_swipe() {
                self.start_native(origin_x, out);
            }
        }
        // Follow the fingers.
        let centroid = self.centroid_x();
        if let (Some(n), Some(cx)) = (self.native.as_mut(), centroid) {
            if n.tail.is_none() {
                n.lag = if n.lag.abs() <= n.lag_step.abs() {
                    0.
                } else {
                    n.lag - n.lag_step
                };
                let d = cx - n.origin_x - n.lag;
                n.offset = n.dir * (n.dir * d).max(0.);
            }
        }
    }

    fn centroid_x(&self) -> Option<f64> {
        let xs: Vec<f64> = self
            .phys
            .iter()
            .filter(|p| p.role == Role::Gesture && !p.palm)
            .map(|p| p.mm.0)
            .collect();
        (xs.len() == 4).then(|| xs.iter().sum::<f64>() / 4.)
    }

    fn start_native(&mut self, origin_x: f64, out: &mut Vec<Out>) {
        let Some(cx) = self.centroid_x() else {
            self.shortcut_only = true;
            return;
        };
        let young = self.phys.iter().any(|p| {
            p.role == Role::Presented && self.now.saturating_sub(p.land_t) < self.cfg.rest_min_us
        });
        if young {
            self.shortcut_only = true;
            self.stats.native_skipped += 1;
            out.push(Out::Note(
                "native swipe skipped: a recently landed finger is on the clone; using shortcut"
                    .into(),
            ));
            return;
        }
        for p in &mut self.phys {
            if p.role == Role::Presented {
                p.role = Role::Ignored; // lifted from the clone; it rested long enough
            }
        }
        let mut fingers: Vec<&Phys> = self
            .phys
            .iter()
            .filter(|p| p.role == Role::Gesture && !p.palm)
            .collect();
        fingers.sort_by(|a, b| a.mm.1.total_cmp(&b.mm.1));
        let chosen: Vec<(i32, i32, Option<i32>, Option<i32>)> = fingers
            .iter()
            .take(3)
            .map(|p| (p.raw.0, p.raw.1, p.pressure, p.major))
            .collect();
        let d = cx - origin_x;
        let dir = if d < 0. { -1. } else { 1. };
        let frames = f64::from(self.cfg.catchup_frames.max(1));
        let mut nf = Vec::new();
        for (x, y, pressure, major) in chosen {
            nf.push(NativeFinger {
                key: self.key(),
                lock_raw: (x, y),
                pressure,
                major,
            });
        }
        self.native = Some(Native {
            fingers: nf,
            origin_x,
            dir,
            d_lock: d,
            // native_update subtracts one step on this same frame, so the clone starts at the
            // origin and catches up with the fingers over `catchup_frames`.
            lag: d + d / frames,
            lag_step: d / frames,
            offset: 0.,
            tail: None,
        });
        self.stats.native_swipes += 1;
        out.push(Out::Note(format!(
            "native swipe: presenting 3 fingers, direction {}",
            if dir < 0. { "left" } else { "right" }
        )));
    }

    fn start_tail(&mut self, commit: bool, out: &mut Vec<Out>) {
        let cfg = self.cfg;
        let now = self.now;
        let Some(n) = self.native.as_mut() else {
            return;
        };
        let from = n.offset;
        let to = if commit {
            from + n.dir * cfg.commit_tail_mm
        } else {
            from * cfg.cancel_keep.clamp(0., 1.)
        };
        let k = cfg.tail_frames.max(1);
        let mut steps: VecDeque<Option<f64>> = (1..=k)
            .map(|i| Some(from + (to - from) * f64::from(i) / f64::from(k)))
            .collect();
        steps.push_back(None);
        n.tail = Some(Tail {
            steps,
            next_t: now + cfg.tail_frame_us,
        });
        if commit {
            self.stats.native_commits += 1;
        } else {
            self.stats.native_cancels += 1;
        }
        out.push(Out::Note(format!(
            "native swipe: {} tail from {from:.1} mm to {to:.1} mm",
            if commit { "commit" } else { "cancel" }
        )));
    }

    fn desired(&self) -> OutState {
        let mut contacts = Vec::new();
        let n = f64::from(self.cfg.catchup_frames.max(1));
        for p in self.phys.iter().filter(|p| p.role == Role::Presented) {
            let f = f64::from(p.lag_left) / n;
            contacts.push(OutContact {
                key: p.key,
                x: p.raw.0 - (f64::from(p.lag.0) * f).round() as i32,
                y: p.raw.1 - (f64::from(p.lag.1) * f).round() as i32,
                pressure: p.pressure,
                touch_major: p.major,
                palm: p.palm,
            });
        }
        if let Some(nat) = &self.native {
            let upm = self.geom.x_units_per_mm();
            let dx = ((nat.offset - nat.d_lock) * upm).round() as i32;
            let (xmin, xmax) = (self.geom.x_axis().minimum, self.geom.x_axis().maximum);
            for f in &nat.fingers {
                contacts.push(OutContact {
                    key: f.key,
                    x: (f.lock_raw.0 + dx).clamp(xmin, xmax),
                    y: f.lock_raw.1,
                    pressure: f.pressure,
                    touch_major: f.major,
                    palm: false,
                });
            }
        }
        let presented = !contacts.is_empty() && self.native.is_none();
        OutState {
            contacts,
            button_left: self.button && presented && !self.gesture_active,
        }
    }

    fn emit(&mut self, out: &mut Vec<Out>) {
        let want = self.desired();
        let ev = self.emitter.update(&want);
        self.stats.max_clone_contacts = self.stats.max_clone_contacts.max(self.emitter.active());
        if !ev.is_empty() {
            out.push(Out::Clone(ev));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::FrameSynth;
    use crate::tracker::Tracker;

    fn geom() -> Geometry {
        crate::synth::fine_geometry(150., 90.)
    }

    /// Drives a router with synthetic contact snapshots and decodes the clone stream.
    struct Rig {
        r: Router,
        s: FrameSynth,
        clone: Tracker,
        outs: Vec<Out>,
        clone_counts: Vec<usize>,
        clone_x: Vec<Vec<f64>>,
        t: u64,
    }
    impl Rig {
        fn new(cfg: RouterConfig) -> Self {
            Self {
                r: Router::new(cfg, geom(), EmitterCaps::default()),
                s: FrameSynth::new(geom(), 5),
                clone: Tracker::new(geom(), 5),
                outs: vec![],
                clone_counts: vec![],
                clone_x: vec![],
                t: 1_000_000,
            }
        }
        fn absorb(&mut self, outs: Vec<Out>) {
            for o in outs {
                if let Out::Clone(ev) = &o {
                    for e in ev {
                        if let Some(f) = self.clone.feed(*e) {
                            assert_eq!(usize::from(f.tool_finger_count), f.finger_count());
                            self.clone_counts.push(f.finger_count());
                            self.clone_x
                                .push(f.down().map(|c| c.x_mm).collect::<Vec<_>>());
                        }
                    }
                }
                self.outs.push(o);
            }
        }
        /// Advance to `dt_ms` later, running timers, then deliver a frame.
        fn at(&mut self, dt_ms: f64, pts: &[(i32, f64, f64)]) {
            let t = self.t + (dt_ms * 1000.) as u64;
            while let Some(d) = self.r.next_deadline().filter(|&d| d <= t) {
                let o = self.r.tick(d);
                self.absorb(o);
            }
            self.t = t;
            let f = self.s.frame(t, pts);
            let o = self.r.frame(&f, 0.5);
            self.absorb(o);
        }
        fn settle(&mut self) {
            for _ in 0..100 {
                let Some(d) = self.r.next_deadline() else {
                    break;
                };
                self.t = self.t.max(d);
                let o = self.r.tick(d);
                self.absorb(o);
            }
        }
        fn actions(&self) -> Vec<Action> {
            self.outs
                .iter()
                .filter_map(|o| match o {
                    Out::Action(a) => Some(*a),
                    _ => None,
                })
                .collect()
        }
        fn max_clone(&self) -> usize {
            self.clone_counts.iter().copied().max().unwrap_or(0)
        }
    }

    fn fingers(n: usize, x: f64, y: f64) -> Vec<(i32, f64, f64)> {
        (0..n).map(|j| (j as i32, x + 15. * j as f64, y)).collect()
    }

    #[test]
    fn quick_one_finger_tap_reaches_clone_as_a_tap() {
        let mut g = Rig::new(RouterConfig::default());
        g.at(0., &[(0, 50., 40.)]);
        g.at(8., &[(0, 50., 40.)]);
        g.at(40., &[]);
        g.settle();
        assert_eq!(g.clone_counts, [1, 0], "down then up");
        assert!(g.r.clone_idle() && g.r.is_idle());
    }

    #[test]
    fn moving_finger_is_released_at_slop_and_catches_up() {
        let mut g = Rig::new(RouterConfig::default());
        let mut x = 50.;
        g.at(0., &[(0, x, 40.)]);
        for _ in 0..12 {
            x += 0.5;
            g.at(8., &[(0, x, 40.)]);
        }
        // Released once moved > 1.5 mm, presented at the landing point first.
        assert!((g.clone_x[0][0] - 50.).abs() < 0.01, "{:?}", g.clone_x[0]);
        let last = g.clone_x.last().unwrap()[0];
        assert!((last - x).abs() < 0.01, "caught up: {last} vs {x}");
        g.at(8., &[]);
        assert!(g.r.clone_idle());
    }

    #[test]
    fn stationary_finger_is_presented_after_the_window() {
        let mut g = Rig::new(RouterConfig::default());
        g.at(0., &[(0, 50., 40.)]);
        g.at(30., &[(0, 50., 40.)]);
        assert!(g.clone_counts.is_empty());
        g.at(45., &[(0, 50., 40.)]); // 75 ms > 70 ms window (timer fires at 70 ms)
        assert_eq!(g.clone_counts, [1]);
    }

    #[test]
    fn three_finger_tap_never_reaches_clone() {
        let mut g = Rig::new(RouterConfig::default());
        g.at(0., &fingers(1, 40., 40.));
        g.at(10., &fingers(2, 40., 40.));
        g.at(10., &fingers(3, 40., 40.));
        for _ in 0..10 {
            g.at(8., &fingers(3, 40., 40.));
        }
        g.at(8., &[]);
        g.settle();
        assert!(g.clone_counts.is_empty());
        assert_eq!(g.actions(), [Action::PlayPause]);
    }

    #[test]
    fn rolled_four_finger_tap_is_a_middle_click() {
        // Session 43124: 4th finger at 139 ms, release at 304 ms.
        let mut g = Rig::new(RouterConfig::default());
        g.at(0., &fingers(1, 40., 40.));
        g.at(49., &fingers(2, 40., 40.));
        g.at(34., &fingers(3, 40., 40.));
        g.at(56., &fingers(4, 40., 40.));
        let mut t = 139.;
        while t < 297. {
            g.at(7., &fingers(4, 40., 40.));
            t += 7.;
        }
        g.at(7., &[]);
        assert!(g.clone_counts.is_empty());
        assert_eq!(g.actions(), [Action::MiddleClick]);
    }

    #[test]
    fn two_finger_scroll_with_a_late_third_finger_stays_two_fingers() {
        let mut g = Rig::new(RouterConfig::default());
        let mut y = 40.;
        g.at(0., &fingers(2, 40., y));
        for _ in 0..30 {
            y += 1.;
            g.at(8., &fingers(2, 40., y));
        }
        for _ in 0..20 {
            y += 1.;
            g.at(8., &fingers(3, 40., y));
        }
        g.at(8., &[]);
        g.settle();
        assert_eq!(g.max_clone(), 2);
        assert!(g.actions().is_empty());
        assert!(g.r.clone_idle());
    }

    #[test]
    fn resting_thumb_plus_three_finger_volume() {
        let mut g = Rig::new(RouterConfig::default());
        let thumb = (9, 75., 85.);
        g.at(0., &[thumb]);
        for _ in 0..60 {
            g.at(8., &[thumb]);
        }
        assert_eq!(g.r.clone_contacts(), 1);
        let mut y = 40.;
        let three = |y: f64| {
            let mut v = vec![thumb];
            v.extend(fingers(3, 40., y));
            v
        };
        g.at(8., &three(y));
        for _ in 0..30 {
            y -= 0.8;
            g.at(8., &three(y));
        }
        g.at(8., &[thumb]);
        assert_eq!(g.max_clone(), 1, "the thumb stays; the gesture never shows");
        let vols: Vec<_> = g
            .outs
            .iter()
            .filter_map(|o| match o {
                Out::Volume { level, .. } => Some(*level),
                _ => None,
            })
            .collect();
        assert!(vols.last().copied().unwrap() > 0.6, "{vols:?}");
        assert!(g.outs.iter().any(|o| matches!(o, Out::VolumeEnd { .. })));
        g.at(8., &[]);
        assert!(g.r.clone_idle());
    }

    fn four_swipe(g: &mut Rig, mm: f64, move_ms: f64, dwell_ms: f64) {
        g.at(0., &fingers(4, 50., 40.));
        let steps = (move_ms / 8.).round() as usize;
        for i in 1..=steps {
            g.at(8., &fingers(4, 50. + mm * i as f64 / steps as f64, 40.));
        }
        let mut d = 0.;
        while d < dwell_ms {
            g.at(8., &fingers(4, 50. + mm, 40.));
            d += 8.;
        }
        g.at(8., &fingers(3, 50. + mm, 40.));
        g.at(8., &[]);
        g.settle();
    }

    #[test]
    fn native_commit_presents_three_fingers_and_pushes_forward() {
        let mut g = Rig::new(RouterConfig::default());
        four_swipe(&mut g, -34., 300., 300.);
        assert!(g.actions().is_empty(), "no shortcut in native mode");
        assert_eq!(g.max_clone(), 3);
        assert_eq!(g.r.stats().native_commits, 1);
        // The clone moved left past the physical travel (commit push), then lifted.
        let xs: Vec<f64> = g
            .clone_x
            .iter()
            .filter(|v| v.len() == 3)
            .map(|v| v[0])
            .collect();
        let first = xs[0];
        let min = xs.iter().copied().fold(f64::INFINITY, f64::min);
        assert!(first - min > 34. + 10., "{first} -> {min}");
        assert_eq!(*g.clone_counts.last().unwrap(), 0);
        assert!(g.r.clone_idle() && g.r.is_idle());
    }

    #[test]
    fn native_cancel_returns_toward_start_but_never_past_it() {
        let mut g = Rig::new(RouterConfig::default());
        four_swipe(&mut g, 22., 300., 400.); // stopped at 22 mm: Windows cancels
        assert_eq!(g.r.stats().native_cancels, 1);
        let xs: Vec<f64> = g
            .clone_x
            .iter()
            .filter(|v| v.len() == 3)
            .map(|v| v[0])
            .collect();
        let start = xs[0];
        let peak = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let last = *xs.last().unwrap();
        assert!(peak - start > 20., "followed the fingers");
        assert!(
            last - start < 0.35 * (peak - start),
            "returned: {start} {peak} {last}"
        );
        assert!(
            xs.iter().all(|&x| x >= start - 1e-9),
            "never past the start"
        );
        assert!(g.r.clone_idle());
    }

    #[test]
    fn remapped_workspace_does_not_also_animate() {
        let mut cfg = RouterConfig::default();
        cfg.mappings.right4 = Some(Action::Next);
        let mut g = Rig::new(cfg);
        four_swipe(&mut g, 34., 300., 300.);
        assert_eq!(g.actions(), [Action::Next]);
        assert!(g.clone_counts.is_empty());
    }

    #[test]
    fn inverted_volume_tracks_the_opposite_direction() {
        for inverted in [false, true] {
            let mut cfg = RouterConfig::default();
            cfg.mappings.vertical3 = crate::gesture::Vertical::Volume { inverted };
            let mut g = Rig::new(cfg);
            for y in [40., 40., 32., 30.] {
                g.at(50., &fingers(3, 40., y));
            }
            g.at(10., &[]);
            let levels: Vec<_> = g
                .outs
                .iter()
                .filter_map(|o| match o {
                    Out::Volume { level, .. } => Some(*level),
                    _ => None,
                })
                .collect();
            assert!(!levels.is_empty());
            assert!(levels
                .iter()
                .all(|&level| if inverted { level < 0.5 } else { level > 0.5 }));
        }
    }

    #[test]
    fn discrete_vertical_fires_once_and_taps_can_be_disabled() {
        let mut cfg = RouterConfig::default();
        cfg.mappings.vertical3 = crate::gesture::Vertical::Discrete {
            up: Some(Action::Previous),
            down: None,
        };
        cfg.mappings.tap3 = None;
        let mut g = Rig::new(cfg);
        for y in [40., 40., 32., 25., 20.] {
            g.at(50., &fingers(3, 40., y));
        }
        g.at(10., &[]);
        g.at(100., &fingers(3, 40., 40.));
        g.at(70., &[]);
        assert_eq!(g.actions(), [Action::Previous]);
        assert!(!g.outs.iter().any(|o| matches!(o, Out::Volume { .. })));
    }

    #[test]
    fn shortcut_mode_reports_workspace_at_lift() {
        let mut g = Rig::new(RouterConfig {
            workspace: WorkspaceMode::Shortcut,
            ..Default::default()
        });
        four_swipe(&mut g, 34., 300., 300.);
        assert_eq!(g.actions(), [Action::WorkspaceRight]);
        assert!(g.clone_counts.is_empty());
    }

    #[test]
    fn five_finger_hold_requests_escape() {
        let mut g = Rig::new(RouterConfig::default());
        for _ in 0..120 {
            g.at(8., &fingers(5, 20., 40.));
        }
        assert_eq!(
            g.outs.iter().filter(|o| matches!(o, Out::Escape)).count(),
            1
        );
    }

    #[test]
    fn click_during_settle_is_forwarded_and_released() {
        let mut g = Rig::new(RouterConfig::default());
        g.at(0., &[(0, 50., 80.)]);
        let mut f = g.s.frame(g.t + 8000, &[(0, 50., 80.)]);
        f.button_left = true;
        g.t += 8000;
        let o = g.r.frame(&f, 0.5);
        g.absorb(o);
        assert_eq!(g.r.clone_contacts(), 1);
        g.at(8., &[(0, 50., 80.)]); // button released
        g.at(8., &[]);
        assert!(g.r.clone_idle());
    }

    #[test]
    fn reset_lifts_everything() {
        let mut g = Rig::new(RouterConfig::default());
        g.at(0., &fingers(2, 40., 40.));
        for i in 0..20 {
            g.at(8., &fingers(2, 40., 40. + i as f64));
        }
        assert_eq!(g.r.clone_contacts(), 2);
        let o = g.r.reset();
        g.absorb(o);
        assert!(g.r.clone_idle());
        assert_eq!(*g.clone_counts.last().unwrap(), 0);
    }
}
