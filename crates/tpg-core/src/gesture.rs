//! Calibrated gesture predictor (pure). It only decides; the daemon's router
//! (`crate::router`) and `tpgd` perform the actions.
use crate::Frame;
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    MiddleClick,
    PlayPause,
    Previous,
    Next,
    Overview,
    ShowDesktop,
    WorkspaceLeft,
    WorkspaceRight,
    Volume(f64),
}
/// Three-finger vertical motion is either continuous or fires once per gesture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Vertical {
    Volume {
        inverted: bool,
    },
    Discrete {
        up: Option<Action>,
        down: Option<Action>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mappings {
    pub tap3: Option<Action>,
    pub left3: Option<Action>,
    pub right3: Option<Action>,
    pub vertical3: Vertical,
    pub tap4: Option<Action>,
    pub left4: Option<Action>,
    pub right4: Option<Action>,
    pub up4: Option<Action>,
    pub down4: Option<Action>,
}

impl Default for Mappings {
    fn default() -> Self {
        use Action::*;
        Self {
            tap3: Some(PlayPause),
            left3: Some(Previous),
            right3: Some(Next),
            vertical3: Vertical::Volume { inverted: false },
            tap4: Some(MiddleClick),
            left4: Some(WorkspaceLeft),
            right4: Some(WorkspaceRight),
            up4: Some(Overview),
            down4: Some(ShowDesktop),
        }
    }
}

impl Mappings {
    // The compositor starts tracking before the final swipe direction is known.
    pub fn native_pair(&self) -> bool {
        self.left4 == Some(Action::WorkspaceLeft) && self.right4 == Some(Action::WorkspaceRight)
    }
}

/// Longest first-contact-to-release time still counted as a tap.
/// Windows (XPS 9530, sessions 29952/42124/24164/43124): every clicked 4-finger tap lasted
/// <= 304 ms; every stationary 4-finger touch it ignored lasted >= 424 ms. See CALIBRATION.md.
pub const TAP_MAX_US: u64 = 320_000;
/// Latest time after first contact at which another finger may still join the gesture.
/// Was 120 ms; Windows accepted rolled taps whose 4th finger landed at 121 ms and 139 ms.
pub const LATE_FINGER_US: u64 = 160_000;

/// Three-finger vertical volume response, fitted to Windows master volume (session 11160).
///
/// Volume stays put until the finger centroid has moved `dead_mm` vertically from where the
/// last finger landed. After that, every frame adds `-dy * gain`, with
/// `gain = min(base_gain + speed_gain * speed, max_gain)` per mm, where `speed` (mm/s) is an
/// exponential moving average of the vertical centroid speed with time constant `tau_us`.
/// Upward motion (negative y) raises volume. Results clamp to 0..=1 incrementally, so a reversal
/// after hitting a limit moves away from the limit immediately (as Windows does).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VolumeCurve {
    pub dead_mm: f64,
    pub base_gain: f64,
    pub speed_gain: f64,
    pub max_gain: f64,
    pub tau_us: f64,
}
impl VolumeCurve {
    /// Tuned on 15 complete gestures; leave-one-gesture-out MAE 1.49 pp vs 8.70 pp for linear 0.01.
    pub const WINDOWS: Self = Self {
        dead_mm: 3.5,
        base_gain: 0.012,
        speed_gain: 0.0002,
        max_gain: 0.03,
        tau_us: 60_000.,
    };
    /// The original fixed-gain response (no dead zone, no speed term). Bit-for-bit identical to
    /// the pre-calibration predictor for the same `gain`.
    pub fn linear(gain: f64) -> Self {
        Self {
            dead_mm: 0.,
            base_gain: gain,
            speed_gain: 0.,
            max_gain: gain,
            tau_us: 60_000.,
        }
    }
    fn gain(&self, speed: f64) -> f64 {
        (self.base_gain + self.speed_gain * speed).min(self.max_gain)
    }
}
impl Default for VolumeCurve {
    fn default() -> Self {
        Self::WINDOWS
    }
}

/// Horizontal swipe rule, calibrated on Swipes.exe session 25388 (see SWIPE-RESULTS.md).
///
/// * Three fingers: `Previous`/`Next` fires mid-gesture once the centroid has moved `three_mm`
///   horizontally (and horizontally dominant). The user reported that every 3-finger swipe changed
///   track, down to a 5.1 mm one; the media outcome itself is not observable in the log.
/// * Four fingers: Windows switches desktop at finger lift (median 34 ms after the first finger
///   leaves), not mid-gesture. Past `lock_mm` the gesture is locked as a desktop swipe and nothing
///   fires yet. When the first finger lifts (or all lift together) it commits if
///   `|dx| >= commit_mm`, or if `|dx| >= flick_mm` and the centroid was still moving the same way
///   at `flick_v` mm/s or more over the last `vel_us` of 4-finger frames; otherwise it cancels.
///   Measured: swipes stopped before lifting switched at >= 30.5 mm and not at <= 25.1 mm (one
///   exception: a stopped 21.4 mm swipe switched); every swipe still moving at lift switched, the
///   shortest at 10.4 mm.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwipeRule {
    pub three_mm: f64,
    pub lock_mm: f64,
    pub commit_mm: f64,
    pub flick_mm: f64,
    pub flick_v: f64,
    pub vel_us: u64,
}
impl SwipeRule {
    pub const WINDOWS: Self = Self {
        three_mm: 4.5,
        lock_mm: 6.0,
        commit_mm: 28.0,
        flick_mm: 8.0,
        flick_v: 100.0,
        vel_us: 50_000,
    };
}
impl Default for SwipeRule {
    fn default() -> Self {
        Self::WINDOWS
    }
}

pub struct Predictor {
    curve: VolumeCurve,
    /// `None` = the original rule: 3 and 4 fingers fire mid-gesture at 6 mm.
    swipe: Option<SwipeRule>,
    /// Four-finger horizontal swipe locked, waiting for lift.
    hlock: bool,
    /// (time, centroid x) of 4-finger frames in the last `vel_us` (swipe rule only).
    hist: std::collections::VecDeque<(u64, f64)>,
    start: Option<u64>,
    last: u64,
    peak: usize,
    ids: Vec<i32>,
    origin: (f64, f64),
    base: f64,
    blocked: bool,
    lifted: bool,
    vertical: bool,
    moved: bool,
    armed: bool,
    speed: f64,
    prev: Option<(u64, f64)>,
    last_y: f64,
    /// Copy of the level latched into `base`; read-only for the daemon.
    latched: f64,
}
impl Default for Predictor {
    fn default() -> Self {
        Self::new(VolumeCurve::WINDOWS)
    }
}
impl Predictor {
    /// Calibrated swipe rule with the given volume curve.
    pub fn new(curve: VolumeCurve) -> Self {
        Self::with_swipe(curve, Some(SwipeRule::WINDOWS))
    }
    /// `swipe = None` reproduces the pre-calibration 6 mm mid-gesture rule exactly.
    pub fn with_swipe(curve: VolumeCurve, swipe: Option<SwipeRule>) -> Self {
        Self {
            curve,
            swipe,
            hlock: false,
            hist: Default::default(),
            start: None,
            last: 0,
            peak: 0,
            ids: Vec::new(),
            origin: (0., 0.),
            base: 0.,
            blocked: false,
            lifted: false,
            vertical: false,
            moved: false,
            armed: false,
            speed: 0.,
            prev: None,
            last_y: 0.,
            latched: 0.,
        }
    }
    pub fn curve(&self) -> VolumeCurve {
        self.curve
    }
    pub fn swipe(&self) -> Option<SwipeRule> {
        self.swipe
    }
    /// Read-only view for the daemon's router (no effect on decisions).
    /// `Some(origin x mm)` while a 4-finger horizontal swipe is locked and still undecided.
    pub fn locked_swipe(&self) -> Option<f64> {
        (self.hlock && !self.blocked && self.peak == 4 && !self.lifted).then_some(self.origin.0)
    }
    /// True once the current touch sequence can no longer produce an action (except the
    /// all-lift decision of a locked swipe, which [`Predictor::locked_swipe`] reports).
    pub fn is_blocked(&self) -> bool {
        self.blocked
    }
    /// True while the sequence is a 3-finger vertical (volume) gesture.
    pub fn is_volume(&self) -> bool {
        self.vertical
    }
    /// Most fingers seen in the current sequence.
    pub fn peak(&self) -> usize {
        self.peak
    }
    /// Volume level the current gesture started from (latched when the last finger joined).
    pub fn latched_volume(&self) -> f64 {
        self.latched
    }
    /// Decide a locked 4-finger swipe when the first finger lifts.
    fn commit(&mut self, map: &Mappings) -> Option<Action> {
        let s = self.swipe?;
        if !self.hlock || self.blocked || self.peak != 4 {
            return None;
        }
        let (&(t1, x1), &(t0, x0)) = (self.hist.back()?, self.hist.front()?);
        self.blocked = true;
        let v = if t1 > t0 {
            (x1 - x0) / ((t1 - t0) as f64 / 1e6)
        } else {
            0.
        };
        let dx = x1 - self.origin.0;
        let flick = dx.abs() >= s.flick_mm && v * dx > 0. && v.abs() >= s.flick_v;
        if dx.abs() < s.commit_mm && !flick {
            return None;
        }
        if dx < 0. {
            map.left4
        } else {
            map.right4
        }
    }
    /// `volume` is the current level; it is latched only when a new finger joins the gesture,
    /// before any volume motion, and never read back while the gesture is changing it.
    pub fn frame(&mut self, frame: &Frame, volume: f64) -> Option<Action> {
        let points: Vec<_> = frame
            .down()
            .map(|c| (c.tracking_id, c.x_mm, c.y_mm))
            .collect();
        self.step(
            frame.time_us,
            &points,
            volume,
            frame.resynced
                || frame.button_left
                || frame.down().any(|c| c.is_palm())
                || frame.tool_finger_count as usize > points.len(),
        )
    }
    fn volume(&mut self, y: f64, mode: Vertical) -> Option<Action> {
        let inverted = match mode {
            Vertical::Volume { inverted } => inverted,
            Vertical::Discrete { up, down } => {
                let dy = y - self.origin.1;
                if dy.abs() < 6.0 {
                    return None;
                }
                self.blocked = true;
                return if dy < 0. { up } else { down };
            }
        };
        if !self.armed {
            let d = y - self.origin.1;
            if d.abs() < self.curve.dead_mm {
                return None;
            }
            self.armed = true;
            self.last_y = self.origin.1 + self.curve.dead_mm.copysign(d);
        }
        if y == self.last_y {
            return None;
        }
        let delta = if inverted {
            y - self.last_y
        } else {
            self.last_y - y
        };
        self.base = (self.base + delta * self.curve.gain(self.speed)).clamp(0., 1.);
        self.last_y = y;
        Some(Action::Volume(self.base))
    }
    pub fn step(
        &mut self,
        t: u64,
        p: &[(i32, f64, f64)],
        volume: f64,
        cancel: bool,
    ) -> Option<Action> {
        self.step_mapped(t, p, volume, cancel, &Mappings::default())
    }

    pub(crate) fn step_mapped(
        &mut self,
        t: u64,
        p: &[(i32, f64, f64)],
        volume: f64,
        cancel: bool,
        map: &Mappings,
    ) -> Option<Action> {
        let n = p.len();
        let start = *self.start.get_or_insert(t);
        self.blocked |= cancel
            || n > 4
            || t < self.last
            || t.saturating_sub(self.last) > 500_000 && self.last != 0;
        self.last = t;
        if n == 0 {
            // All fingers left in the same report: decide a locked 4-finger swipe now.
            let swipe = if self.lifted { None } else { self.commit(map) };
            let tap = !self.blocked && !self.moved && t.saturating_sub(start) <= TAP_MAX_US;
            let peak = self.peak;
            *self = Self::with_swipe(self.curve, self.swipe);
            if swipe.is_some() {
                return swipe;
            }
            return match (tap, peak) {
                (true, 3) => map.tap3,
                (true, 4) => map.tap4,
                _ => None,
            };
        }
        if self.blocked {
            return None;
        }
        if n < self.peak {
            self.lifted = true;
            return self.commit(map);
        }
        if self.lifted {
            self.blocked = true;
            return None;
        }
        let x = p.iter().map(|c| c.1).sum::<f64>() / n as f64;
        let y = p.iter().map(|c| c.2).sum::<f64>() / n as f64;
        let mut ids: Vec<_> = p.iter().map(|c| c.0).collect();
        ids.sort_unstable();
        if !self.ids.iter().all(|id| ids.contains(id)) {
            self.blocked = true;
            return None;
        }
        if n > self.peak {
            if self.moved || t - start > LATE_FINGER_US {
                self.blocked = true;
                return None;
            }
            self.peak = n;
            self.ids = ids;
            self.origin = (x, y);
            self.base = volume;
            self.latched = volume;
            self.last_y = y;
            self.prev = Some((t, y));
            self.speed = 0.;
            self.hist.clear();
            self.hist.push_back((t, x));
            return None;
        }
        if let Some(s) = self.swipe {
            while self.hist.front().is_some_and(|&(ht, _)| ht + s.vel_us < t) {
                self.hist.pop_front();
            }
            self.hist.push_back((t, x));
        }
        if let Some((pt, py)) = self.prev {
            if t > pt {
                let dt = (t - pt) as f64;
                let inst = (y - py).abs() / (dt / 1e6);
                self.speed += (1. - (-dt / self.curve.tau_us).exp()) * (inst - self.speed);
                self.prev = Some((t, y));
            }
        }
        let (dx, dy) = (x - self.origin.0, y - self.origin.1);
        if self.vertical {
            return self.volume(y, map.vertical3);
        }
        if dx.hypot(dy) > 1.6 {
            self.moved = true
        }
        if n < 3 || t - start < 45_000 {
            return None;
        }
        if dy.abs() > dx.abs() * 1.3 && dy.abs() >= 2.0 && n == 3 {
            self.vertical = true;
            return self.volume(y, map.vertical3);
        }
        if self.hlock {
            return None;
        }
        let horizontal = dx.abs() > dy.abs() * 1.3;
        let a = if let Some(s) = self.swipe.filter(|_| horizontal) {
            if n == 4 && dx.abs() >= s.lock_mm {
                self.hlock = true;
                return None;
            } else if n == 3 && dx.abs() >= s.three_mm {
                if dx < 0. {
                    map.left3
                } else {
                    map.right3
                }
            } else {
                return None;
            }
        } else if self.swipe.is_none() && horizontal && dx.abs() >= 6.0 {
            match (n, dx < 0.) {
                (3, true) => map.left3,
                (3, false) => map.right3,
                (_, true) => map.left4,
                _ => map.right4,
            }
        } else if n == 4 && dy.abs() > dx.abs() * 1.3 && dy.abs() >= 6.0 {
            if dy < 0. {
                map.up4
            } else {
                map.down4
            }
        } else {
            return None;
        };
        self.blocked = true;
        a
    }
}
#[cfg(test)]
mod tests {
    use super::{Action::*, *};
    /// Original-response harness: 50 ms between frames, fixed 0.01/mm gain.
    fn run(seq: &[(usize, f64, f64)]) -> Vec<Action> {
        let mut g = Predictor::new(VolumeCurve::linear(0.01));
        seq.iter()
            .enumerate()
            .filter_map(|(i, &(n, x, y))| {
                let p: Vec<_> = (0..n).map(|j| (j as i32, x, y)).collect();
                g.step(10_000 + i as u64 * 50_000, &p, 0.5, false)
            })
            .collect()
    }
    /// Timed harness with the tuned curve: (time ms, finger count, centroid y mm).
    fn timed(seq: &[(u64, usize, f64)]) -> Vec<Action> {
        let mut g = Predictor::default();
        seq.iter()
            .filter_map(|&(ms, n, y)| {
                let p: Vec<_> = (0..n).map(|j| (j as i32, 20. * j as f64, y)).collect();
                g.step(1_000 + ms * 1_000, &p, 0.5, false)
            })
            .collect()
    }
    /// Rolled 4-finger tap: fingers land one by one, the last at `fourth` ms, all lift at `end`.
    fn rolled(fourth: u64, end: u64) -> Vec<Action> {
        let mut seq = vec![(0, 1, 40.), (fourth / 3, 2, 40.), (2 * fourth / 3, 3, 40.)];
        let mut t = fourth;
        while t < end {
            seq.push((t, 4, 40.));
            t += 7;
        }
        seq.push((end, 0, 0.));
        timed(&seq)
    }
    /// Steady 3-finger vertical stroke of `mm` (negative = up) over `ms`, 7 ms frames.
    fn stroke(mm: f64, ms: u64) -> Vec<Action> {
        let mut seq = vec![(0, 3, 40.)];
        let mut t = 7;
        while t <= ms {
            seq.push((t, 3, 40. + mm * t as f64 / ms as f64));
            t += 7;
        }
        seq.push((ms + 7, 0, 0.));
        timed(&seq)
    }
    fn final_volume(a: &[Action]) -> f64 {
        a.iter()
            .rev()
            .find_map(|a| match a {
                Volume(v) => Some(*v),
                _ => None,
            })
            .unwrap_or(0.5)
    }
    // Session 43124 at 18.317 s and 24.662 s: 4th finger at 121 ms / 139 ms, release at
    // 265 ms / 304 ms. Windows clicked both; the original 120 ms join window rejected them.
    #[test]
    fn rolled_taps_windows_accepted() {
        assert_eq!(rolled(121, 265), [MiddleClick]);
        assert_eq!(rolled(139, 304), [MiddleClick]);
    }
    #[test]
    fn finger_joining_too_late_is_not_a_tap() {
        assert!(rolled(LATE_FINGER_US / 1000 + 20, 300).is_empty());
    }
    // Session 24164 step 3: stationary 4-finger holds of 424-792 ms got no Windows click.
    #[test]
    fn slow_holds_are_not_taps() {
        assert!(rolled(30, 424).is_empty());
        assert!(rolled(30, TAP_MAX_US / 1000 + 10).is_empty());
        assert_eq!(rolled(30, TAP_MAX_US / 1000), [MiddleClick]);
    }
    /// 4-finger vertical: fingers up (y decreasing) → Overview, down → ShowDesktop, once each;
    /// short vertical travel does nothing (and is not a tap: the fingers moved).
    #[test]
    fn four_finger_vertical_is_overview_up_and_show_desktop_down() {
        let swipe = |mm: f64| {
            let mut seq = vec![(0, 4, 40.)];
            let mut t = 7;
            while t <= 200 {
                seq.push((t, 4, 40. + mm * t as f64 / 200.));
                t += 7;
            }
            seq.push((207, 0, 0.));
            timed(&seq)
        };
        assert_eq!(swipe(-15.), [Overview]);
        assert_eq!(swipe(15.), [ShowDesktop]);
        assert!(swipe(4.).is_empty());
        assert!(swipe(-4.).is_empty());
    }
    #[test]
    fn tuned_dead_zone_holds_volume() {
        assert!(stroke(-3.0, 300).is_empty());
        assert!(final_volume(&stroke(-6.0, 300)) > 0.5);
        assert!(final_volume(&stroke(6.0, 300)) < 0.5);
    }
    #[test]
    fn faster_strokes_move_volume_further() {
        let slow = final_volume(&stroke(-20., 2000)) - 0.5;
        let fast = final_volume(&stroke(-20., 250)) - 0.5;
        // 10 mm/s: ~1.4 pp/mm past the dead zone; 80 mm/s: capped near 2.8-3 pp/mm.
        assert!((0.18..0.25).contains(&slow), "{slow}");
        assert!(fast > slow * 1.6, "{fast} vs {slow}");
        assert!(fast <= 16.5 * VolumeCurve::WINDOWS.max_gain + 1e-9);
    }
    #[test]
    fn reversal_after_limit_moves_immediately() {
        let mut seq = vec![(0, 3, 40.)];
        for i in 1..=60u64 {
            seq.push((i * 7, 3, 40. - i as f64)); // 60 mm up: saturates at 1.0
        }
        for i in 1..=10u64 {
            seq.push((420 + i * 7, 3, -20. + i as f64));
        }
        let a = timed(&seq);
        assert!(a.contains(&Volume(1.0)));
        assert!(final_volume(&a) < 1.0);
    }
    #[test]
    fn linear_curve_matches_original_formula() {
        assert_eq!(
            run(&[(3, 0., 0.), (3, 0., -2.5), (3, 0., -4.), (0, 0., 0.)]),
            [
                Volume(0.5 + 2.5 * 0.01),
                Volume(0.5 + 2.5 * 0.01 + 1.5 * 0.01)
            ]
        );
    }
    #[test]
    fn staggered() {
        assert_eq!(
            run(&[
                (2, 0., 0.),
                (3, 5., 6.),
                (4, 8., 3.),
                (3, 4., 7.),
                (0, 0., 0.)
            ]),
            [MiddleClick]
        );
    }
    #[test]
    fn reverse() {
        assert_eq!(
            run(&[
                (3, 0., 0.),
                (3, 0., -5.),
                (3, 0., -5.),
                (3, 0., 0.),
                (0, 0., 0.)
            ]),
            [Volume(0.55), Volume(0.5)]
        )
    }
    #[test]
    fn single() {
        assert_eq!(
            run(&[(3, 0., 0.), (3, 8., 0.), (3, 12., 0.), (0, 0., 0.)]),
            [Next]
        )
    }
    #[test]
    fn ambiguous() {
        assert!(run(&[(3, 0., 0.), (3, 8., 8.), (0, 0., 0.)]).is_empty())
    }
    #[test]
    fn no_false_tap() {
        assert!(run(&[(4, 0., 0.), (3, 0., 0.), (4, 0., 0.), (0, 0., 0.)]).is_empty())
    }
    #[test]
    fn click() {
        assert_eq!(run(&[(3, 0., 0.), (0, 0., 0.)]), [PlayPause])
    }
    #[test]
    fn hold() {
        assert!(run(&[(4, 0., 0.); 7]
            .into_iter()
            .chain([(0, 0., 0.)])
            .collect::<Vec<_>>())
        .is_empty())
    }
    /// Horizontal swipe with `n` fingers: travel `mm` over `move_ms`, hold still `dwell_ms`, then
    /// lift one finger (`stagger`) or all at once. 7 ms frames. Returns (frame ms, action).
    fn swipe(
        n: usize,
        mm: f64,
        move_ms: u64,
        dwell_ms: u64,
        stagger: bool,
        rule: Option<SwipeRule>,
    ) -> Vec<(u64, Action)> {
        let mut g = Predictor::with_swipe(VolumeCurve::WINDOWS, rule);
        let at = |x: f64, k: usize| -> Vec<(i32, f64, f64)> {
            (0..k)
                .map(|j| (j as i32, 30. + x + 15. * j as f64, 40.))
                .collect()
        };
        let mut frames = vec![(0u64, at(0., n))];
        let mut t = 7;
        while t <= move_ms + dwell_ms {
            frames.push((t, at(mm * (t.min(move_ms) as f64 / move_ms as f64), n)));
            t += 7;
        }
        if stagger {
            frames.push((t, at(mm, n - 1)));
            t += 7;
        }
        frames.push((t, vec![]));
        frames
            .into_iter()
            .filter_map(|(ms, p)| g.step(1_000 + ms * 1_000, &p, 0.5, false).map(|a| (ms, a)))
            .collect()
    }
    fn acts(v: Vec<(u64, Action)>) -> Vec<Action> {
        v.into_iter().map(|(_, a)| a).collect()
    }
    // Session 25388 step 8: swipes stopped before lifting did not switch at 12-25 mm and did at
    // 30.5-46 mm.
    #[test]
    fn stopped_four_finger_swipe_commits_only_past_threshold() {
        let w = Some(SwipeRule::WINDOWS);
        assert!(swipe(4, -25., 600, 400, true, w).is_empty());
        assert!(swipe(4, -12., 500, 300, false, w).is_empty());
        assert_eq!(acts(swipe(4, -31., 600, 400, true, w)), [WorkspaceLeft]);
        assert_eq!(acts(swipe(4, 31., 600, 400, false, w)), [WorkspaceRight]);
    }
    // Steps 6/7/9: every swipe still moving at lift switched, down to 10.4 mm.
    #[test]
    fn four_finger_flick_commits_at_lift() {
        let w = Some(SwipeRule::WINDOWS);
        let a = swipe(4, 11., 60, 0, true, w);
        assert_eq!(acts(swipe(4, 11., 60, 0, true, w)), [WorkspaceRight]);
        assert_eq!(a[0].0, 63, "fires on the lift frame, not mid-gesture");
        assert_eq!(acts(swipe(4, -11., 60, 0, false, w)), [WorkspaceLeft]);
        assert!(
            swipe(4, 7., 40, 0, true, w).is_empty(),
            "below flick distance"
        );
    }
    // Old 4-finger wiggles: 6-15 mm sideways during long holds, no desktop switch.
    #[test]
    fn four_finger_wiggle_does_not_switch() {
        let mut g = Predictor::default();
        let mut out = vec![];
        for i in 0..200u64 {
            let x = 30. + 7. * ((i as f64) / 15.).sin();
            let p: Vec<_> = (0..4).map(|j| (j, x + 15. * j as f64, 40.)).collect();
            out.extend(g.step(1_000 + i * 7_000, &p, 0.5, false));
        }
        out.extend(g.step(1_000 + 200 * 7_000, &[], 0.5, false));
        assert!(out.is_empty(), "{out:?}");
    }
    // User report: every 3-finger swipe changed track, the smallest measured at 5.1 mm.
    #[test]
    fn tiny_three_finger_swipe_changes_track() {
        let w = Some(SwipeRule::WINDOWS);
        assert_eq!(acts(swipe(3, 5.1, 600, 0, false, w)), [Next]);
        assert_eq!(acts(swipe(3, -5.1, 600, 0, false, w)), [Previous]);
        assert!(
            swipe(3, 5.1, 600, 0, false, None).is_empty(),
            "old 6 mm rule missed it"
        );
    }
    #[test]
    fn legacy_rule_still_fires_mid_gesture() {
        let a = swipe(4, -25., 600, 400, true, None);
        assert_eq!(acts(swipe(4, -25., 600, 400, true, None)), [WorkspaceLeft]);
        assert!(a[0].0 < 600);
    }
    #[test]
    fn native() {
        assert!(run(&[(2, 0., 0.), (2, 0., 10.), (0, 0., 0.)]).is_empty())
    }
}
