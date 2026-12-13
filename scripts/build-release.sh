#!/bin/sh
# Build production binaries and separately named VM-test variants.
# Usage: build-release.sh TARGET OUTPUT_DIRECTORY [build-std/jobs/verbosity options]
set -eu
fail() { echo "$*" >&2; exit 2; }
[ "$#" -ge 2 ] || fail 'usage: build-release.sh TARGET OUTPUT_DIRECTORY [build options]'
target=$1
out=$2
shift 2
case "$target" in
    x86_64-unknown-linux-gnu|x86_64-unknown-linux-musl|aarch64-unknown-linux-gnu|riscv64gc-unknown-linux-gnu|aarch64-unknown-linux-musl|riscv64gc-unknown-linux-musl) ;;
    *) fail "Unsupported target: $target";;
esac
# Do not allow extra options to change the target, selected crates, features
# or profiles. In particular, a probe must never become the production init.
validate_options() {
    while [ "$#" -gt 0 ]; do
        case "$1" in
            -Z)
                [ "$#" -ge 2 ] || fail 'Missing -Z argument'
                case "$2" in build-std=core|build-std=core,compiler_builtins|build-std=compiler_builtins,core|build-std-features=compiler-builtins-mem) ;; *) fail "Unsupported -Z option: $2";; esac
                shift;;
            -Zbuild-std=core|-Zbuild-std=core,compiler_builtins|-Zbuild-std=compiler_builtins,core|-Zbuild-std-features=compiler-builtins-mem|-v|-vv|--verbose) ;;
            -j|--jobs)
                [ "$#" -ge 2 ] || fail 'Missing job count'
                case "$2" in ''|*[!0-9]*|0) fail 'Invalid job count';; esac
                shift;;
            *) fail "Unsupported extra Cargo option: $1";;
        esac
        shift
    done
}
validate_options "$@"
# Reject explicit probe cfgs even when supplied as raw rustflags.
case "${RUSTFLAGS:-} ${CARGO_ENCODED_RUSTFLAGS:-}" in
    *panic-probe*|*boot-probe*|*test-fixture*) fail 'Test probe flags are not allowed in production builds';;
esac
mkdir -p "$out"
out=$(cd "$out" && pwd)
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR="$PWD/target"
bin="$CARGO_TARGET_DIR/$target/release"
dest="$out/$target"
work=$(mktemp -d "$out/.build-$target.XXXXXX")
stage="$work/new"
mkdir "$stage"
cleanup() {
    if [ -e "$work/previous" ] && [ ! -e "$dest" ]; then mv "$work/previous" "$dest"; fi
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
# A source archive without Git metadata can still be used for local tests.
source_commit=
source_tree=
source_clean=false
if [ "$(git rev-parse --show-toplevel 2>/dev/null || :)" = "$PWD" ]; then
    source_commit=$(git rev-parse HEAD)
    source_tree=$(git rev-parse HEAD^{tree})
    if git diff --quiet HEAD --; then source_clean=true; fi
fi
cargo build --offline --locked --release --workspace --target "$target" "$@"
for name in yaid yaau yaesh; do
    install -m755 "$bin/$name" "$stage/$name"
done
cargo build --offline --locked --release --target "$target" -p yaid --bin yaid-fixture --features test-fixture "$@"
install -m755 "$bin/yaid-fixture" "$stage/yaid-fixture"
cargo build --offline --locked --release --target "$target" -p yaid --bin yaid --no-default-features "$@"
install -m755 "$bin/yaid" "$stage/yaid-minimal"
cargo build --offline --locked --release --target "$target" -p yaid --bin yaid --features panic-probe "$@"
install -m755 "$bin/yaid" "$stage/yaid-panic-probe"
cargo build --offline --locked --release --target "$target" -p yaid --bin yaid --features boot-probe "$@"
install -m755 "$bin/yaid" "$stage/yaid-boot-probe"
for name in yaid yaau yaesh yaid-fixture yaid-minimal yaid-panic-probe yaid-boot-probe; do
    sh scripts/audit-elf.sh "$stage/$name"
done
# Leave Cargo's ordinary output as the production executable, not a probe.
cargo build --offline --locked --release --workspace --target "$target" "$@"
if [ -n "$source_commit" ]; then
    if [ "$(git rev-parse HEAD)" != "$source_commit" ] || ! git diff --quiet HEAD --; then source_clean=false; fi
fi
python3 - "$stage" "$target" "$source_commit" "$source_tree" "$source_clean" "$@" <<'PY'
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
stage, target, commit, tree, clean, *options = sys.argv[1:]
stage = Path(stage)
info = {
    'target': target, 'source_commit': commit or None, 'source_tree': tree or None,
    'tracked_clean': clean == 'true', 'rustc': subprocess.check_output(['rustc', '-Vv'], text=True).strip(),
    'cargo': subprocess.check_output(['cargo', '-V'], text=True).strip(), 'cargo_options': options,
    'production_features': ['cgroups', 'log-history', 'emergency-shell'],
    'rustflags': {name: os.environ[name] for name in ('RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS',
        'CARGO_TARGET_' + target.upper().replace('-', '_') + '_RUSTFLAGS') if name in os.environ},
    'sha256': {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(stage.iterdir())},
}
(stage/'build-info.json').write_text(json.dumps(info, indent=2, sort_keys=True)+'\n')
PY
# Publish only a complete audited target directory. On failure retain the old one.
if [ -e "$dest" ]; then mv "$dest" "$work/previous"; fi
mv "$stage" "$dest"
