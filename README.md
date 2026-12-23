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

## Build and test without taking over a touchpad

Use stable Rust and a Linux C toolchain. These commands need no root access.

```sh
cargo test --locked --workspace
cargo build --locked --release
./target/release/tpgd replay fixtures/synthetic/synthetic-basic.csv
./target/release/tpgd replay fixtures/synthetic/synthetic-escape.csv
```

The [live USB guide](kit/GUIDE.md) covers hardware trials. A live run takes exclusive control of the physical device. Keep a second input device available and never start a second instance over a running service.

## Source layout

- [tpg-core](crates/tpg-core/src) tracks contacts in millimetres, classifies gestures and reconstructs virtual frames. Replay uses the same routing code.
- [tpgd](crates/tpgd/src) handles Linux devices, supervision, GNOME actions and volume.
- [Fedora session templates](packaging/fedora) preserve the original single-user deployment. The account and touchpad path are placeholders. These files require rendering and a checksum manifest before installation.
- [Legacy KDE daemon](legacy/README.md) documents the earlier Python implementation. Its JSON settings apply only to that version.

The [original roadmap](docs/ROADMAP.md) records the design at the start of the rewrite. Desktop integration in this snapshot assumes GNOME Wayland.

[MIT license](LICENSE)
