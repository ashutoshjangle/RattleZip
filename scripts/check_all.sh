#!/bin/bash
# Extracts every test archive with TOOL and compares the tree with 7-Zip's (contents, types, links, times, modes).
# Also runs TOOL's test command. Usage: [CHECK_OUT=DIR] check_all.sh TOOL [ARCHIVE-NAME...]
set -u
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
tool=$1
shift
zips=/dev/shm/rz/zips
refs=/dev/shm/rz/ref
out=${CHECK_OUT:-/dev/shm/rz/check}
log=$(mktemp -d)
names=("$@")
if [ ${#names[@]} -eq 0 ]; then
    names=(silesia_zip9 silesia_7z5 silesia_store streamed_dd forced_zip64 mixed_zip6 many_small_zip64
           rattle_src_zip6 rattle_src_7z9 toolchain_zip6 enwik9_orig enwik9_zip1)
fi
failed=0
for n in "${names[@]}"; do
    rm -rf "$out"
    start=$(date +%s.%N)
    "$tool" x "$zips/$n.zip" -o "$out" > $log/x 2>&1
    code=$?
    end=$(date +%s.%N)
    if [ $code -ne 0 ]; then
        echo "FAIL $n: extract exit $code"; head -5 $log/x; failed=1; continue
    fi
    if ! python3 -I "$root/scripts/compare_trees.py" "$refs/$n" "$out" --mtime --mode > $log/cmp 2>&1; then
        echo "FAIL $n: trees differ"; head -8 $log/cmp; failed=1; continue
    fi
    "$tool" t "$zips/$n.zip" > $log/t 2>&1
    code=$?
    if [ $code -ne 0 ]; then
        echo "FAIL $n: test exit $code"; head -5 $log/t; failed=1; continue
    fi
    printf "ok   %-18s %6.3fs\n" "$n" "$(echo "$end - $start" | bc)"
done
rm -rf "$out" "$log"
exit $failed
