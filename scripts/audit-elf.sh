#!/bin/sh
# Host-side structural checks. Symbol inspection is required, not optional.
set -eu
export LC_ALL=C
binary=${1:?usage: scripts/audit-elf.sh PATH_TO_YAID}
fail() { echo "FAIL: $*" >&2; exit 1; }
headers=$(readelf -W -h "$binary") || fail 'cannot read ELF header'
segments=$(readelf -W -l "$binary") || fail 'cannot read program headers'
dynamic=$(readelf -W -d "$binary") || fail 'cannot read dynamic section'
sections=$(readelf -W -S "$binary") || fail 'cannot read section headers'
printf '%s\n%s\n%s\n' "$headers" "$segments" "$dynamic"
printf '%s\n' "$headers" | grep -Eq 'Class:[[:space:]]+ELF64' || fail 'not ELF64'
printf '%s\n' "$headers" | grep -Eq 'Data:.*little endian' || fail 'not little endian'
printf '%s\n' "$headers" | grep -Eq 'Type:[[:space:]]+EXEC' || fail 'not ET_EXEC'
if printf '%s\n' "$segments" | grep -q 'INTERP'; then fail 'ELF interpreter present'; fi
if printf '%s\n' "$dynamic" | grep -q '(NEEDED)'; then fail 'dynamic dependency present'; fi
if printf '%s\n' "$segments" | grep -E '^[[:space:]]*(LOAD|GNU_STACK)[[:space:]]' | grep -Eq 'RWE|RW[[:space:]]+E'; then fail 'writable and executable mapping'; fi
printf '%s\n' "$segments" | grep -q 'GNU_STACK' || fail 'GNU_STACK missing'
if printf '%s\n' "$segments" | grep 'GNU_STACK' | grep -Eq 'R[[:space:]]*E|RWE|RW[[:space:]]+E'; then fail 'executable stack'; fi
printf '%s\n' "$sections" | grep -Eq '[[:space:]]\.symtab[[:space:]]+SYMTAB' || fail 'symbol table missing (audit before stripping)'
undefined=$(nm -u "$binary") || fail 'cannot inspect undefined symbols'
[ -z "$undefined" ] || { printf '%s\n' "$undefined" >&2; fail 'undefined symbols'; }
symbols=$(nm --defined-only "$binary") || fail 'cannot inspect defined symbols'
printf '%s\n' "$symbols" | grep -Eq '[[:space:]][Tt][[:space:]]+_start$' || fail 'entry symbol missing'
if printf '%s\n' "$symbols" | grep -Eq '(__rust_alloc|__rg_alloc|__rdl_alloc|__rust_dealloc|__rust_realloc|__libc_malloc|[[:space:]](malloc|calloc|realloc|free|aligned_alloc|posix_memalign)$)'; then
    fail 'allocator symbol found'
fi
echo 'PASS: static ELF checks (not a runtime or security proof)'
