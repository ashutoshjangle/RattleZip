#!/usr/bin/env python3
"""Breaks large deflate streams at random places, and compares rattlezip with zlib, on one, four and all threads.

usage: fuzz_streams.py [--tool RATTLEZIP] [-n CASES] [--seed S] [--workers N] [--small]

Each case takes real data, compresses it in a random way, and damages the stream (or not). zlib says whether the result is
valid and what it gives. The archive is then made twice: once with a size that is too large, so that a valid stream has to
be reported as "wrong size: N bytes", with zlib's N, and an invalid one as invalid; and, if it is valid, once with the right
size and CRC, so that it has to be extracted to the same bytes. With --small, the streams are small ones, many to an
archive, which take another path through the program."""
import argparse, binascii, multiprocessing, os, random, re, shutil, struct, subprocess, sys, zlib

DATA = '/dev/shm/rz/ref/silesia_zip9'

def damage(r, s):
    s = bytearray(s)
    for _ in range(r.choice((0, 1, 1, 1, 2, 3))):
        if len(s) < 16: break
        at = r.randrange(len(s)) if r.random() < 0.8 else r.randrange(min(len(s), 600))
        n = min(len(s) - at, r.choice((1, 2, 3, 8, 100, 4096)))
        k = r.randrange(9)
        if k <= 2: s[at] ^= 1 << r.randrange(8)
        elif k == 3: s[at:at + n] = r.randbytes(n)
        elif k == 4: del s[at:at + n]
        elif k == 5: s[at:at] = r.randbytes(n)
        elif k == 6: del s[at:]
        elif k == 7: s[at:at + n] = bytes(n)
        else:
            b = r.randrange(len(s)); s[at:at + n] = s[b:b + n]
    return bytes(s)

def reference(s):
    """What zlib makes of a raw stream: its output, or None if it is not valid or not whole."""
    d = zlib.decompressobj(-15)
    try: out = d.decompress(s)
    except zlib.error: return None
    return out if d.eof else None

def archive(entries):
    body, directory = [], []
    at = 0
    for name, packed, size, crc in entries:
        head = struct.pack('<HHHHHIIIHH', 20, 0, 8, 0x6000, 0x5021, crc, len(packed), min(size, 0xffffffff), len(name), 0)
        body += [b'PK\3\4' + head + name, packed]
        directory.append(b'PK\1\2' + struct.pack('<H', 0x314) + head + struct.pack('<HHHII', 0, 0, 0, 0o100644 << 16, at) + name)
        at += 30 + len(name) + len(packed)
    cd = b''.join(directory)
    return b''.join(body) + cd + b'PK\5\6' + struct.pack('<HHHHIIH', 0, 0, len(entries) & 0xffff, len(entries) & 0xffff, len(cd), at, 0)

def make_stream(r, files, small):
    size = int(2 ** r.uniform(0, 17)) if small else r.randrange(5 << 20, 24 << 20)
    data = b''
    while len(data) < size:
        f = r.choice(files); a = r.randrange(len(f)); data += f[a:a + min(size - len(data), r.randrange(1, 4 << 20))]
    c = zlib.compressobj(r.choice((1, 1, 2, 4, 6, 9)), 8, -15, r.randint(1, 9), r.choice((0, 0, 0, 0, 1, 2, 3, 4)))
    out = []
    at = 0
    while at < len(data):
        n = len(data) if r.random() < 0.5 else r.randrange(1, max(2, len(data) // 3))
        out.append(c.compress(data[at:at + n])); at += n
        if at < len(data) and r.random() < 0.5: out.append(c.flush(r.choice((zlib.Z_SYNC_FLUSH, zlib.Z_FULL_FLUSH, zlib.Z_PARTIAL_FLUSH))))
    out.append(c.flush())
    return b''.join(out)

def run(tool, args):
    p = subprocess.run([tool] + args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=120)
    return p.returncode, p.stdout.decode(errors='replace')

def work(options, w, queue):
    files = [open(os.path.join(DATA, f), 'rb').read() for f in sorted(os.listdir(DATA))]
    here = '/dev/shm/rz/fuzz_streams/%d' % w
    os.makedirs(here, exist_ok=True)
    z, out = here + '/a.zip', here + '/out'
    for i in range(w, options.n, options.workers):
        r = random.Random('%d %d' % (options.seed, i))
        streams = [damage(r, make_stream(r, files, options.small)) for _ in range(300 if options.small else 1)]
        want = [reference(s) for s in streams]
        problems = []
        limit = [min(1032 * len(s), 1 << 31 if options.small else 96 << 20) for s in streams]
        open(z, 'wb').write(archive([(b'e%d' % k, s, limit[k], 0) for k, s in enumerate(streams)]))
        for j in (['-j', '1'], ['-j', '4'], []):
            code, text = run(options.tool, ['t', z, '-a'] + j)
            if code < 0: problems.append('signal %d with %s' % (-code, j)); continue
            said = dict(re.findall(r'^rattlezip: e(\d+): (.*)$', text, re.M))
            for k, w0 in enumerate(want):
                got = said.get(str(k), 'nothing')
                if w0 is None: ok = got == 'invalid deflate data' or 'larger than' in got
                else: ok = got.startswith('wrong size: %d bytes' % len(w0)) or (len(w0) == limit[k] and (got == 'CRC mismatch' or got == 'nothing')) or (limit[k] < len(w0) and 'larger' in got)
                if not ok: problems.append('%s: entry %d says "%s", zlib %s' % (j, k, got, 'invalid' if w0 is None else '%d bytes' % len(w0)))
        good = [(b'e%d' % k, s, len(want[k]), binascii.crc32(want[k])) for k, s in enumerate(streams) if want[k] is not None]
        if good:
            open(z, 'wb').write(archive(good))
            for j in (['-j', '1'], []):
                shutil.rmtree(out, ignore_errors=True)
                code, text = run(options.tool, ['x', z, '-o', out] + j)
                if code: problems.append('%s: exit %d for valid data: %s' % (j, code, text[:200]))
                for name, s, size, crc in good:
                    p = os.path.join(out, name.decode())
                    if not os.path.exists(p) or open(p, 'rb').read() != want[int(name[1:])]: problems.append('%s: %s differs' % (j, name)); break
        queue.put((i, len(good), len(streams), problems))
        if problems: shutil.copy(z, '/dev/shm/rz/fuzz_streams/bad_%d_%d.zip' % (options.seed, i))
    queue.put(None)

def main():
    a = argparse.ArgumentParser(); a.add_argument('--tool', default=os.path.dirname(os.path.dirname(os.path.abspath(__file__))) + '/bin/rattlezip'); a.add_argument('-n', type=int, default=100)
    a.add_argument('--seed', type=int, default=1); a.add_argument('--workers', type=int, default=8); a.add_argument('--small', action='store_true')
    options = a.parse_args()
    queue = multiprocessing.Queue()
    ps = [multiprocessing.Process(target=work, args=(options, w, queue)) for w in range(options.workers)]
    for p in ps: p.start()
    left, cases, valid, total, bad = len(ps), 0, 0, 0, 0
    while left:
        got = queue.get()
        if got is None: left -= 1; continue
        i, v, n, problems = got
        cases += 1; valid += v; total += n; bad += bool(problems)
        for p in problems[:4]: print('case %d: %s' % (i, p), flush=True)
    print('%d cases, %d streams, of which zlib takes %d; %d cases went wrong' % (cases, total, valid, bad))
    return 1 if bad else 0

if __name__ == '__main__': sys.exit(main())
