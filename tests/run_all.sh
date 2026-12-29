#!/bin/bash
# Builds RattleZip and runs all of its tests. It takes a few minutes, and stops at the first failure.
#
# The archives in /dev/shm/rz/zips and 7-Zip's extractions of them in /dev/shm/rz/ref are needed for the first test and
# as data for the stream fuzzer: scripts/setup_ram.sh makes them.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
./build.sh
echo "== All archives, against 7-Zip's extractions"
scripts/check_all.sh "$PWD/bin/rattlezip"
echo "== CRC, against one that goes bit by bit"
tests/run_crc_test.sh
echo "== Decoder, against a simple one, with missing pages around its buffers"
tests/run_decoder_test.sh 3000 $(seq 1 32)
echo "== Broken, hostile and odd archives"
python3 tests/hostile_test.py | tail -1
echo "== Damaged streams, against zlib"
python3 tests/fuzz_streams.py -n 200
python3 tests/fuzz_streams.py -n 400 --small
echo "== Damaged directories"
python3 tests/fuzz_directory.py -n 8000
echo "All tests passed."
