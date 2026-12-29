#!/usr/bin/env python3
"""Times zip extractors on the same archives, from outside of the process, with the runs of all tools interleaved.

usage: bench.py [--runs N] [--slow-runs N] [--out DIR] [--tools 'A;B'] [--names Z1,Z2] [--mode x|t] [--json FILE]

Each run extracts into a folder that is not there yet (its removal is not timed). It prints the median and the least time of
each tool, and how many times as long as RattleZip it takes. Tools that take more than a second get --slow-runs runs.
--all takes all of the tools below; a tool that isn't there is left out."""
import argparse, json, os, shutil, statistics, subprocess, time

R = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
Z7 = R + '/ext/7zip/CPP/7zip/Bundles/Alone2/b/'
QUIET = ['-y', '-bd', '-bso0', '-bsp0']
TOOLS = {
    'RattleZip': {'x': [R + '/bin/rattlezip', 'x', '{zip}', '-o', '{out}'], 't': [R + '/bin/rattlezip', 't', '{zip}']},
    'RattleZip -j 1': {'x': [R + '/bin/rattlezip', 'x', '{zip}', '-o', '{out}', '-j', '1'], 't': [R + '/bin/rattlezip', 't', '{zip}', '-j', '1']},
    'libdeflate, parallel': {'x': [R + '/proto/target/release/protozip', 'x', '{zip}', '-o', '{out}']},
    'libdeflate, 1 thread': {'x': [R + '/proto/target/release/protozip', 'x', '{zip}', '-o', '{out}', '-j', '1']},
    'ripunzip': {'x': [R + '/tools/ripunzip/bin/ripunzip', '-q', 'unzip-file', '{zip}', '-d', '{out}']},
    '7zz 26.06': {'x': [Z7 + 'g/7zz', 'x', *QUIET, '-o{out}', '{zip}'], 't': [Z7 + 'g/7zz', 't', *QUIET, '{zip}']},
    '7zz -march=native': {'x': [Z7 + 'n/7zz', 'x', *QUIET, '-o{out}', '{zip}'], 't': [Z7 + 'n/7zz', 't', *QUIET, '{zip}']},
    'unzip 6.0': {'x': ['/usr/bin/unzip', '-q', '-o', '{zip}', '-d', '{out}'], 't': ['/usr/bin/unzip', '-tqq', '{zip}']},
    'p7zip 16.02': {'x': ['/usr/bin/7z', 'x', *QUIET, '-o{out}', '{zip}'], 't': ['/usr/bin/7z', 't', *QUIET, '{zip}']},
    'BusyBox 1.30.1': {'x': ['/usr/bin/busybox', 'unzip', '-q', '-o', '{zip}', '-d', '{out}']},
    'Python 3.10 zipfile': {'x': ['/usr/bin/python3', '-I', '-m', 'zipfile', '-e', '{zip}', '{out}']},
    # A command without {out} runs in that folder. CMake's tar is libarchive, as is bsdtar.
    'libarchive 3.6.0': {'x': ['/usr/bin/cmake', '-E', 'tar', 'xf', '{zip}']},
}
# With more than 65,535 entries it extracts them all, but then ends with an error.
MAY_FAIL = {'BusyBox 1.30.1'}
NAMES = 'silesia_zip9,silesia_7z5,silesia_store,enwik9_orig,enwik9_zip1,toolchain_zip6,mixed_zip6,rattle_src_zip6,many_small_zip64'

def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument('--runs', type=int, default=11); a.add_argument('--slow-runs', type=int, default=3); a.add_argument('--out', default='/dev/shm/rz/bench_out')
    a.add_argument('--tools', default='RattleZip;RattleZip -j 1;ripunzip;7zz 26.06;unzip 6.0'); a.add_argument('--all', action='store_true'); a.add_argument('--names', default=NAMES)
    a.add_argument('--mode', default='x'); a.add_argument('--sync', action='store_true', help='write out what is cached before each run'); a.add_argument('--json')
    o = a.parse_args()
    tools = [t for t in (TOOLS if o.all else [t for t in TOOLS if t in o.tools.split(';')]) if o.mode in TOOLS[t] and os.path.exists(TOOLS[t][o.mode][0])]
    results = {}
    for name in o.names.split(','):
        z = f'/dev/shm/rz/zips/{name}.zip'
        times = {t: [] for t in tools}
        for r in range(o.runs):
            for k in range(len(tools)):
                t = tools[(k + r) % len(tools)]
                if r >= o.slow_runs and statistics.median(times[t]) > 1: continue
                shutil.rmtree(o.out, ignore_errors=True)
                if o.sync: subprocess.run(['sync'])
                # Some of the tools want the folder to be there, and it makes no difference to the others.
                if o.mode == 'x': os.makedirs(o.out)
                cmd = [c.replace('{zip}', z).replace('{out}', o.out) for c in TOOLS[t][o.mode]]
                where = None if o.mode == 't' or any('{out}' in c for c in TOOLS[t][o.mode]) else o.out
                s = time.perf_counter(); p = subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, cwd=where); e = time.perf_counter()
                if p.returncode and not (t in MAY_FAIL and p.returncode == 1): raise SystemExit(f'{t} on {name}: exit {p.returncode}: {p.stderr[-300:]}')
                times[t].append(e - s)
        shutil.rmtree(o.out, ignore_errors=True)
        base = statistics.median(times[tools[0]])
        for t in tools:
            m = statistics.median(times[t])
            print(f'{name:18} {t:22} median {m * 1e3:8.1f} ms   least {min(times[t]) * 1e3:8.1f} ms   {m / base:6.1f}x   ({len(times[t])} runs)', flush=True)
        results[name] = times
    if o.json: json.dump(results, open(o.json, 'w'))

if __name__ == '__main__': main()
