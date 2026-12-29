#!/usr/bin/env python3
"""Damages the directories of small archives at random, and looks for crashes, hangs and files outside of the output folder.

usage: fuzz_directory.py [--tool RATTLEZIP] [-n CASES] [--seed S] [--workers N]"""
import argparse, io, multiprocessing, os, random, shutil, struct, subprocess, sys, zipfile

def bases():
    all = []
    def entry(z, name, data, mode, method, extra=b''):
        i = zipfile.ZipInfo('x', (2021, 3, 4, 5, 6, 8)); i.filename = name; i.create_system = 3; i.external_attr = mode << 16; i.compress_type = method; i.extra = extra
        z.writestr(i, data)
    for kind in range(4):
        b = io.BytesIO()
        with zipfile.ZipFile(b, 'w', allowZip64=True) as z:
            entry(z, 'dir/', b'', 0o040755, 0)
            entry(z, 'dir/a.txt', b'hello ' * 50, 0o100644, 8, struct.pack('<HHBi', 0x5455, 5, 1, 1600000000))
            entry(z, 'dir/sub/b.bin', bytes(range(256)) * 9, 0o100755, 8)
            entry(z, 'l', b'dir/a.txt', 0o120777, 0)
            entry(z, 'stored', b'x' * 700, 0o100600, 0)
            if kind == 1:
                with z.open(zipfile.ZipInfo('big'), 'w', force_zip64=True) as f: f.write(b'y' * 5000)
            if kind == 2:
                for k in range(300): entry(z, 'many/%d/f%d' % (k % 7, k), b'%d' % k, 0o100644, 8)
            if kind == 3: z.comment = b'PK\5\6' + b'c' * 60
        all.append(b.getvalue())
    # One with a ZIP64 end record.
    s = all[1]; e = s.rindex(b'PK\5\6'); n, _, size, off = struct.unpack('<HHII', s[e + 8:e + 20])
    all.append(s[:e] + b'PK\6\6' + struct.pack('<QHHIIQQQQ', 44, 45, 45, 0, 0, n, n, size, off) + b'PK\6\7' + struct.pack('<IQI', 0, e, 1)
               + b'PK\5\6' + struct.pack('<HHHHIIH', 0, 0, 0xffff, 0xffff, 0xffffffff, 0xffffffff, 0))
    return all

VALUES = [b'\0', b'\xff', b'\0\0', b'\xff\xff', b'\xff\xff\xff\xff', b'\0\0\0\0', b'\xff' * 8, b'\x7f' + b'\xff' * 7, b'/', b'..', b'../', b'\\', b'\x80', b'PK\1\2', b'PK\5\6', b'PK\6\7', b'\1\0', b'\0\0\0\x80']

def work(options, w, queue):
    here = '/dev/shm/rz/fuzz_directory/%d' % w; shutil.rmtree(here, ignore_errors=True); os.makedirs(here)
    z, jail = here + '/a.zip', here + '/jail'
    all = bases()
    for i in range(w, options.n, options.workers):
        r = random.Random('%d %d' % (options.seed, i)); s = bytearray(r.choice(all)); start = s.find(b'PK\1\2')
        for _ in range(r.randint(1, 6)):
            at = r.randrange(start, len(s)) if r.random() < 0.85 else r.randrange(len(s)); k = r.randrange(6)
            if k <= 1: s[at] = r.randrange(256)
            elif k <= 3: v = r.choice(VALUES); s[at:at + len(v)] = v
            elif k == 4: del s[at:at + r.randint(1, 40)]
            else: s[at:at] = r.randbytes(r.randint(1, 30))
        open(z, 'wb').write(s)
        problems = []
        for args in (['l', z], ['t', z], ['x', z, '-o', jail + '/out'], ['x', z, '-o', jail + '/out', '-j', '1']):
            shutil.rmtree(jail, ignore_errors=True); os.makedirs(jail)
            try: p = subprocess.run([options.tool] + args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=20)
            except subprocess.TimeoutExpired: problems.append('%s: no end' % args[0]); continue
            if p.returncode not in (0, 1, 2): problems.append('%s: exit %d %s' % (args, p.returncode, p.stdout[-200:]))
            if os.listdir(jail) not in ([], ['out']) or [f for f in os.listdir(here) if f not in ('a.zip', 'jail')]: problems.append('%s: something outside' % args)
            for d, ds, fs in os.walk(jail + '/out'):
                for f in ds + fs:
                    q = os.path.join(d, f)
                    if os.path.islink(q) and not os.path.realpath(q).startswith(jail + '/out'): problems.append('%s: link %s leads out' % (args[0], q))
        if problems: shutil.copy(z, '/dev/shm/rz/fuzz_directory/bad_%d_%d.zip' % (options.seed, i))
        queue.put((i, problems))
    shutil.rmtree(here, ignore_errors=True); queue.put(None)

def main():
    a = argparse.ArgumentParser(); a.add_argument('--tool', default=os.path.dirname(os.path.dirname(os.path.abspath(__file__))) + '/bin/rattlezip'); a.add_argument('-n', type=int, default=4000)
    a.add_argument('--seed', type=int, default=1); a.add_argument('--workers', type=int, default=16); o = a.parse_args()
    q = multiprocessing.Queue(); ps = [multiprocessing.Process(target=work, args=(o, w, q)) for w in range(o.workers)]
    for p in ps: p.start()
    left, n, bad = len(ps), 0, 0
    while left:
        g = q.get()
        if g is None: left -= 1; continue
        n += 1; bad += bool(g[1])
        for p in g[1][:2]:
            if bad < 20: print('case %d: %s' % (g[0], p), flush=True)
    print('%d damaged archives, %d went wrong' % (n, bad)); return 1 if bad else 0

if __name__ == '__main__': sys.exit(main())
