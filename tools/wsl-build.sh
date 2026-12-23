#!/usr/bin/env bash
# Offline, reproducible build + test + package on x86_64 Ubuntu (WSL or native). No sudo.
#
#   tools/wsl-build.sh                 full run: lint, tests, release build, verify, replays, package
#   FIXTURE_DIR=/path tools/wsl-build.sh   also replay the ORIGINAL private recordings (*.csv in
#                                      that directory) for a private report in dist/private/;
#                                      they are never copied into the kit or the source archive.
# Env: ALLOW_NETWORK=1 (drop --offline), MAX_GLIBC (default 2.39), SOURCE_DATE_EPOCH.
# Dependencies come from ./vendor (tools/vendor.sh) or an already-populated cargo cache.
set -euo pipefail
ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"
TARGET=x86_64-unknown-linux-gnu
DIST="$ROOT/dist"
mkdir -p "$DIST"
LOG="$DIST/build-log.txt"
: > "$LOG"
step() { printf '\n=== %s\n' "$*" | tee -a "$LOG"; }
die() { echo "wsl-build: FAIL: $*" | tee -a "$LOG" >&2; exit 1; }

[ "$(id -u)" -ne 0 ] || die "do not build as root"
[ "$(uname -m)" = x86_64 ] || die "host is $(uname -m); this script builds natively on x86_64 only"
command -v cargo >/dev/null || die "cargo not found (install rustup's stable toolchain first)"

CARGO_FLAGS=(--locked)
[ "${ALLOW_NETWORK:-0}" = 1 ] || CARGO_FLAGS+=(--offline)
if [ -d vendor ]; then
    CARGO_FLAGS+=(--config 'source.crates-io.replace-with="vendored-sources"'
                  --config 'source.vendored-sources.directory="vendor"')
fi

step "toolchain"
{ cargo --version; rustc -vV; uname -a; ldd --version 2>&1 | head -1; } | tee "$DIST/build-env.txt" | tee -a "$LOG"
# (no `| grep -q`: with pipefail, grep exiting early can SIGPIPE rustc and fail the check)
[[ "$(rustc -vV)" == *"host: $TARGET"* ]] || die "rustc host is not $TARGET"

step "synthetic fixtures are reproducible"
gen=$(mktemp -d); trap 'rm -rf "$gen"' EXIT
python3 -I tools/gen-synthetic-fixtures.py "$gen" >/dev/null
diff -r "$gen" fixtures/synthetic || die "fixtures/synthetic differs from generator output"
python3 -I tools/check-csv-format.py fixtures/synthetic/*.csv | tee -a "$LOG"

step "script syntax"
for s in kit/*.sh tools/*.sh; do bash -n "$s" || die "bash -n $s"; done

step "rustfmt"
if cargo fmt --version >/dev/null 2>&1; then
    cargo fmt --all -- --check >>"$LOG" 2>&1 \
        && echo "fmt: clean" | tee -a "$LOG" \
        || die "rustfmt differences (run 'cargo fmt --all')"
else
    echo "fmt: rustfmt not installed, skipped" | tee -a "$LOG"
fi

step "clippy (warnings are errors)"
cargo clippy "${CARGO_FLAGS[@]}" --workspace --all-targets -- -D warnings 2>&1 | tee -a "$LOG"
[ "${PIPESTATUS[0]}" -eq 0 ] || die "clippy"

step "tests"
cargo test "${CARGO_FLAGS[@]}" --workspace 2>&1 | tee "$DIST/test-log.txt" | tee -a "$LOG"
[ "${PIPESTATUS[0]}" -eq 0 ] || die "tests"
grep -E '^test result:' "$DIST/test-log.txt" | awk '{p+=$4; f+=$6} END {print "total passed", p, "failed", f}' \
    | tee "$DIST/test-summary.txt" | tee -a "$LOG"

step "release build ($TARGET)"
cargo build "${CARGO_FLAGS[@]}" --release --target "$TARGET" -p tpgd 2>&1 | tee -a "$LOG"
[ "${PIPESTATUS[0]}" -eq 0 ] || die "release build"
BIN="target/$TARGET/release/tpgd"

step "verify binary"
bash tools/verify-binary.sh "$BIN" 2>&1 | tee -a "$LOG"
[ "${PIPESTATUS[0]}" -eq 0 ] || die "binary verification"

step "smoke test (no sudo, no input devices)"
bash kit/smoke-test.sh "$BIN" 2>&1 | tee "$DIST/smoke-test.txt" | tee -a "$LOG"
[ "${PIPESTATUS[0]}" -eq 0 ] || die "smoke test"

if [ -n "${FIXTURE_DIR:-}" ]; then
    step "private replay of original recordings in FIXTURE_DIR (report stays in dist/private)"
    mkdir -p "$DIST/private"; chmod 700 "$DIST/private"
    rep="$DIST/private/replay-original-fixtures.txt"
    : > "$rep"
    n=0; bad=0
    # Top level only (FIXTURE_DIR may be the source root, which also holds fixtures/synthetic).
    while IFS= read -r -d '' f; do
        n=$((n + 1))
        for ws in native shortcut; do
            echo "=== $(basename "$f") --workspace $ws" >> "$rep"
            rc=0
            "$BIN" replay --workspace "$ws" "$f" >> "$rep" 2>&1 || rc=$?
            if [ "$rc" -ne 0 ]; then bad=$((bad + 1)); echo "  ^ exit $rc" >> "$rep"; fi
        done
    done < <(find "$FIXTURE_DIR" -maxdepth 1 -type f -iname '*.csv' -print0 | sort -z)
    echo "original recordings replayed: $n files, $bad runs with invariant violations or errors" | tee -a "$LOG"
    echo "(details: $rep; keep private, do not publish)" | tee -a "$LOG"
fi

step "package"
bash tools/package.sh "$BIN" 2>&1 | tee -a "$LOG"
[ "${PIPESTATUS[0]}" -eq 0 ] || die "packaging"
step "done: artifacts in dist/ (kit ZIP, source archive, SHA256SUMS, logs)"
