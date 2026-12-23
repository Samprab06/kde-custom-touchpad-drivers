#!/usr/bin/env python3
"""Check CSV files against the row rules of tpg_core::capture::parse_line (a mirror, used where
no Rust toolchain exists). Exit 1 on the first malformed row.
Run with:  python3 -I tools/check-csv-format.py FILE...
"""
import sys


def check_line(line):
    r = line.rstrip().split(",")
    if len(r) < 3:
        return "short row"
    if not r[0].isdigit():
        return "time"
    kind = r[1]
    if kind == "V":
        float(r[2])
    elif kind == "M":
        pass
    elif kind == "S":
        if not r[2].isdigit():
            return "step"
    elif kind in ("D", "F"):
        if r[2] not in ("0", "1"):
            return "bad flag"
    elif kind == "H":
        if len(r) < 4 or not r[3].isdigit():
            return "count"
        n = int(r[3])
        if n > len(r) - 4:
            return "split reports need reassembly"
        for field in r[4 : 4 + n]:
            a = [int(v) for v in field.split(":")]
            if len(a) != 4 or min(a[1:]) < 0:
                return "missing contact fields"
    else:
        return "unknown row"
    return None


def main():
    bad = 0
    for path in sys.argv[1:]:
        rows = 0
        with open(path) as f:
            for i, line in enumerate(f, 1):
                if not line.strip():
                    continue
                rows += 1
                try:
                    err = check_line(line)
                except ValueError as e:
                    err = str(e)
                if err:
                    print("%s:%d: %s" % (path, i, err))
                    bad += 1
                    break
        print("%s: %d rows %s" % (path, rows, "BAD" if bad else "ok"))
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
