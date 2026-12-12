#!/bin/sh
# Host-side manual verification; no guest dependencies.
set -eu
binary=${1:?usage: scripts/audit-elf.sh PATH_TO_YAID}
readelf -W -h -l -d "$binary"
if readelf -W -l "$binary" | grep -q 'INTERP'; then
    echo 'FAIL: ELF interpreter present' >&2; exit 1
fi
if readelf -W -d "$binary" | grep -q '(NEEDED)'; then
    echo 'FAIL: dynamic dependency present' >&2; exit 1
fi
if readelf -W -l "$binary" | grep -E '^[[:space:]]*(LOAD|GNU_STACK)[[:space:]]' | grep -Eq 'RWE|RW[[:space:]]+E'; then
    echo 'FAIL: writable and executable mapping' >&2; exit 1
fi
if ! readelf -W -l "$binary" | grep -q 'GNU_STACK'; then
    echo 'FAIL: GNU_STACK missing' >&2; exit 1
fi
if readelf -W -l "$binary" | grep 'GNU_STACK' | grep -Eq 'R[[:space:]]*E|RWE|RW[[:space:]]+E'; then
    echo 'FAIL: executable stack' >&2; exit 1
fi
if [ -n "$(nm -u "$binary")" ]; then
    echo 'FAIL: undefined symbols' >&2; nm -u "$binary"; exit 1
fi
if nm "$binary" | grep -Eq '(__rust_alloc|__rg_alloc|__rdl_alloc|__rust_dealloc|__rust_realloc|[[:space:]]malloc$|[[:space:]]calloc$|[[:space:]]realloc$|[[:space:]]free$)'; then
    echo 'FAIL: allocator symbol found' >&2; exit 1
fi
echo 'PASS: static ELF checks (not a runtime or security proof)'
