//! Whole-pipeline replay of a Windows recording through the daemon's own code path.
//!
//! recording rows → kernel-style protocol-B events ([`PhysicalEncoder`]) → [`Tracker`] →
//! [`Router`] (settle window, claims, calibrated [`crate::gesture::Predictor`], native swipe
//! presentation, timers) → virtual-touchpad events → an independent [`Tracker`] that decodes the
//! clone stream and checks its invariants.
//!
//! Only the kernel and the desktop are missing: `tpgd run` feeds the same [`Router`] from the
//! real device and writes the same events to uinput.

use crate::capture::{parse_line, Row};
use crate::emitter::EmitterCaps;
use crate::gesture::Action;
use crate::router::{Out, Router, RouterConfig, RouterStats};
use crate::synth::{fine_geometry, PhysicalEncoder};
use crate::tracker::Tracker;

/// XPS 9530 touch area (the Windows logical extent used by the recorders).
pub const XPS_WIDTH_MM: f64 = 149.606;
pub const XPS_HEIGHT_MM: f64 = 88.646;

#[derive(Debug, Default)]
pub struct PipelineReport {
    pub reports: usize,
    pub actions: Vec<(u64, Action)>,
    pub volume_updates: usize,
    pub windows_middle: Vec<u64>,
    pub desktop_changes: Vec<(u64, bool)>,
    pub clone_frames: usize,
    pub max_clone: usize,
    pub escapes: usize,
    pub violations: Vec<String>,
    pub stats: RouterStats,
    /// Same "fair" volume metric as [`crate::capture::Score`].
    pub fair_sum: f64,
    pub fair_frames: usize,
}

impl PipelineReport {
    pub fn fair_mae_pp(&self) -> Option<f64> {
        (self.fair_frames > 0).then(|| 100. * self.fair_sum / self.fair_frames as f64)
    }
    pub fn count(&self, a: Action) -> usize {
        self.actions.iter().filter(|(_, x)| *x == a).count()
    }
}

struct Checker {
    clone: Tracker,
    frames: usize,
    max: usize,
    violations: Vec<String>,
}

impl Checker {
    fn absorb(&mut self, t: u64, ev: &[crate::tracker::RawEvent], native: bool) {
        for e in ev {
            if let Some(f) = self.clone.feed(*e) {
                self.frames += 1;
                let n = f.down().count();
                self.max = self.max.max(n);
                if usize::from(f.tool_finger_count) != n {
                    self.violations.push(format!(
                        "{t}: tool bits say {} but {n} down",
                        f.tool_finger_count
                    ));
                }
                if n > 3 || (n == 3 && !native) {
                    self.violations
                        .push(format!("{t}: clone shows {n} contacts (native={native})"));
                }
            }
        }
    }
}

/// Replay a recording. `log` receives one line per action / router note.
pub fn replay_pipeline(
    text: &str,
    cfg: RouterConfig,
    mut log: impl FnMut(String),
) -> Result<PipelineReport, String> {
    let geom = fine_geometry(XPS_WIDTH_MM, XPS_HEIGHT_MM);
    let mut enc = PhysicalEncoder::new(geom.clone(), 5);
    let mut phys = Tracker::new(geom.clone(), 5);
    let mut router = Router::new(cfg, geom.clone(), EmitterCaps::default());
    let mut chk = Checker {
        clone: Tracker::new(geom, 5),
        frames: 0,
        max: 0,
        violations: Vec::new(),
    };
    let mut rep = PipelineReport::default();
    let mut windows_volume = 0.5;
    let mut latched = 0.5;
    let mut last_n = 0usize;
    let mut desk = None::<bool>;
    // Fair volume metric state (see capture.rs).
    let mut pred = None::<f64>;
    let (mut started, mut seq_peak, mut seq_sum, mut seq_frames) = (false, 0usize, 0., 0usize);

    fn handle(
        outs: Vec<Out>,
        t: u64,
        router_native: bool,
        rep: &mut PipelineReport,
        pred: &mut Option<f64>,
        chk: &mut Checker,
        log: &mut dyn FnMut(String),
    ) {
        for o in outs {
            match o {
                Out::Clone(ev) => chk.absorb(t, &ev, router_native),
                Out::Action(a) => {
                    log(format!("{t} action {a:?}"));
                    rep.actions.push((t, a));
                }
                Out::Volume { level, .. } => {
                    rep.volume_updates += 1;
                    *pred = Some(level);
                }
                Out::VolumeEnd { gesture } => log(format!("{t} volume gesture {gesture} ended")),
                Out::Escape => {
                    rep.escapes += 1;
                    log(format!("{t} ESCAPE"));
                }
                Out::Note(n) => log(format!("{t} {n}")),
                Out::SessionStart => {}
            }
        }
    }

    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match parse_line(line).map_err(|e| format!("line {}: {e}", i + 1))? {
            Row::Volume(_, v) => windows_volume = v,
            Row::Middle(t) => rep.windows_middle.push(t),
            Row::Step(_, 99) => break,
            Row::Step(..) | Row::Foreground(..) => {}
            Row::OnDesktop(t, on) => {
                if desk.is_some_and(|p| p != on) {
                    rep.desktop_changes.push((t, on));
                }
                desk = Some(on);
            }
            Row::Hid(t, p) => {
                rep.reports += 1;
                // Timers due before this report.
                while let Some(d) = router.next_deadline().filter(|&d| d <= t) {
                    let outs = router.tick(d);
                    let native = router.native_active();
                    handle(outs, d, native, &mut rep, &mut pred, &mut chk, &mut log);
                }
                if last_n == 0 && !p.is_empty() {
                    latched = windows_volume;
                    pred = Some(windows_volume);
                    (started, seq_peak, seq_sum, seq_frames) = (false, 0, 0., 0);
                }
                seq_peak = seq_peak.max(p.len());
                for ev in enc.encode(t, &p, false) {
                    if let Some(frame) = phys.feed(ev) {
                        let outs = router.frame(&frame, latched);
                        let native = router.native_active();
                        handle(outs, t, native, &mut rep, &mut pred, &mut chk, &mut log);
                    }
                }
                started |= p.len() == 3;
                if started {
                    if let Some(v) = pred {
                        seq_sum += (windows_volume - v).abs();
                        seq_frames += 1;
                    }
                }
                if p.is_empty() && last_n != 0 && seq_peak == 3 && started {
                    rep.fair_sum += seq_sum;
                    rep.fair_frames += seq_frames;
                }
                if p.is_empty() && router.is_idle() && !router.clone_idle() {
                    rep.violations
                        .push(format!("{t}: pad and router idle but clone not idle"));
                }
                last_n = p.len();
            }
        }
    }
    // Drain timers, then the daemon's shutdown path.
    let mut t_end = 0;
    for _ in 0..1000 {
        let Some(d) = router.next_deadline() else {
            break;
        };
        t_end = d;
        let outs = router.tick(d);
        let native = router.native_active();
        handle(outs, d, native, &mut rep, &mut pred, &mut chk, &mut log);
    }
    let outs = router.reset();
    handle(outs, t_end, false, &mut rep, &mut pred, &mut chk, &mut log);
    if chk.clone.down_count() != 0 || !router.clone_idle() {
        rep.violations.push("clone not idle after shutdown".into());
    }
    rep.clone_frames = chk.frames;
    rep.max_clone = chk.max;
    rep.violations.extend(chk.violations);
    rep.stats = router.stats().clone();
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{X_MM_PER_UNIT, Y_MM_PER_UNIT};
    use std::fmt::Write;

    /// Builds a synthetic GestureLab CSV (same row format as the Windows recorders).
    struct Csv {
        s: String,
        t: u64,
    }

    impl Csv {
        fn new() -> Self {
            Self {
                s: "0,V,0.5\n".into(),
                t: 1_000_000,
            }
        }
        fn report(&mut self, dt_ms: u64, pts: &[(i32, f64, f64)]) {
            self.t += dt_ms * 1000;
            let _ = write!(self.s, "{},H,0,{}", self.t, pts.len());
            for &(id, x, y) in pts {
                let _ = write!(
                    self.s,
                    ",{id}:1:{}:{}",
                    (x / X_MM_PER_UNIT).round() as i32,
                    (y / Y_MM_PER_UNIT).round() as i32
                );
            }
            self.s.push('\n');
        }
        fn gap(&mut self) {
            self.report(500, &[]);
        }
    }

    fn fingers(n: usize, x: f64, y: f64) -> Vec<(i32, f64, f64)> {
        (0..n).map(|j| (j as i32, x + 15. * j as f64, y)).collect()
    }

    fn three_finger_tap(c: &mut Csv) {
        c.report(8, &fingers(1, 40., 40.));
        c.report(10, &fingers(2, 40., 40.));
        c.report(10, &fingers(3, 40., 40.));
        for _ in 0..10 {
            c.report(8, &fingers(3, 40., 40.));
        }
        c.report(8, &[]);
        c.gap();
    }

    fn two_finger_scroll(c: &mut Csv) {
        let mut y = 30.;
        c.report(8, &fingers(2, 40., y));
        for _ in 0..30 {
            y += 1.;
            c.report(8, &fingers(2, 40., y));
        }
        c.report(8, &[]);
        c.gap();
    }

    fn four_finger_swipe(c: &mut Csv, mm: f64) {
        c.report(8, &fingers(4, 50., 40.));
        let steps = 38;
        for i in 1..=steps {
            c.report(
                8,
                &fingers(4, 50. + mm * f64::from(i) / f64::from(steps), 40.),
            );
        }
        for _ in 0..38 {
            c.report(8, &fingers(4, 50. + mm, 40.));
        }
        c.report(8, &fingers(3, 50. + mm, 40.));
        c.report(8, &[]);
        c.gap();
    }

    fn session() -> String {
        let mut c = Csv::new();
        three_finger_tap(&mut c);
        two_finger_scroll(&mut c);
        four_finger_swipe(&mut c, -34.);
        c.s
    }

    #[test]
    fn synthetic_session_native_mode_keeps_clone_invariants() {
        let rep = replay_pipeline(&session(), RouterConfig::default(), |_| {}).expect("replay");
        assert!(rep.violations.is_empty(), "{:?}", rep.violations);
        assert_eq!(rep.count(Action::PlayPause), 1, "{:?}", rep.actions);
        assert_eq!(rep.stats.native_commits, 1, "{:?}", rep.stats);
        assert!(rep.max_clone <= 3, "max clone {}", rep.max_clone);
        assert_eq!(rep.escapes, 0);
    }

    #[test]
    fn synthetic_session_shortcut_mode_reports_workspace() {
        let cfg = RouterConfig {
            workspace: crate::router::WorkspaceMode::Shortcut,
            ..Default::default()
        };
        let rep = replay_pipeline(&session(), cfg, |_| {}).expect("replay");
        assert!(rep.violations.is_empty(), "{:?}", rep.violations);
        assert_eq!(rep.count(Action::WorkspaceLeft), 1, "{:?}", rep.actions);
        assert!(rep.max_clone <= 2, "ordinary input never shows 3 fingers");
    }

    fn four_finger_vertical(c: &mut Csv, mm: f64) {
        c.report(8, &fingers(4, 30., 45.));
        for i in 1..=25 {
            c.report(8, &fingers(4, 30., 45. + mm * f64::from(i) / 25.));
        }
        c.report(8, &[]);
        c.gap();
    }

    /// 4-finger up → Overview, 4-finger down → ShowDesktop, in both workspace modes, through the
    /// whole daemon path; the gesture's touches never reach the clone; `overview: false` mutes
    /// both while still keeping the touches away from GNOME.
    #[test]
    fn synthetic_four_finger_vertical_overview_and_show_desktop() {
        let mut c = Csv::new();
        four_finger_vertical(&mut c, -15.);
        four_finger_vertical(&mut c, 15.);
        for ws in [
            crate::router::WorkspaceMode::Native,
            crate::router::WorkspaceMode::Shortcut,
        ] {
            let cfg = RouterConfig {
                workspace: ws,
                ..Default::default()
            };
            let rep = replay_pipeline(&c.s, cfg, |_| {}).expect("replay");
            assert!(rep.violations.is_empty(), "{:?}", rep.violations);
            let acts: Vec<Action> = rep.actions.iter().map(|(_, a)| *a).collect();
            assert_eq!(acts, [Action::Overview, Action::ShowDesktop], "{ws:?}");
            assert_eq!(rep.max_clone, 0, "{ws:?}");
            assert_eq!(rep.stats.native_commits + rep.stats.native_cancels, 0);
        }
        let mut cfg = RouterConfig::default();
        cfg.enabled.overview = false;
        let rep = replay_pipeline(&c.s, cfg, |_| {}).expect("replay");
        assert!(rep.actions.is_empty(), "{:?}", rep.actions);
        assert_eq!(rep.max_clone, 0);
    }

    #[test]
    fn synthetic_five_finger_hold_escapes_once() {
        let mut c = Csv::new();
        for _ in 0..150 {
            c.report(8, &fingers(5, 10., 40.));
        }
        c.report(8, &[]);
        let rep = replay_pipeline(&c.s, RouterConfig::default(), |_| {}).expect("replay");
        assert_eq!(rep.escapes, 1);
        assert!(rep.violations.is_empty(), "{:?}", rep.violations);
    }

    #[test]
    fn malformed_rows_are_rejected_with_line_numbers() {
        let e = replay_pipeline("0,V,0.5\nnot a row\n", RouterConfig::default(), |_| {})
            .expect_err("must fail");
        assert!(e.starts_with("line 2"), "{e}");
    }
}
