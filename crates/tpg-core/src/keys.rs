//! GNOME accelerator strings → Linux key codes, for injecting the user's *actual* shortcuts.
//!
//! GNOME stores shortcuts as GTK accelerators in gsettings, e.g. `['<Super>Page_Up',
//! '<Super><Alt>Left']`. The daemon reads them (as the session user) and presses the first one it
//! can express. Key codes are US-layout positions: GNOME resolves them through the active XKB
//! layout, so non-letter keys (Page_Up, arrows, Super) are layout independent but letters may not
//! be; [`pick`] therefore prefers bindings without letters.

pub const KEY_ESC: u16 = 1;
pub const KEY_TAB: u16 = 15;
pub const KEY_ENTER: u16 = 28;
pub const KEY_LEFTCTRL: u16 = 29;
pub const KEY_LEFTSHIFT: u16 = 42;
pub const KEY_LEFTALT: u16 = 56;
pub const KEY_SPACE: u16 = 57;
pub const KEY_HOME: u16 = 102;
pub const KEY_UP: u16 = 103;
pub const KEY_PAGEUP: u16 = 104;
pub const KEY_LEFT: u16 = 105;
pub const KEY_RIGHT: u16 = 106;
pub const KEY_END: u16 = 107;
pub const KEY_DOWN: u16 = 108;
pub const KEY_PAGEDOWN: u16 = 109;
pub const KEY_MUTE: u16 = 113;
pub const KEY_VOLUMEDOWN: u16 = 114;
pub const KEY_VOLUMEUP: u16 = 115;
pub const KEY_LEFTMETA: u16 = 125;
pub const KEY_RIGHTMETA: u16 = 126;
pub const KEY_RIGHTCTRL: u16 = 97;
pub const KEY_RIGHTALT: u16 = 100;
pub const KEY_NEXTSONG: u16 = 163;
pub const KEY_PLAYPAUSE: u16 = 164;
pub const KEY_PREVIOUSSONG: u16 = 165;

const LETTERS: [(char, u16); 26] = [
    ('q', 16),
    ('w', 17),
    ('e', 18),
    ('r', 19),
    ('t', 20),
    ('y', 21),
    ('u', 22),
    ('i', 23),
    ('o', 24),
    ('p', 25),
    ('a', 30),
    ('s', 31),
    ('d', 32),
    ('f', 33),
    ('g', 34),
    ('h', 35),
    ('j', 36),
    ('k', 37),
    ('l', 38),
    ('z', 44),
    ('x', 45),
    ('c', 46),
    ('v', 47),
    ('b', 48),
    ('n', 49),
    ('m', 50),
];

/// Every key the virtual keyboard must declare.
pub fn keyboard_keys() -> Vec<u16> {
    let mut v = vec![
        KEY_ESC,
        KEY_TAB,
        KEY_ENTER,
        KEY_LEFTCTRL,
        KEY_LEFTSHIFT,
        KEY_LEFTALT,
        KEY_SPACE,
        KEY_HOME,
        KEY_UP,
        KEY_PAGEUP,
        KEY_LEFT,
        KEY_RIGHT,
        KEY_END,
        KEY_DOWN,
        KEY_PAGEDOWN,
        KEY_MUTE,
        KEY_VOLUMEDOWN,
        KEY_VOLUMEUP,
        KEY_LEFTMETA,
        KEY_RIGHTMETA,
        KEY_RIGHTCTRL,
        KEY_RIGHTALT,
        KEY_NEXTSONG,
        KEY_PLAYPAUSE,
        KEY_PREVIOUSSONG,
    ];
    v.extend(LETTERS.iter().map(|&(_, k)| k));
    v.extend(2..=11); // 1..9, 0
    v.extend(59..=68); // F1..F10
    v.extend([87, 88]); // F11, F12
    v.sort_unstable();
    v.dedup();
    v
}

/// A key press with modifiers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord {
    pub mods: Vec<u16>,
    pub key: u16,
    /// Source text, for logs.
    pub text: String,
    pub uses_letter: bool,
}

fn key_code(name: &str) -> Option<(u16, bool)> {
    let lower = name.to_ascii_lowercase();
    let code = match lower.as_str() {
        "page_up" | "prior" | "kp_page_up" => KEY_PAGEUP,
        "page_down" | "next" | "kp_page_down" => KEY_PAGEDOWN,
        "left" => KEY_LEFT,
        "right" => KEY_RIGHT,
        "up" => KEY_UP,
        "down" => KEY_DOWN,
        "home" => KEY_HOME,
        "end" => KEY_END,
        "escape" => KEY_ESC,
        "tab" => KEY_TAB,
        "return" => KEY_ENTER,
        "space" => KEY_SPACE,
        "super_l" => KEY_LEFTMETA,
        "super_r" => KEY_RIGHTMETA,
        "control_l" => KEY_LEFTCTRL,
        "control_r" => KEY_RIGHTCTRL,
        "alt_l" => KEY_LEFTALT,
        "alt_r" => KEY_RIGHTALT,
        _ => {
            let mut chars = lower.chars();
            if let (Some(c), None) = (chars.next(), chars.next()) {
                if let Some(&(_, k)) = LETTERS.iter().find(|(l, _)| *l == c) {
                    return Some((k, true));
                }
                if let Some(d) = c.to_digit(10) {
                    return Some((if d == 0 { 11 } else { 1 + d as u16 }, false));
                }
                return None;
            }
            if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
                return match n {
                    1..=10 => Some((58 + n, false)),
                    11 => Some((87, false)),
                    12 => Some((88, false)),
                    _ => None,
                };
            }
            return None;
        }
    };
    Some((code, false))
}

/// Parse one GTK accelerator (`<Super><Alt>Left`, `Super_L`). `None` if unsupported.
pub fn parse_accel(text: &str) -> Option<Chord> {
    let mut rest = text.trim();
    let mut mods = Vec::new();
    while let Some(r) = rest.strip_prefix('<') {
        let end = r.find('>')?;
        let m = match r[..end].to_ascii_lowercase().as_str() {
            "super" => KEY_LEFTMETA,
            "control" | "ctrl" | "primary" | "ctl" => KEY_LEFTCTRL,
            "alt" | "mod1" => KEY_LEFTALT,
            "shift" => KEY_LEFTSHIFT,
            _ => return None,
        };
        if !mods.contains(&m) {
            mods.push(m);
        }
        rest = &r[end + 1..];
    }
    if rest.is_empty() {
        return None;
    }
    let (key, uses_letter) = key_code(rest)?;
    Some(Chord {
        mods,
        key,
        text: text.trim().to_string(),
        uses_letter,
    })
}

/// Parse `gsettings get` output for a string or string-array key:
/// `['<Super>Page_Up', '<Super><Alt>Left']`, `@as []`, `'Super_L'`.
pub fn parse_strv(output: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    let mut chars = output.chars();
    while let Some(c) = chars.next() {
        match (&mut cur, c) {
            (None, '\'') => cur = Some(String::new()),
            (Some(s), '\\') => {
                if let Some(n) = chars.next() {
                    s.push(n);
                }
            }
            (Some(_), '\'') => out.push(cur.take().unwrap_or_default()),
            (Some(s), c) => s.push(c),
            (None, _) => {}
        }
    }
    out.retain(|s| !s.is_empty());
    out
}

/// The first usable chord among `bindings`, preferring layout-independent ones (no letters).
pub fn pick(bindings: &[String]) -> Option<Chord> {
    let parsed: Vec<Chord> = bindings.iter().filter_map(|b| parse_accel(b)).collect();
    parsed
        .iter()
        .find(|c| !c.uses_letter)
        .or_else(|| parsed.first())
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gnome_defaults() {
        let c = parse_accel("<Super>Page_Up").unwrap();
        assert_eq!(
            (c.mods.as_slice(), c.key),
            (&[KEY_LEFTMETA][..], KEY_PAGEUP)
        );
        let c = parse_accel("<Control><Alt>Right").unwrap();
        assert_eq!(c.mods, [KEY_LEFTCTRL, KEY_LEFTALT]);
        assert_eq!(c.key, KEY_RIGHT);
        let c = parse_accel("<Primary><Super>d").unwrap();
        assert!(c.uses_letter);
        assert_eq!(c.key, 32);
        let c = parse_accel("Super_L").unwrap();
        assert!(c.mods.is_empty());
        assert_eq!(c.key, KEY_LEFTMETA);
        assert_eq!(parse_accel("<Super>F10").unwrap().key, 68);
        assert_eq!(parse_accel("<Super>1").unwrap().key, 2);
        assert!(parse_accel("<Hyper>x").is_none());
        assert!(parse_accel("XF86AudioPlay").is_none());
        assert!(parse_accel("<Super>").is_none());
    }

    #[test]
    fn parses_gsettings_output() {
        assert_eq!(
            parse_strv("['<Super>Page_Up', '<Super><Alt>Left', '<Control><Alt>Left']\n"),
            ["<Super>Page_Up", "<Super><Alt>Left", "<Control><Alt>Left"]
        );
        assert!(parse_strv("@as []\n").is_empty());
        assert_eq!(parse_strv("'Super_L'\n"), ["Super_L"]);
    }

    #[test]
    fn pick_prefers_layout_independent_keys() {
        let b = vec!["<Super>s".to_string(), "<Super>Page_Down".to_string()];
        assert_eq!(pick(&b).unwrap().key, KEY_PAGEDOWN);
        let b = vec!["<Super>s".to_string()];
        assert_eq!(pick(&b).unwrap().key, 31);
        assert!(pick(&[]).is_none());
    }

    #[test]
    fn keyboard_declares_every_parsable_key() {
        let keys = keyboard_keys();
        for a in [
            "<Super>Page_Up",
            "<Control><Alt>Left",
            "<Super>s",
            "Super_L",
            "<Super>F12",
        ] {
            let c = parse_accel(a).unwrap();
            assert!(keys.contains(&c.key), "{a}");
            assert!(c.mods.iter().all(|m| keys.contains(m)));
        }
    }
}
