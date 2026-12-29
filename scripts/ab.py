#!/usr/bin/env python3
"""Compares rattlezip binaries (or option sets) by wall time, with the runs interleaved.
usage: ab.py [-n RUNS] [-m x|t] [-a "EXTRA ARGS"] ARCHIVE-NAME[,NAME...] BINARY...
A binary may carry options: "bin/rattlezip -j 1"."""
import argparse, os, shutil, statistics, subprocess, time
ap = argparse.ArgumentParser()
ap.add_argument('-n', type=int, default=11); ap.add_argument('-m', default='x')
ap.add_argument('names'); ap.add_argument('tools', nargs='+')
a = ap.parse_args()
OUT = '/dev/shm/rz/ab_out'
for name in a.names.split(','):
    z = f'/dev/shm/rz/zips/{name}.zip'
    times = [[] for _ in a.tools]
    for r in range(a.n):
        for k in range(len(a.tools)):
            k = (k + r) % len(a.tools)
            t = a.tools[k].split()
            shutil.rmtree(OUT, ignore_errors=True)
            cmd = [t[0], a.m, z] + (['-o', OUT] if a.m == 'x' else []) + t[1:]
            s = time.perf_counter(); p = subprocess.run(cmd, capture_output=True); e = time.perf_counter()
            if p.returncode: print('EXIT', p.returncode, cmd, p.stderr[-200:])
            times[k].append((e - s) * 1e3)
    shutil.rmtree(OUT, ignore_errors=True)
    base = statistics.median(times[0])
    for k, t in enumerate(times):
        t.sort()
        print(f'{name:18} {a.m} {a.tools[k][-38:]:38} min {t[0]:7.1f}  quarter {t[len(t) // 4]:7.1f}  median {statistics.median(t):7.1f} ms  {100 * (statistics.median(t) / base - 1):+6.1f}%')
