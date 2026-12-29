#!/bin/bash
# Builds and runs the decoder test. Usage: run_decoder_test.sh [CASES] [SEEDS...]
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC="${RZ_SRC:-$ROOT/rattlezip}"
mkdir -p "$ROOT/build"
"$ROOT/scripts/rattle1.sh" decoder_test "$ROOT/build/decoder_test" "rzflate=$SRC/rzflate/src/lib.rt,core,std" \
  "decoder_test=$ROOT/tests/decoder/main.rt,core,std,rzflate" 2>&1 | grep -v "^note: this build" || true
cases=${1:-3000}; shift || true
seeds=("$@"); [ ${#seeds[@]} -eq 0 ] && seeds=(1 2 3 4 5 6 7 8)
printf '%s\n' "${seeds[@]}" | xargs -P 16 -I{} "$ROOT/build/decoder_test" "$cases" {}
