#!/bin/bash
# Compiles one Rattle program for a test: rattle1.sh NAME OUTPUT [CRATE=ROOT,DEPS...] NAME=ROOT,core,std,...
# RATTLE=DIR says where Rattle is, as for build.sh.
set -euo pipefail
R="${RATTLE:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/ext/rattle/rattle}"; L=$R/library
name=$1; out=$2; shift 2
exec "$R/build/rattle" build --unproved -O3 --whole-program --no-fallback --threads ${RATTLE_THREADS:-8} --crate-name "$name" --output "$out" \
  --library-crates core,os,access,heap,global,alloc,std "core=$L/core/src/lib.rt" "os=$L/os/src/lib.rt,core" "access=$L/access/src/lib.rt,core,os" \
  "global=$L/global/src/lib.rt,core" "alloc=$L/alloc/src/lib.rt,core,global" "heap=$L/heap/src/lib.rt,core,access,os" \
  "std=$L/std/src/lib.rt,core,access,alloc,global,heap,os" "$@"
