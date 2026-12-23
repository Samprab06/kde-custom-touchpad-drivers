import runpy
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from stage import stage


class Package(unittest.TestCase):
    def test_static_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            stage(root)
            for path in root.rglob("*"):
                if path.is_file():
                    text = path.read_text()
                    for local in ("/home/", "/usr/local/", "@USER@", "@TOUCHPAD@", "tpgd-gesture.sock"):
                        self.assertNotIn(local, text)
            api = runpy.run_path(str(root / "usr/libexec/tpgd/session.py"))
            self.assertEqual(api["DAEMON"], "/usr/bin/tpgd")
            self.assertEqual(api["SOCKET"], "/run/tpgd-control.sock")
            system = root / "usr/lib/systemd/system"
            self.assertIn("SocketUser=root", (system / "tpgd-control.socket").read_text())
            unit = (system / "tpgd-control@.service").read_text()
            self.assertIn("PartOf=tpgd-control.socket", unit)
            self.assertIn("DevicePolicy=closed", unit)
            self.assertNotIn("/dev/input", unit)

    def test_existing_install_blocks_enable_before_sudo(self):
        api = runpy.run_path(str(Path(__file__).with_name("tpgctl")))
        entry = api["main"]
        with patch.dict(entry.__globals__, {"conflict": lambda: True}), \
                patch("sys.argv", ["tpgctl", "enable"]), \
                patch("os.geteuid", return_value=1000), \
                patch.dict("os.environ", {"XDG_SESSION_TYPE": "wayland"}), \
                patch("subprocess.run") as run:
            with self.assertRaisesRegex(SystemExit, "existing tpgd"):
                entry()
            run.assert_not_called()

    def test_machine_settings_are_separate(self):
        api = runpy.run_path(str(Path(__file__).with_name("tpgctl")))
        pad = "/dev/input/by-path/platform-test-event-mouse"
        units = api["unit_files"]("tester", pad)
        self.assertIn("SocketUser=tester", units[api["SOCKET"]])
        self.assertIn("DeviceAllow=" + pad + " rw", units[api["SERVICE"]])
        self.assertIn("TPGD_ACCOUNT=tester", units[api["SERVICE"]])


if __name__ == "__main__":
    unittest.main()
