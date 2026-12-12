#!/bin/sh
# Usage: check-abi.sh [C compiler (with arguments)]
set -eu
cd "$(dirname "$0")/.."
if [ "$#" -eq 0 ]; then set -- "${CC:-cc}"; fi
"$@" -std=c11 -Wall -Wextra -Werror -fsyntax-only scripts/abi-check.c
