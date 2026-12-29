#!/bin/bash
# Puts the test archives in memory, and 7-Zip's extractions of them beside those, for the tests and benchmarks.
# Needs about 14 GB in /dev/shm. Run it again after a reboot.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
mkdir -p /dev/shm/rz/zips /dev/shm/rz/ref
cp -u "$ROOT"/corpus/zips/*.zip /dev/shm/rz/zips/
for z in /dev/shm/rz/zips/*.zip; do
  n=$(basename "$z" .zip)
  [ -d "/dev/shm/rz/ref/$n" ] || "$ROOT/ext/7zip/CPP/7zip/Bundles/Alone2/b/g/7zz" x -y -bso0 -bsp0 "-o/dev/shm/rz/ref/$n" "$z"
done
