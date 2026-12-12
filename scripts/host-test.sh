#!/bin/sh
# Host tests use std's harness only; the production build remains freestanding.
set -eu
cd "$(dirname "$0")/.."
export RUST_MIN_STACK=${RUST_MIN_STACK:-16777216}
host=$(rustc -vV | sed -n 's/^host: //p')
: "${host:?cannot determine Rust host}"
cc=${CC:-cc}
"$cc" -std=c11 -Wall -Wextra -Werror -fsyntax-only scripts/abi-check.c
printf '%s\n' 'PASS: installed native Linux UAPI layout checks'
# Common tests run once; every production feature combination gets its own daemon tests.
RUSTFLAGS="-C linker=$cc" cargo test --offline --locked --target "$host" --workspace --lib -- --test-threads=1
for features in '' cgroups log-history emergency-shell cgroups,log-history cgroups,emergency-shell log-history,emergency-shell; do
    printf '\nFeatures: %s\n' "${features:-none}"
    if [ -n "$features" ]; then
        set -- --features "$features"
    else
        set --
    fi
    RUSTFLAGS="-C linker=$cc" cargo test --offline --locked --target "$host" -p yaid --no-default-features "$@" --lib -- --test-threads=1
done
