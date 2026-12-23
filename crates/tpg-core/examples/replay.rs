//! Replay a Windows GestureLab capture through the passive predictor.
//!
//! usage: replay <capture.csv> [tuned | <linear gain per mm>] [--quiet] [--legacy-swipe]
//!   tuned (default)  the calibrated VolumeCurve::WINDOWS
//!   0.01             the original fixed-gain response, for before/after comparison
//!   --legacy-swipe   the original 6 mm mid-gesture swipe rule instead of SwipeRule::WINDOWS
use std::{env, fs};
use tpg_core::{
    capture::replay_with,
    gesture::{SwipeRule, VolumeCurve, LATE_FINGER_US, TAP_MAX_US},
};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let quiet = args.iter().any(|a| a == "--quiet");
    let swipe = (!args.iter().any(|a| a == "--legacy-swipe")).then_some(SwipeRule::WINDOWS);
    let mut pos = args.iter().filter(|a| !a.starts_with("--"));
    let path = pos.next().ok_or("supply CSV path")?;
    let curve = match pos.next().map(String::as_str) {
        None | Some("tuned") => VolumeCurve::WINDOWS,
        Some(g) => VolumeCurve::linear(g.parse()?),
    };
    let data = fs::read_to_string(path)?;
    let s = replay_with(&data, curve, swipe, |line| {
        if !quiet {
            println!("{line}")
        }
    })?;
    let (matched, missed, extra) = s.middle_match();
    println!(
        "curve {curve:?}; tap <= {} ms, late finger <= {} ms",
        TAP_MAX_US / 1000,
        LATE_FINGER_US / 1000
    );
    match swipe {
        Some(r) => println!("swipe rule {r:?}"),
        None => println!("swipe rule: legacy (3 and 4 fingers fire mid-gesture at 6 mm)"),
    }
    let mut kinds = std::collections::BTreeMap::new();
    for (_, a) in &s.other_actions {
        *kinds.entry(a.as_str()).or_insert(0) += 1;
    }
    if !kinds.is_empty() {
        println!("discrete predictions by kind: {kinds:?}");
    }
    println!(
        "HID reports {}, peak {}, volume updates after baseline {}",
        s.reports,
        s.peak,
        s.volume_rows.saturating_sub(1)
    );
    println!(
        "middle clicks: Windows {}, predicted {}, matched within 50 ms {}, missed {}, extra {}; PlayPause predictions {}",
        s.windows_middle.len(),
        s.predicted_middle.len(),
        matched,
        missed.len(),
        extra.len(),
        s.play_pause
    );
    for m in &missed {
        println!("  missed Windows middle click at {:.3} s", *m as f64 / 1e6);
    }
    for e in &extra {
        println!("  extra predicted middle click at {:.3} s", *e as f64 / 1e6);
    }
    if !s.other_actions.is_empty() {
        println!("other discrete predictions: {}", s.other_actions.len());
    }
    if !s.desktop_changes.is_empty() {
        let (hit, unconfirmed, unpredicted) = s.workspace_match();
        println!(
            "Windows desktop changes {}; workspace predictions followed by a change within 2 s {hit}, without a change {}, changes without a prediction {}",
            s.desktop_changes.len(),
            unconfirmed.len(),
            unpredicted.len()
        );
        for t in &unconfirmed {
            println!(
                "  workspace prediction without desktop change at {:.3} s",
                *t as f64 / 1e6
            );
        }
        for t in &unpredicted {
            println!(
                "  desktop change without prediction at {:.3} s",
                *t as f64 / 1e6
            );
        }
    }
    if let Some(mae) = s.fair_mae_pp() {
        println!(
            "Volume MAE (fair: all frames of {} three-finger gestures, start level only) {mae:.2} pp over {} frames",
            s.fair_gestures, s.fair_frames
        );
    }
    if let Some(mae) = s.legacy_mae_pp() {
        println!(
            "Volume MAE (legacy replay metric, 3-contact frames after first prediction) {mae:.2} pp over {} frames, includes timing lag",
            s.legacy_frames
        );
    }
    if s.peak < 3 {
        return Err("No usable multi-finger trace".into());
    }
    Ok(())
}
