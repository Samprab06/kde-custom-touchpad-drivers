#!/usr/bin/env bash
# Prepare both source archives and build in the checkout. Never install a package.
set -euo pipefail
cd "$(dirname "$0")/.."
top="$PWD/target/rpmbuild"
mkdir -p "$top/SOURCES" "$top/vendor-src/.cargo" dist
OUT_DIR="$top/SOURCES" bash tools/make-source-archive.sh
(
    cargo vendor --locked --versioned-dirs "$top/vendor-src/vendor" >"$top/vendor-src/config.raw"
    cd "$top/vendor-src"
    sed 's|^directory = .*|directory = "vendor"|' config.raw > .cargo/config.toml
    # Collect licenses from the same pinned crate sources used by the build.
    for f in vendor/*/LICENSE*; do
        if [[ -f $f ]]; then
            printf '\n--- %s ---\n' "$f"
            cat "$f"
        fi
    done > THIRD-PARTY-LICENSES
    tar -czf "$top/SOURCES/tpgd-vendor.tar.gz" vendor .cargo/config.toml THIRD-PARTY-LICENSES
)
rpmbuild -ba --define "_topdir $top" --define "_buildhost localhost" "$@" packaging/rpm/tpgd.spec
cp "$top"/RPMS/*/tpgd-*.rpm "$top"/SRPMS/tpgd-*.src.rpm dist/
