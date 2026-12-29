#!/bin/bash
# Builds and runs the test of crc.rt.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
V="$ROOT/build/crc_test"; rm -rf "$V"; mkdir -p "$V"
cp "$ROOT/tests/crc/main.rt" "$ROOT/tests/decoder/guard.rt" "$ROOT/rattlezip/src/crc.rt" "$V/"
"$ROOT/scripts/rattle1.sh" crc_test "$V/run" "crc_test=$V/main.rt,core,std" 2>&1 | grep -v "^note: this build" || true
"$V/run"
