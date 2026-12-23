# tpgd · Touchpad gestures for Linux

This Rust daemon was developed on Fedora Workstation with GNOME Wayland and a Dell XPS 15 9530. It reads Linux multitouch events and presents a virtual touchpad to the desktop. One- and two-finger input goes through libinput. The daemon handles larger gestures.

| Gesture | Fedora profile |
| --- | --- |
| Three-finger tap | Play or pause |
| Three fingers up or down | Adjust volume continuously |
| Three fingers left or right | Previous or next track |
| Four-finger tap | Middle click |
| Four fingers left or right | Switch workspaces with GNOME animation |
| Four fingers up | Open Overview |
| Four fingers down | Close Overview or invoke Show Desktop if bound |
| Hold five fingers still for about a second | Stop the daemon |

## Fedora RPM preview

See the [Fedora guide](packaging/rpm/FEDORA.md) for building, installing and removing the RPM on a clean test machine. Installation leaves gestures disabled. Check the session with `tpgctl doctor` and opt in with `tpgctl enable`. The package has separate service names and refuses activation over a detected manual deployment.

## Build and test without taking over a touchpad

Use stable Rust and a Linux C toolchain. These commands need no root access.

```sh
cargo test --locked --workspace
cargo build --locked --release
./target/release/tpgd replay fixtures/synthetic/synthetic-basic.csv
./target/release/tpgd replay fixtures/synthetic/synthetic-escape.csv
```

The [live USB guide](kit/GUIDE.md) covers hardware trials. A live run takes exclusive control of the physical device. Keep a second input device available and never start a second instance over a running service.

## Configure gestures

The built-in [Fedora profile](profiles/fedora.toml) matches the table above. At startup the worker reads the desktop user's `~/.config/tpgd/config.toml` if present. An explicit `run --config FILE` selects that file instead. Both support partial overrides. Restart the new daemon to pick up edits. No configuration is written automatically.

For example, this swaps the taps and disables four-finger swipe down while leaving the other bindings intact.

```toml
[gestures.three_finger]
tap = "mouse.middle"

[gestures.four_finger]
tap = "media.play_pause"
swipe_down = "off"
```

Validate and replay a file as a regular user. Both commands work offline. Replay without `--config` always uses the bundled Fedora defaults.

```sh
./target/release/tpgd check-config profiles/fedora.toml
./target/release/tpgd replay fixtures/synthetic/synthetic-basic.csv --config profiles/fedora.toml
```

Each group accepts `tap`, `swipe_left`, `swipe_right`, `swipe_up` and `swipe_down`. The supported discrete actions are listed below.

| Actions | Behaviour |
| --- | --- |
| `media.play_pause`, `media.previous`, `media.next` | Send media keys |
| `mouse.middle` | Click the middle mouse button |
| `desktop.overview`, `desktop.show_desktop` | Use GNOME's overview and desktop bindings |
| `workspace.swipe_left`, `workspace.swipe_right` | Reproduce a physical swipe in that direction, with the existing workspace direction convention |
| `off` | Consume the gesture without firing an action |

Three-finger vertical swipes support continuous volume. Pair `volume.increase` and `volume.decrease` in either order, or set **both** directions to discrete actions or `off`. Discrete vertical actions fire once after 6 mm. Other gestures only accept discrete actions.

Changing either horizontal four-finger binding switches both directions to discrete actions at lift, avoiding a simultaneous GNOME animation. Desktop availability and CLI action filters still apply after remapping. The five-finger emergency stop is independent of the file.

Profiles are UTF-8 TOML files up to 4096 bytes. Unknown keys, unsupported actions and malformed files stop startup before the daemon opens the touchpad. A missing explicit file also fails. Profiles cannot execute commands.

## Source layout

- [tpg-core](crates/tpg-core/src) tracks contacts in millimetres, classifies gestures and reconstructs virtual frames. Replay uses the same routing code.
- [tpgd](crates/tpgd/src) handles Linux devices, supervision, GNOME actions and volume.
- [Systemd templates](packaging/systemd) and the [bundle generator](packaging/render.py) handle local deployment.
- [Legacy KDE daemon](legacy/README.md) documents the earlier Python implementation. Its JSON settings apply only to that version.

## Desktop support

The session helper and live kit select the GNOME profile when the desktop identifies itself as GNOME, including sessions such as `ubuntu:GNOME`. For manual trials, pass `--desktop "$XDG_CURRENT_DESKTOP"` to both `preflight` and `run`. The shell needs to expand the variable before sudo clears the environment.

Other or unspecified desktops use the generic profile. It supports volume via wpctl or pactl, media keys, middle click and emergency stop. Use `--volume keys` for desktop-controlled volume steps. Generic mode consumes workspace and overview swipes without sending actions. It does not query GNOME settings or synthesize GNOME animations. Native Plasma support remains future work.

## Alternative manual installation bundle

After building the release binary, run as the intended desktop user.

```sh
python3 -I packaging/render.py
(cd dist/systemd && sha256sum -c SHA256SUMS)
```

This reads udev metadata and writes a private bundle under `dist/systemd`. It never opens the input device, installs files or starts services. If several touchpads qualify, specify one with `--device /dev/input/by-path/<name>-event-mouse`. Use a fresh `--output` directory to regenerate. Keep the generated account and device information local.

The experimental installer in the bundle targets one local Wayland user on seat0. It requires systemd with logind, a user session that activates graphical-session.target, udev, a stable internal touchpad link, uinput, Python 3.9+ with pidfd support, Bash and sudo. SELinux labels are restored when restorecon is available. The socket checks the peer account and logind verifies session ownership. Device access is limited to the selected touchpad and uinput.

Test installation on a spare system. The generated installer uses the same paths and service names as the original Fedora deployment. Never run it over a working installation. The system and user helpers must be upgraded together because they now exchange a desktop profile byte.

[Original roadmap](docs/ROADMAP.md) · [MIT license](LICENSE)
