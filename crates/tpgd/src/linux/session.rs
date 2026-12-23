//! The desktop session user: identity, environment for desktop commands, privilege drop.

use std::io::Read;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use nix::unistd::{Gid, Uid, User};

#[derive(Clone, Debug)]
pub struct Session {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
    pub runtime: PathBuf,
    pub bus: String,
}

impl Session {
    /// `user`: explicit name, else `$SUDO_USER`, else the current user if not root.
    pub fn resolve(user: Option<&str>) -> Result<Session> {
        let name = match user {
            Some(u) => u.to_string(),
            None => match std::env::var("SUDO_USER") {
                Ok(u) if !u.is_empty() && u != "root" => u,
                _ => {
                    let me = User::from_uid(Uid::current())?
                        .context("cannot look up the current user")?;
                    me.name
                }
            },
        };
        let u = User::from_name(&name)?.with_context(|| format!("no such user {name:?}"))?;
        if u.uid.is_root() {
            bail!(
                "desktop actions must run as your normal user, not root: start tpgd with \
                 `sudo tpgd ... --user $USER` from your desktop session (start.sh does this)"
            );
        }
        let runtime = PathBuf::from(format!("/run/user/{}", u.uid));
        let md = std::fs::metadata(&runtime).with_context(|| {
            format!(
                "{} is missing: is {name} logged in to a desktop session?",
                runtime.display()
            )
        })?;
        if md.uid() != u.uid.as_raw() {
            bail!("{} is not owned by {name}", runtime.display());
        }
        let bus_path = runtime.join("bus");
        let bus = format!("unix:path={}", bus_path.display());
        Ok(Session {
            name: u.name,
            uid: u.uid.as_raw(),
            gid: u.gid.as_raw(),
            home: u.dir,
            runtime,
            bus,
        })
    }

    pub fn bus_socket_ok(&self) -> bool {
        std::fs::metadata(self.runtime.join("bus")).is_ok_and(|m| m.file_type().is_socket())
    }

    /// Directory for the pid and stop files (`$XDG_RUNTIME_DIR/tpgd`, tmpfs, user-owned).
    pub fn state_dir(&self) -> PathBuf {
        self.runtime.join("tpgd")
    }

    /// A command that runs as the session user with a minimal desktop environment.
    pub fn cmd(&self, prog: &str) -> Command {
        let mut c = Command::new(prog);
        c.env_clear()
            .env("HOME", &self.home)
            .env("USER", &self.name)
            .env("LOGNAME", &self.name)
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("LANG", "C.UTF-8")
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("DBUS_SESSION_BUS_ADDRESS", &self.bus)
            .stdin(Stdio::null());
        if Uid::effective().is_root() {
            // Still privileged (preflight): run the helper as the user, without root's groups.
            c.uid(self.uid).gid(self.gid);
        }
        c
    }

    /// Run as the user with a timeout. Returns (success, stdout, stderr).
    pub fn run(
        &self,
        prog: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<(bool, String, String)> {
        let mut c = self.cmd(prog);
        c.args(args);
        run_timeout(c, timeout).with_context(|| format!("running {prog}"))
    }
}

/// Spawn, wait at most `timeout`, kill on expiry. Returns (success, stdout, stderr).
pub fn run_timeout(mut c: Command, timeout: Duration) -> Result<(bool, String, String)> {
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    let mut out = String::new();
    let mut err = String::new();
    if let Some(mut s) = child.stdout.take() {
        let _ = s.read_to_string(&mut out);
    }
    if let Some(mut s) = child.stderr.take() {
        let _ = s.read_to_string(&mut err);
    }
    match status {
        Some(s) => Ok((s.success(), out, err)),
        None => Ok((
            false,
            out,
            format!("timed out after {} ms", timeout.as_millis()),
        )),
    }
}

/// Is `prog` on the session PATH?
pub fn have(prog: &str) -> bool {
    ["/usr/local/bin", "/usr/bin", "/bin"]
        .iter()
        .any(|d| std::path::Path::new(d).join(prog).exists())
}

/// Permanently become the session user. Open every device first: afterwards only the already
/// open touchpad and uinput descriptors remain usable. Also makes the process non-dumpable (other
/// processes of the user cannot ptrace it to reach those descriptors), sets no_new_privs and asks
/// for SIGTERM if the root supervisor dies.
pub fn drop_privileges(s: &Session) -> Result<()> {
    if !Uid::effective().is_root() {
        return Ok(());
    }
    let (uid, gid) = (Uid::from_raw(s.uid), Gid::from_raw(s.gid));
    nix::unistd::setgroups(&[]).context("setgroups")?;
    nix::unistd::setresgid(gid, gid, gid).context("setresgid")?;
    nix::unistd::setresuid(uid, uid, uid).context("setresuid")?;
    if nix::unistd::setresuid(Uid::from_raw(0), Uid::from_raw(0), Uid::from_raw(0)).is_ok() {
        bail!("privilege drop failed: could regain root");
    }
    nix::sys::prctl::set_dumpable(false).context("PR_SET_DUMPABLE")?;
    nix::sys::prctl::set_no_new_privs().context("PR_SET_NO_NEW_PRIVS")?;
    // Cleared by the uid change, so set it afterwards.
    nix::sys::prctl::set_pdeathsig(nix::sys::signal::Signal::SIGTERM)
        .context("PR_SET_PDEATHSIG")?;
    Ok(())
}
