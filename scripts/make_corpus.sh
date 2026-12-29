#!/bin/bash
# Makes the test archives: make_corpus.sh [FOLDER], by default corpus/. They end up in FOLDER/zips.
#
# It downloads the Silesia corpus (68 MB) and enwik9 (323 MB), unless they are in FOLDER/raw already. The rest is made
# from Rattle's sources and the Rust toolchain that they pin (both in ext/rattle, see the README) and from random data.
# Needs 7-Zip (built as the README says), zip, unzip, curl, git, rustup, Python 3, and about 6 GB.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
C="$(realpath -m "${1:-$ROOT/corpus}")"
Z="$C/zips"
P="$ROOT/ext/7zip/CPP/7zip/Bundles/Alone2/b/g/7zz"
mkdir -p "$C/raw" "$Z" "$C"/src/{silesia,enwik9,rattle-src,toolchain,mixed}

[ -s "$C/raw/silesia.zip" ] || curl -fsSL -o "$C/raw/silesia.zip" https://sun.aei.polsl.pl/~sdeor/corpus/silesia.zip
[ -s "$C/raw/enwik9.zip" ] || curl -fsSL -o "$C/raw/enwik9.zip" http://mattmahoney.net/dc/enwik9.zip
unzip -oq "$C/raw/silesia.zip" -d "$C/src/silesia"
unzip -oq "$C/raw/enwik9.zip" -d "$C/src/enwik9"
git -C "$ROOT/ext/rattle" archive --format=tar HEAD | tar -x -C "$C/src/rattle-src"
cp -a "$(cd "$ROOT/ext/rattle/antt" && rustc --print sysroot)/." "$C/src/toolchain/"
python3 -I "$ROOT/scripts/make_mixed.py" "$C/src/silesia/dickens" "$C/src/mixed"

rm -f "$Z"/*.zip
cp "$C/raw/enwik9.zip" "$Z/enwik9_orig.zip"
(cd "$C/src/enwik9" && zip -q -1 "$Z/enwik9_zip1.zip" enwik9) &
(cd "$C/src/silesia" && zip -q -r -9 "$Z/silesia_zip9.zip" .) &
(cd "$C/src/silesia" && zip -q -r -0 "$Z/silesia_store.zip" .) &
(cd "$C/src/silesia" && "$P" a -tzip -mx=5 -bd -bso0 "$Z/silesia_7z5.zip" .) &
(cd "$C/src/toolchain" && zip -q -r -6 "$Z/toolchain_zip6.zip" .) &
(cd "$C/src/mixed" && zip -q -r -y -6 "$Z/mixed_zip6.zip" .) &
# Links are followed here, so there are more files in the archive than in the sources.
(cd "$C/src/rattle-src" && zip -q -r -6 "$Z/rattle_src_zip6.zip" .) &
(cd "$C/src/rattle-src" && "$P" a -tzip -mx=9 -bd -bso0 "$Z/rattle_src_7z9.zip" .) &
python3 -I "$ROOT/scripts/make_py_zips.py" "$C/src/silesia" "$Z" &
for job in $(jobs -p); do wait "$job"; done
ls -l "$Z"
