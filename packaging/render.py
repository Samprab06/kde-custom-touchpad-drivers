"""Build a single-user systemd bundle without opening devices or installing files."""

import argparse
import hashlib
import os
from pathlib import Path
import pwd
import re
import shutil
import subprocess

TEMPLATES = Path(__file__).resolve().parent / "systemd"
DEVICE = re.compile(r"/dev/input/by-path/[A-Za-z0-9_.:+-]+-event[A-Za-z0-9_-]*")
ACCOUNT = re.compile(r"[a-zA-Z_][a-zA-Z0-9_-]*")


def supported(properties):
    return (
        properties.get("ID_INPUT_TOUCHPAD") == "1"
        and properties.get("ID_SEAT", "seat0") == "seat0"
        and properties.get("ID_BUS") not in ("usb", "bluetooth")
        and not properties.get("DEVPATH", "").startswith("/devices/virtual/")
    )


def candidates():
    for path in sorted(Path("/dev/input/by-path").glob("*-event*")):
        if not DEVICE.fullmatch(str(path)) or not path.is_char_device():
            continue
        result = subprocess.run(
            ["udevadm", "info", "--query=property", "--name", str(path)],
            capture_output=True, text=True, check=True,
        )
        properties = dict(line.split("=", 1) for line in result.stdout.splitlines() if "=" in line)
        if supported(properties):
            yield path


def choose(paths, requested):
    devices = {p.resolve(): p for p in paths if requested is None or p == requested}
    if len(devices) != 1:
        raise ValueError("Expected one internal touchpad on seat0. Select a stable /dev/input/by-path/...-event-mouse with --device.")
    return str(next(iter(devices.values())))


def render(output, user, device, binary):
    if not ACCOUNT.fullmatch(user) or user == "root":
        raise ValueError("Unsupported account name")
    if not DEVICE.fullmatch(device):
        raise ValueError("Unsupported device path")
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise ValueError("Build the release binary first")
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    shutil.copyfile(binary, output / "tpgd")
    (output / "tpgd").chmod(0o755)
    for src in sorted(TEMPLATES.iterdir()):
        if src.suffix not in (".in", ".desktop"):
            continue
        dest = output / src.name.removesuffix(".in")
        dest.write_text(src.read_text().replace("@USER@", user).replace("@TOUCHPAD@", device))
    with (output / "SHA256SUMS").open("w") as sums:
        for f in sorted(output.iterdir()):
            if f.name != "SHA256SUMS":
                print(hashlib.sha256(f.read_bytes()).hexdigest(), f.name, sep="  ", file=sums)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", type=Path)
    parser.add_argument("--binary", type=Path, default=Path("target/release/tpgd"))
    parser.add_argument("--output", type=Path, default=Path("dist/systemd"))
    args = parser.parse_args()
    if os.getuid() == 0:
        parser.error("Run as the target desktop user")
    try:
        device = choose(candidates(), args.device)
        render(args.output, pwd.getpwuid(os.getuid()).pw_name, device, args.binary)
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        parser.error(str(exc))
    print(f"Prepared {args.output} for {device}. No services changed.")


if __name__ == "__main__":
    main()
