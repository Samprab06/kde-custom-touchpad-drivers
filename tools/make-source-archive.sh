#!/usr/bin/env bash
# Deterministic source archive: dist/tpgd-source-<version>.tar.gz
# Contains code, scripts, docs and the synthetic fixtures only. Never target/, dist/, vendor/,
# logs, crates/*/tests/ (real-recording regression tests and their private fixture excerpts),
# or any CSV that is not a listed synthetic fixture.
# Files are staged in a temporary directory on the Linux filesystem with explicit modes
# (scripts 0755, everything else 0644), so a source tree on a metadata-less mount such as WSL's
# /mnt/c (where every file reads as 0777) still yields a clean archive. The tree is not modified.
# Usage: tools/make-source-archive.sh   (env SOURCE_DATE_EPOCH, OUT_DIR)
set -euo pipefail
ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"
VERSION=$(tr -d '\r' < Cargo.toml | sed -n 's/^version = "\(.*\)"/\1/p' | head -1)
[[ "$VERSION" =~ ^[0-9A-Za-z.+-]+$ ]] || { echo "cannot read version" >&2; exit 1; }
EPOCH=${SOURCE_DATE_EPOCH:-1765843200}   # 2025-12-16T00:00:00Z, fixed for reproducibility
OUT_DIR=${OUT_DIR:-$ROOT/dist}
NAME="tpgd-source-$VERSION"
mkdir -p "$OUT_DIR"

paths=(Cargo.toml Cargo.lock LICENSE README.md profiles/fedora.toml packaging/render.py packaging/test_render.py packaging/systemd packaging/rpm crates kit tools fixtures/synthetic)
for p in "${paths[@]}"; do [ -e "$p" ] || { echo "missing $p" >&2; exit 1; }; done

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
list="$work/list"
find "${paths[@]}" -type f ! -path '*/target/*' ! -path 'crates/*/tests/*' \
    ! -name '*.pyc' ! -name '*.log' ! -name '*~' -print | LC_ALL=C sort > "$list"

# Privacy guard: CSVs must be manifest-listed synthetic fixtures with matching hashes.
while IFS= read -r f; do
    case "$f" in
        *.csv|*.CSV)
            case "$f" in fixtures/synthetic/synthetic-*.csv) ;; *) echo "refusing CSV $f" >&2; exit 1 ;; esac
            (cd fixtures/synthetic && grep -E "  $(basename "$f")\$" MANIFEST.sha256 | sha256sum -c --quiet -) \
                || { echo "refusing $f: not the generated synthetic fixture" >&2; exit 1; }
            ;;
        */tests/*|*SWIPE-RESULTS*|*CALIBRATION*|*private*|*REPLAY-RESULTS*)
            echo "refusing private material $f" >&2; exit 1 ;;
    esac
done < "$list"

stage="$work/$NAME"
while IFS= read -r f; do
    case "$f" in *.sh|tools/*.py) m=0755 ;; *) m=0644 ;; esac
    install -D -m "$m" "$f" "$stage/$f"
done < "$list"
find "$stage" -type d -exec chmod 0755 {} +

(cd "$work" && sed "s,^,$NAME/," "$list" \
    | tar --format=gnu --sort=name --mtime="@$EPOCH" --owner=0 --group=0 --numeric-owner \
          --no-recursion -cf - -T - ) \
    | gzip -n -9 > "$OUT_DIR/$NAME.tar.gz"
echo "$OUT_DIR/$NAME.tar.gz ($(wc -l < "$list") files)"
