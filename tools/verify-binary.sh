#!/usr/bin/env bash
# Refuse anything that is not an x86_64 GNU/Linux ELF executable suitable for Fedora.
# Usage: tools/verify-binary.sh path/to/tpgd    (env MAX_GLIBC, default 2.39)
set -euo pipefail
f=${1:?usage: verify-binary.sh BINARY}
MAX_GLIBC=${MAX_GLIBC:-2.39}
fail() { echo "verify-binary: REJECT $f: $*" >&2; exit 1; }

[ -f "$f" ] || fail "no such file"
command -v file >/dev/null && command -v readelf >/dev/null || fail "need file(1) and readelf (binutils)"

info=$(file -b "$f")
echo "file:    $info"
case "$info" in
    *aarch64*|*ARM*) fail "this is an ARM binary; an x86_64 build is required" ;;
    *"ELF 64-bit LSB"*x86-64*) ;;
    *) fail "not an x86-64 ELF" ;;
esac

hdr=$(readelf -h "$f")
class=$(sed -n 's/^ *Class: *//p' <<<"$hdr")
machine=$(sed -n 's/^ *Machine: *//p' <<<"$hdr")
type=$(sed -n 's/^ *Type: *//p' <<<"$hdr")
echo "readelf: $class, $machine, $type"
[ "$class" = ELF64 ] || fail "class $class"
[ "$machine" = "Advanced Micro Devices X86-64" ] || fail "machine $machine"
case "$type" in EXEC*|DYN*) ;; *) fail "type $type" ;; esac

interp=$(readelf -l "$f" | sed -n 's/.*Requesting program interpreter: \(.*\)]/\1/p')
echo "interp:  ${interp:-none (static)}"
if [ -n "$interp" ] && [ "$interp" != /lib64/ld-linux-x86-64.so.2 ]; then
    fail "unexpected interpreter $interp"
fi

needed=$(readelf -d "$f" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | tr '\n' ' ')
echo "needed:  ${needed:-none}"
for lib in $needed; do
    case "$lib" in
        libc.so.6|libm.so.6|libgcc_s.so.1|ld-linux-x86-64.so.2|libpthread.so.0|libdl.so.2|librt.so.1|libutil.so.1) ;;
        *) fail "depends on $lib (not guaranteed on a Fedora live USB)" ;;
    esac
done

maxg=$(readelf -V "$f" 2>/dev/null | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1 || true)
echo "glibc:   needs ${maxg:-none} (limit $MAX_GLIBC)"
if [ -n "$maxg" ] && [ "$(printf '%s\n%s\n' "$maxg" "$MAX_GLIBC" | sort -V | tail -1)" != "$MAX_GLIBC" ]; then
    fail "requires glibc $maxg, newer than $MAX_GLIBC: build on an older distribution"
fi
echo "verify-binary: OK x86_64-linux-gnu $f"
