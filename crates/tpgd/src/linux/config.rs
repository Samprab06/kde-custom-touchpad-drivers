//! Load mappings before opening input devices. User files are read as the desktop user.
use super::session::{run_timeout, Session};
use anyhow::{bail, ensure, Context, Result};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;
use tpg_core::gesture::{Action, Mappings, Vertical};

const LIMIT: u64 = 4096;
const FEDORA: &str = include_str!("../../../../profiles/fedora.toml");

fn action(value: &str) -> Result<Option<Action>> {
    use Action::*;
    Ok(Some(match value {
        "off" => return Ok(None),
        "media.play_pause" => PlayPause,
        "media.previous" => Previous,
        "media.next" => Next,
        "mouse.middle" => MiddleClick,
        "desktop.overview" => Overview,
        "desktop.show_desktop" => ShowDesktop,
        "workspace.swipe_left" => WorkspaceLeft,
        "workspace.swipe_right" => WorkspaceRight,
        _ => bail!("unknown discrete action {value:?}"),
    }))
}

fn parse(text: &str) -> Result<Mappings> {
    let mut map = Mappings::default();
    let mut up = "volume.increase".to_owned();
    let mut down = "volume.decrease".to_owned();
    let root: toml::Table = toml::from_str(text)?;
    for (section, table) in root {
        ensure!(section == "gestures", "unknown section {section:?}");
        for (group, bindings) in table.as_table().context("expected [gestures] table")? {
            ensure!(
                matches!(group.as_str(), "three_finger" | "four_finger"),
                "unknown gesture group {group:?}"
            );
            for (key, value) in bindings
                .as_table()
                .with_context(|| format!("expected [gestures.{group}] table"))?
            {
                let name = format!("gestures.{group}.{key}");
                let value = value
                    .as_str()
                    .with_context(|| format!("{name} must be a string"))?;
                let dest = match (group.as_str(), key.as_str()) {
                    ("three_finger", "tap") => &mut map.tap3,
                    ("three_finger", "swipe_left") => &mut map.left3,
                    ("three_finger", "swipe_right") => &mut map.right3,
                    ("three_finger", "swipe_up") => {
                        up = value.to_owned();
                        continue;
                    }
                    ("three_finger", "swipe_down") => {
                        down = value.to_owned();
                        continue;
                    }
                    ("four_finger", "tap") => &mut map.tap4,
                    ("four_finger", "swipe_left") => &mut map.left4,
                    ("four_finger", "swipe_right") => &mut map.right4,
                    ("four_finger", "swipe_up") => &mut map.up4,
                    ("four_finger", "swipe_down") => &mut map.down4,
                    _ => bail!("unknown gesture {name}"),
                };
                *dest = action(value).with_context(|| name)?;
            }
        }
    }
    map.vertical3 = match (up.as_str(), down.as_str()) {
        ("volume.increase", "volume.decrease") => Vertical::Volume { inverted: false },
        ("volume.decrease", "volume.increase") => Vertical::Volume { inverted: true },
        (a, b) if a.starts_with("volume.") || b.starts_with("volume.") => bail!(
            "three_finger swipe_up and swipe_down must pair volume.increase with \
                 volume.decrease, or both use discrete actions or off"
        ),
        (a, b) => Vertical::Discrete {
            up: action(a).context("gestures.three_finger.swipe_up")?,
            down: action(b).context("gestures.three_finger.swipe_down")?,
        },
    };
    Ok(map)
}

pub fn read(path: &Path, optional: bool) -> Result<String> {
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOCTTY)
        .open(path)
    {
        Err(e) if optional && e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(FEDORA.to_owned())
        }
        other => other?,
    };
    ensure!(file.metadata()?.is_file(), "expected a regular file");
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= LIMIT, "profile exceeds {LIMIT} bytes");
    Ok(text)
}

/// Offline commands only use a named file or the bundled profile, never the live user's overrides.
pub fn offline(path: Option<&Path>) -> Result<Mappings> {
    match path {
        Some(p) => read(p, false)
            .and_then(|s| parse(&s))
            .with_context(|| p.display().to_string()),
        None => parse(FEDORA),
    }
}

pub fn for_session(session: Option<&Session>, path: Option<&Path>) -> Result<Mappings> {
    let Some(s) = session else {
        ensure!(
            path.is_none(),
            "explicit configuration requires a session user"
        );
        return offline(None);
    };
    let default = s.home.join(".config/tpgd/config.toml");
    let file = path.unwrap_or(&default);
    // Reuse the session helper's uid/gid drop and timeout before acquiring the grab.
    let exe = std::env::current_exe()?;
    let mut cmd = s.cmd(exe.to_str().context("invalid executable path")?);
    cmd.arg("read-profile");
    if path.is_none() {
        cmd.arg("--optional");
    }
    cmd.arg("--").arg(file);
    let (ok, text, err) = run_timeout(cmd, Duration::from_secs(3))?;
    ensure!(
        ok,
        "reading {} as {}: {}",
        file.display(),
        s.name,
        err.trim()
    );
    parse(&text).with_context(|| format!("profile {}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_matches_fedora_and_partial_overrides_inherit() {
        let mut expected = Mappings::default();
        assert_eq!(parse(FEDORA).unwrap(), expected);
        assert_eq!(parse("").unwrap(), expected);
        expected.tap3 = Some(Action::MiddleClick);
        expected.tap4 = None;
        assert_eq!(
            parse("[gestures.three_finger]\ntap='mouse.middle'\n[gestures.four_finger]\ntap='off'")
                .unwrap(),
            expected
        );
    }
    #[test]
    fn reject_invalid_profiles() {
        for bad in [
            "[",
            "extra=1",
            "[gestures.five_finger]",
            "gestures.three_finger.tap=false",
            "gestures.three_finger.tpa='off'",
            "gestures.four_finger.tap='volume.increase'",
            "gestures.three_finger.swipe_up='off'",
            "gestures.four_finger.tap='command:echo'",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn vertical_pair() {
        assert_eq!(
            parse(
                "[gestures.three_finger]\nswipe_up='volume.decrease'\nswipe_down='volume.increase'"
            )
            .unwrap()
            .vertical3,
            Vertical::Volume { inverted: true }
        );
        assert_eq!(
            parse("[gestures.three_finger]\nswipe_up='media.next'\nswipe_down='off'")
                .unwrap()
                .vertical3,
            Vertical::Discrete {
                up: Some(Action::Next),
                down: None
            }
        );
    }
}
