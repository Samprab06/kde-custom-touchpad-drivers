use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use evdev::Device;
use tpg_core::{classify, DeviceKind, Frame, RawEvent, Tracker};

/// Log lines go to stderr; write errors (closed pipe) are ignored so logging can never take the
/// daemon down.
pub fn log_line(level: &str, msg: std::fmt::Arguments) {
    use std::io::Write;
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let t = START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64();
    let _ = writeln!(std::io::stderr().lock(), "[{t:9.3}] {level}{msg}");
}
#[macro_export]
macro_rules! log_info { ($($a:tt)*) => { $crate::linux::log_line("", format_args!($($a)*)) } }
#[macro_export]
macro_rules! log_warn { ($($a:tt)*) => { $crate::linux::log_line("WARN ", format_args!($($a)*)) } }
#[macro_export]
macro_rules! log_error { ($($a:tt)*) => { $crate::linux::log_line("ERROR ", format_args!($($a)*)) } }

mod config;
mod daemon;
mod desktop;
mod dev;
mod preflight;
mod session;
mod supervise;
mod volume;

/// Longest allowed trial. The supervisor, the worker and the launcher's `timeout` wrapper all
/// enforce it independently.
pub const MAX_TRIAL_SECS: u64 = 3600;

#[derive(Parser)]
#[command(
    name = "tpgd",
    version,
    about = "Multitouch gestures for Linux desktops"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum WorkspaceArg {
    /// Show the 4-finger swipe to GNOME as a 3-finger swipe (animation follows the fingers).
    Native,
    /// Press the workspace shortcut when the calibrated rule commits at lift.
    Shortcut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum VolumeMode {
    /// Exact, continuous level through PipeWire (wpctl, or pactl).
    Pipewire,
    /// Volume keys (desktop-controlled steps).
    Keys,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Gesture {
    Volume,
    Media,
    Playpause,
    Middleclick,
    Workspace,
    Overview,
}

#[derive(Args, Clone, Debug)]
pub struct RunArgs {
    /// Override ~/.config/tpgd/config.toml. Missing default uses the Fedora profile.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// XDG_CURRENT_DESKTOP value. Unknown desktops use generic input actions.
    #[arg(long, default_value = "generic")]
    pub desktop: String,
    /// Touchpad event device. Auto-detected (internal touchpad only) if omitted.
    #[arg(long)]
    pub device: Option<PathBuf>,
    /// Desktop session user for actions (default: $SUDO_USER).
    #[arg(long)]
    pub user: Option<String>,
    /// Stop a foreground trial after this many seconds (1 to 3600).
    #[arg(
        long,
        default_value_t = 600,
        value_parser = clap::value_parser!(u64).range(1..=MAX_TRIAL_SECS)
    )]
    pub trial_secs: u64,
    /// Run until the login service closes the session, with no trial timer.
    #[arg(long, hide = true, conflicts_with = "trial_secs")]
    pub session_service: bool,
    /// Read the touchpad without grabbing it; log decisions; inject nothing.
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long, value_enum, default_value_t = WorkspaceArg::Native)]
    pub workspace: WorkspaceArg,
    #[arg(long, value_enum, default_value_t = VolumeMode::Pipewire)]
    pub volume: VolumeMode,
    /// Do not try GNOME's on-screen volume bar.
    #[arg(long)]
    pub no_osd: bool,
    /// Fingers left goes to the workspace on the left (default: content follows the fingers).
    #[arg(long)]
    pub invert_workspace: bool,
    /// Gestures to switch off, comma separated.
    #[arg(long, value_enum, value_delimiter = ',')]
    pub disable: Vec<Gesture>,
    /// Settle window in ms for 2 fingers (default 100).
    #[arg(long)]
    pub settle_ms: Option<u64>,
    /// Settle slop in mm (default 1.5).
    #[arg(long)]
    pub slop_mm: Option<f64>,
    /// Disable the 5-finger emergency stop.
    #[arg(long)]
    pub no_escape: bool,
    /// Allow USB/Bluetooth touchpads.
    #[arg(long)]
    pub allow_external: bool,
    /// Log router decisions.
    #[arg(long)]
    pub verbose: bool,
    /// Run the worker in this process (no root supervisor).
    #[arg(long, hide = true)]
    pub no_supervisor: bool,
}

impl RunArgs {
    pub fn trial_seconds(&self) -> Option<u64> {
        (!self.session_service).then_some(self.trial_secs)
    }

    /// Arguments for the worker process, with the remaining trial time.
    pub fn to_args(&self, trial: Option<u64>) -> Vec<String> {
        let mut v = vec!["--desktop".into(), self.desktop.clone()];
        if let Some(file) = &self.config {
            v.extend(["--config".into(), file.display().to_string()]);
        }
        if let Some(d) = &self.device {
            v.extend(["--device".into(), d.display().to_string()]);
        }
        if let Some(u) = &self.user {
            v.extend(["--user".into(), u.clone()]);
        }
        if self.session_service {
            v.push("--session-service".into());
        } else {
            v.extend([
                "--trial-secs".into(),
                trial.unwrap_or(self.trial_secs).to_string(),
            ]);
        }
        if self.dry_run {
            v.push("--dry-run".into());
        }
        v.extend([
            "--workspace".into(),
            self.workspace
                .to_possible_value()
                .map(|p| p.get_name().to_string())
                .unwrap_or_default(),
        ]);
        v.extend([
            "--volume".into(),
            self.volume
                .to_possible_value()
                .map(|p| p.get_name().to_string())
                .unwrap_or_default(),
        ]);
        for (flag, on) in [
            ("--no-osd", self.no_osd),
            ("--invert-workspace", self.invert_workspace),
            ("--no-escape", self.no_escape),
            ("--allow-external", self.allow_external),
            ("--verbose", self.verbose),
        ] {
            if on {
                v.push(flag.into());
            }
        }
        if !self.disable.is_empty() {
            let names: Vec<String> = self
                .disable
                .iter()
                .filter_map(|g| g.to_possible_value().map(|p| p.get_name().to_string()))
                .collect();
            v.extend(["--disable".into(), names.join(",")]);
        }
        if let Some(s) = self.settle_ms {
            v.extend(["--settle-ms".into(), s.to_string()]);
        }
        if let Some(s) = self.slop_mm {
            v.extend(["--slop-mm".into(), s.to_string()]);
        }
        v
    }
}

#[derive(Subcommand)]
enum Command {
    /// List input devices and show which one is the touchpad.
    List,
    /// Print decoded touchpad frames (read-only: the device is not grabbed).
    Dump {
        #[arg(long)]
        device: Option<PathBuf>,
    },
    /// Read-only checks before a live run (needs sudo).
    Preflight {
        #[arg(long)]
        device: Option<PathBuf>,
        #[arg(long)]
        user: Option<String>,
        /// $XDG_SESSION_TYPE of the desktop session.
        #[arg(long)]
        session_type: Option<String>,
        /// $XDG_CURRENT_DESKTOP of the desktop session.
        #[arg(long)]
        desktop: Option<String>,
        #[arg(long)]
        allow_external: bool,
        /// Skip the momentary grab/ungrab check.
        #[arg(long)]
        no_grab_test: bool,
        /// Do not open any /dev/input or /dev/uinput device at all (build-machine smoke test).
        #[arg(long)]
        no_devices: bool,
    },
    /// Run the gesture daemon (needs sudo; start.sh is the friendly way).
    Run(RunArgs),
    /// Internal: the worker process started by `run`.
    #[command(hide = true)]
    Worker(RunArgs),
    /// Validate a TOML profile offline, without opening devices.
    CheckConfig { file: PathBuf },
    /// Bounded read under the desktop user's credentials.
    #[command(hide = true)]
    ReadProfile {
        file: PathBuf,
        #[arg(long)]
        optional: bool,
    },
    /// Replay a GestureLab Windows recording through the daemon's full decision pipeline.
    Replay {
        file: PathBuf,
        /// Apply a TOML profile instead of the bundled Fedora defaults.
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = WorkspaceArg::Native)]
        workspace: WorkspaceArg,
        /// Print every action and router note.
        #[arg(long)]
        verbose: bool,
    },
}

pub fn main() -> Result<()> {
    let code = match Cli::parse().command {
        Command::List => list().map(|()| 0)?,
        Command::Dump { device } => dump(device).map(|()| 0)?,
        Command::Preflight {
            device,
            user,
            session_type,
            desktop,
            allow_external,
            no_grab_test,
            no_devices,
        } => preflight::preflight(&preflight::PreflightArgs {
            device,
            user,
            session_type,
            desktop,
            allow_external,
            grab_test: !no_grab_test && !no_devices,
            devices: !no_devices,
        }),
        Command::Run(a) => {
            if a.dry_run || a.no_supervisor || !nix::unistd::Uid::effective().is_root() {
                daemon::worker(&a)?
            } else {
                supervise::supervise(&a)?
            }
        }
        Command::Worker(a) => daemon::worker(&a)?,
        Command::ReadProfile { file, optional } => {
            use std::io::Write;
            std::io::stdout().write_all(config::read(&file, optional)?.as_bytes())?;
            0
        }
        Command::CheckConfig { file } => {
            let mappings = config::offline(Some(&file))?;
            println!("{} is valid", file.display());
            if !mappings.native_pair() {
                println!("Custom horizontal four-finger bindings use discrete actions without native animation.");
            }
            0
        }
        Command::Replay {
            file,
            config,
            workspace,
            verbose,
        } => replay(&file, config.as_deref(), workspace, verbose)?,
    };
    std::process::exit(code);
}

fn replay(
    file: &std::path::Path,
    config: Option<&std::path::Path>,
    workspace: WorkspaceArg,
    verbose: bool,
) -> Result<i32> {
    let text =
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let cfg = tpg_core::router::RouterConfig {
        mappings: config::offline(config)?,
        workspace: match workspace {
            WorkspaceArg::Native => tpg_core::router::WorkspaceMode::Native,
            WorkspaceArg::Shortcut => tpg_core::router::WorkspaceMode::Shortcut,
        },
        ..Default::default()
    };
    let rep = tpg_core::pipeline::replay_pipeline(&text, cfg, |l| {
        if verbose {
            println!("{l}");
        }
    })
    .map_err(|e| anyhow::anyhow!(e))?;
    let mut counts = std::collections::BTreeMap::new();
    for (_, a) in &rep.actions {
        *counts.entry(format!("{a:?}")).or_insert(0) += 1;
    }
    println!("{}", file.display());
    println!(
        "  reports {}, touch groups {}, claimed {}, passed to the virtual pad {} (taps {})",
        rep.reports,
        rep.stats.sessions,
        rep.stats.claims,
        rep.stats.releases,
        rep.stats.taps_presented
    );
    println!(
        "  actions {counts:?}, volume updates {}",
        rep.volume_updates
    );
    println!(
        "  native swipes {} ({} commit, {} cancel), Windows desktop changes {}",
        rep.stats.native_swipes,
        rep.stats.native_commits,
        rep.stats.native_cancels,
        rep.desktop_changes.len()
    );
    let mid = rep.count(tpg_core::gesture::Action::MiddleClick);
    println!(
        "  middle clicks {mid} (Windows {}), fair volume MAE {}",
        rep.windows_middle.len(),
        rep.fair_mae_pp()
            .map_or("n/a".into(), |v| format!("{v:.2} pp"))
    );
    println!(
        "  virtual pad: {} frames, max {} contacts, invariant violations {}",
        rep.clone_frames,
        rep.max_clone,
        rep.violations.len()
    );
    for v in rep.violations.iter().take(10) {
        println!("    {v}");
    }
    Ok(if rep.violations.is_empty() { 0 } else { 2 })
}

fn list() -> Result<()> {
    let devices = dev::sorted_devices();
    if devices.is_empty() {
        eprintln!("{}", permission_hint());
        return Ok(());
    }
    for (path, d) in &devices {
        let caps = dev::caps_of(d);
        let kind = classify(&caps);
        let label = match kind {
            DeviceKind::Touchpad => "touchpad",
            DeviceKind::Touchscreen => "touchscreen",
            DeviceKind::OwnVirtual => "tpgd virtual",
            DeviceKind::Other => "-",
        };
        println!("{:<20} {:<13} {}", path.display(), label, caps.name);
        if kind == DeviceKind::Touchpad {
            if let Ok(raw) = evdev::raw_stream::RawDevice::open(path) {
                match dev::pad_info(path, &raw) {
                    Ok(i) => println!(
                        "{:<20} {:<13} {:.0} x {:.0} mm, {} slots, bus {}{}",
                        "",
                        "",
                        i.geometry.width_mm(),
                        i.geometry.height_mm(),
                        i.slots,
                        dev::bus_name(i.bus),
                        match dev::reject_reason(&raw, false) {
                            Some(r) => format!(" (not used: {r})"),
                            None => " (usable)".into(),
                        }
                    ),
                    Err(err) => println!("{:<34} could not read geometry: {err:#}", ""),
                }
            }
        }
    }
    Ok(())
}

fn dump(device: Option<PathBuf>) -> Result<()> {
    let (path, mut d) = match device {
        Some(path) => {
            let d = Device::open(&path)
                .with_context(|| format!("opening {}\n{}", path.display(), permission_hint()))?;
            (path, d)
        }
        None => {
            let (p, _) = dev::select(None, false)?;
            let d = Device::open(&p)?;
            (p, d)
        }
    };
    let raw = evdev::raw_stream::RawDevice::open(&path)?;
    let info = dev::pad_info(&path, &raw)?;
    drop(raw);
    eprintln!(
        "Reading {} ({}), {:.0} x {:.0} mm, {} slots. Ctrl+C to stop.",
        path.display(),
        d.name().unwrap_or("?"),
        info.geometry.width_mm(),
        info.geometry.height_mm(),
        info.slots
    );
    let mut tracker = Tracker::new(info.geometry, info.slots);
    let mut t0 = None;
    loop {
        for ev in d.fetch_events().context("reading events")? {
            let time_us = ev
                .timestamp()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
            let raw = RawEvent::new(time_us, ev.event_type().0, ev.code(), ev.value());
            if let Some(frame) = tracker.feed(raw) {
                let start = *t0.get_or_insert(frame.time_us);
                print_frame(&frame, start);
            }
        }
    }
}

fn print_frame(frame: &Frame, start_us: u64) {
    use std::fmt::Write;
    let secs = frame.time_us.saturating_sub(start_us) as f64 / 1e6;
    let mut line = format!(
        "{secs:9.3}s fingers={} tool={}{}",
        frame.finger_count(),
        frame.tool_finger_count,
        if frame.button_left { " CLICK" } else { "" }
    );
    for c in &frame.contacts {
        let mark = match c.state {
            tpg_core::ContactState::Began => "+",
            tpg_core::ContactState::Active => "",
            tpg_core::ContactState::Ended => "-",
        };
        let _ = write!(
            line,
            "  [{mark}s{} #{} {:6.1},{:5.1}mm{}]",
            c.slot,
            c.tracking_id,
            c.x_mm,
            c.y_mm,
            if c.is_palm() { " PALM" } else { "" }
        );
    }
    println!("{line}");
}

fn permission_hint() -> &'static str {
    "No readable input devices: run tpgd with sudo."
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> RunArgs {
        let mut v = vec!["tpgd", "run"];
        v.extend_from_slice(args);
        match Cli::try_parse_from(v).expect("parse").command {
            Command::Run(a) => a,
            _ => panic!("not run"),
        }
    }

    #[test]
    fn worker_args_round_trip() {
        let a = parse(&[
            "--desktop",
            "ubuntu:GNOME",
            "--config",
            "my gestures.toml",
            "--device",
            "/dev/input/event7",
            "--user",
            "liveuser",
            "--workspace",
            "shortcut",
            "--volume",
            "keys",
            "--no-osd",
            "--invert-workspace",
            "--disable",
            "media,overview",
            "--settle-ms",
            "90",
            "--slop-mm",
            "1.2",
            "--verbose",
        ]);
        let mut v = vec!["tpgd".to_string(), "worker".to_string()];
        v.extend(a.to_args(Some(42)));
        let Command::Worker(b) = Cli::try_parse_from(v).expect("worker parse").command else {
            panic!("not worker");
        };
        assert_eq!(b.trial_secs, 42);
        assert_eq!(b.desktop, "ubuntu:GNOME");
        assert_eq!(b.config, Some(PathBuf::from("my gestures.toml")));
        assert_eq!(b.device, a.device);
        assert_eq!(b.user, a.user);
        assert_eq!(b.workspace, WorkspaceArg::Shortcut);
        assert_eq!(b.volume, VolumeMode::Keys);
        assert!(b.no_osd && b.invert_workspace && b.verbose && !b.dry_run);
        assert_eq!(b.disable, [Gesture::Media, Gesture::Overview]);
        assert_eq!(b.settle_ms, Some(90));
        assert_eq!(b.slop_mm, Some(1.2));
    }

    #[test]
    fn defaults_are_the_calibrated_configuration() {
        let a = parse(&["--desktop", "GNOME"]);
        assert_eq!(a.trial_secs, 600, "a timed trial unless asked otherwise");
        assert!(!a.dry_run);
        let c = daemon::router_config(&a);
        assert_eq!(c, tpg_core::router::RouterConfig::default());
        let off = daemon::router_config(&parse(&["--volume", "off", "--no-escape"]));
        assert!(!off.enabled.volume);
        assert_eq!(off.escape_fingers, 0);
        let clamp = daemon::router_config(&parse(&["--settle-ms", "5000", "--slop-mm", "99"]));
        assert_eq!(clamp.settle_us, 300_000);
        assert_eq!(clamp.slop_mm, 6.0);
    }

    #[test]
    fn generic_desktops_do_not_synthesize_gnome_actions() {
        for name in ["KDE", "sway", "notgnome", ""] {
            let c = daemon::router_config(&parse(&["--desktop", name]));
            assert_eq!(c.workspace, tpg_core::router::WorkspaceMode::Shortcut);
            assert!(!c.enabled.workspace && !c.enabled.overview);
            assert!(
                c.enabled.media
                    && c.enabled.volume
                    && c.enabled.play_pause
                    && c.enabled.middle_click
            );
        }
        assert!(!daemon::router_config(&parse(&[])).enabled.workspace);
        assert!(desktop::is_gnome("ubuntu:GNOME"));
        assert!(desktop::is_gnome("gnome"));
        assert!(!desktop::is_gnome("GNOMEish"));
    }

    fn error_kind(args: &[&str]) -> Option<clap::error::ErrorKind> {
        match Cli::try_parse_from(args) {
            Ok(_) => None,
            Err(e) => Some(e.kind()),
        }
    }

    #[test]
    fn cli_definition_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn every_public_subcommand_has_help_and_version_works() {
        use clap::error::ErrorKind;
        for sub in ["list", "dump", "preflight", "run", "replay"] {
            assert_eq!(
                error_kind(&["tpgd", sub, "--help"]),
                Some(ErrorKind::DisplayHelp),
                "{sub} --help"
            );
        }
        assert_eq!(
            error_kind(&["tpgd", "--help"]),
            Some(ErrorKind::DisplayHelp)
        );
        assert_eq!(
            error_kind(&["tpgd", "--version"]),
            Some(ErrorKind::DisplayVersion)
        );
        assert!(error_kind(&["tpgd"]).is_some(), "a subcommand is required");
        assert!(error_kind(&["tpgd", "bogus"]).is_some());
    }

    #[test]
    fn foreground_trials_are_bounded() {
        assert!(error_kind(&["tpgd", "run", "--trial-secs", "0"]).is_some());
        assert!(error_kind(&["tpgd", "run", "--trial-secs", "3601"]).is_some());
        assert!(error_kind(&["tpgd", "worker", "--trial-secs", "0"]).is_some());
        assert_eq!(parse(&["--trial-secs", "3600"]).trial_secs, MAX_TRIAL_SECS);
        assert_eq!(parse(&["--trial-secs", "1"]).trial_secs, 1);
        // The supervisor hands the worker the remaining time; the smallest value still parses.
        let mut v = vec!["tpgd".to_string(), "worker".to_string()];
        v.extend(parse(&[]).to_args(Some(1)));
        let Command::Worker(w) = Cli::try_parse_from(v).expect("worker parse").command else {
            panic!("not worker");
        };
        assert_eq!(w.trial_secs, 1);
    }

    #[test]
    fn login_service_omits_both_trial_deadlines() {
        let service = parse(&["--session-service"]);
        assert_eq!(service.trial_seconds(), None);
        let mut args = vec!["tpgd".to_string(), "worker".to_string()];
        args.extend(service.to_args(None));
        let Command::Worker(worker) = Cli::try_parse_from(args).expect("worker parse").command
        else {
            panic!("not worker");
        };
        assert_eq!(worker.trial_seconds(), None);
        assert!(error_kind(&["tpgd", "run", "--trial-secs", "1", "--session-service"]).is_some());
    }

    #[test]
    fn escape_is_on_unless_explicitly_disabled() {
        assert_eq!(daemon::router_config(&parse(&[])).escape_fingers, 5);
        assert!(!parse(&[]).no_escape);
    }

    #[test]
    fn preflight_and_replay_parse() {
        let c = Cli::try_parse_from([
            "tpgd",
            "preflight",
            "--no-devices",
            "--user",
            "liveuser",
            "--session-type",
            "wayland",
            "--desktop",
            "GNOME",
        ])
        .expect("preflight parse");
        let Command::Preflight {
            no_devices,
            no_grab_test,
            user,
            ..
        } = c.command
        else {
            panic!("not preflight");
        };
        assert!(no_devices && !no_grab_test);
        assert_eq!(user.as_deref(), Some("liveuser"));
        let c = Cli::try_parse_from(["tpgd", "replay", "x.csv", "--workspace", "shortcut"])
            .expect("replay parse");
        let Command::Replay {
            file, workspace, ..
        } = c.command
        else {
            panic!("not replay");
        };
        assert_eq!(file, PathBuf::from("x.csv"));
        assert_eq!(workspace, WorkspaceArg::Shortcut);
    }
}
