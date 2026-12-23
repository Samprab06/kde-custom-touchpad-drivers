#!/usr/bin/env python3
"""Generate SYNTHETIC GestureLab-format CSVs for replay smoke tests.

No real recording is read or embedded: every row is computed below from fixed geometry.
Output: fixtures/synthetic/synthetic-*.csv and fixtures/synthetic/MANIFEST.sha256.
The packager only admits CSV files listed (with matching hash) in that manifest.

Row format (see crates/tpg-core/src/capture.rs):
  t,V,level            Windows master volume (0..1)
  t,H,scan,count,id:tip:x:y,...   one HID report, x/y in XPS 9530 logical units
Run with:  python3 -I tools/gen-synthetic-fixtures.py [output_dir]
"""
import hashlib
import os
import sys

X_UNITS_PER_MM = 4654 / 149.606
Y_UNITS_PER_MM = 2730 / 88.646


class Csv:
    def __init__(self):
        self.rows = ["0,V,0.5"]
        self.t = 1_000_000

    def report(self, dt_ms, pts):
        self.t += int(dt_ms * 1000)
        fields = [str(self.t), "H", "0", str(len(pts))]
        for cid, x, y in pts:
            fields.append(
                "%d:1:%d:%d" % (cid, round(x * X_UNITS_PER_MM), round(y * Y_UNITS_PER_MM))
            )
        self.rows.append(",".join(fields))

    def gap(self, ms=500):
        self.report(ms, [])

    def text(self):
        return "\n".join(self.rows) + "\n"


def fingers(n, x, y):
    return [(j, x + 15.0 * j, y) for j in range(n)]


def pointer_move(c):
    x = 60.0
    c.report(8, [(0, x, 50.0)])
    for _ in range(40):
        x += 0.6
        c.report(8, [(0, x, 50.0)])
    c.report(8, [])
    c.gap()


def one_finger_tap(c):
    c.report(8, [(0, 70.0, 45.0)])
    c.report(8, [(0, 70.0, 45.0)])
    c.report(40, [])
    c.gap()


def two_finger_scroll(c):
    y = 30.0
    c.report(8, fingers(2, 40.0, y))
    for _ in range(30):
        y += 1.0
        c.report(8, fingers(2, 40.0, y))
    c.report(8, [])
    c.gap()


def three_finger_tap(c):
    c.report(8, fingers(1, 40.0, 40.0))
    c.report(10, fingers(2, 40.0, 40.0))
    c.report(10, fingers(3, 40.0, 40.0))
    for _ in range(10):
        c.report(8, fingers(3, 40.0, 40.0))
    c.report(8, [])
    c.gap()


def three_finger_volume(c, mm_per_frame):
    y = 50.0
    c.report(8, fingers(1, 40.0, y))
    c.report(10, fingers(2, 40.0, y))
    c.report(10, fingers(3, 40.0, y))
    for _ in range(30):
        y += mm_per_frame
        c.report(8, fingers(3, 40.0, y))
    c.report(8, [])
    c.gap()


def four_finger_tap(c):
    c.report(8, fingers(1, 40.0, 40.0))
    c.report(30, fingers(2, 40.0, 40.0))
    c.report(30, fingers(3, 40.0, 40.0))
    c.report(30, fingers(4, 40.0, 40.0))
    for _ in range(12):
        c.report(8, fingers(4, 40.0, 40.0))
    c.report(8, [])
    c.gap()


def four_finger_swipe(c, mm):
    c.report(8, fingers(4, 50.0, 40.0))
    steps = 38
    for i in range(1, steps + 1):
        c.report(8, fingers(4, 50.0 + mm * i / steps, 40.0))
    for _ in range(38):
        c.report(8, fingers(4, 50.0 + mm, 40.0))
    c.report(8, fingers(3, 50.0 + mm, 40.0))
    c.report(8, [])
    c.gap()


def basic():
    c = Csv()
    pointer_move(c)
    one_finger_tap(c)
    two_finger_scroll(c)
    three_finger_tap(c)
    three_finger_volume(c, -0.8)  # fingers up: louder
    three_finger_volume(c, 0.8)  # fingers down: quieter
    four_finger_tap(c)
    four_finger_swipe(c, -34.0)  # long: commits
    four_finger_swipe(c, 22.0)  # short, stopped: cancels
    return c.text()


def escape():
    c = Csv()
    for _ in range(150):
        c.report(8, fingers(5, 10.0, 40.0))
    c.report(8, [])
    c.gap()
    return c.text()


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(
        os.path.dirname(os.path.abspath(__file__)), "..", "fixtures", "synthetic"
    )
    os.makedirs(out, exist_ok=True)
    files = {"synthetic-basic.csv": basic(), "synthetic-escape.csv": escape()}
    lines = []
    for name in sorted(files):
        data = files[name].encode()
        with open(os.path.join(out, name), "wb") as f:
            f.write(data)
        lines.append("%s  %s" % (hashlib.sha256(data).hexdigest(), name))
    with open(os.path.join(out, "MANIFEST.sha256"), "w") as f:
        f.write("\n".join(lines) + "\n")
    print("wrote", ", ".join(sorted(files)), "and MANIFEST.sha256 to", os.path.normpath(out))


if __name__ == "__main__":
    main()
