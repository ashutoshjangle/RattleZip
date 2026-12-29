#!/usr/bin/env python3
"""Summarizes `rattlezip x ... -vv 2> TRACE`: for each large file, when its output was written and how long its writer
waited, and what the threads did. Usage: trace_summary.py TRACE"""
import sys
from collections import defaultdict
spans = []
for line in open(sys.argv[1], errors='replace'):
    p = line.split(None, 5)
    if len(p) == 6 and p[2] == 'us':
        spans.append((int(p[0]) / 1000, int(p[1]) / 1000, p[3], int(p[4]), p[5].strip()))
end = max(s + d for s, d, *_ in spans)
kinds = defaultdict(lambda: [0, 0.0, 0.0])
files = defaultdict(lambda: defaultdict(list))
for s, d, kind, part, name in spans:
    k = kinds[kind]; k[0] += 1; k[1] += d; k[2] = max(k[2], d)
    files[name][kind].append((s, d, part))
print(f"all done at {end:.1f} ms")
for kind, (n, total, most) in sorted(kinds.items()):
    print(f"  {kind:7} {n:6} tasks, {total:8.1f} ms in all, {total / n:7.3f} on average, {most:7.2f} at most")
rows = []
for name, k in files.items():
    if 'write' not in k and 'piece' not in k and 'direct' not in k:
        continue
    w = k.get('write', [])
    busy = sum(d for _, d, _ in w)
    first = min((s for s, _, _ in w), default=0); last = max((s + d for s, d, _ in w), default=0)
    d0 = k.get('direct', [])
    sc = k.get('scout', [])
    pc = k.get('piece', [])
    rows.append((last, f"  {name[-44:]:44} direct {len(d0)} (first {d0[0][1] if d0 else 0:5.1f} ms) scouts {len(sc):3} done {max((s + d for s, d, _ in sc), default=0):6.1f}"
                 f" pieces {len(pc):3} from {min((s for s, _, _ in pc), default=0):6.1f} to {max((s + d for s, d, _ in pc), default=0):6.1f} | writes {len(w):5} from {first:6.1f} to {last:6.1f}, busy {busy:6.1f}, idle {last - first - busy:5.1f}"))
for _, r in sorted(rows, reverse=True)[:14]:
    print(r)
