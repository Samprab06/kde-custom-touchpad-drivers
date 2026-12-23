#!/usr/bin/env bash
# Stop tpgd from any terminal, independently of the touchpad and of the daemon's own loop.
#
#   bash stop.sh          1. ask politely (stop file), 2. SIGTERM, 3. SIGKILL the worker.
#                         The worker runs as YOU (it drops root), so no sudo is needed.
#   bash stop.sh --force  additionally stops root-owned tpgd processes (supervisor, outer
#                         timeout) with sudo.
#
# Whatever way tpgd ends, the kernel releases the touchpad grab and deletes the virtual
# touchpad/keyboard/mouse together with any key or finger they held.
set -u

PREFIX="tpgd virtual"
FORCE=0
case "${1:-}" in
    --force) FORCE=1 ;;
    ""|--) ;;
    -h|--help|help) sed -n '2,11p' "$0"; exit 0 ;;
    *) echo "usage: bash stop.sh [--force]" >&2; exit 2 ;;
esac

RT=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
STATE="$RT/tpgd"

is_tpgd() { [ -r "/proc/$1/comm" ] && [ "$(cat "/proc/$1/comm" 2>/dev/null)" = tpgd ]; }
mine() { pgrep -u "$(id -u)" -x tpgd 2>/dev/null; }
any() { pgrep -x tpgd 2>/dev/null; }
virtual_left() { grep -q "Name=\"$PREFIX" /proc/bus/input/devices 2>/dev/null; }
wait_gone() { # $1 = seconds; true when no own tpgd process remains
    local i
    for ((i = 0; i < $1 * 10; i++)); do
        [ -z "$(mine)" ] && return 0
        sleep 0.1
    done
    [ -z "$(mine)" ]
}

if [ -z "$(any)" ]; then
    echo "tpgd is not running."
else
    if [ -d "$STATE" ]; then
        : > "$STATE/stop" 2>/dev/null && echo "1/3 stop requested (stop file)…"
    fi
    if ! wait_gone 3; then
        echo "2/3 sending SIGTERM to the worker…"
        for p in $(mine); do is_tpgd "$p" && kill -TERM "$p" 2>/dev/null; done
        if ! wait_gone 3; then
            echo "3/3 sending SIGKILL (the kernel releases the touchpad immediately)…"
            for p in $(mine); do is_tpgd "$p" && kill -KILL "$p" 2>/dev/null; done
            wait_gone 2
        fi
    fi
    sleep 0.5
    if [ -n "$(any)" ]; then
        if [ "$FORCE" -eq 1 ]; then
            echo "stopping root-owned tpgd processes with sudo…"
            sudo pkill -TERM -x tpgd
            sleep 3
            [ -n "$(any)" ] && sudo pkill -KILL -x tpgd
            sleep 0.5
        else
            echo "root-owned tpgd processes remain (supervisor: it exits by itself within"
            echo "seconds once the worker is gone). If they persist: bash stop.sh --force"
        fi
    fi
fi

rm -f "$STATE/stop" 2>/dev/null
if virtual_left; then
    echo "WARNING: tpgd virtual devices still listed in /proc/bus/input/devices."
    echo "         Run: bash stop.sh --force   (or log out / reboot as a last resort)."
    exit 1
fi
if [ -n "$(any)" ]; then
    echo "WARNING: tpgd processes still running: $(any | tr '\n' ' ')"
    exit 1
fi
echo "OK: tpgd is stopped and no virtual devices remain; the touchpad is GNOME's again."
