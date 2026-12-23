# tpgd live kit — user guide

Windows-calibrated touchpad gestures for **Fedora GNOME on Wayland**, made for the
**Dell XPS 15 9530** touchpad, run from a **live USB session** without installing anything.

> This guide describes the temporary live USB kit.
> Start with `preflight`, then `preview`, then a short `trial` — in that order.

## 1. What it does

| Fingers | Movement                  | Action                                              |
|---------|---------------------------|-----------------------------------------------------|
| 1–2     | anything                  | Normal GNOME input (pointer, tap, scroll, pinch, click) — passed through unchanged |
| 3       | tap                       | Play / pause                                        |
| 3       | slide up / down           | Volume up / down, continuous (calibrated to Windows) |
| 3       | slide left / right        | Previous / next track                               |
| 4       | tap                       | Middle click                                        |
| 4       | swipe left / right        | Switch workspace (animated; Windows' commit/cancel rule) |
| 4       | swipe up                  | Activities overview                                 |
| 4       | swipe down                | If the overview is open: close it. Otherwise "show desktop" — **only if you bound a shortcut for it** (GNOME ships none; see §5) |
| 5       | hold still ~1 s           | **Emergency stop** (tpgd exits; touchpad returns to GNOME) |

How it works: tpgd takes exclusive hold ("grab") of the internal touchpad, re-creates it as a
virtual touchpad named `tpgd virtual …`, and passes ordinary 1–2 finger input to GNOME through
it. At most 2 fingers are ever shown to GNOME, so GNOME's own 3-finger gestures cannot fire by
accident. Touches of 3+ fingers become the actions above, using your own GNOME shortcuts and
PipeWire (`wpctl`) for volume.

## 2. Safety model (read once)

* **Nothing is installed or changed.** No packages, services, udev rules, autostart entries or
  GNOME settings. The binary is copied to a RAM folder for each run. Rebooting the live USB
  removes every trace except logs you copied elsewhere.
* **Root only for opening devices.** sudo is needed to open the touchpad and `/dev/uinput`. The
  daemon drops root to your user immediately afterwards (no way back, non-dumpable,
  `no_new_privs`) and runs desktop commands as you through your session bus.
* **Fail-open.** If tpgd stops for *any* reason — clean stop, error, crash, `kill -9`, power
  management, watchdog — the kernel releases the touchpad and deletes the virtual devices along
  with any finger or key they held. The real touchpad then goes straight back to GNOME. Nothing
  can stay "stuck" after tpgd is gone.
* **Every run is bounded.** `trial` lasts 10 minutes by default and 60 at most; `preview` 2 by
  default. Three independent timers enforce it: the worker, its root supervisor, and an outer
  `timeout` wrapper started by `start.sh`.
* **Independent ways to stop**, any one is enough:
  1. `Ctrl+C` in the terminal running `start.sh`;
  2. `bash stop.sh` from any other terminal (no touchpad or sudo needed);
  3. hold **5 fingers** on the touchpad for about a second;
  4. wait for the trial timer.
  Your keyboard and any external mouse are never touched by tpgd, so you can always reach a
  terminal.
* **Only the internal touchpad.** USB/Bluetooth touchpads, touchscreens and other virtual
  devices are refused.

## 3. Quick start

1. Boot the Fedora live USB into GNOME (Wayland is the default).
2. Copy the kit ZIP to the live session (e.g. into `~/Downloads`) and extract it:
   ```
   cd ~/Downloads && unzip tpgd-live-kit-*-x86_64-linux-gnu.zip && cd tpgd-live-kit-*/
   ```
3. Optional, no sudo, touches no device: `bash smoke-test.sh`
4. Checks: `bash start.sh preflight` — must end with `PREFLIGHT PASSED`.
   It opens the touchpad read-only and grabs it for a split second; add `--no-grab-test` to skip
   that part.
5. Look without acting: `bash start.sh preview`
   The touchpad is **not** grabbed; GNOME keeps working normally while the log shows what tpgd
   *would* do (`[dry-run] would perform PlayPause`, volume levels, …). Try each gesture.
6. Short live trial: `bash start.sh trial --minutes 3`
   Wait for `ready.` in the terminal, then use the touchpad. Lift your fingers if asked
   ("lift your fingers off the touchpad to start…").
7. Stop with `Ctrl+C`, `bash stop.sh`, or a 5-finger hold. The launcher then confirms
   `no tpgd virtual devices remain`.

Use `bash start.sh help` for every option. Useful ones:

* `--workspace shortcut` — press the GNOME workspace shortcut at lift instead of the animated
  native swipe (try this if the animated swipe misbehaves).
* `--volume keys` — use GNOME's volume keys (coarse steps, GNOME's own on-screen bar) instead of
  exact PipeWire levels; `--volume off` disables volume gestures.
* `--disable media,overview` — switch individual gestures off.
* `--invert-workspace` — fingers left goes to the workspace on the left.
* `--verbose` — log every decision (for bug reports).

## 4. Logs

Each run writes `~/tpgd-logs/tpgd-<mode>-<date>.log` (override with `TPGD_LOG_DIR=/path`). On
a live USB your home folder lives in RAM: **copy the logs to another USB stick before
rebooting** if you want to keep them. Logs contain timing, gesture names, volume levels and
device names — no keystrokes and no raw touch coordinates unless `--verbose` is used (verbose
logs include router notes; review before sharing).

## 5. If something goes wrong

| Symptom | What to do |
|---|---|
| Pointer does not move after `ready.` | Lift all fingers once. If it persists: `Ctrl+C` or `bash stop.sh`. |
| Anything feels wrong | Stop it (any method in §2). The touchpad is GNOME's again immediately. |
| `stop.sh` says root processes remain | Wait 5 s; the supervisor exits by itself. Else `bash stop.sh --force`. |
| Touchpad still dead after stopping | `bash stop.sh --force`; confirm `grep tpgd /proc/bus/input/devices` prints nothing. Last resort: log out, or reboot (live USB loses its RAM state). |
| `already running` | `bash stop.sh` first. |
| `PREFLIGHT FAILED` | Read the `[FAIL]` lines; do not start a trial until they are fixed. |
| Volume gestures do nothing | Check `wpctl status` works in a terminal; or use `--volume keys`. |
| No on-screen volume bar | Normal on GNOME 41+ with `--volume pipewire`; the level still changes. `--volume keys` shows GNOME's bar. |
| 4-finger down does nothing outside the overview | Expected on a stock GNOME: its "show desktop" action (`show-desktop`, labelled **Hide all normal windows**) has no shortcut by default, and the log says `show desktop: no GNOME shortcut bound`. Check (read-only): `gsettings get org.gnome.desktop.wm.keybindings show-desktop` → `@as []` means unbound. tpgd never changes settings; if you want Windows-like behaviour, bind one yourself in Settings › Keyboard › View and Customize Shortcuts › Navigation › Hide all normal windows (e.g. Super+D), then restart the trial. |
| Session is X11 / not GNOME | Designed for GNOME on Wayland. `trial` refuses other sessions unless `--force-session`. |

## 6. Limitations

* Untested on real Fedora hardware at the time of this build (see BUILD-INFO.txt and the
  project's BUILD-REPORT.md). Gesture thresholds were calibrated against Windows recordings of
  the XPS 15 9530; other touchpads may feel different.
* While tpgd runs, GNOME's touchpad settings apply to the virtual touchpad. libinput quirks that
  match on the exact device name may not apply to it.
* Suspend/resume: tpgd resynchronises after resume; if the touchpad is re-created by the kernel
  the supervisor restarts the worker (up to 5 times) within the trial time.
* The 5-finger stop needs a pad that tracks 5 contacts; the other stop methods always work.
* 4-finger up/down (overview / show desktop) is verified only with synthetic input: the Windows
  calibration recordings contain no 4-finger vertical swipes.
* Native workspace mode shows GNOME a 3-finger swipe as soon as 4 fingers lock horizontally,
  so a hesitant 4-finger sideways wiggle can start the workspace animation, which then snaps
  back (cancel). `--workspace shortcut` avoids this.
* The binary needs glibc ≥ 2.35 (Fedora 36 or newer; it was built on Ubuntu 24.04).
