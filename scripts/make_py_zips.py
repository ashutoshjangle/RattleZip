#!/usr/bin/env python3
"""Makes unusual archives with Python's zipfile (and zlib): make_py_zips.py SILESIA-FOLDER OUTPUT-FOLDER
 - many_small_zip64.zip: 100k small entries (forces ZIP64 EOCD since > 65535 entries)
 - streamed_dd.zip: written to a non-seekable stream => data descriptors (flag bit 3), zip64 extra in locals
 - forced_zip64.zip: every entry with force_zip64 (zip64 extra fields even for small sizes)
"""
import io, os, random, sys, zipfile, zlib
src, Z = sys.argv[1] + '/', sys.argv[2]
words = open(src + 'dickens', 'rb').read()
random.seed(7)

class NoSeek(io.RawIOBase):
    def __init__(self, f): self.f = f
    def writable(self): return True
    def write(self, b): return self.f.write(b)
    def seekable(self): return False
    def tell(self): raise OSError('no tell')

# 1) many small entries
with zipfile.ZipFile(f'{Z}/many_small_zip64.zip', 'w', zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
    for i in range(100_000):
        n = random.choice([0, 5, 50, 500, 2000, 9000])
        off = random.randrange(0, len(words) - n - 1)
        zf.writestr(f'dir{i % 100:03d}/sub{i % 7}/file{i:06d}.txt', words[off:off + n])

# 2) streamed with data descriptors
with open(f'{Z}/streamed_dd.zip', 'wb') as raw:
    with zipfile.ZipFile(NoSeek(raw), 'w', zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for name in sorted(os.listdir(src)):
            with zf.open(name, 'w', force_zip64=True) as w:
                data = open(src + name, 'rb').read()
                for i in range(0, len(data), 1 << 20):
                    w.write(data[i:i + (1 << 20)])
        zf.writestr('stored_entry.bin', os.urandom(1 << 20), compress_type=zipfile.ZIP_STORED)

# 3) force zip64 extras everywhere, mixed methods, level 1
with zipfile.ZipFile(f'{Z}/forced_zip64.zip', 'w', zipfile.ZIP_DEFLATED, compresslevel=1) as zf:
    for name in sorted(os.listdir(src)):
        with zf.open(name, 'w', force_zip64=True) as w:
            w.write(open(src + name, 'rb').read())
    zi = zipfile.ZipInfo('empty.txt'); zf.writestr(zi, b'')
    zi = zipfile.ZipInfo('emptydir/'); zf.writestr(zi, b'')
print('ok')
