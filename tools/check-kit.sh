#!/usr/bin/env bash
# Guard a staged live-kit directory before it is zipped.
#  * the only CSV files allowed are the synthetic fixtures listed in fixtures/MANIFEST.sha256
#  * no private/report material (calibration reports, raw recordings, logs, dumps)
#  * shell scripts parse, and contain no persistent-install or settings-changing commands
#  * the binary passes tools/verify-binary.sh
# Usage: tools/check-kit.sh STAGED_KIT_DIR
set -euo pipefail
HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
K=${1:?usage: check-kit.sh KIT_DIR}
fail() { echo "check-kit: FAIL: $*" >&2; exit 1; }

[ -d "$K" ] || fail "no such directory $K"
[ -x "$K/bin/tpgd" ] || fail "bin/tpgd missing or not executable"
bash "$HERE/verify-binary.sh" "$K/bin/tpgd" >/dev/null

# 1. CSVs: only manifest-listed synthetic fixtures, hashes must match.
man="$K/fixtures/MANIFEST.sha256"
while IFS= read -r -d '' csv; do
    rel=${csv#"$K/"}
    case "$rel" in fixtures/synthetic-*.csv) ;; *) fail "unexpected CSV $rel" ;; esac
    [ -f "$man" ] || fail "CSV present but no fixtures/MANIFEST.sha256"
    want=$(awk -v n="$(basename "$csv")" '$2 == n {print $1}' "$man")
    have=$(sha256sum "$csv" | awk '{print $1}')
    [ -n "$want" ] && [ "$want" = "$have" ] || fail "$rel is not a listed synthetic fixture"
done < <(find "$K" -type f -iname '*.csv' -print0)

# 2. Private or bulky material that must never ship in the live kit.
bad=$(find "$K" -type f \( -iname 'SWIPE-RESULTS*' -o -iname 'CALIBRATION*' -o -iname '*.log' \
      -o -iname '*.pcap' -o -iname '*.evemu' -o -iname '*.etl' -o -iname '*.tsv' -o -iname '*.json' \
      -o -iname '*.xlsx' -o -iname '*recording*' -o -iname '*capture*' \) -print)
[ -z "$bad" ] || fail "private/report material in kit: $bad"
big=$(find "$K" -type f ! -path "$K/bin/tpgd" -size +512k -print)
[ -z "$big" ] || fail "unexpectedly large files: $big"

# 3. Scripts: syntax, and nothing that installs or changes settings persistently.
forbidden='gsettings[[:space:]]+(set|reset)|dconf[[:space:]]+(write|reset|load)|systemctl[[:space:]]+(enable|start|--user)|udevadm|modprobe|crontab|autostart|/etc/|/usr/local/|>>?[[:space:]]*~?/\.(bash|profile|config)|chattr|setcap|chmod[[:space:]]+[ug]?\+s'
for s in "$K"/*.sh; do
    bash -n "$s" || fail "syntax error in $(basename "$s")"
    if grep -q $'\r' "$s"; then fail "CRLF line endings in $(basename "$s")"; fi
    if grep -nE "$forbidden" "$s"; then fail "forbidden command in $(basename "$s")"; fi
done

# 4. Modes: nothing group/world-writable (scripts run next to sudo); scripts + binary 0755.
ww=$(find "$K" -perm /022 -print)
[ -z "$ww" ] || fail "group/world-writable entries: $ww"
for x in bin/tpgd start.sh stop.sh smoke-test.sh; do
    [ "$(stat -c %a "$K/$x")" = 755 ] || fail "$x mode $(stat -c %a "$K/$x"), want 755"
done

# 5. Checksums cover every file.
[ -f "$K/SHA256SUMS" ] || fail "SHA256SUMS missing"
(cd "$K" && sha256sum -c --quiet SHA256SUMS) || fail "SHA256SUMS mismatch"
n_files=$(cd "$K" && find . -type f ! -name SHA256SUMS | wc -l)
n_sums=$(grep -c . "$K/SHA256SUMS")
[ "$n_files" -eq "$n_sums" ] || fail "SHA256SUMS lists $n_sums files, kit has $n_files"
echo "check-kit: OK $K"
