//! Parser and scorer for GestureLab Windows capture CSVs (pure, no I/O).
//!
//! Row kinds written by `Capture.exe` / `Guided.exe` / `Follow.exe`:
//! * `t,V,level` – Windows master volume scalar changed (0..1)
//! * `t,M,1` – WM_MBUTTONDOWN delivered to the capture window (Windows middle click)
//! * `t,H,scan,count,id:tip:x:y,...` – one precision-touchpad HID report
//!
//! Additional rows from `Swipes.exe` (window state only, never keyboard input):
//! * `t,S,step` – instruction step shown (99 = finished)
//! * `t,D,0|1` – the recorder window is on the current virtual desktop
//! * `t,F,0|1` – the recorder window is foreground
//!
//! `t` is host microseconds since capture start. Coordinates are scaled with the XPS 9530
//! logical maxima (4654 x 2730 for 149.606 x 88.646 mm).
use crate::gesture::{Action, Predictor, SwipeRule, VolumeCurve};

pub const X_MM_PER_UNIT: f64 = 149.606 / 4654.;
pub const Y_MM_PER_UNIT: f64 = 88.646 / 2730.;
/// A predicted tap matches a Windows middle click if within this many microseconds.
pub const MATCH_US: u64 = 50_000;

#[derive(Debug, PartialEq)]
pub enum Row {
    Volume(u64, f64),
    Middle(u64),
    /// Time and the contacts whose tip switch is set: (contact id, x mm, y mm).
    Hid(u64, Vec<(i32, f64, f64)>),
    Step(u64, u32),
    OnDesktop(u64, bool),
    Foreground(u64, bool),
}

fn flag(v: &str) -> Result<bool, String> {
    match v {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(format!("bad flag {v}")),
    }
}

pub fn parse_line(line: &str) -> Result<Row, String> {
    let r: Vec<_> = line.trim_end().split(',').collect();
    if r.len() < 3 {
        return Err("short row".into());
    }
    let t: u64 = r[0].parse().map_err(|e| format!("time: {e}"))?;
    match r[1] {
        "V" => Ok(Row::Volume(
            t,
            r[2].parse().map_err(|e| format!("volume: {e}"))?,
        )),
        "M" => Ok(Row::Middle(t)),
        "S" => Ok(Row::Step(
            t,
            r[2].parse().map_err(|e| format!("step: {e}"))?,
        )),
        "D" => Ok(Row::OnDesktop(t, flag(r[2])?)),
        "F" => Ok(Row::Foreground(t, flag(r[2])?)),
        "H" => {
            let n: usize = r
                .get(3)
                .ok_or("missing contact count")?
                .parse()
                .map_err(|e| format!("count: {e}"))?;
            if n > r.len() - 4 {
                return Err("split reports need reassembly".into());
            }
            let mut p = Vec::new();
            for field in r.iter().skip(4).take(n) {
                let a: Vec<i32> = field
                    .split(':')
                    .map(str::parse)
                    .collect::<Result<_, _>>()
                    .map_err(|e| format!("contact: {e}"))?;
                if a.len() != 4 || a[1] < 0 || a[2] < 0 || a[3] < 0 {
                    return Err("missing contact fields".into());
                }
                if a[1] == 1 {
                    p.push((
                        a[0],
                        f64::from(a[2]) * X_MM_PER_UNIT,
                        f64::from(a[3]) * Y_MM_PER_UNIT,
                    ));
                }
            }
            Ok(Row::Hid(t, p))
        }
        _ => Err("unknown row".into()),
    }
}

/// Replay summary. All volume errors are in volume fraction units (multiply by 100 for pp).
#[derive(Debug, Default)]
pub struct Score {
    pub reports: usize,
    pub peak: usize,
    pub volume_rows: usize,
    pub windows_middle: Vec<u64>,
    pub predicted_middle: Vec<u64>,
    pub play_pause: usize,
    pub other_actions: Vec<(u64, String)>,
    /// Fair metric: sum |pred - Windows| over every report from the first 3-finger report of a
    /// 3-finger touch sequence through its release; prediction starts at the level observed at
    /// first contact. Same frames for every curve.
    pub fair_sum: f64,
    pub fair_frames: usize,
    pub fair_gestures: usize,
    /// Legacy metric from the original replay example (3-contact frames after the first
    /// Volume prediction of a sequence). Comparable only between runs of the same curve family.
    pub legacy_sum: f64,
    pub legacy_frames: usize,
    /// Swipes.exe only: times the recorder window left / returned to the current desktop.
    pub desktop_changes: Vec<(u64, bool)>,
}
/// A Windows desktop change counts as caused by a predicted workspace swipe if it happens
/// within this long after the prediction (Windows commits on release, then animates).
pub const DESKTOP_MATCH_US: u64 = 2_000_000;
impl Score {
    /// Workspace predictions vs observed desktop changes:
    /// (predictions followed by a change, predictions with no change, changes with no prediction).
    pub fn workspace_match(&self) -> (usize, Vec<u64>, Vec<u64>) {
        let preds: Vec<u64> = self
            .other_actions
            .iter()
            .filter(|(_, a)| a.starts_with("Workspace"))
            .map(|(t, _)| *t)
            .collect();
        let mut used = vec![false; self.desktop_changes.len()];
        let mut hit = 0;
        let mut unconfirmed = Vec::new();
        for &p in &preds {
            match self
                .desktop_changes
                .iter()
                .enumerate()
                .find(|(i, (t, _))| !used[*i] && *t >= p && *t - p <= DESKTOP_MATCH_US)
            {
                Some((i, _)) => {
                    used[i] = true;
                    hit += 1;
                }
                None => unconfirmed.push(p),
            }
        }
        let unpredicted = self
            .desktop_changes
            .iter()
            .zip(&used)
            .filter(|(_, &u)| !u)
            .map(|((t, _), _)| *t)
            .collect();
        (hit, unconfirmed, unpredicted)
    }
    /// Greedy one-to-one matching within [`MATCH_US`]: (matched, missed, extra).
    pub fn middle_match(&self) -> (usize, Vec<u64>, Vec<u64>) {
        let mut used = vec![false; self.predicted_middle.len()];
        let mut missed = Vec::new();
        let mut matched = 0;
        for &m in &self.windows_middle {
            let best = self
                .predicted_middle
                .iter()
                .enumerate()
                .filter(|(i, &p)| !used[*i] && p.abs_diff(m) <= MATCH_US)
                .min_by_key(|(_, &p)| p.abs_diff(m))
                .map(|(i, _)| i);
            match best {
                Some(i) => {
                    used[i] = true;
                    matched += 1;
                }
                None => missed.push(m),
            }
        }
        let extra = self
            .predicted_middle
            .iter()
            .zip(&used)
            .filter(|(_, &u)| !u)
            .map(|(&p, _)| p)
            .collect();
        (matched, missed, extra)
    }
    pub fn fair_mae_pp(&self) -> Option<f64> {
        (self.fair_frames > 0).then(|| 100. * self.fair_sum / self.fair_frames as f64)
    }
    pub fn legacy_mae_pp(&self) -> Option<f64> {
        (self.legacy_frames > 0).then(|| 100. * self.legacy_sum / self.legacy_frames as f64)
    }
}

/// Replay a capture through a fresh predictor. `log` receives one line per event of interest.
///
/// The predictor is given the Windows level observed at the first contact of each touch
/// sequence; observed volume after a gesture starts is never fed back into it.
pub fn replay(text: &str, curve: VolumeCurve, log: impl FnMut(String)) -> Result<Score, String> {
    replay_with(text, curve, Some(SwipeRule::WINDOWS), log)
}

/// [`replay`] with an explicit swipe rule (`None` = the original 6 mm mid-gesture rule).
/// Rows from the first `S,99` (recorder finished) onward are ignored: Swipes.exe builds before
/// 2026-12-15 kept logging touchpad input while its closing message was shown.
pub fn replay_with(
    text: &str,
    curve: VolumeCurve,
    swipe: Option<SwipeRule>,
    mut log: impl FnMut(String),
) -> Result<Score, String> {
    let mut s = Score::default();
    let mut model = Predictor::with_swipe(curve, swipe);
    let mut volume = 0.5;
    let mut latched = volume;
    let mut last = 0usize;
    let mut desk = None::<bool>;
    // Per touch sequence: current prediction, whether scoring started, peak, fair sums.
    let mut pred = None::<f64>;
    let mut target = None::<f64>;
    let (mut started, mut seq_peak, mut seq_sum, mut seq_frames) = (false, 0usize, 0., 0usize);
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match parse_line(line).map_err(|e| format!("line {}: {e}", i + 1))? {
            Row::Volume(t, v) => {
                volume = v;
                s.volume_rows += 1;
                log(format!("{t} windows volume {v:.4}"));
            }
            Row::Middle(t) => {
                s.windows_middle.push(t);
                log(format!("{t} windows middle"));
            }
            Row::Step(t, 99) => {
                log(format!("{t} step 99 (finished): rest of log ignored"));
                break;
            }
            Row::Step(t, n) => log(format!("{t} step {n}")),
            Row::OnDesktop(t, on) => {
                // The first D row is the initial state, not a change.
                if desk.is_some_and(|prev| prev != on) {
                    s.desktop_changes.push((t, on));
                }
                desk = Some(on);
                log(format!(
                    "{t} windows desktop {}",
                    if on { "returned" } else { "left" }
                ));
            }
            Row::Foreground(t, f) => log(format!("{t} foreground {f}")),
            Row::Hid(t, p) => {
                s.reports += 1;
                s.peak = s.peak.max(p.len());
                if last == 0 && !p.is_empty() {
                    latched = volume;
                    pred = Some(volume);
                    target = None;
                    (started, seq_peak, seq_sum, seq_frames) = (false, 0, 0., 0);
                }
                seq_peak = seq_peak.max(p.len());
                if let Some(action) = model.step(t, &p, latched, false) {
                    log(format!("{t} prediction {action:?}"));
                    match action {
                        Action::MiddleClick => s.predicted_middle.push(t),
                        Action::PlayPause => s.play_pause += 1,
                        Action::Volume(v) => {
                            pred = Some(v);
                            target = Some(v);
                        }
                        other => s.other_actions.push((t, format!("{other:?}"))),
                    }
                }
                if let Some(v) = target {
                    if p.len() == 3 {
                        s.legacy_sum += (volume - v).abs();
                        s.legacy_frames += 1;
                    }
                }
                started |= p.len() == 3;
                if started {
                    if let Some(v) = pred {
                        seq_sum += (volume - v).abs();
                        seq_frames += 1;
                    }
                }
                if p.is_empty() && last != 0 && seq_peak == 3 && started {
                    s.fair_sum += seq_sum;
                    s.fair_frames += seq_frames;
                    s.fair_gestures += 1;
                }
                last = p.len();
            }
        }
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_rows() {
        assert_eq!(parse_line("5,V,0.25").unwrap(), Row::Volume(5, 0.25));
        assert_eq!(parse_line("9,M,1").unwrap(), Row::Middle(9));
        match parse_line("7,H,100,2,0:1:4654:2730,1:0:10:10").unwrap() {
            Row::Hid(7, p) => {
                assert_eq!(p.len(), 1);
                assert!((p[0].1 - 149.606).abs() < 1e-9 && (p[0].2 - 88.646).abs() < 1e-9);
            }
            other => panic!("{other:?}"),
        }
        assert!(parse_line("7,H,100,3,0:1:1:1").is_err());
        assert!(parse_line("7,X,1").is_err());
        assert_eq!(parse_line("3,S,4").unwrap(), Row::Step(3, 4));
        assert_eq!(parse_line("3,D,0").unwrap(), Row::OnDesktop(3, false));
        assert_eq!(parse_line("3,F,1").unwrap(), Row::Foreground(3, true));
        assert!(parse_line("3,D,2").is_err());
    }
    /// Synthetic Swipes.exe log: a 4-finger 20 mm swipe followed by a desktop change, then a
    /// desktop change nobody predicted.
    #[test]
    fn scores_workspace_swipes_against_desktop_changes() {
        let mut text = String::from("0,S,0\n0,D,1\n0,F,1\n");
        let unit = |mm: f64| (mm / X_MM_PER_UNIT).round() as i32;
        for i in 0..12u64 {
            let x = unit(30. - 2. * i as f64);
            let contacts: Vec<String> = (0..4)
                .map(|j| format!("{j}:1:{}:{}", x + unit(15. * j as f64), 1000))
                .collect();
            text += &format!("{},H,0,4,{}\n", 100_000 + i * 7_000, contacts.join(","));
        }
        text += "190000,H,0,1,0:0:0:0\n600000,D,0\n600000,F,0\n5000000,D,1\n";
        // Anything after the finish marker is ignored.
        text += "6000000,S,99\n6100000,D,0\n6200000,H,0,1,0:1:100:100\n";
        let s = replay(&text, VolumeCurve::WINDOWS, |_| {}).unwrap();
        assert_eq!(s.desktop_changes, [(600_000, false), (5_000_000, true)]);
        assert_eq!(s.reports, 13);
        assert_eq!(s.other_actions, [(190_000, "WorkspaceLeft".to_string())]);
        let (hit, unconfirmed, unpredicted) = s.workspace_match();
        assert_eq!(
            (hit, unconfirmed.len(), unpredicted),
            (1, 0, vec![5_000_000])
        );
    }
}
