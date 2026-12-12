#!/bin/sh
# Build production binaries and separately named VM-test variants.
# Usage: build-release.sh TARGET OUTPUT_DIRECTORY [extra cargo build options]
set -eu
if [ "$#" -lt 2 ]; then
    echo 'usage: build-release.sh TARGET OUTPUT_DIRECTORY [extra cargo build options]' >&2
    exit 2
fi
target=$1
out=$2
shift 2
case "$target" in
    x86_64-unknown-linux-gnu|x86_64-unknown-linux-musl|aarch64-unknown-linux-gnu|riscv64gc-unknown-linux-gnu|aarch64-unknown-linux-musl|riscv64gc-unknown-linux-musl) ;;
    *) echo "Unsupported target: $target" >&2; exit 2;;
esac
mkdir -p "$out/$target"
out=$(cd "$out/$target" && pwd)
cd "$(dirname "$0")/.."
# Avoid relying on Cargo's configurable output location.
export CARGO_TARGET_DIR="$PWD/target"
bin="$CARGO_TARGET_DIR/$target/release"
# Clear any stale executable from a failed previous invocation by copying only
# after a successful build, and check every staged binary.
cargo build --offline --locked --release --workspace --target "$target" "$@"
for name in yaid yaau yaesh; do
    install -m755 "$bin/$name" "$out/$name"
done
cargo build --offline --locked --release --target "$target" -p yaid --bin yaid-fixture --features test-fixture "$@"
install -m755 "$bin/yaid-fixture" "$out/yaid-fixture"
cargo build --offline --locked --release --target "$target" -p yaid --bin yaid --no-default-features "$@"
install -m755 "$bin/yaid" "$out/yaid-minimal"
cargo build --offline --locked --release --target "$target" -p yaid --bin yaid --features panic-probe "$@"
install -m755 "$bin/yaid" "$out/yaid-panic-probe"
cargo build --offline --locked --release --target "$target" -p yaid --bin yaid --features boot-probe "$@"
install -m755 "$bin/yaid" "$out/yaid-boot-probe"
for name in yaid yaau yaesh yaid-fixture yaid-minimal yaid-panic-probe yaid-boot-probe; do
    sh scripts/audit-elf.sh "$out/$name"
done
# Leave Cargo's ordinary output as the production executable, not a probe.
cargo build --offline --locked --release --workspace --target "$target" "$@"
