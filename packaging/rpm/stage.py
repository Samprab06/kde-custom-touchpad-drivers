"""Stage static package files without consulting the build machine's input devices."""
from pathlib import Path
import sys


def stage(root):
    templates = Path(__file__).resolve().parents[1] / "systemd"

    def emit(source, destination, replacements):
        text = (templates / (source + ".in")).read_text()
        for before, after in replacements:
            if before not in text:
                raise ValueError(f"template changed: {before}")
            text = text.replace(before, after)
        if "@TOUCHPAD@" in text or "@USER@" in text:
            raise ValueError("unexpected host placeholder")
        dest = root / destination
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_text(text)

    lib = "/usr/libexec/tpgd"
    sock = ("/run/tpgd-gesture.sock", "/run/tpgd-control.sock")
    helper = ("/usr/local/libexec/tpgd", lib)
    emit("session.py", "usr/libexec/tpgd/session.py", [
        sock, ("/usr/local/libexec/tpgd/tpgd", "/usr/bin/tpgd"),
        ('"@USER@"', 'os.environ.get("TPGD_ACCOUNT", "")'),
        ('"@TOUCHPAD@"', 'os.environ.get("TPGD_DEVICE", "")'),
        ("@USER@'s", "the configured user's"),
    ])
    emit("tpgd-gesture.socket", "usr/lib/systemd/system/tpgd-control.socket", [
        sock, ("@USER@'s", "the local user's"), ("SocketUser=@USER@", "SocketUser=root"),
    ])
    emit("tpgd-gesture@.service", "usr/lib/systemd/system/tpgd-control@.service", [
        helper, ("@USER@'s local", "the local"),
        ("[Unit]", "[Unit]\nPartOf=tpgd-control.socket"),
        ("DeviceAllow=@TOUCHPAD@ rw\n", ""),
    ])
    emit("tpgd-session.service", "usr/lib/systemd/user/tpgd-client.service", [
        helper, ("ConditionUser=@USER@\n", ""),
    ])


if __name__ == "__main__":
    stage(Path(sys.argv[1]))
