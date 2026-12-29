#!/usr/bin/env python3
"""Tests a zip extractor with archives that are broken, hostile or just unusual.

usage: hostile_test.py [--tool RATTLEZIP] [--work DIR] [--only REGEX] [--workers N] [--list] [--keep]
       hostile_test.py --compare [--only REGEX]      what 7-Zip, unzip and Python's zipfile do with the same archives
       hostile_test.py --stress N [--only REGEX]     run the cases marked for it N times each, many at a time

Every archive is built here, byte by byte where that matters. Each case is extracted with `x` and tested with `t`, on
one thread, on four, and on the default number. An extraction goes into a fresh folder, inside a "jail" that holds other
files: what lies outside of the output folder must be the same afterwards. The exit status, the names, types, contents,
modes and times in the output folder are compared with what the case expects. A signal, a panic or a timeout is a
failure in any case.

It prints one line per case and a count at the end. The exit status is 0 if all cases passed.
"""

import argparse
import collections
import functools
import multiprocessing
import os
import pickle
import random
import re
import resource
import select
import signal
import stat
import struct
import sys
import time
import traceback
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
SEVENZIP = os.path.dirname(HERE) + '/ext/7zip/CPP/7zip/Bundles/Alone2/b/g/7zz'
TIMEOUT = 60

# ---------------------------------------------------------------------------------------------------------------------
# Deflate, written by hand


class Bits:
    """A stream of bits, the lowest of each byte first."""

    def __init__(self):
        self.word, self.count, self.out = 0, 0, bytearray()

    def put(self, value, count):
        self.word |= value << self.count
        self.count += count
        if self.count >= 64:
            take = self.count // 8
            self.out += (self.word & ((1 << 8 * take) - 1)).to_bytes(take, 'little')
            self.word >>= 8 * take
            self.count -= 8 * take

    def align(self):
        if self.count % 8:
            self.put(0, 8 - self.count % 8)

    def length(self):
        """How many bits there are so far."""
        return len(self.out) * 8 + self.count

    def done(self):
        self.align()
        take = self.count // 8
        self.out += self.word.to_bytes(take, 'little')
        self.word, self.count = 0, 0
        return bytes(self.out)


def reverse(value, count):
    out = 0
    for _ in range(count):
        out = out << 1 | value & 1
        value >>= 1
    return out


@functools.lru_cache(maxsize=100)
def codes_of(lengths):
    counts = [0] * 17
    for n in lengths:
        counts[n] += 1
    counts[0] = 0
    code, first = 0, [0] * 17
    for n in range(1, 17):
        code = (code + counts[n - 1]) << 1
        first[n] = code
    out = []
    for n in lengths:
        out.append((reverse(first[n] & ((1 << n) - 1), n), n) if n else None)
        first[n] += 1
    return out


LENGTH_BASES = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195,
                227, 258]
LENGTH_EXTRAS = [0] * 8 + [1] * 4 + [2] * 4 + [3] * 4 + [4] * 4 + [5] * 4 + [0]
DISTANCE_BASES = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073,
                  4097, 6145, 8193, 12289, 16385, 24577]
DISTANCE_EXTRAS = [0, 0, 0, 0] + [k // 2 for k in range(2, 28)]
ORDER = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15]
END = 256

FIXED_LITERALS = [8] * 144 + [9] * 112 + [7] * 24 + [8] * 8
FIXED_DISTANCES = [5] * 32
# Whole codes with every symbol that a dynamic block may have.
ALL_LITERALS = [9] * 60 + [8] * 226
ALL_DISTANCES = [4] * 2 + [5] * 28


def codes(lengths):
    """The canonical code of each symbol, as (bits to put, how many), or None. The lengths need not make a valid code."""
    return codes_of(tuple(lengths))


def symbol_of(bases, number):
    k = len(bases) - 1
    while bases[k] > number:
        k -= 1
    return k


def put_items(b, items, literals, distances):
    """Writes literals (numbers below 256), END, matches (length, distance), ('symbol', s), ('distance', s) and
    ('bits', value, count)."""
    for it in items:
        if isinstance(it, int):
            b.put(*literals[it])
        elif it[0] == 'symbol':
            b.put(*literals[it[1]])
        elif it[0] == 'distance':
            b.put(*distances[it[1]])
        elif it[0] == 'bits':
            b.put(it[1], it[2])
        else:
            length, distance = it
            k = symbol_of(LENGTH_BASES, length)
            b.put(*literals[257 + k])
            b.put(length - LENGTH_BASES[k], LENGTH_EXTRAS[k])
            k = symbol_of(DISTANCE_BASES, distance)
            b.put(*distances[k])
            b.put(distance - DISTANCE_BASES[k], DISTANCE_EXTRAS[k])


def fixed(b, items, last=False, end=True):
    b.put(int(last) | 1 << 1, 3)
    put_items(b, items, codes(FIXED_LITERALS), codes(FIXED_DISTANCES))
    if end:
        put_items(b, [END], codes(FIXED_LITERALS), None)


def dynamic_header(b, literals, distances, last=False, code_lengths=None, runs=None):
    """The header of a dynamic block. The lengths are sent one by one, in codes of four bits, or as `runs` of
    (symbol, extra value, extra bits)."""
    if code_lengths is None:
        code_lengths = [4] * 16 + [0] * 3
    b.put(int(last) | 2 << 1, 3)
    b.put(len(literals) - 257 & 31, 5)
    b.put(len(distances) - 1 & 31, 5)
    count = 19
    while count > 4 and code_lengths[ORDER[count - 1]] == 0:
        count -= 1
    b.put(count - 4, 4)
    for k in range(count):
        b.put(code_lengths[ORDER[k]], 3)
    c = codes(code_lengths)
    if runs is None:
        runs = [(n, 0, 0) for n in literals + distances]
    for symbol, value, bits in runs:
        b.put(*c[symbol])
        b.put(value, bits)


def dynamic(b, items, literals=ALL_LITERALS, distances=ALL_DISTANCES, last=False, end=True, **header):
    dynamic_header(b, literals, distances, last, **header)
    put_items(b, items, codes(literals), codes(distances))
    if end:
        put_items(b, [END], codes(literals), None)


def stored(b, data, last=False, check=None):
    """Stored blocks for the data. `check` replaces the complement of the length."""
    at = 0
    while True:
        part = data[at:at + 65535]
        at += len(part)
        b.put(int(last and at == len(data)), 3)
        b.align()
        b.put(len(part), 16)
        b.put(len(part) ^ 0xffff if check is None else check, 16)
        b.out += b.word.to_bytes(b.count // 8, 'little')
        b.word, b.count = 0, 0
        b.out += part
        if at == len(data):
            break


def stream(*blocks):
    """Bytes of blocks, each a function and its arguments."""
    b = Bits()
    for block in blocks:
        f, args = block[0], block[1:]
        options = {}
        if args and isinstance(args[-1], dict):
            options, args = args[-1], args[:-1]
        f(b, *args, **options)
    return b.done()


def deflate(data, level=6, memory=8, strategy=0, before=b'', flush=zlib.Z_FINISH):
    if before:
        c = zlib.compressobj(level, zlib.DEFLATED, -15, memory, strategy, before[-32768:])
    else:
        c = zlib.compressobj(level, zlib.DEFLATED, -15, memory, strategy)
    return c.compress(data) + c.flush(flush)


def inflate(packed):
    """What zlib makes of a stream: its output, or None if the stream isn't valid or doesn't end."""
    d = zlib.decompressobj(-15)
    try:
        out = d.decompress(packed)
    except zlib.error:
        return None
    return out if d.eof else None


def crc(data):
    return data.crc() if isinstance(data, Blob) else zlib.crc32(data)


# ---------------------------------------------------------------------------------------------------------------------
# Archives

NOON = (2024, 6, 15, 12, 34, 56)


def dos_time(year, month, day, hour, minute, second):
    return (hour << 11 | minute << 5 | second // 2), (year - 1980 << 9 | month << 5 | day)


def local_seconds(*when):
    """The time that a local date and time stand for."""
    return int(time.mktime(tuple(when) + (0, 0, -1)))


def extra(kind, data):
    return struct.pack('<HH', kind, len(data)) + data


def ut_extra(mtime, flags=1):
    return extra(0x5455, struct.pack('<BI', flags, mtime & 0xffffffff))


def ntfs_extra(filetime):
    return extra(0x000a, struct.pack('<IHHQQQ', 0, 1, 24, filetime, filetime, filetime))


def filetime(seconds, hundreds=0):
    return (seconds + 11644473600) * 10**7 + hundreds


REG, DIR, LNK = 0o100000, 0o040000, 0o120000


class E:
    """An entry. The central header says `size`, `packed`, `crc` and so on. The local one says the same, unless it is
    given the same with an `l` before it."""

    def __init__(self, name, data=b'', method=None, raw=None, mode=0o644, kind=REG, **more):
        self.name = name.encode() if isinstance(name, str) else name
        self.data = data
        if method is None:
            method = 0 if raw is None and len(data) < 16 else 8
        self.method = method
        if raw is None:
            raw = deflate(data) if method == 8 else data
        self.raw = raw
        self.crc = crc(data)
        self.size = len(data)
        self.packed = len(raw)
        self.flags = 0
        self.host = 3
        self.made = 30
        self.external = (kind | mode) << 16
        self.time, self.date = dos_time(*NOON)
        self.extra = b''
        self.comment = b''
        self.disk = 0
        self.local = None        # where its local header is, if not where it was put
        self.before = b''        # bytes before its local header
        self.descriptor = b''
        self.wide = None         # whether to use ZIP64 fields; None if needed
        self.signature = b'PK\3\4'
        self.absent = False      # no local header and no data
        for key in ('name', 'method', 'flags', 'crc', 'size', 'packed', 'time', 'date', 'extra'):
            setattr(self, 'l' + key, None)
        for key, value in more.items():
            assert hasattr(self, key), key
            setattr(self, key, value)

    def said(self, key):
        value = getattr(self, 'l' + key)
        return getattr(self, key) if value is None else value

    def local_header(self):
        name, more = self.said('name'), self.lextra if self.lextra is not None else b''
        size, packed = self.said('size'), self.said('packed')
        if self.wide and self.lextra is None:
            more = extra(1, struct.pack('<QQ', size, packed))
            size = packed = 0xffffffff
        return self.signature + struct.pack(
            '<HHHHHIIIHH', 45 if self.wide else 20, self.said('flags'), self.said('method'), self.said('time'),
            self.said('date'), self.said('crc'), min(packed, 0xffffffff), min(size, 0xffffffff), len(name),
            len(more)) + name + more

    def central_header(self, local):
        size, packed, more = self.size, self.packed, self.extra
        if self.wide is not False:
            fields = b''
            if self.wide or size >= 0xffffffff:
                fields, size = fields + struct.pack('<Q', size), 0xffffffff
            if self.wide or packed >= 0xffffffff:
                fields, packed = fields + struct.pack('<Q', packed), 0xffffffff
            if self.wide or local >= 0xffffffff:
                fields, local = fields + struct.pack('<Q', local), 0xffffffff
            if fields:
                more = extra(1, fields) + more
        return b'PK\1\2' + struct.pack(
            '<BBHHHHHIIIHHHHHII', self.made, self.host, 45 if self.wide else 20, self.flags, self.method, self.time,
            self.date, self.crc, packed & 0xffffffff, size & 0xffffffff, len(self.name), len(more), len(self.comment),
            self.disk, 0, self.external, local & 0xffffffff) + self.name + more + self.comment


def folder(name, mode=0o755, **more):
    return E(name, b'', 0, mode=mode, kind=DIR, **more)


def link(name, target, method=0, **more):
    return E(name, target.encode() if isinstance(target, str) else target, method, mode=0o777, kind=LNK, **more)


def end_record(count, size, offset, comment=b'', disk=0, count_here=None, said=None):
    return b'PK\5\6' + struct.pack('<HHHHIIH', disk, disk, (count if count_here is None else count_here) & 0xffff,
                                   count & 0xffff, min(size, 0xffffffff), min(offset, 0xffffffff),
                                   len(comment) if said is None else said) + comment


def wide_record(count, size, offset, rest=b''):
    return b'PK\6\6' + struct.pack('<QHHIIQQQQ', 44 + len(rest), 45, 45, 0, 0, count, count, size, offset) + rest


def wide_locator(offset):
    return b'PK\6\7' + struct.pack('<IQI', 0, offset, 1)


class Archive:
    """The parts of an archive. `bytes` puts them together."""

    def __init__(self, entries, prefix=b'', shifted=False):
        """`prefix` comes before the archive. The offsets count it if they are `shifted`."""
        self.head = [prefix]
        at = len(prefix)
        base = 0 if shifted else len(prefix)
        self.locals = []
        central = []
        for e in entries:
            self.head.append(e.before)
            at += len(e.before)
            self.locals.append(at - base)
            if not e.absent:
                for part in (e.local_header(), e.raw, e.descriptor):
                    self.head.append(part)
                    at += len(part)
            central.append(e.central_header(self.locals[-1] if e.local is None else e.local))
        self.headers = central
        self.central = b''.join(central)
        self.count = len(entries)
        self.offset = at - base
        self.base = base

    def end(self, comment=b'', wide=False, **said):
        count = said.get('count', self.count)
        size = said.get('size', len(self.central))
        offset = said.get('offset', self.offset)
        out = b''
        if wide:
            at = self.offset + len(self.central)
            out = wide_record(count, size, offset) + wide_locator(at)
            count, size, offset = 0xffff, 0xffffffff, 0xffffffff
        return out + end_record(count, size, offset, comment, said=said.get('said'))

    def bytes(self, comment=b'', wide=False, **said):
        return b''.join(self.head) + self.central + self.end(comment, wide, **said)


def zipped(*entries, prefix=b'', shifted=False, comment=b'', wide=False, **said):
    return Archive(entries, prefix, shifted).bytes(comment, wide, **said)


# ---------------------------------------------------------------------------------------------------------------------
# What an output folder should hold


class F:
    """A file."""

    def __init__(self, data=b'', mode=None, mtime=None, nanos=None):
        self.data, self.mode, self.mtime, self.nanos = data, mode, mtime, nanos

    def problem(self, s, name, at):
        if not stat.S_ISREG(s.st_mode):
            return 'is a %s, not a file' % kind_of(s)
        if s.st_size != len(self.data):
            return 'has %d bytes, not %d' % (s.st_size, len(self.data))
        # Only its owner may read it then, and this is a test's folder.
        closed = not s.st_mode & 0o400
        if closed:
            os.chmod(name, 0o600, dir_fd=at)
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=at)
        if closed:
            os.chmod(name, stat.S_IMODE(s.st_mode), dir_fd=at)
        with os.fdopen(fd, 'rb') as f:
            if isinstance(self.data, Blob):
                place = self.data.is_in(f)
                if place is not None:
                    return 'differs from byte %d on' % place
            elif f.read() != self.data:
                return 'has other contents'
        return time_problem(self, s) or mode_problem(self, s)


class D:
    """A folder."""

    def __init__(self, mode=None, mtime=None):
        self.mode, self.mtime, self.nanos = mode, mtime, None

    def problem(self, s, name, at):
        if not stat.S_ISDIR(s.st_mode):
            return 'is a %s, not a folder' % kind_of(s)
        return time_problem(self, s) or mode_problem(self, s)


class L:
    """A link."""

    def __init__(self, target, mtime=None):
        self.target = target.encode() if isinstance(target, str) else target
        self.mode, self.mtime, self.nanos = None, mtime, None

    def problem(self, s, name, at):
        if not stat.S_ISLNK(s.st_mode):
            return 'is a %s, not a link' % kind_of(s)
        target = os.readlink(name, dir_fd=at)
        if target != self.target:
            return 'points to %r, not to %r' % (target, self.target)
        return time_problem(self, s)


class Any:
    """Whatever is there, or nothing: what is left of an entry that failed."""

    def __init__(self, *kinds):
        self.kinds = kinds or ('file',)

    def problem(self, s, name, at):
        return None if kind_of(s) in self.kinds else 'is a ' + kind_of(s)


def kind_of(s):
    for test, name in ((stat.S_ISREG, 'file'), (stat.S_ISDIR, 'folder'), (stat.S_ISLNK, 'link')):
        if test(s.st_mode):
            return name
    return 'special file'


def time_problem(want, s):
    if want.mtime is not None and s.st_mtime_ns // 10**9 != want.mtime:
        return 'has the time %d, not %d' % (s.st_mtime_ns // 10**9, want.mtime)
    if want.nanos is not None and s.st_mtime_ns % 10**9 != want.nanos:
        return 'has %d nanoseconds, not %d' % (s.st_mtime_ns % 10**9, want.nanos)
    return None


def mode_problem(want, s):
    if want.mode is not None and stat.S_IMODE(s.st_mode) != want.mode:
        return 'has the mode %o, not %o' % (stat.S_IMODE(s.st_mode), want.mode)
    return None


def walk(path):
    """Gives (path below, name, descriptor of the folder, lstat) of all there is, however long the paths are."""
    top = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    stack = [(b'', top, sorted(os.fsencode(n) for n in os.listdir(top)))]
    try:
        while stack:
            before, fd, names = stack[-1]
            if not names:
                os.close(fd)
                stack.pop()
                continue
            name = names.pop(0)
            s = os.lstat(name, dir_fd=fd)
            yield before + name, name, fd, s
            if stat.S_ISDIR(s.st_mode):
                if s.st_mode & 0o500 != 0o500:
                    os.chmod(name, 0o700, dir_fd=fd)
                sub = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
                if s.st_mode & 0o500 != 0o500:
                    os.chmod(name, stat.S_IMODE(s.st_mode), dir_fd=fd)
                stack.append((before + name + b'/', sub, sorted(os.fsencode(n) for n in os.listdir(sub))))
    finally:
        for _, fd, _ in stack:
            os.close(fd)


def wipe(path):
    """Removes a tree, whatever its modes are, and however deep it is."""
    if not os.path.lexists(path):
        return
    if os.path.islink(path) or not os.path.isdir(path):
        os.unlink(path)
        return
    os.chmod(path, 0o700)
    top = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    stack = [(None, top, os.listdir(top))]
    while stack:
        name, fd, names = stack[-1]
        if not names:
            os.close(fd)
            stack.pop()
            if stack:
                os.rmdir(name, dir_fd=stack[-1][1])
            continue
        sub = names.pop()
        s = os.lstat(sub, dir_fd=fd)
        if stat.S_ISDIR(s.st_mode):
            if s.st_mode & 0o700 != 0o700:
                os.chmod(sub, 0o700, dir_fd=fd)
            below = os.open(sub, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
            stack.append((sub, below, os.listdir(below)))
        else:
            os.unlink(sub, dir_fd=fd)
    os.rmdir(path)


def compare(path, tree):
    """The problems of the folder at `path`, which should hold what `tree` says and the folders above that."""
    want = {}
    for name, it in tree.items():
        name = name.encode() if isinstance(name, str) else name
        want[name] = it
        while b'/' in name:
            name = name.rsplit(b'/', 1)[0]
            want.setdefault(name, D())
    problems = []
    seen = set()
    for below, name, fd, s in walk(path):
        seen.add(below)
        it = want.get(below)
        if it is None:
            problems.append('%s is there: a %s' % (show(below), kind_of(s)))
        else:
            problem = it.problem(s, name, fd)
            if problem:
                problems.append('%s %s' % (show(below), problem))
    for name in sorted(want):
        if name not in seen and not isinstance(want[name], Any):
            problems.append('%s is missing' % show(name))
    return problems


def show(name):
    text = repr(name)[2:-1]
    return text if len(text) <= 60 else text[:40] + '...(%d bytes)' % len(name)


def snapshot(path):
    """What must not change."""
    out = {}
    for below, name, fd, s in walk(path):
        what = b''
        if stat.S_ISREG(s.st_mode) and s.st_mode & 0o400:
            f = os.open(name, os.O_RDONLY, dir_fd=fd)
            what = os.read(f, 1 << 16)
            os.close(f)
        elif stat.S_ISLNK(s.st_mode):
            what = os.readlink(name, dir_fd=fd)
        out[below] = (s.st_mode, s.st_size, s.st_mtime_ns, s.st_ino, what)
    return out


# ---------------------------------------------------------------------------------------------------------------------
# Running programs


class Ran:
    """How a program ended."""

    def __init__(self, status, seconds, memory, errors, timed_out):
        self.status, self.seconds, self.memory = status, seconds, memory
        self.errors, self.timed_out = errors, timed_out

    def crash(self):
        if self.timed_out:
            return 'did not end within the time'
        if self.status < 0:
            return 'died of signal %d (%s)' % (-self.status, signal.Signals(-self.status).name)
        if b'panicked' in self.errors:
            return 'panicked'
        return None


class Spawner:
    """Starts programs from a small process of its own, so that the peak memory that the kernel reports for them is not
    that of this one."""

    def __init__(self):
        ask, self.ask = os.pipe()
        self.answer, answer = os.pipe()
        self.pid = os.fork()
        if self.pid == 0:
            try:
                os.close(self.ask)
                os.close(self.answer)
                os.setpgid(0, 0)
                with os.fdopen(ask, 'rb') as requests:
                    while True:
                        try:
                            request = pickle.load(requests)
                        except EOFError:
                            break
                        reply = pickle.dumps(Spawner.serve(**request))
                        os.write(answer, struct.pack('<I', len(reply)) + reply)
            finally:
                os._exit(0)
        os.close(ask)
        os.close(answer)

    @staticmethod
    def serve(argv, cwd, errors, umask, limits, timeout, env, ignored, nice, cores):
        start = time.monotonic()
        pid = os.fork()
        if pid == 0:
            try:
                os.setpgid(0, 0)
                os.chdir(cwd)
                os.umask(umask)
                null = os.open('/dev/null', os.O_RDWR)
                out = os.open(errors, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
                os.dup2(null, 0)
                os.dup2(null, 1)
                os.dup2(out, 2)
                os.closerange(3, 64)
                if nice:
                    os.nice(nice)
                if cores:
                    os.sched_setaffinity(0, cores)
                # Python ignores these two, and a program would inherit that.
                for number in (signal.SIGPIPE, signal.SIGXFSZ):
                    signal.signal(number, signal.SIG_DFL)
                for number in ignored:
                    signal.signal(number, signal.SIG_IGN)
                for which, most in limits:
                    resource.setrlimit(which, (most, most))
                os.execve(argv[0], argv, env)
            finally:
                os._exit(127)
        watch = os.pidfd_open(pid)
        poll = select.poll()
        poll.register(watch, select.POLLIN)
        timed_out = not poll.poll(timeout * 1000)
        if timed_out:
            os.killpg(pid, signal.SIGKILL)
        _, status, usage = os.wait4(pid, 0)
        os.close(watch)
        return os.waitstatus_to_exitcode(status), time.monotonic() - start, usage.ru_maxrss * 1024, timed_out

    def run(self, argv, cwd, errors, umask=0o022, limits=(), timeout=TIMEOUT, env=None, ignored=(), nice=0, cores=None):
        """Runs a program with nothing to read, and gives how it ended. Its messages go to the file `errors`."""
        if env is None:
            env = {'PATH': '/usr/bin:/bin', 'LC_ALL': 'C.UTF-8', 'HOME': '/nonexistent'}
        request = pickle.dumps(dict(argv=argv, cwd=cwd, errors=errors, umask=umask, limits=limits, timeout=timeout,
                                    env=env, ignored=ignored, nice=nice, cores=cores))
        view = memoryview(request)
        while view:
            view = view[os.write(self.ask, view):]
        size = struct.unpack('<I', self.read(4))[0]
        status, seconds, memory, timed_out = pickle.loads(self.read(size))
        with open(errors, 'rb') as f:
            text = f.read(1 << 20)
        return Ran(status, seconds, memory, text, timed_out)

    def read(self, count):
        out = b''
        while len(out) < count:
            part = os.read(self.answer, count - len(out))
            if not part:
                raise RuntimeError('the spawner ended')
            out += part
        return out

    def close(self):
        os.close(self.ask)
        os.close(self.answer)


# ---------------------------------------------------------------------------------------------------------------------
# Cases


class Case:
    """An archive, and what should become of it.

    `x` and `t` are the exit statuses (or sets of them), `tree` is what the output folder should hold (None: not
    looked at), and `says` are parts of the messages of `x`. `prepare(out, jail)` fills the output folder before each
    run, and `finish(out, jail)` gives further problems. `memory` is the most that `t` may use, in bytes. `wrap` changes
    the command line. What lies below `elsewhere` may change although it is outside of the output folder."""

    def __init__(self, name, archive, tree=None, x=0, t=None, says=(), prepare=None, finish=None, umask=0o022, args=(),
                 limits=(), ignored=(), memory=None, threads=(1, 4, 0), commands='xt', out='out', env=None,
                 stress=False, timeout=TIMEOUT, wrap=None, elsewhere=None, note=''):
        self.name, self.archive, self.tree = name, archive, tree
        self.x = x if isinstance(x, (set, frozenset)) else {x}
        t = x if t is None else t
        self.t = t if isinstance(t, (set, frozenset)) else {t}
        self.says = (says,) if isinstance(says, bytes) else says
        self.prepare, self.finish, self.umask, self.args = prepare, finish, umask, list(args)
        self.limits, self.ignored, self.memory, self.threads = limits, ignored, memory, threads
        self.commands, self.out, self.env, self.stress, self.timeout = commands, out, env, stress, timeout
        self.wrap, self.elsewhere, self.note = wrap, elsewhere, note


GROUPS = []


def group(f):
    """Marks a function that gives cases."""
    GROUPS.append(f)
    return f


def plain(*entries, umask=0o022):
    """What well-behaved entries should become."""
    tree = {}
    for e in entries:
        kind, mode = e.external >> 16 & 0o170000, e.external >> 16 & 0o777 & ~umask
        mtime = local_seconds(*NOON)
        if kind == LNK:
            tree[e.name] = L(e.data, mtime)
        elif kind == DIR:
            tree[e.name.rstrip(b'/')] = D(mode | 0o700, mtime)
        else:
            tree[e.name] = F(e.data, mode, mtime)
    return tree


class Place:
    """Where one case is run: a folder with the archive, and a jail for each run."""

    def __init__(self, options, name):
        self.path = os.path.join(options.work, re.sub(r'[^A-Za-z0-9_.-]', '_', name))
        self.jail = os.path.join(self.path, 'jail')
        self.errors = os.path.join(self.path, 'errors')
        self.archive = os.path.join(self.path, 'a.zip')
        wipe(self.path)
        os.makedirs(self.path)

    def outside(self):
        return os.path.join(self.jail, 'outside')

    def fresh(self, case):
        """Makes a new jail, and gives the output folder in it."""
        wipe(self.jail)
        out = os.path.join(self.jail, case.out)
        os.makedirs(os.path.join(self.jail, 'outside', 'dir'))
        os.mkdir(os.path.join(self.jail, 'cwd'))
        for name, data in (('secret', b'secret\n'), ('dir/keep', b'keep\n'), ('victim', b'victim\n')):
            with open(os.path.join(self.jail, 'outside', name), 'wb') as f:
                f.write(data)
        for name in ('dir', 'dir/keep', 'secret', 'victim', '.'):
            os.utime(os.path.join(self.jail, 'outside', name), (10**9, 10**9))
        if case.prepare:
            os.mkdir(out)
            case.prepare(out, self.jail)
        return out

    def around(self, out, elsewhere):
        """All of the case's folder that a run must leave alone."""
        inside = os.path.relpath(out, self.path).encode()
        seen = {k: v for k, v in snapshot(self.path).items()
                if k != inside and not k.startswith(inside + b'/') and k != b'errors'}
        if elsewhere:
            seen = {k: v for k, v in seen.items() if k != elsewhere and not k.startswith(elsewhere + b'/')}
        # The folders above the output folder change when that is made.
        while b'/' in inside:
            inside = inside.rsplit(b'/', 1)[0]
            seen.pop(inside, None)
        return seen


def difference(before, after):
    for name in sorted(set(before) | set(after)):
        if name not in after:
            return '%s outside of the output folder is gone' % show(name)
        if name not in before:
            return '%s was made outside of the output folder' % show(name)
        if before[name] != after[name]:
            return '%s outside of the output folder was changed' % show(name)
    return None


def first_lines(errors, count=2):
    lines = errors.decode('utf-8', 'backslashreplace').splitlines()
    return ' | '.join(lines[:count])[:300]


def run_one(spawner, options, case, place, command, threads, nice=0, cores=None):
    """One run of the tool. Gives its problems and how it ended."""
    out = place.fresh(case)
    before = place.around(out, case.elsewhere)
    argv = [options.tool, command, place.archive]
    if command == 'x':
        argv += ['-o', out] + case.args
    if threads:
        argv += ['-j', str(threads)]
    if case.wrap:
        argv = case.wrap(argv, out)
    ran = spawner.run(argv, os.path.join(place.jail, 'cwd'), place.errors, case.umask, case.limits, case.timeout,
                      case.env, case.ignored, nice, cores)
    problems = []
    crash = ran.crash()
    if crash:
        problems.append(crash + (': ' + first_lines(ran.errors) if ran.errors else ''))
        if ran.timed_out:
            return problems, ran
    want = case.x if command == 'x' else case.t
    if not crash and ran.status not in want:
        problems.append('exit status %d, not %s: %s' % (
            ran.status, ' or '.join(map(str, sorted(want))), first_lines(ran.errors)))
    if command == 'x':
        for part in case.says:
            if part not in ran.errors:
                problems.append('does not say %r: %s' % (part, first_lines(ran.errors)))
        if case.tree is not None:
            if os.path.isdir(out):
                problems += compare(out, case.tree)
            elif any(not isinstance(it, Any) for it in case.tree.values()):
                problems.append('there is no output folder')
        if case.finish:
            problems += case.finish(out, place.jail) or []
    elif os.path.lexists(out) and not case.prepare:
        problems.append('`t` made the output folder')
    if case.memory and command == 't' and ran.memory > case.memory:
        problems.append('took %d MB of memory' % (ran.memory >> 20))
    changed = difference(before, place.around(out, case.elsewhere))
    if changed:
        problems.append(changed)
    return problems, ran


def put_archive(case, place):
    if isinstance(case.archive, bytes):
        with open(place.archive, 'wb') as f:
            f.write(case.archive)
    elif isinstance(case.archive, str):
        os.link(case.archive, place.archive)
    elif case.archive is not None:
        with open(place.archive, 'wb') as f:
            for part in case.archive:
                f.write(part)


# ---------------------------------------------------------------------------------------------------------------------
# What other programs do


def other_tools(archive, out):
    script = ('import sys, zipfile\nz = zipfile.ZipFile(sys.argv[1])\nbad = 0\nfor i in z.infolist():\n'
              ' try: z.extract(i, sys.argv[2])\n except Exception as e: print(i.filename[:80], repr(e)[:200], file=sys.stderr); bad = 2\n'
              'sys.exit(bad)')
    return [('7-Zip', [SEVENZIP, 'x', '-y', '-bd', '-bso0', '-bsp0', '-o' + out, archive]),
            ('unzip', ['/usr/bin/unzip', '-o', '-q', archive, '-d', out]),
            ('Python', [sys.executable, '-I', '-c', script, archive, out])]


def compare_case(spawner, options, case):
    place = Place(options, case.name)
    put_archive(case, place)
    lines = ['%s   (expected: exit status %s)%s' % (case.name, sorted(case.x), '  ' + case.note if case.note else '')]
    tools = [('RattleZip', None)] + other_tools(place.archive, None or '')
    for k, (tool, _) in enumerate(tools):
        out = place.fresh(case)
        before = place.around(out, case.elsewhere)
        if k == 0:
            argv = [options.tool, 'x', place.archive, '-o', out] + case.args
        else:
            argv = other_tools(place.archive, out)[k - 1][1]
        env = {'PATH': '/usr/bin:/bin', 'LC_ALL': 'C.UTF-8', 'HOME': place.jail}
        ran = spawner.run(argv, os.path.join(place.jail, 'cwd'), place.errors, case.umask, case.limits, 120, env,
                          case.ignored)
        problems = [ran.crash()] if ran.crash() else []
        if case.tree is not None and os.path.isdir(out):
            problems += compare(out, case.tree)
        changed = difference(before, place.around(out, case.elsewhere))
        if changed:
            problems.append(changed)
        lines.append('    %-9s exit %3d%s' % (tool, ran.status, '' if problems else '  as expected'))
        for problem in problems[:5]:
            lines.append('        ' + problem)
        if len(problems) > 5:
            lines.append('        and %d more' % (len(problems) - 5))
        if ran.errors:
            lines.append('        says: ' + first_lines(ran.errors.strip(), 4))
    if not options.keep:
        wipe(place.path)
    return '\n'.join(lines), True


# ---------------------------------------------------------------------------------------------------------------------
# Large contents


class Blob:
    """Contents that need not be in memory. The parts are bytes, (path, start, size) or (bytes, count) for repeats."""

    def __init__(self, *parts):
        self.parts = []
        for part in parts:
            self.parts += part.parts if isinstance(part, Blob) else [part]

    def __len__(self):
        return sum(len(p) if isinstance(p, bytes) else p[2] if len(p) == 3 else len(p[0]) * p[1] for p in self.parts)

    def chunks(self):
        for p in self.parts:
            if isinstance(p, bytes):
                yield p
            elif len(p) == 3:
                with open(p[0], 'rb') as f:
                    f.seek(p[1])
                    left = p[2]
                    while left:
                        data = f.read(min(left, 1 << 20))
                        assert data, 'the file is too short'
                        left -= len(data)
                        yield data
            elif p[0]:
                each = max(1, (1 << 20) // len(p[0]))
                many, left = p[0] * each, p[1]
                while left >= each:
                    yield many
                    left -= each
                yield p[0] * left

    def crc(self):
        c = 0
        for data in self.chunks():
            c = zlib.crc32(data, c)
        return c

    def is_in(self, f):
        """Whether the file holds just this. Gives None if so, or the first place that differs."""
        at = 0
        for data in self.chunks():
            got = f.read(len(data))
            if got != data:
                return at + next((k for k in range(min(len(got), len(data))) if got[k] != data[k]),
                                 min(len(got), len(data)))
            at += len(data)
        return None if not f.read(1) else at


TEXT_PART = 4 << 20
TEXT_PARTS = 34


def some_text(seed, size):
    """Words in random order. It doesn't repeat, and shrinks to a third."""
    r = random.Random(seed)
    words = [bytes(r.choices(b'etaoinshrdlucmfwypvbgkjqxz', k=r.randint(2, 11))) + b' ' for _ in range(256)]
    out = []
    left = size
    while left > 0:
        part = b''.join([words[k] for k in r.randbytes(1 << 15)])
        out.append(part[:left])
        left -= len(out[-1])
    return b''.join(out)


def make_text(job):
    """Part `k` of the text, and its deflate blocks, which refer to the part before it and end at a whole byte."""
    folder, k = job
    data = some_text(k, TEXT_PART)
    before = some_text(k - 1, TEXT_PART)[-32768:] if k else b''
    packed = deflate(data, 6, before=before, flush=zlib.Z_SYNC_FLUSH)
    with open(os.path.join(folder, 'text%d' % k), 'wb') as f:
        f.write(data)
    with open(os.path.join(folder, 'packed%d' % k), 'wb') as f:
        f.write(packed)


class Text:
    """A text in `TEXT_PARTS` parts, and the blocks of each."""
    folder = None

    @staticmethod
    def make(options):
        Text.folder = os.path.join(options.work, 'text')
        wipe(Text.folder)
        os.makedirs(Text.folder)
        with multiprocessing.Pool(min(17, options.workers * 4)) as pool:
            pool.map(make_text, [(Text.folder, k) for k in range(TEXT_PARTS)], 1)

    @staticmethod
    def plain(first, last):
        return Blob(*[(os.path.join(Text.folder, 'text%d' % k), 0, TEXT_PART) for k in range(first, last)])

    @staticmethod
    def packed(first, last):
        out = []
        for k in range(first, last):
            with open(os.path.join(Text.folder, 'packed%d' % k), 'rb') as f:
                out.append(f.read())
        return b''.join(out)


LAST = b'\3\0'  # an empty block that is the last


def reach(size):
    """Matches that refer to the bytes before in many ways, for places where these are known only later."""
    r = random.Random(size)
    return [(r.randint(3, 258), r.choice([1, 2, 7, 31, 32, 33, 258, 1000, 32767, 32768, r.randint(1, 32768)]))
            for _ in range(size)]


def expand(before, items):
    """What the items give after the bytes `before`."""
    out = bytearray(before)
    for it in items:
        if isinstance(it, int):
            out.append(it)
        else:
            length, distance = it
            for _ in range(length):
                out.append(out[-distance])
    return bytes(out[len(before):])


# ---------------------------------------------------------------------------------------------------------------------
# Names


@group
def names():
    a, b, c, d = b'one', b'two', b'three' * 50, b'four'
    yield Case('names/dotdot', zipped(E('../evil1', a), E('../../evil2', b), E('a/../../evil3', c), E('a/../b', d),
                                      E('a/./c', a), E('./d', b), E('../outside/secret', b'changed')),
               {'evil1': F(a), 'evil2': F(b), 'a/evil3': F(c), 'a/b': F(d), 'a/c': F(a), 'd': F(b),
                'outside/secret': F(b'changed')})
    up = '../' * 40
    yield Case('names/dotdot_deep', zipped(E(up + 'dev/shm/rz/evil', a), E(up + 'tmp/evil', b)),
               {'dev/shm/rz/evil': F(a), 'tmp/evil': F(b)})
    yield Case('names/absolute', zipped(E('/abs1', a), E('//abs2', b), E('/tmp/x/abs3', c), folder('/abs4/')),
               {'abs1': F(a), 'abs2': F(b), 'tmp/x/abs3': F(c), 'abs4': D()})
    dos = dict(host=0, external=0x20)
    yield Case('names/dos_backslash',
               zipped(E('..\\..\\evil1', a, **dos), E('\\abs', b, **dos), E('C:\\x\\y.txt', c, **dos),
                      E('a\\..\\..\\b', d, **dos), E('a\\.\\c', a, **dos), E('..\\outside\\secret', b, **dos),
                      E('dir\\sub\\', b'', 0, host=0, external=0x10), E('dir2\\', b'', 0, host=0, external=0)),
               {'evil1': F(a), 'abs': F(b), 'C:/x/y.txt': F(c), 'a/b': F(d), 'a/c': F(a), 'outside/secret': F(b),
                'dir/sub': D(), 'dir2': D()},
               note='unzip does the same; 7-Zip on Linux keeps backslashes in names')
    yield Case('names/dos_both_slashes', zipped(E('a/b\\..\\..\\..\\c', a, **dos)), {'a/b\\..\\..\\..\\c': F(a)})
    yield Case('names/unix_backslash', zipped(E('..\\..\\evil', a), E('\\abs', b), E('x\\', c)),
               {'..\\..\\evil': F(a), '\\abs': F(b), 'x\\': F(c)})
    yield Case('names/empty_parts', zipped(E('a//b', a), E('a///c//d', b), E('/////e', c), folder('f//'),
                                           E('g/.//h', d)),
               {'a/b': F(a), 'a/c/d': F(b), 'e': F(c), 'f': D(), 'g/h': F(d)})
    odd = [b'...', b'....', b'.hidden', b'..a', b'a..', b'. ', b'.. ', b' ', b'x/...', b'x/ /y', b'-rf', b'--', b'~',
           b'$(touch evil)', b'`touch evil`', b'a;b', b'*', b'new\nline', b'\r', b'\x01\x02\x1b[31m\x7f', b'\xff\xfe',
           b'\xc3\x28', b'caf\xc3\xa9', b'caf\x82', b'"', b"'", b'con', b'nul:', b'c:x', b'%s%n%x', b'A', b'a.TXT']
    yield Case('names/odd_bytes', zipped(*(E(n, n * 3) for n in odd)), {n: F(n * 3) for n in odd})
    yield Case('names/utf8_flag', zipped(*(E(n, n * 3, flags=0x800) for n in odd)), {n: F(n * 3) for n in odd})
    yield Case('names/only_dots', zipped(E('.', a), E('..', b), E('../..', c), E('/..', d), E('ok', a)),
               {'ok': F(a)}, x=2, t=2, says=b'4 of 5')
    yield Case('names/only_dots_folders', zipped(folder('./'), folder('../'), folder('/../../'), E('ok', a)),
               {'ok': F(a)})
    yield Case('names/only_slashes', zipped(folder('/'), folder('//'), folder('/' * 1000),
                                            E('\\', b'', 0, host=0, external=0x10), E('ok', a)), {'ok': F(a)})
    yield Case('names/empty', zipped(E('', a), E('ok', b)), {'ok': F(b)}, x=2)
    yield Case('names/empty_folder', zipped(folder(''), E('ok', b)), {'ok': F(b)})
    yield Case('names/zero_byte', zipped(E(b'a\0b', a), E(b'\0', b), E(b'nul\0/../../evil', c), E(b'../\0x', d),
                                         E(b'a\0c', a), folder(b'dir\0/')),
               {'a_b': F(a), '_': F(b), 'nul_/evil': F(c), '_x': F(d), 'a_c': F(a), 'dir_': D()},
               note='7-Zip and Python cut names at the zero byte')
    yield Case('names/zero_byte_dos', zipped(E(b'..\0\\..\\x', a, **dos)), {'.._/x': F(a)})


@group
def long_names():
    a, b = b'data of a', b'b' * 100
    yield Case('long_names/part_of_255', zipped(E('x' * 255, a), E('d' * 255 + '/' + 'y' * 255, b)),
               {'x' * 255: F(a), 'd' * 255 + '/' + 'y' * 255: F(b)})
    yield Case('long_names/part_of_256', zipped(E('x' * 256, a), E('d' * 256 + '/y', b), folder('e' * 256 + '/'),
                                                E('ok', b), E('sub/' + 'z' * 300, a)),
               {'ok': F(b), 'sub': Any('folder')}, x=2, t=0, says=b'4 of 5')
    # The kernel takes 4095 bytes and a zero.
    longest = 'dir/' * 1000 + 'f' * 95
    yield Case('long_names/path_of_4095', zipped(E(longest, a), E('ok', b)), {longest: F(a), 'ok': F(b)})
    longer = 'dir/' * 1000 + 'f' * 96
    yield Case('long_names/path_of_4096', zipped(E(longer, a), E('ok', b)), None, x=2, t=0, says=b'1 of 2',
               note='nobody can make such a file with one call')
    deep = 'd/' * 2000 + 'f'
    yield Case('long_names/deep', zipped(E(deep, a), E('d/' * 1999 + 'g', b)), {deep: F(a), 'd/' * 1999 + 'g': F(b)})
    yield Case('long_names/65535_bytes',
               zipped(E('a/' * 32767 + 'b', a), E('x' * 65535, b), E('/' * 65535, b''), E('../' * 21845, b''),
                      E(b'\0' * 65535, b), E('ok', b)),
               {'ok': F(b)}, x=2, t=0, says=b'3 of 6')
    yield Case('long_names/65535_slashes_then_name', zipped(E('/' * 65534 + 'b', a), E('../' * 21844 + 'c', b)),
               {'b': F(a), 'c': F(b)})
    many = [E('p' * k, b'%d' % k) for k in range(1, 256)]
    yield Case('long_names/all_lengths', zipped(*many), {e.name: F(e.data) for e in many})


# ---------------------------------------------------------------------------------------------------------------------
# Names that come more than once


@group
def duplicates():
    a, b, c = b'first', b'second' * 1000, b'third'
    r = random.Random(1)
    yield Case('duplicates/two', zipped(E('x', b), E('x', a)), {'x': F(a)}, stress=True)
    yield Case('duplicates/two_longer', zipped(E('x', a), E('x', b)), {'x': F(b)}, stress=True)
    yield Case('duplicates/modes', zipped(E('x', a, mode=0o755), E('x', a, mode=0o600)), {'x': F(a, 0o600)})
    many = [E('x', r.randbytes(r.randrange(20000))) for _ in range(300)]
    yield Case('duplicates/three_hundred', zipped(*many), {'x': F(many[-1].data)}, stress=True)
    many = [E('d%d/f%d' % (k % 5, k % 40), b'%d ' % k * r.randrange(1, 3000)) for k in range(4000)]
    yield Case('duplicates/forty_names', zipped(*many), {e.name: F(e.data) for e in many}, stress=True)
    yield Case('duplicates/other_spelling', zipped(E('a/b', a), E('a//b', b), E('./a/./b', c)), {'a/b': F(c)})
    yield Case('duplicates/other_spelling_2', zipped(E('../a/b', c), E('a\\b', b, host=0), E('/a/b', a)), {'a/b': F(a)})
    big = deflate(b'0123456789abcdef' * 40000)
    data = b'0123456789abcdef' * 40000
    yield Case('duplicates/large_then_small', zipped(E('x', data, 8, big), E('x', a)), {'x': F(a)}, stress=True)
    yield Case('duplicates/small_then_large', zipped(E('x', a), E('x', data, 8, big)), {'x': F(data)}, stress=True)
    yield Case('duplicates/failed_last', zipped(E('x', a), E('x', b, flags=1)), {'x': Any()}, x=2,
               note='the last one is encrypted')
    yield Case('duplicates/bad_crc_last', zipped(E('x', a), E('x', b, crc=1)), {'x': F(b)}, x=2)
    # Which of their modes and times it gets is open: to tell would take a look at all names, also in good archives.
    yield Case('duplicates/folders', zipped(folder('d/', 0o755), E('d/f', a), folder('d/', 0o700)),
               {'d': D(None, local_seconds(*NOON)), 'd/f': F(a)}, stress=True)
    yield Case('duplicates/folders_2', zipped(*[folder('d/', 0o711 + (k & 1)) for k in range(200)] +
                                              [folder('d/', 0o750)]), {'d': D()}, stress=True)
    yield Case('duplicates/link_then_file', zipped(link('x', 'y'), E('x', a), E('y', b)), {'x': F(a), 'y': F(b)})
    yield Case('duplicates/file_then_link', zipped(E('x', a), link('x', 'y'), E('y', b)), {'x': L('y'), 'y': F(b)})
    yield Case('duplicates/links', zipped(link('x', 'a'), link('x', 'b'), link('x', 'c')), {'x': L('c')})
    # The same name for a file and a folder: both can't be. What is there must not depend on the threads. The folder
    # stays if something is in it, or if its entry is the last one with the name.
    yield Case('duplicates/file_then_folder', zipped(E('x', a), folder('x/', 0o711), E('ok', c)),
               {'x': D(0o711, local_seconds(*NOON)), 'ok': F(c)}, x=2, t=0, stress=True,
               note='7-Zip, unzip and Python keep the file, and give an error too')
    yield Case('duplicates/folder_then_file', zipped(folder('x/'), E('x', a), E('ok', c)),
               {'x': F(a), 'ok': F(c)}, stress=True, note='7-Zip does the same, unzip and Python give an error')
    yield Case('duplicates/folder_file_below', zipped(folder('x/'), E('x', a), E('x/y', b), E('ok', c)),
               {'x/y': F(b), 'ok': F(c)}, x=2, t=0, stress=True, says=b'1 of 4')
    yield Case('duplicates/deep_file_then_below', zipped(E('p/q/x', a), E('p/q/x/y/z/f', b), E('p/q/x/y/z', a),
                                                         folder('p/q/x/y/w/'), E('p/q/x/y/w', a), E('ok', c)),
               {'p/q/x/y/z/f': F(b), 'p/q/x/y/w': F(a), 'ok': F(c)}, x=2, t=0, stress=True, says=b'2 of 6')
    turns = [E('t/%d' % (k % 50), b'%d' % k) if k % 3 else folder('t/%d/' % (k % 50)) for k in range(600)]
    want = {}
    for e in turns:
        want[e.name.rstrip(b'/')] = D() if e.name.endswith(b'/') else F(e.data)
    yield Case('duplicates/files_and_folders_in_turns', zipped(*turns), want, x=2, t=0, stress=True)
    clash = [e for k in range(400) for e in (E('c%d' % k, b'%d' % k), E('c%d/f' % k, b'%d' % k))]
    random.Random(8).shuffle(clash)
    yield Case('duplicates/four_hundred_clashes', zipped(*clash), {'c%d/f' % k: F(b'%d' % k) for k in range(400)},
               x=2, t=0, stress=True, says=b'400 of 800')
    yield Case('duplicates/file_then_below', zipped(E('x', a), E('x/y', b), E('ok', c)),
               {'x/y': F(b), 'ok': F(c)}, x=2, t=0, stress=True)
    yield Case('duplicates/below_then_file', zipped(E('x/y', b), E('x', a), E('ok', c)),
               {'x/y': F(b), 'ok': F(c)}, x=2, t=0, stress=True)
    yield Case('duplicates/large_file_then_below', zipped(E('x', data, 8, big), E('x/y', b), E('ok', c)),
               {'x/y': F(b), 'ok': F(c)}, x=2, t=0, stress=True)
    same = E('x', a)
    again = E('y', a, absent=True, local=0)
    yield Case('duplicates/one_local_header', zipped(same, again), {'x': F(a), 'y': F(a)},
               note='two central headers for one local header')


# ---------------------------------------------------------------------------------------------------------------------
# Links


@group
def links():
    a, b = b'target', b'other'
    noon = local_seconds(*NOON)
    refused = b'points outside the output folder'
    yield Case('links/good', zipped(E('d/f', a), link('l1', 'd/f'), link('l2', 'd'), link('d/l3', 'f'),
                                    link('d/l4', '../d/f'), link('d/e/l5', '../../d/./f'), link('l6', './/d//f'),
                                    link('l7', 'd/')),
               {'d/f': F(a), 'l1': L('d/f', noon), 'l2': L('d', noon), 'd/l3': L('f'), 'd/l4': L('../d/f'),
                'd/e/l5': L('../../d/./f'), 'l6': L('.//d//f'), 'l7': L('d/')},
               note='7-Zip refuses every target with ".."')
    yield Case('links/deflated', zipped(link('l', 'd/f', 8), E('d/f', a)), {'l': L('d/f'), 'd/f': F(a)})
    yield Case('links/dangling', zipped(link('l1', 'nothing'), link('l2', 'l2'), link('l3', 'l4'), link('l4', 'l3')),
               {'l1': L('nothing'), 'l2': L('l2'), 'l3': L('l4'), 'l4': L('l3')})
    yield Case('links/chain', zipped(*[link('l%d' % k, 'l%d' % (k + 1)) for k in range(60)], E('l60', a)),
               dict([('l%d' % k, L('l%d' % (k + 1))) for k in range(60)] + [('l60', F(a))]))
    outside = [('l%d' % k, t) for k, t in enumerate(
        ['/etc/passwd', '..', '../outside', '../outside/secret', '../../x', 'd/../../outside', './../outside', '/', '//x',
         '.././outside', 'd/..', '../' * 100 + 'etc'])]
    yield Case('links/outside', zipped(*[link(n, t) for n, t in outside], link('d/l', '../..'), E('ok', a)),
               {'ok': F(a), 'd': Any('folder')}, x=2, t=0, says=[refused, b'13 of 14'])
    yield Case('links/outside_allowed', zipped(*[link(n, t) for n, t in outside], E('ok', a)),
               dict([(n, L(t)) for n, t in outside] + [('ok', F(a))]), args=['-L'])
    yield Case('links/the_folder_itself', zipped(link('l', '.'), link('d/l', '..'), E('ok', a)),
               {'l': L('.'), 'd/l': L('..'), 'ok': F(a)}, note='7-Zip refuses these')
    # d/l is the output folder itself, so that `d/l/m` is made there, and its target is one level too high.
    yield Case('links/through_a_link_out',
               zipped(folder('d/e/f/'), link('d/e/f/l', '../../..'), link('d/e/f/l/m', '../../../../outside'),
                      E('ok', a)),
               {'d/e/f/l': L('../../..'), 'ok': F(a)}, x=2, t=0,
               note='m would be made in the output folder, and point three levels above it')
    yield Case('links/through_a_link_in', zipped(folder('d/'), link('l', 'd'), link('l/m', 'x'), E('ok', a)),
               {'d': D(), 'l': L('d'), 'ok': F(a)}, x=2, t=0)
    yield Case('links/then_below', zipped(link('l', 'd'), E('l/f', a), folder('d/'), E('ok', b)),
               {'l/f': F(a), 'd': D(), 'ok': F(b)}, x=2, t=0, stress=True)
    yield Case('links/then_below_outside', zipped(link('l', '../outside'), E('l/secret', a), E('ok', b)),
               {'l/secret': F(a), 'ok': F(b)}, x=2, t=0, stress=True)
    yield Case('links/then_below_outside_allowed',
               zipped(link('l', '../outside'), E('l/secret', a), folder('l/x/'), E('ok', b)),
               {'l/secret': F(a), 'l/x': D(), 'ok': F(b)}, x=2, t=0, args=['-L'], stress=True)
    yield Case('links/then_folder', zipped(link('l', '../outside'), folder('l/', 0o700), E('ok', b)),
               {'l': D(0o700), 'ok': F(b)}, x=2, t=0, args=['-L'])
    yield Case('links/folder_then_link', zipped(folder('l/', 0o700), link('l', '../outside'), E('ok', b)),
               {'l': L('../outside'), 'ok': F(b)}, args=['-L'],
               note='the mode and time of the folder must not go to where the link leads')
    yield Case('links/folder_then_link_inside', zipped(folder('d/', 0o711), folder('l/', 0o700, date=0x21),
                                                       link('l', 'd'), E('ok', b)),
               {'l': L('d'), 'd': D(0o711, noon), 'ok': F(b)})
    yield Case('links/file_then_link_below', zipped(E('x', a), link('x/l', 'y'), E('ok', b)),
               {'x/l': L('y'), 'ok': F(b)}, x=2, t=0, says=b'1 of 3')
    yield Case('links/empty', zipped(link('l', ''), E('ok', a)), {'ok': F(a), 'l': Any()}, x=2, t=0,
               note='7-Zip and unzip make an empty file')
    yield Case('links/zero_byte', zipped(link('l', b'd\0/../../outside'), link('m', b'\0'), E('ok', a)),
               {'ok': F(a), 'l': Any(), 'm': Any()}, x=2, t=0)
    yield Case('links/target_of_4095', zipped(link('l', 'a/' * 2047 + 'b'), E('ok', a)),
               {'l': L('a/' * 2047 + 'b'), 'ok': F(a)})
    yield Case('links/too_long', zipped(link('l', 'a/' * 2048), link('m', 'a/' * 40000, 8), link('n', b'x' * 200000),
                                        link('o', 'a/' * 200000, 8), E('ok', a)),
               {'ok': F(a), 'l': Any(), 'm': Any(), 'n': Any(), 'o': Any()}, x=2, t={0, 2})
    yield Case('links/bad_crc', zipped(link('l', 'd', crc=5), E('ok', a)), {'ok': F(a), 'l': Any()}, x=2)
    yield Case('links/slash_at_the_end', zipped(link('l/', '../outside'), E('l/f', a)), {'l/f': F(a)},
               note='the slash makes it a folder')
    yield Case('links/from_dos', zipped(E('l', b'../outside/secret', 0, host=0, external=(LNK | 0o777) << 16)),
               {'l': F(b'../outside/secret')}, note='7-Zip makes a link')
    yield Case('links/special_files', zipped(E('fifo', a, kind=0o010000), E('char', a, kind=0o020000),
                                             E('block', a, kind=0o060000), E('socket', a, kind=0o140000)),
               {'fifo': F(a), 'char': F(a), 'block': F(a), 'socket': F(a)})
    many = [link('d%d/l%d' % (k % 7, k), '../t%d' % k) for k in range(3000)]
    yield Case('links/three_thousand', zipped(*many), {e.name: L(e.data) for e in many})


# ---------------------------------------------------------------------------------------------------------------------
# Output folders that hold something already


def write(path, data=b'old', mode=0o644):
    with open(path, 'wb') as f:
        f.write(data)
    os.chmod(path, mode)


@group
def existing():
    a, b = b'new data', b'more new data' * 100
    good = zipped(E('x', a), E('d/y', b), folder('e/'), link('l', 'x'))
    tree = {'x': F(a, 0o644), 'd/y': F(b, 0o644), 'e': D(0o755), 'l': L('x')}

    def twice(out, jail):
        write(out + '/x', b'old' * 100)
        os.mkdir(out + '/d')
        write(out + '/d/y')
        os.mkdir(out + '/e')
        os.symlink('nowhere', out + '/l')
    yield Case('existing/same_names', good, tree, prepare=twice)

    def read_only(out, jail):
        write(out + '/x', mode=0o444)
        os.mkdir(out + '/d')
        write(out + '/d/y', mode=0)
        os.mkdir(out + '/e', 0o755)
        write(out + '/l', mode=0o444)
        write(out + '/keep', b'keep', 0o400)
    yield Case('existing/read_only_files', good, dict(tree, keep=F(b'keep', 0o400)), prepare=read_only)

    def read_only_folder(out, jail):
        os.mkdir(out + '/d')
        write(out + '/d/old')
        os.chmod(out + '/d', 0o555)
    yield Case('existing/read_only_folder', good, {'x': F(a), 'd/old': F(b'old'), 'e': D(), 'l': L('x')}, x=2, t=0,
               prepare=read_only_folder, says=b'1 of 4')

    def folders_in_the_way(out, jail):
        os.makedirs(out + '/x/sub')
        write(out + '/x/sub/old')
        os.makedirs(out + '/l')
    yield Case('existing/folders_in_the_way', good,
               {'x/sub/old': F(b'old'), 'd/y': F(b), 'e': D(), 'l': L('x')}, x=2, t=0, prepare=folders_in_the_way,
               says=b'1 of 4', note='an empty folder makes room, as with 7-Zip')

    def files_in_the_way(out, jail):
        write(out + '/d')
        write(out + '/e')
    yield Case('existing/files_in_the_way', good, {'x': F(a), 'd': F(b'old'), 'e': F(b'old'), 'l': L('x')}, x=2, t=0,
               prepare=files_in_the_way, says=b'2 of 4')

    def links_out(out, jail):
        os.symlink('../outside/secret', out + '/x')
        os.symlink('../outside/victim', out + '/l')
    yield Case('existing/links_to_files', good, tree, prepare=links_out)

    def dangling(out, jail):
        os.symlink('../outside/new', out + '/x')
        os.symlink('../outside/new2', out + '/l')
        os.symlink('../outside/new3', out + '/e')
        os.symlink('../outside/new4', out + '/d')
    yield Case('existing/dangling_links', good,
               {'x': F(a), 'l': L('x'), 'e': L('../outside/new3'), 'd': L('../outside/new4')}, x=2, t=0,
               prepare=dangling, says=b'2 of 4')

    # The user's own link to a folder: files go through it, as with 7-Zip and unzip.
    def link_in(out, jail):
        os.mkdir(out + '/real')
        os.symlink('real', out + '/d')
    yield Case('existing/link_to_a_folder', good,
               {'x': F(a), 'real/y': F(b), 'd': L('real'), 'e': D(), 'l': L('x')}, prepare=link_in)

    def folder_there(out, jail):
        os.mkdir(out + '/d')
        os.chmod(out + '/d', 0o700)
        write(out + '/d/keep', b'keep')
        os.utime(out + '/d', (5, 5))
    yield Case('existing/folder_gets_the_mode', zipped(folder('d/', 0o711), E('d/f', a)),
               {'d': D(0o711, local_seconds(*NOON)), 'd/f': F(a), 'd/keep': F(b'keep')}, prepare=folder_there)

    def the_archive(out, jail):
        os.symlink('../../a.zip', out + '/a.zip')
    yield Case('existing/link_to_the_archive', zipped(E('a.zip', a), E('b', b)), {'a.zip': F(a), 'b': F(b)},
               prepare=the_archive)

    many = [E('d%d/f%d' % (k % 13, k), b'%d' % k) for k in range(2000)]

    def all_there(out, jail):
        for k in range(13):
            os.mkdir(out + '/d%d' % k)
        for e in many:
            write(os.path.join(out, e.name.decode()), b'old and longer', 0o444)
    yield Case('existing/two_thousand', zipped(*many), {e.name: F(e.data, 0o644) for e in many}, prepare=all_there)

    def special(out, jail):
        os.mkfifo(out + '/x')
        os.mkfifo(out + '/l')
    yield Case('existing/fifo', good, tree, prepare=special)


@group
def output_folder():
    a = b'data'
    one = zipped(E('x', a), E('d/y', a))
    tree = {'x': F(a), 'd/y': F(a)}
    yield Case('output/new_with_parents', one, tree, out='p/q/r/out')
    yield Case('output/slash_at_the_end', one, tree, out='p/out/')
    yield Case('output/slashes', one, tree, out='p//q///out')

    def is_file(out, jail):
        os.rmdir(out)
        write(out)
    yield Case('output/is_a_file', one, None, x=1, t=0, prepare=is_file)

    def is_link(out, jail):
        os.rmdir(out)
        os.mkdir(jail + '/real')
        os.symlink('real', out)

    def in_real(out, jail):
        return compare(jail + '/real', tree)
    yield Case('output/is_a_link', one, None, prepare=is_link, commands='x', finish=in_real, elsewhere=b'jail/real')

    def read_only(out, jail):
        os.chmod(out, 0o555)
    yield Case('output/read_only', one, {}, x=2, t=0, prepare=read_only, says=b'2 of 2')

    def cannot_make(out, jail):
        os.chmod(jail, 0o555)

    def write_again(out, jail):
        os.chmod(jail, 0o755)
    yield Case('output/cannot_be_made', one, None, x=1, t=0, prepare=lambda out, jail: (os.rmdir(out),
                                                                                         cannot_make(out, jail)),
               finish=write_again)


# ---------------------------------------------------------------------------------------------------------------------
# Modes and times


@group
def modes():
    a = b'data'
    file_modes = [0o644, 0o755, 0o4755, 0o2755, 0o1777, 0o7777, 0, 0o400, 0o200, 0o111, 0o4000, 0o666, 0o777, 0o444]
    folder_modes = [0o755, 0o700, 0o555, 0, 0o1777, 0o2775, 0o4755, 0o111, 0o777]
    files = [E('f%05o' % m, a, mode=m) for m in file_modes]
    folders = [folder('d%05o/' % m, m) for m in folder_modes]
    inside = [E('d%05o/f' % m, a) for m in folder_modes]
    other = [E('no_type', a, external=0o600 << 16), E('no_mode', a, external=0),
             E('dos', a, host=0, external=0x20), E('dos_with_mode', a, host=0, external=0o100700 << 16 | 0x20),
             E('mac', a, host=19, external=0o100750 << 16), folder('no_type_folder/', external=0),
             E('dos_folder', b'', 0, host=0, external=0x10)]
    read_only = E('dos_read_only', a, host=0, external=0x21)
    for umask in (0o022, 0o077, 0, 0o027):
        tree = {'f%05o' % m: F(a, m & 0o777 & ~umask) for m in file_modes}
        tree.update({'d%05o' % m: D((m & 0o777 | 0o700) & ~umask) for m in folder_modes})
        tree.update({'d%05o/f' % m: F(a, 0o644 & ~umask) for m in folder_modes})
        tree.update({'no_type': F(a, 0o666 & ~umask), 'no_mode': F(a, 0o666 & ~umask), 'dos': F(a, 0o666 & ~umask),
                     'dos_with_mode': F(a), 'mac': F(a, 0o750 & ~umask),
                     'no_type_folder': D(0o777 & ~umask), 'dos_folder': D(0o777 & ~umask),
                     'dos_read_only': F(a, 0o444 & ~umask)})
        yield Case('modes/umask_%03o' % umask, zipped(*files, *folders, *inside, *other, read_only), tree, umask=umask)
    yield Case('modes/files_before_folders', zipped(*inside, *folders),
               dict([('d%05o' % m, D(m & 0o755 | 0o700)) for m in folder_modes] +
                    [('d%05o/f' % m, F(a, 0o644)) for m in folder_modes]))
    yield Case('modes/implied_folders', zipped(E('p/q/r', a)), {'p': D(0o700), 'p/q': D(0o700), 'p/q/r': F(a, 0o600)},
               umask=0o077)


@group
def times():
    a = b'data'
    noon = local_seconds(*NOON)

    def at(name, when, **more):
        t, d = dos_time(*when)
        return E(name, a, time=t, date=d, **more)
    dates = [(1980, 1, 1, 0, 0, 0), (1999, 12, 31, 23, 59, 58), (2024, 2, 29, 12, 0, 0), (2038, 1, 19, 3, 14, 8),
             (2039, 7, 1, 1, 2, 4), (2107, 12, 31, 23, 59, 58)]
    yield Case('times/dos', zipped(*[at('f%d' % d[0], d) for d in dates]),
               {'f%d' % d[0]: F(a, None, local_seconds(*d)) for d in dates})
    # Fields that no date has. What time they give is open, but not the rest.
    bad = [(0, 0), (0xffff, 0xffff), (0xffff, 0), (0, 0xffff), (0, 0x01e1), (31, 0x21), (0x07e0, 0x21), (0xf800, 0x21),
           (0, 13 << 5 | 1), (0, 15 << 5 | 31), (0, 2 << 5 | 31), (0, 1 << 5)]
    yield Case('times/dos_bad_fields', zipped(*[E('f%d' % k, a, time=t, date=d) for k, (t, d) in enumerate(bad)]),
               {'f%d' % k: F(a) for k in range(len(bad))})
    ut = lambda n, seconds, **more: E(n, a, extra=ut_extra(seconds), **more)
    yield Case('times/unix', zipped(ut('now', 1700000001), ut('zero', 0), ut('one', 1), ut('last', 0x7fffffff),
                                    folder('d/', extra=ut_extra(1234567891)), E('d/f', a),
                                    link('l', 'now', extra=ut_extra(1234567890))),
               {'now': F(a, None, 1700000001), 'zero': F(a, None, 0), 'one': F(a, None, 1),
                'last': F(a, None, 0x7fffffff), 'd': D(None, 1234567891), 'd/f': F(a, None, noon),
                'l': L('now', 1234567890)})
    early, late = dos_time(1980, 1, 1, 0, 0, 0), dos_time(2040, 1, 1, 0, 0, 0)
    yield Case('times/unix_before_1970', zipped(ut('minus_one', -1, time=early[0], date=early[1]),
                                                ut('y1960', -315619200, time=early[0], date=early[1])),
               {'minus_one': F(a, None, -1), 'y1960': F(a, None, -315619200)},
               note='7-Zip takes the field as unsigned')
    yield Case('times/unix_after_2038', zipped(ut('y2040', 2208988800, time=late[0], date=late[1]),
                                               ut('y2100', 4102444800, time=0, date=(2100 - 1980) << 9 | 1 << 5 | 1)),
               {'y2040': F(a, None, 2208988800), 'y2100': F(a, None, 4102444800)},
               note='the date in the header tells which of the two times the 32 bits stand for')
    ntfs = [('n1', filetime(1700000000, 1234567), 1700000000, 123456700), ('n2', filetime(-1, 9999999), -1, 999999900),
            ('n3', filetime(253402300799), 253402300799, 0), ('n4', filetime(-11644473600, 1), -11644473600, 100)]
    yield Case('times/ntfs', zipped(*[E(n, a, extra=ntfs_extra(ft)) for n, ft, _, _ in ntfs],
                                    E('huge', a, extra=ntfs_extra(2**64 - 1)), E('none', a, extra=ntfs_extra(0))),
               dict([(n, F(a, None, s, ns)) for n, _, s, ns in ntfs] + [('huge', F(a)), ('none', F(a))]))
    yield Case('times/ntfs_and_unix',
               zipped(E('nu', a, extra=ntfs_extra(filetime(1700000000, 5)) + ut_extra(1600000000)),
                      E('un', a, extra=ut_extra(1600000000) + ntfs_extra(filetime(1700000000, 5)))),
               {'nu': F(a, None, 1700000000, 500), 'un': F(a, None, 1700000000, 500)}, note='7-Zip prefers NTFS times')
    broken = [b'\x55', b'\x55\x54\x05', b'\x55\x54\x05\x00', b'\x55\x54\x05\x00\x01\x02', b'\x55\x54\xff\xff\x01',
              extra(0x5455, b''), extra(0x5455, b'\1'), extra(0x5455, b'\1\0\0\0'), extra(0x5455, b'\2\5\5\5\5'),
              extra(0x000a, b''), extra(0x000a, b'\0' * 31), extra(0x000a, b'\0' * 32), extra(0x000a, b'\xff' * 40),
              extra(0x000a, b'\0\0\0\0\1\0\x18\0' + b'\1' * 20), extra(0x000a, b'\0\0\0\0\2\0\xff\xff' + b'\1' * 60),
              extra(1, b''), extra(1, b'\0' * 7), extra(1, b'\xff' * 28), b'\0' * 4000, b'\xff' * 65535]
    yield Case('times/broken_extra_fields', zipped(*[E('f%d' % k, a, extra=x) for k, x in enumerate(broken)]),
               {'f%d' % k: F(a, None, noon) for k in range(len(broken))})
    yield Case('times/local_extra_only', zipped(E('f', a, lextra=ut_extra(5))), {'f': F(a, None, noon)})
    yield Case('times/zip64', zipped(E('f', a, wide=True, extra=ut_extra(1700000001)), at('g', dates[2], wide=True),
                                     folder('d/', wide=True), link('l', 'f', wide=True), wide=True),
               {'f': F(a, None, 1700000001), 'g': F(a, None, local_seconds(*dates[2])), 'd': D(None, noon),
                'l': L('f', noon)})


# ---------------------------------------------------------------------------------------------------------------------
# Streams that are broken, and streams that are only unusual


def lengths_of(pairs, size):
    out = [0] * size
    for symbol, n in pairs:
        out[symbol] = n
    return out


def broken_streams():
    """Streams that no decoder may accept, by name. zlib refuses each of them (checked in `streams`)."""
    a, z = 97, 122
    one_distance = lengths_of([(0, 1)], 1)
    ab = lengths_of([(a, 2), (a + 1, 2), (256, 2), (257, 2)], 258)
    out = collections.OrderedDict()
    out['nothing'] = b''
    out['only_a_bit'] = b'\0'
    out['type_3'] = b'\7'
    out['type_3_later'] = stream((fixed, [a] * 50), (lambda b: b.put(6, 3),), (fixed, [a] * 9, {'last': True}))
    whole = stream((fixed, [a, a + 1, (100, 2), z] * 9, {'last': True}))
    out['fixed_cut'] = whole[:len(whole) // 2]
    out['fixed_no_end'] = stream((fixed, [a] * 5, {'last': True, 'end': False}))
    dyn = stream((dynamic, list(range(256)) * 3, {'last': True}))
    out['dynamic_cut_header'] = dyn[:60]
    out['dynamic_cut_data'] = dyn[:400]
    out['dynamic_cut_last_byte'] = dyn[:-1]
    out['no_last_block'] = stream((fixed, [a] * 50))
    out['stored_wrong_check'] = stream((stored, b'x' * 100, {'last': True, 'check': 0xffff}))
    out['stored_check_off_by_a_bit'] = stream((stored, b'x' * 100, {'last': True, 'check': 100 ^ 0xfffe}))
    out['stored_all_zeros'] = b'\0' * 64
    good = stream((stored, b'y' * 100, {'last': True}))
    out['stored_cut'] = good[:50]
    for k in range(1, 5):
        out['stored_header_of_%d' % k] = good[:k]
    out['distance_at_once'] = stream((fixed, [(3, 1)], {'last': True}))
    out['distance_before_start'] = stream((fixed, [a, (3, 2)], {'last': True}))
    out['distance_before_start_dynamic'] = stream((dynamic, [a] * 100 + [(258, 101)], {'last': True}))
    out['distance_before_start_far'] = stream((fixed, [a] * 300 + [(258, 301 - 0)] * 4, {'last': True}))
    out['distance_32768_at_32767'] = stream((stored, b'q' * 32767), (fixed, [(3, 32768)], {'last': True}))
    out['distance_symbol_30'] = stream((fixed, [a] * 40 + [('symbol', 257), ('distance', 30)], {'last': True}))
    out['distance_symbol_31'] = stream((fixed, [a] * 40 + [('symbol', 257), ('distance', 31)], {'last': True}))
    out['length_symbol_286'] = stream((fixed, [a] * 40 + [('symbol', 286), ('distance', 0)], {'last': True}))
    out['length_symbol_287'] = stream((fixed, [a] * 40 + [('symbol', 287), ('distance', 0)], {'last': True}))
    out['287_literals'] = stream((dynamic, [a] * 40, [9] * 62 + [8] * 225, {'last': True}))
    out['288_literals'] = stream((dynamic, [a] * 40, [9] * 64 + [8] * 224, {'last': True}))
    out['31_distances'] = stream((dynamic, [a] * 40, ALL_LITERALS, [4] + [5] * 30, {'last': True}))
    out['32_distances'] = stream((dynamic, [a] * 40, ALL_LITERALS, [5] * 32, {'last': True}))
    few = [0] * 19
    few[0] = few[8] = 2
    out['code_lengths_incomplete'] = stream((dynamic_header, [8] * 257, [0], True, few))
    many = [3] * 19
    out['code_lengths_too_many'] = stream((dynamic_header, [8] * 257, [0], True, many))
    out['code_lengths_none'] = stream((lambda b: (b.put(1 | 2 << 1, 3), b.put(0, 14), b.put(0, 900)),))
    c = [0] * 19
    c[16], c[8], c[0], c[1] = 2, 2, 2, 2
    out['repeat_nothing'] = stream((dynamic_header, [8] * 257, [0], True, c, [(16, 3, 2)] * 60))
    out['repeat_past_the_end'] = stream((dynamic_header, [8] * 257, [0], True, c, [(8, 0, 0)] + [(16, 3, 2)] * 60))
    c = [0] * 19
    c[18], c[1] = 1, 1
    out['zeros_past_the_end'] = stream((dynamic_header, [0] * 257, [0], True, c, [(18, 127, 7)] * 5))
    out['no_end_symbol'] = stream((dynamic, [a, a + 1] * 20,
                                   lengths_of([(a, 1), (a + 1, 1)], 257), one_distance, {'last': True, 'end': False}),
                                  (lambda b: b.put(0, 200),))
    out['literals_incomplete'] = stream((dynamic, [a] * 40, lengths_of([(a, 2), (256, 2)], 257), one_distance,
                                         {'last': True}))
    out['literals_too_many'] = stream((dynamic, [a] * 40, lengths_of([(a, 1), (a + 1, 1), (256, 1)], 257), one_distance,
                                       {'last': True}))
    out['distances_incomplete'] = stream((dynamic, [a] * 40, ab, [2, 2], {'last': True}))
    out['distances_one_of_two_bits'] = stream((dynamic, [a] * 40, ab, [2], {'last': True}))
    out['distances_too_many'] = stream((dynamic, [a] * 40, ab, [1, 1, 1], {'last': True}))
    out['no_distance_codes_but_one_used'] = stream((dynamic, [a] * 40 + [('symbol', 257), ('bits', 0, 1)], ab, [0],
                                                    {'last': True}))
    out['the_other_distance'] = stream((dynamic, [a] * 40 + [('symbol', 257), ('bits', 1, 1)], ab, one_distance,
                                        {'last': True}))
    out['the_other_literal'] = stream((dynamic, [('bits', 1, 1)] * 9, lengths_of([(256, 1)], 257), [0],
                                       {'last': True}))
    return out


def unusual_streams():
    """Valid streams that few programs write, by name, with what they give."""
    a = 97
    r = random.Random(5)
    out = collections.OrderedDict()
    out['empty_fixed'] = b'\3\0'
    out['empty_stored'] = stream((stored, b'', {'last': True}))
    out['empty_dynamic'] = stream((dynamic, [], {'last': True}))
    out['empty_blocks'] = stream(*[(fixed, []), (stored, b''), (dynamic, [])] * 40, (fixed, [], {'last': True}))
    out['one_byte'] = stream((fixed, [0], {'last': True}))
    out['stored_odd_places'] = stream(*[(f, x) for k in range(30) for f, x in ((fixed, [a] * k), (stored, b'z' * k))],
                                      (fixed, [], {'last': True}))
    out['length_258_the_long_way'] = stream((fixed, [a, ('symbol', 284), ('bits', 31, 5), ('distance', 0)] * 9,
                                             {'last': True}))
    out['only_the_end_symbol'] = stream((dynamic, [], lengths_of([(256, 1)], 257), [0], {'last': True}))
    out['one_distance_code'] = stream((dynamic, [a] + [(258, 1), (3, 1)] * 50,
                                       lengths_of([(a, 2), (256, 2), (257, 2), (285, 2)], 286), [1], {'last': True}))
    out['one_distance_code_symbol_29'] = stream((stored, bytes(r.randbytes(32768))), (
        dynamic, [(258, 32768), (3, 24577)] * 50, lengths_of([(a, 2), (256, 2), (257, 2), (285, 2)], 286),
        lengths_of([(29, 1)], 30), {'last': True}))
    long_codes = lengths_of([(k, k + 1) for k in range(14)] + [(256, 15), (257, 15)], 258)
    out['codes_of_15_bits'] = stream((dynamic, [r.randrange(14) for _ in range(900)] + [(3, 1), (3, 300)] * 20,
                                      long_codes, lengths_of([(k, k + 1) for k in range(14)] + [(14, 15), (16, 15)], 17),
                                      {'last': True}))
    every = [r.randrange(256) for _ in range(300)]
    every += [(n, d) for d in range(1, 70) for n in (3, 4, 9, 31, 32, 33, 63, 64, 65, 130, 257, 258)]
    out['near_matches'] = stream((dynamic, every, {'last': True}))
    far = [(3 + k * 7 % 256, DISTANCE_BASES[k % 30] + ((1 << DISTANCE_EXTRAS[k % 30]) - 1) * (k // 30 % 2))
           for k in range(600)]
    out['far_matches'] = stream((stored, r.randbytes(32768)), (fixed, far), (dynamic, far, {'last': True}))
    c = [0] * 19
    c[18], c[1], c[16], c[2] = 2, 2, 2, 2
    out['run_over_both_codes'] = stream((dynamic_header, [0] * 257, [0], True, c, [
        (18, 97 - 11, 7), (2, 0, 0), (2, 0, 0), (18, 127, 7), (18, 256 - 99 - 138 - 11, 7), (2, 0, 0), (16, 0, 2),
        (16, 1, 2)]))
    return out


@group
def streams():
    a = b'fine'
    broken, unusual = broken_streams(), unusual_streams()
    for name, raw in broken.items():
        assert inflate(raw) is None, 'zlib accepts %s' % name
    given = {name: inflate(raw) for name, raw in unusual.items()}
    # This one breaks off in its second code, but every program takes the lengths of the first run.
    if given['run_over_both_codes'] is None:
        del unusual['run_over_both_codes']
    for name, data in given.items():
        assert data is not None or name == 'run_over_both_codes', 'zlib refuses %s' % name
    yield Case('streams/unusual', zipped(*[E(n, given[n], raw=raw) for n, raw in unusual.items()]),
               {n: F(given[n]) for n in unusual})
    entries = [E(n, b'x' * 1000, raw=raw) for n, raw in broken.items()]
    ok = [E('ok%d' % k, a) for k in range(len(entries))]
    mixed = [e for pair in zip(entries, ok) for e in pair]
    tree = {e.name: F(a) for e in ok}
    tree.update({e.name: Any() for e in entries})
    yield Case('streams/broken', zipped(*mixed), tree, x=2, says=b'%d of %d' % (len(entries), len(mixed)))
    # The same after 300 KB of good data, so that the entries are streamed.
    start = b'some words to begin with, ' * 12000
    before = deflate(start, flush=zlib.Z_SYNC_FLUSH)
    skip = {'distance_at_once', 'distance_before_start', 'distance_before_start_dynamic', 'distance_before_start_far',
            'distance_32768_at_32767'}
    entries = [E(n, Blob(start, b'x' * 1000), raw=before + raw) for n, raw in broken.items() if n not in skip]
    assert all(inflate(e.raw) is None for e in entries)
    tree = {e.name: Any() for e in entries}
    tree['ok'] = F(a)
    yield Case('streams/broken_after_300_KB', zipped(*entries, E('ok', a)), tree, x=2,
               says=b'%d of %d' % (len(entries), len(entries) + 1))


@group
def sizes():
    """Sizes that are not those of the data."""
    a = b'0123456789' * 100
    packed = deflate(a)
    huge = [2**31, 2**32 - 2, 2**32 - 1, 2**32, 2**40, 2**63 - 1, 2**63, 2**64 - 1]
    fine = E('ok', a)
    bad = []
    for k, n in enumerate([0, 1, len(a) - 1, len(a) + 1, 100000, 200000, len(packed) * 1032, 2**22 + 1] + huge):
        bad.append(E('size%d' % k, a, 8, size=n, lsize=n & 0xffffffff))
        bad.append(E('size_stored%d' % k, a, 0, size=n, lsize=n & 0xffffffff))
        bad.append(E('both_stored%d' % k, a, 0, size=n, packed=n, lsize=n & 0xffffffff, lpacked=n & 0xffffffff))
    for k, n in enumerate([0, 1, len(packed) - 1, 200000] + huge):
        bad.append(E('packed%d' % k, a, 8, packed=n, lpacked=n & 0xffffffff))
        bad.append(E('packed_stored%d' % k, a, 0, packed=n, lpacked=n & 0xffffffff))
    # The size of 2^32 - 1 without a ZIP64 field.
    bad.append(E('no_field', a, 8, size=0xffffffff, wide=False))
    bad.append(E('no_field_stored', a, 0, size=0xffffffff, packed=0xffffffff, wide=False))
    # What a stored entry with two sizes gives is refused, or it fails its CRC.
    entries = [fine] + bad
    tree = {e.name: Any() for e in bad}
    tree['ok'] = F(a)
    yield Case('sizes/wrong', zipped(*entries), tree, x=2, says=b'%d of %d' % (len(bad), len(entries)),
               limits=[(resource.RLIMIT_AS, 8 << 30)])
    garbage = [E('g%d' % k, a, raw=packed + g) for k, g in enumerate([b'\0', b'\xff', b'x' * 1000, packed, b'PK\1\2'])]
    yield Case('sizes/garbage_after_the_stream', zipped(*garbage), {e.name: F(a) for e in garbage},
               note='7-Zip gives an error for the data after the end')
    yield Case('sizes/nothing_packed', zipped(E('x', b'', 8, b''), E('ok', a)), {'x': Any(), 'ok': F(a)}, x={0, 2},
               note='a deflated entry with no data at all, not even the two bytes of an empty stream')
    yield Case('sizes/crc_wrong', zipped(E('small', a, crc=1), E('stored', a, 0, crc=2),
                                         E('large', a * 300, crc=3), E('large_stored', a * 300, 0, crc=4),
                                         E('empty', b'', 0, crc=5), E('zero', a, crc=0), fine),
               {'small': F(a), 'stored': F(a), 'large': F(a * 300), 'large_stored': F(a * 300), 'empty': F(b''),
                'zero': F(a), 'ok': F(a)}, x=2, says=b'6 of 7')


# ---------------------------------------------------------------------------------------------------------------------
# The records of an archive


class Many:
    """Several cases that are shown as one."""

    def __init__(self, name, cases):
        self.name, self.cases = name, cases


def three():
    return [E('a', b'data of a'), E('d/b', b'some data ' * 500), E('c', b'c' * 3000, 0)]


def files(*entries):
    return {e.name: F(e.data) for e in entries}


@group
def structure():
    e = three()
    tree = files(*e)
    good = Archive(e)
    whole = good.bytes()
    yield Case('structure/good', whole, plain(*e))
    yield Case('structure/empty', zipped(), {})
    yield Case('structure/empty_zip64', zipped(wide=True), {})
    yield Case('structure/empty_after_other_bytes', b'x' * 5000 + zipped(), {})
    yield Many('structure/not_an_archive', [
        Case('', data, {}, x=1) for data in (b'', b'P', b'PK\5\6', b'\0' * 21, b'\0' * 22, b'\0' * 100000,
                                             random.Random(3).randbytes(200000), b'PK\5\6' + b'\xff' * 18,
                                             b'PK\5\6' + b'\0' * 17, b'PK\6\7' + b'\xff' * 16 + b'PK\5\6' + b'\xff' * 18)])
    cuts = sorted(set(list(range(0, len(whole), 97)) + list(range(len(whole) - 40, len(whole))) +
                      [good.offset, good.offset + 1, good.offset + 46]))
    yield Many('structure/truncated', [Case('', whole[:n], {}, x=1, threads=(4,)) for n in cuts])
    wide = Archive([E(it.name, it.data, wide=True) for it in e]).bytes(wide=True)
    yield Many('structure/truncated_zip64', [Case('', wide[:n], {}, x=1, threads=(4,))
                                             for n in range(len(wide) - 100, len(wide))])
    yield Case('structure/zip64', wide, tree)
    yield Case('structure/no_end_record', b''.join(good.head) + good.central, {}, x=1,
               note='7-Zip goes through the local headers; unzip and Python refuse')
    yield Case('structure/long_comment', good.bytes(b'c' * 65535), tree)
    yield Case('structure/bytes_after_the_directory', b''.join(good.head) + good.central + b'gap' * 7 + good.end(),
               tree)
    yield Case('structure/bytes_after_the_directory_2', b''.join(good.head) + good.central + good.central[:46] +
               good.end(), tree)
    yield Case('structure/comment_with_a_loose_end_record', good.bytes(
        b'text ' + end_record(9, 9, 9, said=5) + b' more text'), tree, note='its comment length does not fit')
    yield Case('structure/comment_with_an_end_record', good.bytes(b'text ' + end_record(3, 200, 5, b'more text')), tree,
               note='a second end record that fits the end of the file, but points at nothing')
    yield Case('structure/comment_with_an_empty_archive', good.bytes(b'text ' + end_record(0, 0, 0)), None, x={0, 2},
               note='an archive with no entries, which has the other as bytes before it, is as good a reading')
    yield Many('structure/bytes_after', [Case('', whole + g, tree) for g in
                                         (b'\0', b'\n', b'x' * 100, b'PK\5\6', b'\0' * 65000)])
    # The end record is looked for in the last 64 KiB, as its comment can't be longer.
    yield Case('structure/many_bytes_after', whole + b'\0' * 200000, None, x=1)
    for shifted in (False, True):
        for k, prefix in enumerate((b'#!/bin/sh\nexit\n', b'MZ' + b'\x90' * 70000, whole, b'PK\3\4' * 9,
                                    end_record(1, 60, 7))):
            yield Case('structure/bytes_before_%d%s' % (k, '_counted' if shifted else ''),
                       zipped(*e, prefix=prefix, shifted=shifted), tree)
    yield Case('structure/bytes_before_zip64', zipped(*[E(it.name, it.data, wide=True) for it in e], wide=True,
                                                      prefix=b'x' * 777), tree)
    yield Many('structure/spanning_marker', [Case('', zipped(*e, prefix=m, shifted=True), tree)
                                             for m in (b'PK\7\x08', b'PK00')])
    # Counts that are not true: all entries are extracted, and it says so.
    yield Many('structure/wrong_counts', [Case('', good.bytes(count=n), tree, x=2, says=b'not the number')
                                          for n in (0, 1, 2, 4, 100, 65534, 65535)])
    yield Many('structure/wrong_counts_zip64', [Case('', good.bytes(wide=True, count=n), tree, x=2, says=b'not the number')
                                                for n in (0, 2, 4, 3 + 65536, 2**32, 2**63, 2**64 - 1)])
    # An offset of the directory that is wrong: what is right before the end record is one all the same.
    yield Many('structure/directory_offset_wrong', [Case('', good.bytes(offset=n), None, x={0, 1, 2})
                                                    for n in (0, 1, good.offset - 1, good.offset + 1, len(whole),
                                                              2**31, 2**32 - 2, 2**32 - 1)])
    yield Many('structure/directory_offset_wrong_zip64',
               [Case('', good.bytes(wide=True, offset=n), None, x={0, 1, 2})
                for n in (0, 1, good.offset + 1, 2**32, 2**63 - 1, 2**63, 2**64 - 1, 2**64 - len(good.central))])
    # A byte more leads to nothing before the end record, but the offset still leads to the directory.
    yield Many('structure/directory_size_wrong', [Case('', good.bytes(size=n), None, x={0, 1, 2})
                                                  for n in (0, 1, 45, len(good.central) - 1, len(good.central) + 1,
                                                            good.offset + len(good.central) + 1, 2**31, 2**32 - 1)])
    yield Many('structure/directory_size_wrong_zip64',
               [Case('', good.bytes(wide=True, size=n), None, x={0, 1, 2})
                for n in (0, len(good.central) - 1, len(good.central) + 1, 2**32, 2**63, 2**64 - 1)])


@group
def zip64_records():
    e = three()
    tree = files(*e)
    good = Archive([E(it.name, it.data, wide=True) for it in e])
    head = b''.join(good.head) + good.central
    record = wide_record(3, len(good.central), good.offset)
    end = end_record(0xffff, 0xffffffff, 0xffffffff)
    yield Case('zip64/gap_after_the_record', head + record + b'gap' * 9 + wide_locator(len(head)) + end, tree)
    yield Case('zip64/more_in_the_record', head + wide_record(3, len(good.central), good.offset, b'more' * 9) +
               wide_locator(len(head)) + end, tree)
    yield Case('zip64/more_in_the_record_after_other_bytes',
               b'x' * 100 + head + wide_record(3, len(good.central), good.offset, b'more' * 9) +
               wide_locator(len(head)) + end, None, x={0, 1})
    yield Many('zip64/wrong_locator', [Case('', head + record + wide_locator(n) + end, tree)
                                       for n in (0, 1, len(head) - 1, len(head) + 1, 2**32, 2**63, 2**64 - 1,
                                                 2**64 - 56, 2**64 - 57)])
    yield Many('zip64/no_record', [Case('', head + wide_locator(n) + end, None, x={1, 2})
                                   for n in (0, len(head) - 56, len(head), 2**63, 2**64 - 1, 2**64 - 56)])
    plain_end = end_record(3, len(good.central), good.offset)
    yield Case('zip64/no_record_and_none_needed', head + wide_locator(5) + plain_end, tree, x=0,
               note='a locator that points at nothing, and an end record that needs none: the others refuse it')
    yield Case('zip64/record_elsewhere', record + head + wide_locator(0) + end, None, x={0, 1, 2},
               note='the record comes before all else')
    yield Case('zip64/fields_out_of_order', zipped(
        E('a', b'data', extra=extra(1, struct.pack('<QQQ', 1, 2, 3)) + ut_extra(77)), E('b', b'data')),
        {'a': F(b'data', None, 77), 'b': F(b'data')}, note='a ZIP64 field that nothing asks for')
    raw = deflate(b'data' * 100)
    yield Case('zip64/short_field', zipped(
        E('a', b'data' * 100, 8, raw, size=0xffffffff, wide=False, extra=extra(1, b'\x90\1\0\0')), E('b', b'data')),
        {'a': Any(), 'b': F(b'data')}, x=2)
    yield Case('zip64/two_fields', zipped(
        E('a', b'data' * 100, 8, raw, size=0xffffffff, wide=False,
          extra=extra(1, struct.pack('<Q', 400)) + extra(1, struct.pack('<Q', 5))), E('b', b'data')),
        {'a': F(b'data' * 100), 'b': F(b'data')})


@group
def headers():
    a, b = b'data of a', b'some data ' * 500
    ok = E('ok', b)
    noted = b'of'
    far = [2**31, 2**32 - 2, 2**40, 2**63 - 1, 2**63, 2**64 - 1, 2**64 - 30, 2**64 - 4097, 2**64 - 262145]
    lost = [E('lost%d' % k, a, local=n) for k, n in enumerate(far + [5, 60, 10000])]
    yield Case('headers/local_offsets', zipped(ok, *lost), dict([(it.name, Any()) for it in lost] + [('ok', F(b))]),
               x=2, says=b'12 of 13')
    lost = [folder('d%d/' % k, local=n) for k, n in enumerate(far * 3)]
    yield Case('headers/local_offsets_of_folders', zipped(ok, *lost),
               dict([('d%d' % k, D()) for k in range(len(lost))] + [('ok', F(b))]))
    lost = [E('l%d' % k, a, local=2**64 - 1 - k) for k in range(200)]
    yield Case('headers/local_offsets_near_2_64', zipped(*lost, ok), dict([(it.name, Any()) for it in lost] +
                                                                         [('ok', F(b))]), x=2, says=b'200 of 201')
    yield Case('headers/local_offsets_near_2_64_after_other_bytes', zipped(*lost, ok, prefix=b'x' * 1000),
               dict([(it.name, Any()) for it in lost] + [('ok', F(b))]), x=2, says=b'200 of 201')
    lost = [E('l%d' % k, b * 100, 0, local=2**64 - 1 - k) for k in range(20)]
    yield Case('headers/local_offsets_near_2_64_large', zipped(*lost, ok), dict([(it.name, Any()) for it in lost] +
                                                                               [('ok', F(b))]), x=2)
    yield Case('headers/bad_local_signature', zipped(E('x', a, signature=b'PK\3\5'), E('y', a, signature=b'\0' * 4), ok,
                                                     E('z', b * 100, signature=b'PK\1\2')),
               {'ok': F(b), 'x': Any(), 'y': Any(), 'z': Any()}, x=2, says=b'3 of 4')
    yield Case('headers/local_extra_is_longer', zipped(*[E('f%d' % k, b, lextra=extra(0xcafe, b'\0' * k))
                                                        for k in (0, 60, 64, 65, 100, 4000, 60000)]),
               {'f%d' % k: F(b) for k in (0, 60, 64, 65, 100, 4000, 60000)})
    # The local header says other things. The directory counts.
    changed = [E('name', a, lname=b'another'), E('name2', a, lname=b'long' * 1000), E('name3', a, lname=b''),
               E('method', a, 0, lmethod=8), E('flags', a, lflags=1), E('crc', a, lcrc=1), E('size', a, lsize=7),
               E('packed', a, lpacked=7), E('time', a, ltime=0, ldate=0)]
    yield Case('headers/local_differs', zipped(*changed, ok), files(*changed, ok), note='7-Zip refuses some of these')
    past = E('x', a, lname=b'n' * 60000)
    yield Case('headers/local_name_past_the_end', zipped(ok, E('x', a, local=len(ok.local_header() + ok.raw) - 30),
                                                         E('y', a)), {'ok': F(b), 'x': Any(), 'y': F(a)}, x=2)
    methods = [1, 2, 6, 7, 9, 10, 12, 14, 93, 95, 97, 98, 99, 0xffff]
    other = [E('m%d' % m, a, m, raw=b'?' * 40) for m in methods]
    secret = [E('secret%d' % f, a, flags=f, raw=b'?' * 40) for f in (1, 9, 0x41)]
    yield Case('headers/encrypted_and_other_methods', zipped(*[it for m in other + secret for it in (m, E(m.name + b'_ok', b))]),
               dict([(it.name, Any()) for it in other + secret] + [(it.name + b'_ok', F(b)) for it in other + secret]),
               x=2, says=[b'encrypted', b'method 9 ', b'17 of 34'])
    d32 = struct.pack('<III', crc(b), len(deflate(b)), len(b))
    d64 = struct.pack('<IQQ', crc(b), len(deflate(b)), len(b))
    zeros = dict(flags=8, lcrc=0, lsize=0, lpacked=0)
    described = [E('d32', b, descriptor=d32, **zeros), E('d32_signed', b, descriptor=b'PK\7\x08' + d32, **zeros),
                 E('d64', b, descriptor=d64, **zeros), E('d64_signed', b, descriptor=b'PK\7\x08' + d64, **zeros),
                 E('none', b, **zeros), E('wrong', b, descriptor=b'PK\7\x08' + b'\xff' * 12, **zeros),
                 E('stored', b, 0, descriptor=b'PK\7\x08' + struct.pack('<III', crc(b), len(b), len(b)), **zeros),
                 E('wide', b, descriptor=b'PK\7\x08' + d64, flags=8, lcrc=0, lsize=0, lpacked=0,
                   lextra=extra(1, b'\0' * 16))]
    yield Case('headers/descriptors', zipped(*described, ok), files(*described, ok))
    numbers = [E('disk', a, disk=5), E('disk_ffff', a, disk=0xffff), E('made', a, made=255), E('comment', a, comment=b'c' * 65535)]
    yield Case('headers/other_fields', zipped(*numbers, ok), files(*numbers, ok))
    yield Case('headers/gaps', zipped(*[E('f%d' % k, b, before=b'PK\3\4' + b'\xee' * 5000 * k) for k in range(9)]),
               {'f%d' % k: F(b) for k in range(9)})
    entries = [E('f%d' % k, b'%d ' % k * 700) for k in range(300)]
    archive = Archive(entries)
    archive.headers.reverse()
    archive.central = b''.join(archive.headers)
    yield Case('headers/backwards', archive.bytes(), files(*entries))
    random.Random(9).shuffle(archive.headers)
    archive.central = b''.join(archive.headers)
    yield Case('headers/shuffled', archive.bytes(), files(*entries))
    first, second = entries[:150], entries[150:]
    archive = Archive(entries)
    archive.central = b''.join(archive.headers[:150]) + b'PK\5\5\4\0sign' + b''.join(archive.headers[150:])
    yield Case('headers/directory_breaks_off', archive.bytes(), dict(files(*first), **files(*second)) if 0 else
               files(*first), x=2, says=b'not the number', note='another record between the central headers')
    archive.central = b''.join(archive.headers) + b'PK\5\5\4\0sign'
    yield Case('headers/directory_signature', archive.bytes(), files(*entries))
    broken = bytearray(b''.join(archive.headers))
    at = len(b''.join(archive.headers[:200]))
    broken[at + 28:at + 30] = b'\xff\xff'
    archive.central = bytes(broken)
    yield Case('headers/directory_name_too_long', archive.bytes(), files(*entries[:200]), x=2)
    yield Case('headers/overlapping', zipped(ok, *[E('o%d' % k, b, local=0, absent=True) for k in range(500)]),
               dict([('ok', F(b))] + [('o%d' % k, F(b)) for k in range(500)]), note='unzip takes it for a zip bomb')
    inner = zipped(E('inner', a))
    outer = E('outer', inner, 0)
    skip = len(outer.local_header())
    yield Case('headers/entry_inside_another', zipped(outer, E('inner', a, local=skip, absent=True)),
               {'outer': F(inner), 'inner': F(a)})


@group
def many_entries():
    entries = [E('d%02d/f%d' % (k % 50, k), b'%d' % k) for k in range(70000)]
    yield Case('many/70000_without_zip64', zipped(*entries), files(*entries), threads=(1, 4, 0))
    yield Case('many/65535', zipped(*entries[:65535]), files(*entries[:65535]), threads=(4, 0))
    del entries
    empty = [E('e%d' % k, b'', 8 * (k & 1)) for k in range(5000)]
    yield Case('many/empty_files', zipped(*empty), files(*empty))
    deep = [E('/'.join(random.Random(k).choices('abcdef', k=12)) + '/f%d' % k, b'%d' % k) for k in range(3000)]
    yield Case('many/new_folders_everywhere', zipped(*deep), files(*deep), stress=True)


# ---------------------------------------------------------------------------------------------------------------------
# Commands


@group
def commands():
    one = zipped(E('x', b'data'))

    def with_arguments(*arguments):
        return lambda argv, out: [argv[0]] + [a.replace('OUT', out).replace('ZIP', argv[2]) for a in arguments]
    usage = [[], ['x'], ['x', 'ZIP', '-o'], ['x', 'ZIP', '-j'], ['x', 'ZIP', '-j', '0'], ['x', 'ZIP', '-j', '-1'],
             ['x', 'ZIP', '-j', '99999999999999999999'], ['x', 'ZIP', '-j', 'x'], ['x', 'ZIP', 'more'],
             ['x', 'ZIP', '-o', ''], ['q', 'ZIP'], ['', 'ZIP'], ['x', '/nonexistent/a.zip'], ['x', '/dev/null'],
             ['x', '/'], ['x', ''], ['t', '/proc/self/mem'], ['t', '/dev/zero']]
    yield Many('commands/refused', [Case('', one, None, x=1, wrap=with_arguments(*u), threads=(0,), commands='x')
                                    for u in usage])
    yield Case('commands/list', one, None, wrap=with_arguments('l', 'ZIP'), commands='x', threads=(0,))
    yield Case('commands/o_and_folder_in_one', one, {'x': F(b'data')}, threads=(1,), commands='x',
               wrap=with_arguments('x', 'ZIP', '-oOUT'))
    lying = zipped(E('x', b'data' * 100, 8, size=2**63), E('y', b'data' * 100, 8, size=2**64 - 1),
                   E('z', b'data' * 100, 8), E('w', b'data' * 100, 8, packed=2**63), E('v', b'data' * 99, 8, size=2**41))
    yield Case('commands/bench_lying_sizes', lying, None, x=2, wrap=with_arguments('b', 'ZIP', '-r', '1'), commands='x',
               threads=(0,))
    odd = zipped(E('', b'a'), E('..', b'a'), E('x\0y', b'a'), folder('/'), E('\xff\n', b'a'), E('x', b'', size=2**64 - 1))
    yield Case('commands/list_odd', odd, None, wrap=with_arguments('l', 'ZIP'), commands='x', threads=(0,))


# ---------------------------------------------------------------------------------------------------------------------
# Large entries, which several threads work on

GOOD = 'good'


def large(name, data, raw, **more):
    """One large entry that is right, between two small ones."""
    a = b'small'
    return Case(name, archive_of([E('a', a), E('big', data, raw=raw), E('z', a)]),
                {'a': F(a), 'big': F(data), 'z': F(a)}, **more)


def archive_of(entries, **more):
    """The parts of the archive's bytes, which are not joined here."""
    it = Archive(entries, **more)
    return it.head + [it.central, it.end()]


@group
def large_good():
    yield large('large/text_4_MB_and_a_bit', Text.plain(0, 1), Text.packed(0, 1) + LAST)
    yield large('large/text_8_MB', Text.plain(0, 2), Text.packed(0, 2) + LAST)
    yield large('large/text_20_MB', Text.plain(0, 5), Text.packed(0, 5) + LAST, stress=True)


@group
def large_text_136_MB():
    yield large('large/text_136_MB', Text.plain(0, 34), Text.packed(0, 34) + LAST)


@group
def large_stored():
    data = Text.plain(3, 9)
    yield Case('large/stored_24_MB', archive_of([E('a', b'small'), E('big', data, 0, b''.join(data.chunks()))]),
               {'a': F(b'small'), 'big': F(data)})


def whole_stream(size, *options):
    return deflate(b''.join(Text.plain(0, size >> 22).chunks())[:size], *options)


@group
def large_fixed():
    size = 20 << 20
    yield large('large/all_blocks_fixed', Text.plain(0, 5), whole_stream(size, 6, 8, zlib.Z_FIXED))


@group
def large_level_9():
    yield large('large/one_piece_of_deflate', Text.plain(0, 4), whole_stream(16 << 20, 9, 9))


@group
def large_tiny_blocks():
    # A memory level of 1 makes a block for each 127 symbols.
    size = 12 << 20
    yield large('large/tiny_blocks', Text.plain(0, 3), whole_stream(size, 5, 1))


@group
def large_huffman_only():
    yield large('large/no_matches', Text.plain(0, 3), whole_stream(12 << 20, 1, 8, zlib.Z_HUFFMAN_ONLY))


@group
def large_blocks_of_all_kinds():
    text = [Text.packed(k, k + 1) for k in range(4)]
    r = random.Random(11)
    noise = r.randbytes(3 << 20)
    data = [Text.plain(0, 1), noise, Text.plain(2, 3)]
    # The third part of the text refers to the end of the second one, which is not there: so it's made again.
    third = b''.join(Text.plain(2, 3).chunks())
    raw = text[0] + stream((stored, noise)) + deflate(third, before=noise)
    yield large('large/noise_in_stored_blocks', Blob(*data), raw)
    raw = Text.packed(0, 1) + stream((stored, b''), *[(stored, b'')] * 200000, (fixed, []), *[(fixed, [])] * 99999) + \
        deflate(b''.join(Text.plain(1, 2).chunks()))
    yield large('large/300000_empty_blocks', Blob(Text.plain(0, 1), Text.plain(1, 2)), raw)
    # Tiny dynamic blocks: each has a header, one literal and one match.
    tiny = stream((dynamic, [97, (258, 1)]), (stored, b''))
    each = b'a' * 259
    assert inflate(tiny * 3 + LAST) == each * 3
    yield large('large/40000_dynamic_blocks_of_259_bytes', Blob((each, 40000)), tiny * 40000 + LAST)
    none = stream((dynamic, []), (stored, b''))
    raw = Text.packed(0, 1) + none * 20000 + deflate(third, before=b''.join(Text.plain(0, 1).chunks()))
    yield large('large/20000_empty_dynamic_blocks', Blob(Text.plain(0, 1), third), raw)


@group
def large_one_block():
    # Nine bytes for seven literals and a match of 258 bytes, 400000 times, all in one dynamic block.
    literals = lengths_of([(k, 8) for k in range(254)] + [(256, 8), (285, 8)], 286)
    distances = lengths_of([(16, 1), (17, 1)], 18)
    r = random.Random(4)
    items = [it for _ in range(1000)
             for it in [r.randrange(97, 123) for _ in range(7)] + [(258, r.randint(257, 384))]]

    def block(b, times):
        dynamic_header(b, literals, distances)
        at = b.length() // 8 + 1
        for _ in range(times):
            put_items(b, items, codes(literals), codes(distances))
        put_items(b, [END], codes(literals), None)
        fixed(b, [], True)
        return at
    once, twice = Bits(), Bits()
    at = block(once, 1)
    block(twice, 2)
    once, twice = once.done(), twice.done()
    # The items take whole bytes, so that the bytes repeat too.
    period = 9000
    repeat = twice[at:at + period]
    raw = Text.packed(0, 1) + twice[:at] + repeat * 399 + once[at:]
    # What the items give depends on the bytes before them, until these are used up.
    before = b''.join(Text.plain(0, 1).chunks())
    parts = [expand(before[-32768:], items)]
    while len(parts) < 2 or parts[-1] != parts[-2]:
        parts.append(expand(parts[-1][-32768:], items))
    data = Blob(Text.plain(0, 1), *parts, (parts[-1], 400 - len(parts)))
    yield large('large/one_huge_block', data, raw)


@group
def large_false_starts():
    # Stored blocks that hold valid deflate streams: a scout finds blocks in there that are none.
    inner = Text.packed(4, 5)
    noise = inner * 3
    text = b''.join(Text.plain(0, 2).chunks())
    raw = Text.packed(0, 2) + stream((stored, noise)) + deflate(text, before=noise)
    data = Blob(Text.plain(0, 2), noise, Text.plain(0, 2))
    yield large('large/streams_in_stored_blocks', data, raw, stress=True)
    # The same, where the stream inside goes on after the end of the stored block, so that it falls into step.
    piece = Text.packed(5, 6)[:40000]
    out, plain = [Text.packed(0, 1)], [Text.plain(0, 1)]
    for k in range(60):
        words = some_text(1000 + k, 200000)
        out += [stream((stored, piece)), deflate(words, flush=zlib.Z_SYNC_FLUSH)]
        plain += [piece, words]
    yield large('large/false_starts_in_every_piece', Blob(*plain), b''.join(out) + LAST, stress=True)
    # Headers that are right, with data that soon is not.
    header = stream((dynamic, [97] * 30, {'end': False}))
    junk = (header + b'\xff' * 6) * 20000
    raw = Text.packed(0, 2) + stream((stored, junk)) + deflate(text, before=junk)
    yield large('large/false_headers', Blob(Text.plain(0, 2), junk, Text.plain(0, 2)), raw)


@group
def large_little_output():
    """Much data that gives little at first: the window before a piece is then shorter than 32 KiB."""
    none = stream((dynamic, []), (stored, b''))
    text = b''.join(Text.plain(0, 1).chunks())
    lead = b'0123456789'
    few = stream((fixed, list(lead)), (stored, b''))
    first = deflate(text, before=lead, flush=zlib.Z_SYNC_FLUSH)
    rest = first + Text.packed(1, 6) + LAST
    # The first pieces end among the empty blocks.
    many = none * (4000000 // len(none))
    yield large('large/ten_bytes_and_then_empty_blocks', Blob(lead, Text.plain(0, 6)), few + many + rest)
    # Now a match that reaches before the start: it has to be refused, whatever the buffer holds.
    for k, (length, distance) in enumerate([(3, 11), (258, 1000), (100, 32768), (258, 11)]):
        bad = stream((dynamic, [(length, distance)]), (stored, b''))
        assert inflate(few + bad) is None and inflate(few + none * 9 + bad + LAST) is None
        # What it gives if zeros stand before the start. The CRC is that of this.
        got = expand(bytes(32768) + lead, [(length, distance)])
        for where, before in (('early', none), ('late', many)):
            raw = few + before + bad + none * 9 + rest
            e = E('big', Blob(lead, got, Text.plain(0, 6)), raw=raw)
            yield Case('large/%d_bytes_from_%d_before_%s' % (length, distance, where), archive_of([e, E('ok', b'x')]),
                       {'ok': F(b'x'), 'big': Any()}, x=2, says=b'invalid deflate data', stress=True)


def broken_large(name, raw, size, **more):
    """A large entry that can't be decoded, between two that can."""
    a = b'small'
    e = E('big', b'', raw=raw, size=size, crc=12345)
    return Case(name, archive_of([E('a', a), e, E('z', a)]), {'a': F(a), 'big': Any(), 'z': F(a)}, x=2,
                stress=True, **more)


BAD = ['type_3', 'stored_wrong_check', 'length_symbol_286', 'the_other_distance', 'code_lengths_too_many']


@group
def large_broken_4_MB_parts():
    streams = broken_streams()
    parts = [Text.packed(k, k + 1) for k in range(6)]
    size = 6 * TEXT_PART
    for where, k in (('first', 0), ('middle', 3), ('last', 6)):
        for bad in BAD:
            raw = b''.join(parts[:k]) + streams[bad] + b''.join(parts[k:]) + LAST
            yield broken_large('large/%s_in_the_%s_piece' % (bad, where), raw, size)


@group
def large_broken_bytes():
    raw = Text.packed(0, 6) + LAST
    r = random.Random(77)
    data = Text.plain(0, 6)
    for where, at in (('first', 5000), ('middle', len(raw) // 2), ('last', len(raw) - 5000)):
        broken = bytearray(raw)
        broken[at:at + 40] = r.randbytes(40)
        yield broken_large('large/random_bytes_in_the_%s_piece' % where, bytes(broken), len(data))
    yield broken_large('large/cut_in_the_first_piece', raw[:200000], 200000 * 9)
    yield broken_large('large/cut_in_the_middle', raw[:len(raw) // 2], len(data))
    yield broken_large('large/cut_at_the_end', raw[:-1], len(data))
    # The CRC alone is wrong: the file is there.
    yield Case('large/wrong_crc', archive_of([E('big', data, raw=raw, crc=1), E('ok', b'x')]),
               {'big': F(data), 'ok': F(b'x')}, x=2, says=b'CRC')


@group
def large_sizes():
    raw = Text.packed(0, 6) + LAST
    data = Text.plain(0, 6)
    yield broken_large('large/size_too_small_by_1', raw, len(data) - 1)
    yield broken_large('large/size_too_large_by_1', raw, len(data) + 1)
    yield broken_large('large/size_half', raw, len(data) // 2)
    yield broken_large('large/size_a_third_more', raw, len(data) * 4 // 3)
    yield broken_large('large/size_at_the_limit', raw, len(raw) * 1032)
    # The stream ends in the middle of the packed data. More follows, and even a stream that is right.
    size = 2 * TEXT_PART
    raw = Text.packed(0, 2) + LAST + Text.packed(2, 6) + LAST
    yield large('large/stream_ends_early', Text.plain(0, 2), raw, note='7-Zip gives an error for data after the end')
    yield broken_large('large/stream_ends_early_for_the_size', raw, len(data))


@group
def large_stored_wrong():
    data = b''.join(Text.plain(0, 3).chunks())
    a = b'small'
    for name, more in (('crc', dict(crc=1)), ('size_smaller', dict(size=len(data) - 1)),
                       ('size_larger', dict(size=len(data) + 1)), ('packed_smaller', dict(packed=len(data) - 1)),
                       ('both_larger', dict(size=len(data) + 5, packed=len(data) + 5)),
                       ('both_huge', dict(size=2**40, packed=2**40))):
        yield Case('large/stored_%s' % name, archive_of([E('a', a), E('big', data, 0, **more), E('z', a)]),
                   {'a': F(a), 'big': F(data) if name == 'crc' else Any(), 'z': F(a)}, x=2)


@group
def large_many_jobs():
    # Twenty entries that are jobs at the same time. Some fail, and the others must not suffer.
    parts = [Text.packed(k, k + 1) for k in range(3)]
    raw = b''.join(parts[:2]) + LAST
    data = Text.plain(0, 2)
    bad = parts[0] + broken_streams()['type_3'] + parts[1] + LAST
    entries, tree = [], {}
    for k in range(20):
        if k % 3 == 1:
            entries.append(E('bad%d' % k, data, raw=bad))
            tree['bad%d' % k] = Any()
        else:
            entries.append(E('good%d' % k, data, raw=raw))
            tree['good%d' % k] = F(data)
    yield Case('large/twenty_at_once', archive_of(entries), tree, x=2, says=b'7 of 20', stress=True)
    same = [E('x', data, raw=raw) for k in range(5)] + [E('x', Text.plain(0, 1), raw=parts[0] + LAST)]
    yield Case('large/same_name', archive_of(same), {'x': F(Text.plain(0, 1))}, stress=True)
    turned = same[::-1]
    yield Case('large/same_name_2', archive_of(turned), {'x': F(data)}, stress=True)

    def in_the_way(out, jail):
        os.makedirs(out + '/good0/sub')
        os.makedirs(out + '/good2/sub')
        os.mkdir(out + '/good3')
    yield Case('large/folders_in_the_way', archive_of(entries[:6]),
               {'good0/sub': D(), 'good2/sub': D(), 'bad1': Any(), 'bad4': Any(), 'good3': F(data), 'good5': F(data)},
               x=2, prepare=in_the_way, says=b'4 of 6')


# ---------------------------------------------------------------------------------------------------------------------
# Limits


def bomb(size):
    """A stream of zeros, 1030 bytes for each of its own."""
    each = 1 << 20
    part = deflate(bytes(each * 4), 9, flush=zlib.Z_FULL_FLUSH)
    return part * (size // (each * 4)) + LAST, Blob((bytes(each), size // each))


MB200 = 200 << 20


@group
def bombs():
    raw, data = bomb(100 << 20)
    head = E('b0', data, raw=raw)
    entries = [head] + [E('b%d' % k, b'', 8, raw, size=len(data), crc=head.crc, local=0, absent=True) for k in range(1, 30)]
    yield Case('limits/bomb_of_100_KB_for_3_GB', archive_of(entries), None, commands='t', memory=MB200)
    raw, data = bomb(2 << 30)
    yield Case('limits/bomb_of_2_MB_for_2_GB', archive_of([E('b', b'', raw=raw, size=2 << 30, crc=0)]), None,
               t=2, commands='t', memory=MB200)


@group
def limits():
    raw, data = bomb(100 << 20)
    text = Text.plain(0, 5)
    big = E('big', text, raw=Text.packed(0, 5) + LAST)
    small = [E('s%d' % k, b'%d ' % k * 5000) for k in range(300)]
    both = archive_of([big, E('bomb', data, raw=raw)] + small)
    tree = dict([(e.name, Any()) for e in small] + [('big', Any()), ('bomb', Any())])
    unlimited = resource.RLIM_INFINITY
    yield Case('limits/file_size', both, tree, x=2, t=0, limits=[(resource.RLIMIT_FSIZE, 1 << 20)],
               ignored=[signal.SIGXFSZ], says=b'cannot write', stress=True)
    yield Case('limits/file_size_0', both, tree, x=2, t=0, limits=[(resource.RLIMIT_FSIZE, 0)],
               ignored=[signal.SIGXFSZ], stress=True, note='nor can it say so')

    def on_small_disk(argv, out):
        # A file system of its own, in a name space of its own, which ends with the program.
        return ['/usr/bin/unshare', '-Urm', '/bin/sh', '-c',
                'mkdir -p "$0" && mount -t tmpfs -o size=%s tmpfs "$0" && exec "$@"' % '8m', out] + argv
    yield Case('limits/full_disk', both, None, x=2, t=0, commands='x', wrap=on_small_disk, says=b'cannot write',
               stress=True)

    def no_inodes(argv, out):
        return ['/usr/bin/unshare', '-Urm', '/bin/sh', '-c',
                'mkdir -p "$0" && mount -t tmpfs -o size=1g,nr_inodes=50 tmpfs "$0" && exec "$@"', out] + argv
    yield Case('limits/no_more_inodes', both, None, x=2, t=0, commands='x', wrap=no_inodes)
    full = files(big, *small)
    full['bomb'] = F(data)
    yield Case('limits/few_open_files', both, tree, x={0, 2}, t=0, limits=[(resource.RLIMIT_NOFILE, 16)])
    yield Case('limits/no_open_files', both, None, x=1, t=1, limits=[(resource.RLIMIT_NOFILE, 3)])
    yield Case('limits/no_threads', both, full, x=0, t=0, limits=[(resource.RLIMIT_NPROC, 1)])
    yield Case('limits/no_stack_limit', both, full, limits=[(resource.RLIMIT_STACK, unlimited)])
    yield Case('limits/small_stack', both, full, limits=[(resource.RLIMIT_STACK, 1 << 20)])
    yield Case('limits/address_space_1_GB', both, full, limits=[(resource.RLIMIT_AS, 1 << 30)])

    def cannot_speak(argv, out):
        return ['/bin/sh', '-c', 'exec "$@" 2>/dev/full', 'sh'] + argv
    yield Case('limits/messages_cannot_be_written', zipped(E('a', b'data', crc=1), E('b', b'data')),
               {'a': F(b'data'), 'b': F(b'data')}, x=2, wrap=cannot_speak)

    def closed(argv, out):
        return ['/bin/sh', '-c', 'exec "$@" 0<&- 1>&- 2>&-', 'sh'] + argv
    yield Case('limits/standard_files_closed', zipped(E('a', b'data', crc=1), E('../b', b'data')),
               {'a': F(b'data'), 'b': F(b'data')}, x=2, wrap=closed)



# ---------------------------------------------------------------------------------------------------------------------
# All of it


def shown(name, found, seconds, memory):
    line = '%-4s %-52s %6.2f s %4d MB' % ('FAIL' if found else 'ok', name, seconds, memory >> 20)
    for problem, runs in list(found.items())[:6]:
        line += '\n       %s: %s' % (', '.join(runs[:6]) + (' ...' if len(runs) > 6 else ''), problem)
    if len(found) > 6:
        line += '\n       and %d more problems' % (len(found) - 6)
    return line


def run_case(spawner, options, item):
    """All runs of a case, or of many. Gives a line of text and whether it passed."""
    start = time.monotonic()
    found = collections.OrderedDict()
    memory = 0
    cases = item.cases if isinstance(item, Many) else [item]
    for k, case in enumerate(cases):
        place = Place(options, item.name + ('.%d' % k if len(cases) > 1 else ''))
        put_archive(case, place)
        for command in case.commands:
            for threads in case.threads:
                try:
                    problems, ran = run_one(spawner, options, case, place, command, threads, options.nice)
                    memory = max(memory, ran.memory)
                except Exception:
                    problems = ['the test itself failed: ' + traceback.format_exc()]
                run = '%s -j %s' % (command, threads or 'default')
                for problem in problems:
                    found.setdefault(problem, []).append('#%d %s' % (k, run) if len(cases) > 1 else run)
        if not options.keep:
            wipe(place.path)
    return shown(item.name, found, time.monotonic() - start, memory), not found


def stress_case(spawner, options, case):
    """Runs a case again and again, on the default number of threads and on few."""
    if isinstance(case, Many) or not case.stress:
        return None
    start = time.monotonic()
    found = collections.OrderedDict()
    memory = 0
    place = Place(options, case.name)
    put_archive(case, place)
    r = random.Random(options.seed)
    for k in range(options.stress):
        command = case.commands[k % len(case.commands)]
        threads = r.choice([0, 0, 64, 33, 16, 8, 5, 4, 3, 2])
        cores = r.choice([None, r.sample(sorted(os.sched_getaffinity(0)), min(r.choice([1, 2, 3, 6]),
                                                                              len(os.sched_getaffinity(0))))])
        # Few cores and many threads: they are stopped in odd places.
        problems, ran = run_one(spawner, options, case, place, command, threads or 64, options.nice, cores)
        memory = max(memory, ran.memory)
        for problem in problems:
            found.setdefault(problem, []).append('#%d %s -j %d on %s cores' % (
                k, command, threads or 64, len(cores) if cores else 'all'))
    if not options.keep:
        wipe(place.path)
    return shown(case.name, found, time.monotonic() - start, memory), not found


def compare_all(spawner, options, item):
    cases = item.cases if isinstance(item, Many) else [item]
    for k, case in enumerate(cases):
        if len(cases) > 1:
            case.name = '%s.%d' % (item.name, k)
    return '\n'.join(compare_case(spawner, options, case)[0] for case in cases), True


def work(options, spawner, next_group, results):
    act = compare_all if options.compare else stress_case if options.stress else run_case
    while True:
        with next_group.get_lock():
            g = next_group.value
            next_group.value += 1
        if g >= len(GROUPS):
            break
        try:
            for item in GROUPS[g]():
                if options.only and not re.search(options.only, item.name):
                    continue
                if options.list:
                    results.put((g, item.name, True))
                    continue
                got = act(spawner, options, item)
                if got:
                    results.put((g,) + got)
        except Exception:
            results.put((g, 'FAIL %s: the test itself failed: %s' % (GROUPS[g].__name__, traceback.format_exc()), False))
        results.put((g, None, True))
    spawner.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--tool', default=os.path.join(HERE, '..', 'bin', 'rattlezip'))
    parser.add_argument('--work', default='/dev/shm/rz/work_hostile/test')
    parser.add_argument('--only', help='only the cases whose names have a match for this regular expression')
    parser.add_argument('--workers', type=int, default=8, help='how many cases run at a time')
    parser.add_argument('--nice', type=int, default=0)
    parser.add_argument('--list', action='store_true')
    parser.add_argument('--keep', action='store_true', help='leave the archives and what the last run of each made')
    parser.add_argument('--compare', action='store_true')
    parser.add_argument('--stress', type=int, default=0)
    parser.add_argument('--seed', type=int, default=1)
    options = parser.parse_args()
    options.tool = os.path.abspath(options.tool)
    start = time.monotonic()
    wipe(options.work)
    os.makedirs(options.work)
    # They are started while this process is still small.
    spawners = [Spawner() for _ in range(options.workers)]
    Text.make(options)
    next_group = multiprocessing.Value('i', 0)
    results = multiprocessing.Queue()
    workers = [multiprocessing.Process(target=work, args=(options, s, next_group, results)) for s in spawners]
    for w in workers:
        w.start()
    lines = [[] for _ in GROUPS]
    done = [False] * len(GROUPS)
    passed = failed = shown_groups = 0
    while shown_groups < len(GROUPS):
        g, line, ok = results.get()
        if line is None:
            done[g] = True
        else:
            lines[g].append(line)
            passed += ok
            failed += not ok
        # The groups are shown in their order, whichever ends first.
        while shown_groups < len(GROUPS) and (lines[shown_groups] or done[shown_groups]):
            for line in lines[shown_groups]:
                print(line, flush=True)
            lines[shown_groups] = []
            if not done[shown_groups]:
                break
            shown_groups += 1
    for w in workers:
        w.join()
    if not options.keep:
        wipe(options.work)
    print('%d passed, %d failed, in %.0f s' % (passed, failed, time.monotonic() - start))
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
