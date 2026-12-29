#!/usr/bin/env python3
"""Compare two extracted directory trees.

usage: compare_trees.py REF_DIR TEST_DIR [--mtime] [--mode]

Checks: identical set of relative paths, identical entry types (dir / file / symlink),
byte-identical file contents, identical symlink targets. Optionally mtimes (to the second)
and permission bits. Exit status 0 iff everything checked matches.
"""
import os, stat, sys


def walk(root):
    out = {}
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        rel_dir = os.path.relpath(dirpath, root)
        for name in dirnames + filenames:
            full = os.path.join(dirpath, name)
            rel = os.path.normpath(os.path.join(rel_dir, name))
            out[rel] = os.lstat(full)
    return out


def same_content(a, b, size):
    if size == 0:
        return True
    with open(a, 'rb') as fa, open(b, 'rb') as fb:
        while True:
            x = fa.read(1 << 22)
            y = fb.read(1 << 22)
            if x != y:
                return False
            if not x:
                return True


def kind(st):
    m = st.st_mode
    if stat.S_ISLNK(m):
        return 'link'
    if stat.S_ISDIR(m):
        return 'dir'
    if stat.S_ISREG(m):
        return 'file'
    return 'other'


def main():
    args = [a for a in sys.argv[1:] if not a.startswith('--')]
    flags = {a for a in sys.argv[1:] if a.startswith('--')}
    ref, test = args
    r, t = walk(ref), walk(test)
    problems = []
    for p in sorted(set(r) - set(t)):
        problems.append(f'missing in test: {p}')
    for p in sorted(set(t) - set(r)):
        problems.append(f'extra in test: {p}')
    checked = 0
    for p in sorted(set(r) & set(t)):
        a, b = r[p], t[p]
        ka, kb = kind(a), kind(b)
        if ka != kb:
            problems.append(f'type differs: {p}: {ka} vs {kb}')
            continue
        if ka == 'file':
            if a.st_size != b.st_size:
                problems.append(f'size differs: {p}: {a.st_size} vs {b.st_size}')
            elif not same_content(os.path.join(ref, p), os.path.join(test, p), a.st_size):
                problems.append(f'content differs: {p}')
            checked += 1
        elif ka == 'link':
            la, lb = os.readlink(os.path.join(ref, p)), os.readlink(os.path.join(test, p))
            if la != lb:
                problems.append(f'link target differs: {p}: {la!r} vs {lb!r}')
        if '--mtime' in flags and ka == 'file' and int(a.st_mtime) != int(b.st_mtime):
            problems.append(f'mtime differs: {p}: {int(a.st_mtime)} vs {int(b.st_mtime)}')
        if '--mode' in flags and ka == 'file' and stat.S_IMODE(a.st_mode) != stat.S_IMODE(b.st_mode):
            problems.append(f'mode differs: {p}: {oct(stat.S_IMODE(a.st_mode))} vs {oct(stat.S_IMODE(b.st_mode))}')
    for line in problems[:50]:
        print(line)
    if len(problems) > 50:
        print(f'... and {len(problems) - 50} more')
    print(f'{"OK" if not problems else "MISMATCH"}: {len(r)} entries in ref, {len(t)} in test, '
          f'{checked} files compared, {len(problems)} problems')
    sys.exit(0 if not problems else 1)


if __name__ == '__main__':
    main()
