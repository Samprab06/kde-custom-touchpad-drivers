//! `tpgd preflight`: read-only checks before a live run. The only state it touches is a
//! momentary grab/ungrab of the touchpad (unless --no-grab-test) to prove nothing else holds it,
//! and opening/closing /dev/uinput without creating a device.

use std::path::PathBuf;
use std::time::Duration;

use super::session::{have, Session};
use super::{desktop, dev, volume};

#[derive(Default)]
struct Report {
    fails: u32,
    warns: u32,
}

impl Report {
    fn ok(&mut self, m: impl AsRef<str>) {
        println!("  [ ok ] {}", m.as_ref());
    }
    fn info(&mut self, m: impl AsRef<str>) {
        println!("  [info] {}", m.as_ref());
    }
    fn warn(&mut self, m: impl AsRef<str>) {
        self.warns += 1;
        println!("  [WARN] {}", m.as_ref());
    }
    fn fail(&mut self, m: impl AsRef<str>) {
        self.fails += 1;
        println!("  [FAIL] {}", m.as_ref());
    }
}

pub struct PreflightArgs {
    pub device: Option<PathBuf>,
    pub user: Option<String>,
    pub session_type: Option<String>,
    pub desktop: Option<String>,
    pub allow_external: bool,
    pub grab_test: bool,
    /// false: skip every check that opens /dev/input or /dev/uinput.
    pub devices: bool,
}

fn read_first_line(p: &str, key: &str) -> Option<String> {
    let t = std::fs::read_to_string(p).ok()?;
    t.lines()
        .find_map(|l| l.strip_prefix(key))
        .map(|v| v.trim_matches('"').to_string())
}

fn other_gesture_tools() -> Vec<String> {
    let mut found = Vec::new();
    let me = std::process::id();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return found;
    };
    for e in dir.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if pid == me {
            continue;
        }
        let Ok(comm) = std::fs::read_to_string(e.path().join("comm")) else {
            continue;
        };
        let comm = comm.trim();
        let cmdline = std::fs::read_to_string(e.path().join("cmdline"))
            .unwrap_or_default()
            .replace('\0', " ");
        let hit = [
            "libinput-gestu",
            "fusuma",
            "touchegg",
            "gebaar",
            "precision_daemon",
        ]
        .iter()
        .any(|n| comm.starts_with(n) || cmdline.contains(n))
            || (comm == "tpgd" && cmdline.contains(" worker"));
        if hit {
            found.push(format!("{pid} {comm}"));
        }
    }
    found
}

pub fn preflight(a: &PreflightArgs) -> i32 {
    let mut r = Report::default();
    println!("tpgd {} preflight", env!("CARGO_PKG_VERSION"));

    println!("System");
    let os = read_first_line("/etc/os-release", "PRETTY_NAME=").unwrap_or_else(|| "?".into());
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    r.info(format!("{os}, kernel {}", kernel.trim()));
    let dmi = std::fs::read_to_string("/sys/class/dmi/id/product_name").unwrap_or_default();
    if !dmi.trim().is_empty() {
        r.info(format!("machine: {}", dmi.trim()));
    }
    let root = nix::unistd::Uid::effective().is_root();
    if root {
        r.ok("running as root (needed for the touchpad and /dev/uinput only)");
    } else {
        r.fail("not root: run `sudo tpgd preflight --user $USER` (start.sh does this)");
    }

    println!("Desktop session");
    let session = match Session::resolve(a.user.as_deref()) {
        Ok(s) => {
            r.ok(format!(
                "user {} (uid {}), runtime dir {}",
                s.name,
                s.uid,
                s.runtime.display()
            ));
            if s.bus_socket_ok() {
                r.ok("session D-Bus socket present");
            } else {
                r.warn("no session D-Bus socket: overview/OSD queries will fail");
            }
            Some(s)
        }
        Err(e) => {
            r.fail(format!("{e:#}"));
            None
        }
    };
    match a.session_type.as_deref() {
        Some("wayland") => r.ok("Wayland session"),
        Some(t) => r.warn(format!("session type {t:?}: expected Wayland")),
        None => r.info("session type not given (start.sh passes it)"),
    }
    let gnome = a.desktop.as_deref().is_some_and(desktop::is_gnome);
    if !gnome {
        r.info("Generic desktop: media, middle click and volume only. Workspace and overview swipes are consumed.");
    }
    if let Some(s) = session.as_ref().filter(|_| gnome) {
        if let Ok((true, out, _)) = s.run("gnome-shell", &["--version"], Duration::from_secs(3)) {
            r.info(out.trim());
        } else {
            r.warn("could not run `gnome-shell --version`");
        }
    }

    let pad_ok = if a.devices {
        device_checks(a, &mut r)
    } else {
        println!("Touchpad / virtual input");
        r.info("skipped (--no-devices): nothing under /dev/input or /dev/uinput was opened");
        false
    };
    let others = other_gesture_tools();
    if others.is_empty() {
        r.ok("no other gesture tools running");
    } else {
        r.warn(format!(
            "other gesture tools running: {}",
            others.join(", ")
        ));
    }

    println!("Actions (as the session user)");
    if let Some(s) = &session {
        match volume::detect_tool() {
            Some(t) => match volume::read(s, t) {
                Some((v, m)) => r.ok(format!(
                    "volume via {t:?}: default sink at {:.0}%{}",
                    v * 100.,
                    if m { " (muted)" } else { "" }
                )),
                None => r.warn(format!("{t:?} could not read the default sink")),
            },
            None => r.warn("neither wpctl nor pactl found: volume gestures will be off"),
        }
        if gnome {
            if have("gdbus") {
                r.ok("gdbus present (overview state)");
            } else {
                r.warn("gdbus missing: overview toggling cannot check state");
            }
            if have("gsettings") {
                let b = desktop::read_bindings(s);
                r.ok(format!("shortcuts: {}", b.describe()));
                for n in b.notes {
                    r.warn(n);
                }
                let tp = "org.gnome.desktop.peripherals.touchpad";
                let mut parts = Vec::new();
                for k in [
                    "send-events",
                    "tap-to-click",
                    "natural-scroll",
                    "click-method",
                    "disable-while-typing",
                    "speed",
                ] {
                    if let Ok((true, out, _)) =
                        s.run("gsettings", &["get", tp, k], Duration::from_secs(2))
                    {
                        parts.push(format!("{k}={}", out.trim()));
                    }
                }
                if !parts.is_empty() {
                    r.info(format!(
                        "GNOME touchpad settings (apply to the virtual pad too): {}",
                        parts.join(", ")
                    ));
                }
            } else {
                r.warn("gsettings missing: default GNOME shortcuts will be used");
            }
        }
    }

    println!();
    if r.fails == 0 {
        println!(
            "PREFLIGHT PASSED ({} warning{}){}",
            r.warns,
            if r.warns == 1 { "" } else { "s" },
            if pad_ok {
                ""
            } else if a.devices {
                " (no touchpad?)"
            } else {
                " (device checks skipped)"
            }
        );
        0
    } else {
        println!("PREFLIGHT FAILED: {} problem(s) above", r.fails);
        1
    }
}

/// Checks that open input devices: the touchpad (read-only, plus an optional momentary
/// grab/ungrab), leftover virtual devices and /dev/uinput (opened and closed, nothing created).
fn device_checks(a: &PreflightArgs, r: &mut Report) -> bool {
    println!("Touchpad");
    let mut pad_ok = false;
    for (p, d) in dev::sorted_devices() {
        let caps = dev::caps_of(&d);
        if caps.has_mt_position && tpg_core::classify(&caps) != tpg_core::DeviceKind::Touchpad {
            r.info(format!(
                "excluded {} \"{}\" ({:?})",
                p.display(),
                caps.name,
                tpg_core::classify(&caps)
            ));
        }
    }
    match dev::select(a.device.as_deref(), a.allow_external) {
        Ok((path, mut pad)) => match dev::pad_info(&path, &pad) {
            Ok(info) => {
                pad_ok = true;
                r.ok(format!(
                    "{} \"{}\" bus {} id {:04x}:{:04x}",
                    path.display(),
                    info.name,
                    dev::bus_name(info.bus),
                    info.vendor,
                    info.product
                ));
                let g = &info.geometry;
                if g.resolution_estimated() {
                    r.warn("the pad reports no resolution: mm thresholds are estimates");
                } else {
                    r.ok(format!(
                        "{:.1} x {:.1} mm (XPS 15 9530 is about 150 x 89 mm)",
                        g.width_mm(),
                        g.height_mm()
                    ));
                }
                if info.slots >= 4 {
                    r.ok(format!("{} touch slots", info.slots));
                } else {
                    r.fail(format!(
                        "{} touch slots: 4-finger gestures impossible",
                        info.slots
                    ));
                }
                r.info(format!(
                    "palm flag {}, pressure {}, touch size {}",
                    if info.caps.mt_tool_type { "yes" } else { "no" },
                    if info.caps.mt_pressure { "yes" } else { "no" },
                    if info.caps.mt_touch_major {
                        "yes"
                    } else {
                        "no"
                    }
                ));
                if a.grab_test {
                    match pad.grab() {
                        Ok(()) => {
                            let _ = pad.ungrab();
                            r.ok("exclusive grab possible (grabbed and released at once)");
                        }
                        Err(e) => r.fail(format!(
                            "cannot grab the touchpad ({e}): another program holds it"
                        )),
                    }
                }
            }
            Err(e) => r.fail(format!("{e:#}")),
        },
        Err(e) => r.fail(format!("{e:#}")),
    }
    let left = dev::existing_virtual_devices();
    if left.is_empty() {
        r.ok("no tpgd virtual devices present (no other instance running)");
    } else {
        r.warn(format!(
            "tpgd virtual devices already exist: {}",
            left.join("; ")
        ));
    }
    println!("Virtual input");
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/uinput")
    {
        Ok(_) => r.ok("/dev/uinput can be opened (closed again, nothing created)"),
        Err(e) => r.fail(format!("/dev/uinput: {e}")),
    }

    pad_ok
}
