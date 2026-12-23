//! `tpgd`: touchpad gesture daemon (GNOME on Wayland, calibrated against Windows on the
//! Dell XPS 15 9530).
//!
//! `tpgd run` grabs the internal touchpad, shows ordinary 1–2 finger input to GNOME through a
//! virtual touchpad, and turns 3/4-finger gestures into actions. `tpgd preflight`, `tpgd run
//! --dry-run` and `tpgd replay` are the safe ways to look first. See the live kit's GUIDE.

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    linux::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("tpgd only runs on Linux (it reads /dev/input via evdev).");
    std::process::exit(1);
}
