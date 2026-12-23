#!/usr/bin/env bash
# Smoke test of the live kit. Safe anywhere: no sudo, never opens /dev/input or /dev/uinput,
# writes nothing outside a temporary directory. Usage: bash smoke-test.sh [path/to/tpgd]
set -u

KIT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
BIN=${1:-$KIT_DIR/bin/tpgd}
PASS=0
FAIL=0
ok()   { PASS=$((PASS + 1)); printf '  [ ok ] %s\n' "$*"; }
bad()  { FAIL=$((FAIL + 1)); printf '  [FAIL] %s\n' "$*"; }
skip() { printf '  [skip] %s\n' "$*"; }

echo "tpgd kit smoke test ($(uname -sm))"

echo "Integrity"
if [ -f "$KIT_DIR/SHA256SUMS" ]; then
    if (cd "$KIT_DIR" && sha256sum -c --quiet SHA256SUMS); then ok "SHA256SUMS verified"
    else bad "SHA256SUMS mismatch"; fi
else
    skip "no SHA256SUMS (running from the source tree?)"
fi
for s in start.sh stop.sh smoke-test.sh; do
    if [ -f "$KIT_DIR/$s" ]; then
        bash -n "$KIT_DIR/$s" && ok "bash -n $s" || bad "bash -n $s"
    fi
done
if ls "$KIT_DIR"/fixtures/*.csv >/dev/null 2>&1 && [ -f "$KIT_DIR/fixtures/MANIFEST.sha256" ]; then
    if (cd "$KIT_DIR/fixtures" && sha256sum -c --quiet MANIFEST.sha256) \
        && [ "$(ls "$KIT_DIR"/fixtures/*.csv | wc -l)" -eq "$(grep -c . "$KIT_DIR/fixtures/MANIFEST.sha256")" ]; then
        ok "only synthetic fixtures present"
    else
        bad "fixtures do not match the synthetic manifest"
    fi
fi

echo "Binary"
[ -f "$BIN" ] || { bad "binary not found: $BIN"; echo "RESULT: FAIL"; exit 1; }
if command -v file >/dev/null 2>&1; then
    info=$(file -b "$BIN")
    case "$info" in
        *"ELF 64-bit LSB"*x86-64*) ok "file: $info" ;;
        *) bad "not an x86-64 ELF: $info" ;;
    esac
else
    skip "file(1) not installed"
fi
if command -v readelf >/dev/null 2>&1; then
    m=$(readelf -h "$BIN" 2>/dev/null | sed -n 's/^ *Machine: *//p')
    [ "$m" = "Advanced Micro Devices X86-64" ] && ok "readelf machine: $m" || bad "readelf machine: ${m:-?}"
else
    skip "readelf not installed (binutils)"
fi
if [ "$(uname -m)" != x86_64 ]; then
    skip "this machine is $(uname -m): cannot execute the x86_64 binary here"
    echo "RESULT: $([ "$FAIL" -eq 0 ] && echo PASS || echo FAIL) (static checks only), $PASS ok, $FAIL failed"
    [ "$FAIL" -eq 0 ]; exit $?
fi

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
cp "$BIN" "$TMP/tpgd" && chmod 755 "$TMP/tpgd"
T="$TMP/tpgd"

echo "Command line"
v=$("$T" --version 2>&1) && ok "--version: $v" || bad "--version"
"$T" --help >/dev/null 2>&1 && ok "--help" || bad "--help"
for sub in list dump preflight run replay; do
    "$T" "$sub" --help >"$TMP/h" 2>&1 && grep -q Usage "$TMP/h" && ok "$sub --help" || bad "$sub --help"
done
# "--help" last: if a bound ever regressed, clap would only print help; nothing can start.
for secs in 0 3601; do
    if "$T" run --trial-secs "$secs" --help >"$TMP/b" 2>&1; then
        bad "accepted --trial-secs $secs"
    elif grep -q 'trial-secs' "$TMP/b"; then
        ok "--trial-secs $secs refused (trials are bounded to 1..3600 s)"
    else
        bad "--trial-secs $secs: unexpected error"; sed 's/^/      /' "$TMP/b"
    fi
done
"$T" run --help | grep -q -- '--no-supervisor' && bad "hidden flag shown" || ok "internal flags hidden"

echo "Preflight without devices (no input device is opened)"
"$T" preflight --no-devices --user "$(id -un)" --session-type "${XDG_SESSION_TYPE:-none}" \
    --desktop "${XDG_CURRENT_DESKTOP:-none}" >"$TMP/pf" 2>&1
rc=$?
if { [ "$rc" -eq 0 ] || [ "$rc" -eq 1 ]; } && grep -q 'skipped (--no-devices)' "$TMP/pf"; then
    ok "preflight --no-devices ran (exit $rc; FAIL lines are expected without root)"
else
    bad "preflight --no-devices (exit $rc)"; sed 's/^/      /' "$TMP/pf"
fi

echo "Replay (synthetic recordings through the full decision pipeline)"
shopt -s nullglob
fx=("$KIT_DIR"/fixtures/synthetic-*.csv "$KIT_DIR"/../fixtures/synthetic/synthetic-*.csv)
[ "${#fx[@]}" -gt 0 ] || bad "no synthetic fixtures found"
for f in "${fx[@]}"; do
    for ws in native shortcut; do
        if "$T" replay --workspace "$ws" "$f" >"$TMP/r" 2>&1; then
            ok "replay $(basename "$f") ($ws): $(grep -o 'invariant violations [0-9]*' "$TMP/r")"
        else
            bad "replay $(basename "$f") ($ws)"; sed 's/^/      /' "$TMP/r"
        fi
    done
done
if [ -f "$KIT_DIR/fixtures/synthetic-escape.csv" ]; then
    "$T" replay --verbose "$KIT_DIR/fixtures/synthetic-escape.csv" 2>&1 | grep -q ESCAPE \
        && ok "5-finger emergency stop recognised in replay" || bad "escape not recognised"
fi

echo
echo "RESULT: $([ "$FAIL" -eq 0 ] && echo PASS || echo FAIL), $PASS ok, $FAIL failed"
[ "$FAIL" -eq 0 ]
