"""Hardware-free checks for deployment templates and device selection."""

import runpy
import subprocess
import tempfile
import unittest
from pathlib import Path

import render


class Packaging(unittest.TestCase):
    pad = "/dev/input/by-path/platform-test-event-mouse"

    def test_select_internal_only(self):
        props = {"ID_INPUT_TOUCHPAD": "1"}
        self.assertTrue(render.supported(props))
        self.assertFalse(render.supported({}))
        for extra in ({"ID_BUS": "usb"}, {"ID_BUS": "bluetooth"},
                      {"DEVPATH": "/devices/virtual/input/input5"}, {"ID_SEAT": "seat1"}):
            self.assertFalse(render.supported({**props, **extra}))

    def test_ambiguous_or_missing(self):
        pads = [Path(self.pad), Path(self.pad.replace("test", "other"))]
        for group in ([], pads):
            with self.assertRaises(ValueError):
                render.choose(group, None)
        self.assertEqual(render.choose(pads, pads[0]), self.pad)

    def test_reject_unsafe_substitutions(self):
        for user, device in [("root", self.pad), ("test;id", self.pad),
                             ("test", "/dev/input/event1"), ("test", self.pad + "\nX=1")]:
            with self.assertRaises(ValueError):
                render.render(Path("unused"), user, device, Path("/bin/true"))

    def test_staged_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "bundle"
            render.render(out, "tester", self.pad, Path("/bin/true"))
            subprocess.run(["sha256sum", "--quiet", "-c", "SHA256SUMS"], cwd=out, check=True)
            for script in out.glob("*.sh"):
                subprocess.run(["bash", "-n", str(script)], check=True)
            session = runpy.run_path(str(out / "session.py"))
            self.assertEqual(session["TOUCHPAD"], self.pad)
            self.assertEqual(session["backend_flag"]("ubuntu:GNOME"), b"G")
            for name in ("KDE", "notgnome", ""):
                self.assertEqual(session["backend_flag"](name), b"X")
            self.assertIn("SocketUser=tester", (out / "tpgd-gesture.socket").read_text())
            unit = (out / "tpgd-gesture@.service").read_text()
            self.assertIn("DeviceAllow=" + self.pad + " rw", unit)
            self.assertIn("DevicePolicy=closed", unit)
            with self.assertRaises(FileExistsError):
                render.render(out, "tester", self.pad, Path("/bin/true"))


if __name__ == "__main__":
    unittest.main()
