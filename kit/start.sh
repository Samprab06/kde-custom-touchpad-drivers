#!/usr/bin/env bash
# tpgd live kit launcher: preflight, preview (dry run) and bounded live trials.
#
# Nothing is installed. The binary is copied to a RAM directory ($XDG_RUNTIME_DIR or /tmp),
# checked against SHA256SUMS, and run with sudo for the current trial only. No settings, services
# or files outside that RAM directory and the log directory are written.
set -euo pipefail

KIT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
PREFIX="tpgd virtual"
MAX_MINUTES=60

say()  { printf '%s\n' "$*"; }
warn() { printf 'WARNING: %s\n' "$*" >&2; }
die()  { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

usage() {
    cat <<'EOF'
Usage: bash start.sh MODE [options]

Modes
  preflight            Read-only checks (sudo). Opens the touchpad read-only and grabs it for a
                       split second to prove nothing else holds it (skip with --no-grab-test).
  preview              Dry run (sudo): reads the touchpad WITHOUT grabbing it, logs what it would
                       do, injects nothing. Default 2 minutes.
  trial                Live trial (sudo): gestures active. Default 10 minutes, max 60.
  help                 This text.

Options (preview / trial)
  --minutes N          Trial length, 1..60.
  --workspace MODE     native (animated, default) | shortcut (keyboard shortcut at lift)
  --volume MODE        pipewire (default) | keys | off
  --disable LIST       comma list: volume,media,playpause,middleclick,workspace,overview
  --invert-workspace   fingers left goes to the workspace on the left
  --no-osd             do not try GNOME's volume bar
  --device PATH        touchpad event device (default: auto, internal touchpad only)
  --verbose            log every router decision
  --force-session      run even if this is not a GNOME Wayland session

Options (preflight)
  --no-grab-test       skip the momentary grab/ungrab

Stopping (any one is enough; they are independent)
  Ctrl+C in this terminal | bash stop.sh (another terminal) | hold 5 fingers on the pad ~1 s |
  the trial timer | the outer timeout | any crash (the kernel releases the touchpad at once).
EOF
}

[ "$#" -ge 1 ] || { usage; exit 2; }
MODE=$1; shift
case "$MODE" in
    preflight|preview|trial) ;;
    help|-h|--help) usage; exit 0 ;;
    *) usage; exit 2 ;;
esac

# --- Basic environment checks -------------------------------------------------------------
[ "$(id -u)" -ne 0 ] || die "run start.sh as your normal desktop user (it calls sudo itself), not as root"
ARCH=$(uname -m)
[ "$ARCH" = x86_64 ] || die "this kit contains an x86_64 binary; this machine is $ARCH"
for tool in sudo sha256sum timeout install; do
    command -v "$tool" >/dev/null 2>&1 || die "required tool '$tool' not found"
done
[ -f "$KIT_DIR/bin/tpgd" ] || die "bin/tpgd missing next to start.sh (extract the whole ZIP)"
[ -f "$KIT_DIR/SHA256SUMS" ] || die "SHA256SUMS missing next to start.sh"

# --- Options -------------------------------------------------------------------------------
MINUTES=""
FORCE_SESSION=0
GRAB_TEST=1
RUN_ARGS=()
while [ "$#" -gt 0 ]; do
    case "$1" in
        --minutes) [ "$#" -ge 2 ] || die "--minutes needs a value"; MINUTES=$2; shift 2 ;;
        --workspace|--volume|--disable|--device)
            [ "$#" -ge 2 ] || die "$1 needs a value"; RUN_ARGS+=("$1" "$2"); shift 2 ;;
        --invert-workspace|--no-osd|--verbose) RUN_ARGS+=("$1"); shift ;;
        --force-session) FORCE_SESSION=1; shift ;;
        --no-grab-test) GRAB_TEST=0; shift ;;
        *) die "unknown option $1 (see: bash start.sh help)" ;;
    esac
done
case "$MODE" in
    preview) DEFAULT_MIN=2 ;;
    *) DEFAULT_MIN=10 ;;
esac
MINUTES=${MINUTES:-$DEFAULT_MIN}
case "$MINUTES" in
    ''|*[!0-9]*) die "--minutes must be a whole number" ;;
esac
[ "$MINUTES" -ge 1 ] && [ "$MINUTES" -le "$MAX_MINUTES" ] || die "--minutes must be 1..$MAX_MINUTES"
SECS=$((MINUTES * 60))

# --- Session -------------------------------------------------------------------------------
SESSION_TYPE=${XDG_SESSION_TYPE:-}
DESKTOP=${XDG_CURRENT_DESKTOP:-}
RT=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
[ -d "$RT" ] || die "no runtime directory $RT: start.sh must run inside your desktop session"
if [ "$SESSION_TYPE" != wayland ] || [[ "${DESKTOP^^}" != *GNOME* ]]; then
    msg="session is '${SESSION_TYPE:-?}' / '${DESKTOP:-?}'; tpgd was designed for GNOME on Wayland"
    if [ "$MODE" = trial ] && [ "$FORCE_SESSION" -ne 1 ]; then
        die "$msg (use --force-session to try anyway)"
    fi
    warn "$msg"
fi

STATE="$RT/tpgd"
if [ -f "$STATE/worker.pid" ]; then
    pid=$(cat "$STATE/worker.pid" 2>/dev/null || true)
    if [ -n "$pid" ] && [ -r "/proc/$pid/comm" ] && [ "$(cat "/proc/$pid/comm")" = tpgd ]; then
        die "tpgd is already running (pid $pid). Stop it first: bash stop.sh"
    fi
fi
if [ "$MODE" != preflight ] && grep -q "Name=\"$PREFIX" /proc/bus/input/devices 2>/dev/null; then
    die "tpgd virtual devices already exist (another instance?). Run: bash stop.sh --force"
fi

# --- Verify and stage the binary in RAM ------------------------------------------------------
( cd "$KIT_DIR" && grep -E '  bin/tpgd$' SHA256SUMS | sha256sum -c --quiet - ) \
    || die "bin/tpgd does not match SHA256SUMS: re-extract the kit"
stage() {
    local dir=$1
    mkdir -p "$dir" && chmod 700 "$dir" || return 1
    install -m 0755 "$KIT_DIR/bin/tpgd" "$dir/tpgd" || return 1
    "$dir/tpgd" --version >/dev/null 2>&1
}
BIN=""
if stage "$RT/tpgd-kit"; then
    BIN="$RT/tpgd-kit/tpgd"
else
    TMPD=$(mktemp -d /tmp/tpgd-kit.XXXXXX)
    stage "$TMPD" && BIN="$TMPD/tpgd" || die "cannot run the staged binary (noexec RAM dirs?)"
fi
( cd "$(dirname "$BIN")" && sha256sum tpgd ) | awk '{print $1}' > "$(dirname "$BIN")/tpgd.sha256"
grep -qF "$(cat "$(dirname "$BIN")/tpgd.sha256")" "$KIT_DIR/SHA256SUMS" \
    || die "staged binary changed while copying"

# --- Logging -------------------------------------------------------------------------------
LOG_DIR=${TPGD_LOG_DIR:-$HOME/tpgd-logs}
mkdir -p "$LOG_DIR"
LOG="$LOG_DIR/tpgd-$MODE-$(date +%Y%m%d-%H%M%S).log"
{
    say "# tpgd kit $MODE $(date -Is)"
    say "# $("$BIN" --version) | $(uname -sr) | $SESSION_TYPE $DESKTOP"
    say "# args: ${RUN_ARGS[*]:-} minutes=$MINUTES"
} >> "$LOG"

say "Log: $LOG"
say "Asking sudo for the touchpad and /dev/uinput (the daemon drops root right after opening them)."
sudo -v || die "sudo is required"

post_check() {
    local rc=$1
    sleep 1
    if pgrep -x tpgd >/dev/null 2>&1; then
        warn "a tpgd process is still running: run 'bash stop.sh --force'"
    fi
    if grep -q "Name=\"$PREFIX" /proc/bus/input/devices 2>/dev/null; then
        warn "tpgd virtual devices still present: run 'bash stop.sh --force'"
    else
        say "Check: no tpgd virtual devices remain; the touchpad belongs to GNOME again."
    fi
    say "Exit code $rc. Log: $LOG"
}

# The tee keeps running through Ctrl+C so the shutdown summary reaches the log.
logged() { ( trap '' INT TERM HUP; exec tee -a "$LOG" ); }

set +e
case "$MODE" in
    preflight)
        args=(preflight --user "$USER" --session-type "${SESSION_TYPE:-unknown}"
              --desktop "${DESKTOP:-unknown}")
        [ "$GRAB_TEST" -eq 1 ] || args+=(--no-grab-test)
        for ((i = 0; i < ${#RUN_ARGS[@]}; i++)); do
            [ "${RUN_ARGS[i]}" = --device ] && args+=(--device "${RUN_ARGS[i+1]}")
        done
        sudo -- timeout --foreground --kill-after=5 60 "$BIN" "${args[@]}" 2>&1 | logged
        rc=${PIPESTATUS[0]}
        say "Exit code $rc. Log: $LOG"
        exit "$rc"
        ;;
    preview)
        say "PREVIEW (dry run) for $MINUTES min: the touchpad is NOT grabbed, nothing is injected."
        sudo -- timeout --foreground --kill-after=10 $((SECS + 15)) \
            "$BIN" run --desktop "${DESKTOP:-generic}" --dry-run --verbose --user "$USER" --trial-secs "$SECS" "${RUN_ARGS[@]}" \
            2>&1 | logged
        rc=${PIPESTATUS[0]}
        ;;
    trial)
        say "LIVE TRIAL for $MINUTES min. Stop: Ctrl+C here, 'bash stop.sh', or hold 5 fingers ~1 s."
        say "Your keyboard and any external mouse are never touched by tpgd."
        sudo -- timeout --foreground --kill-after=10 $((SECS + 20)) \
            "$BIN" run --desktop "${DESKTOP:-generic}" --user "$USER" --trial-secs "$SECS" "${RUN_ARGS[@]}" \
            2>&1 | logged
        rc=${PIPESTATUS[0]}
        ;;
esac
set -e
[ "$rc" -eq 124 ] && warn "the outer timeout had to stop tpgd (it should have stopped itself)"
post_check "$rc" | tee -a "$LOG"
exit "$rc"
