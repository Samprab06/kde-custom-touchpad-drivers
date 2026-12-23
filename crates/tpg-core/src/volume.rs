//! Pure helpers for the volume backend: baseline re-basing and tool output parsing.

/// Turns the router's calibrated levels into system volume targets.
///
/// The router latches the cached system level when a gesture's last finger lands. The daemon
/// refreshes that cache as soon as fingers start landing, and if the fresh reading differs from
/// what was latched (volume changed by keyboard just before), the whole gesture is shifted by the
/// difference, so the first update continues from the real level instead of jumping.
#[derive(Debug, Default)]
pub struct Rebase {
    gesture: Option<u64>,
    offset: f64,
    last: Option<f64>,
}

impl Rebase {
    /// Target for this update, or `None` if it would not change the level by at least 0.05 pp.
    pub fn target(
        &mut self,
        gesture: u64,
        base: f64,
        level: f64,
        fresh: Option<f64>,
    ) -> Option<f64> {
        if self.gesture != Some(gesture) {
            self.gesture = Some(gesture);
            self.offset = fresh.map_or(0., |f| f - base);
            self.last = None;
        }
        let t = (level + self.offset).clamp(0., 1.);
        if self.last.is_some_and(|l| (l - t).abs() < 0.0005) {
            return None;
        }
        self.last = Some(t);
        Some(t)
    }
}

/// `wpctl get-volume` → (level, muted). Example: `Volume: 0.45 [MUTED]`.
pub fn parse_wpctl(out: &str) -> Option<(f64, bool)> {
    let line = out
        .lines()
        .find(|l| l.trim_start().starts_with("Volume:"))?;
    let v: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some((v, line.contains("[MUTED]")))
}

/// `pactl get-sink-volume @DEFAULT_SINK@` → level from the first percentage.
pub fn parse_pactl_volume(out: &str) -> Option<f64> {
    let pct = out.split('%').next()?;
    let num: String = pct
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    num.parse::<f64>().ok().map(|p| p / 100.)
}

/// `pactl get-sink-mute @DEFAULT_SINK@` → muted.
pub fn parse_pactl_mute(out: &str) -> Option<bool> {
    let l = out.to_ascii_lowercase();
    if l.contains("mute: yes") {
        Some(true)
    } else if l.contains("mute: no") {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebase_shifts_a_gesture_by_the_fresh_reading() {
        let close = |a: Option<f64>, b: f64| a.is_some_and(|a| (a - b).abs() < 1e-9);
        let mut r = Rebase::default();
        // Latched 0.40, but the keyboard had set 0.50 just before: continue from 0.50.
        assert!(close(r.target(1, 0.40, 0.42, Some(0.50)), 0.52));
        assert!(
            close(r.target(1, 0.40, 0.45, Some(0.10)), 0.55),
            "offset fixed per gesture"
        );
        assert_eq!(r.target(1, 0.40, 0.4502, None), None, "below 0.05 pp");
        assert!(close(r.target(2, 0.60, 0.61, None), 0.61));
        assert!(close(r.target(3, 0.90, 0.99, Some(0.95)), 1.0), "clamped");
    }

    #[test]
    fn parses_tools() {
        assert_eq!(parse_wpctl("Volume: 0.45\n"), Some((0.45, false)));
        assert_eq!(parse_wpctl("Volume: 0.30 [MUTED]\n"), Some((0.30, true)));
        assert_eq!(parse_wpctl("garbage"), None);
        assert_eq!(
            parse_pactl_volume(
                "Volume: front-left: 29491 /  45% / -20.81 dB,   front-right: 29491 /  45% / -20.81 dB\n"
            ),
            Some(0.45)
        );
        assert_eq!(parse_pactl_mute("Mute: yes\n"), Some(true));
        assert_eq!(parse_pactl_mute("Mute: no\n"), Some(false));
    }
}
