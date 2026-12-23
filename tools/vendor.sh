#!/usr/bin/env bash
# ONE-TIME ONLINE STEP (only if the orchestrator allows network access): download the exact
# crate versions pinned in Cargo.lock into ./vendor so tools/wsl-build.sh can run fully offline.
# Downloads from crates.io only; uploads nothing. Skip it if ~/.cargo already holds the crates
# (then `cargo fetch --locked` is not needed either).
set -euo pipefail
ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"
cargo vendor --locked vendor > /dev/null
( cd vendor && find . -type f -name '.cargo-checksum.json' | LC_ALL=C sort | xargs sha256sum ) > vendor.sha256
echo "vendored $(ls vendor | wc -l) crates into ./vendor (checksums: vendor.sha256)"
