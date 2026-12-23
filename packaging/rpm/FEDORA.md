# Fedora RPM preview

Use a separate Fedora Workstation test installation with Wayland, systemd, one local user on seat0 and an internal multitouch pad with a stable by-path link. Keep an external mouse available. The package does not enable gestures on installation. Do not install it alongside a manual deployment.

On the build machine, install rpm-build, rust, cargo, gcc, python3 and standard Fedora build utilities. Run `bash tools/build-rpm.sh` from the repository root. Cargo fetches the locked dependencies for a vendored source archive. The RPM build itself runs offline. The binary RPM and source RPM appear under dist/.

## Trial on a clean machine

Install the matching binary RPM using `sudo dnf install ./tpgd-<version>-<release>.x86_64.rpm` with the actual filename. Preview builds are unsigned. Use only a package you built or verified.

Run these as the desktop user.

```sh
tpgctl doctor
tpgctl enable
tpgctl status
```

Enable asks for sudo to configure the socket and device restriction. If multiple pads qualify, supply `--device /dev/input/by-path/...` to doctor and enable. The selected user and pad are stored under /etc/systemd/system in two managed drop-ins. The user's service starts at graphical login. The client status reports the session connection. Check `journalctl -b -u 'tpgd-control@*.service'` for worker startup and errors.

The sample is /usr/share/tpgd/fedora.toml. Put optional overrides in ~/.config/tpgd/config.toml. Validate them with `tpgd check-config ~/.config/tpgd/config.toml` before `tpgctl restart`. Gesture details are in README.md.

## Recovery and removal

Hold five fingers still for about a second or use `tpgctl stop` to end a session. Use `tpgctl start` to resume. Run `tpgctl disable` before removing with `sudo dnf remove tpgd`. Disable stops the user client and system socket. It removes only the managed drop-ins. User mappings are retained. To change accounts or hardware, disable first and then enable for the new session.
