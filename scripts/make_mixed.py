#!/usr/bin/env python3
"""Makes the folder of the "mixed" archive: make_mixed.py TEXT FOLDER. TEXT is where the words come from (Silesia's dickens).
It has 2,000 small texts, 64 MB that can't be compressed, 256 MB of zeros, 200 MB that repeat after each megabyte, links,
empty folders, a deep path, and names with spaces and letters that aren't ASCII."""
import os, random, sys
words = open(sys.argv[1], 'rb').read()
base = sys.argv[2]
random.seed(42)
with open(f'{base}/random64M.bin', 'wb') as f: f.write(os.urandom(64 << 20))
for i in range(2000):
    n = random.choice([0, 1, 2, 10, 100, 1000, 4096, 10000, 65536, 100000])
    off = random.randrange(0, len(words) - n - 1)
    d = f'{base}/small/d{i % 37}/e{i % 5}'
    os.makedirs(d, exist_ok=True)
    with open(f'{d}/f{i}.txt', 'wb') as f: f.write(words[off:off + n])
os.makedirs(f'{base}/empty_dir/nested_empty', exist_ok=True)
os.makedirs(f'{base}/unicode/日本語/ünïcödé', exist_ok=True)
with open(f'{base}/unicode/日本語/ünïcödé/файл.txt', 'wb') as f: f.write(b'hello unicode\n' * 100)
with open(f'{base}/unicode/spaces in name.txt', 'wb') as f: f.write(b'spaces\n')
deep = base + '/deep' + ''.join(f'/level{i}' for i in range(40))
os.makedirs(deep, exist_ok=True)
with open(deep + '/leaf.txt', 'wb') as f: f.write(b'deep leaf\n')
with open(f'{base}/zeros256M.bin', 'wb') as f: f.write(bytes(256 << 20))
with open(f'{base}/repeat200M.txt', 'wb') as f:
    for _ in range(200): f.write(words[:1 << 20])
for link, target in (('link_to_file', 'small/d0/e0/f0.txt'), ('link_to_dir', 'small/d1')):
    if not os.path.lexists(f'{base}/{link}'): os.symlink(target, f'{base}/{link}')
os.chmod(f'{base}/small/d2/e2/f2.txt', 0o755)
os.chmod(f'{base}/small/d3/e3/f3.txt', 0o600)
