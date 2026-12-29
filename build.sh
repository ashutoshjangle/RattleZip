#!/bin/bash
# Builds RattleZip with the Rattle compiler: ./build.sh [OUTPUT] [extra rattle flags...]
#   RATTLE=DIR   where Rattle is, the folder with build/rattle and library/ in it (default: ext/rattle/rattle)
#   RZ_SRC=DIR   builds another copy of the sources (a folder laid out as rattlezip/)
# The build is unproved (--unproved): the checker proves nothing about this program.
set -euo pipefail
OUT="$(realpath -m "${1:-$(dirname "${BASH_SOURCE[0]}")/bin/rattlezip}")"
shift || true
# The paths of the sources end up in the program, so they are given relative to this folder.
cd "$(dirname "${BASH_SOURCE[0]}")"
R="${RATTLE:-ext/rattle/rattle}"
L="$R/library"
SRC="${RZ_SRC:-rattlezip}"
if [ ! -x "$R/build/rattle" ]; then
  echo "build.sh: no Rattle compiler at $R/build/rattle. The README says how to build it." >&2
  exit 1
fi
mkdir -p "$(dirname "$OUT")"
exec "$R/build/rattle" build --unproved -O3 --whole-program --no-fallback --threads "${RATTLE_THREADS:-24}" \
  --crate-name rattlezip --output "$OUT" \
  --library-crates core,os,access,heap,global,alloc,std \
  "core=$L/core/src/lib.rt" \
  "os=$L/os/src/lib.rt,core" \
  "access=$L/access/src/lib.rt,core,os" \
  "global=$L/global/src/lib.rt,core" \
  "alloc=$L/alloc/src/lib.rt,core,global" \
  "heap=$L/heap/src/lib.rt,core,access,os" \
  "std=$L/std/src/lib.rt,core,access,alloc,global,heap,os" \
  "rzflate=$SRC/rzflate/src/lib.rt,core,std" \
  "rattlezip=$SRC/src/main.rt,core,std,rzflate" \
  "$@"
