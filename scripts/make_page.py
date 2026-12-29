#!/usr/bin/env python3
"""Makes docs/index.html, the page with the results, and the tables in README.md, from the raw numbers in results/.

usage: make_page.py [--owner GITHUB-NAME]

It stops if something that the text claims doesn't hold for the numbers. The owner is only needed for the links, and is
taken from the address of the repository if it isn't given."""
import argparse, base64, html, json, math, os, re, statistics, subprocess

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
load = lambda name: json.load(open(f'{ROOT}/results/{name}'))
ME, ONE = 'RattleZip', 'RattleZip -j 1'
LABEL = {
    ME: 'RattleZip', ONE: 'RattleZip, 1 thread', 'libdeflate, parallel': 'libdeflate, in parallel', 'ripunzip': 'ripunzip 2.0.3',
    '7zz 26.06': '7-Zip 26.06', 'unzip 6.0': 'unzip 6.0', 'p7zip 16.02': 'p7zip 16.02', 'BusyBox 1.30.1': 'BusyBox 1.30.1',
    'Python 3.10 zipfile': 'Python 3.10', 'libarchive 3.6.0': 'libarchive 3.6.0'}
# name: what it is called, how much is in it, what that is, how it was packed
ARCHIVES = {
    'silesia_zip9': ('Silesia', '12 files, 212 MB', 'The Silesia corpus, a usual test for compressors: texts, programs, a database, medical images', 'packed with zip -9'),
    'silesia_store': ('Silesia, stored', '12 files, 212 MB', 'The same without compression, so there is nothing to decompress', 'packed with zip -0'),
    'enwik9_orig': ('enwik9', '1 file, 1 GB', 'The first gigabyte of an English Wikipedia dump', 'packed by its author'),
    'toolchain_zip6': ('Rust toolchain', '238 files, 879 MB', 'A Rust toolchain: programs and libraries', 'packed with zip -6'),
    'mixed_zip6': ('Mixed', '2,008 files, 582 MB', 'Zeros, random data, repeated text, 2,000 small texts, links and odd names', 'packed with zip -6'),
    'rattle_src_zip6': ("Rattle's sources", '71,267 files, 1.04 GB', 'The source code of Rattle, with its links followed', 'packed with zip -6'),
    'many_small_zip64': ('Small files', '100,000 files, 192 MB', 'Pieces of a novel, up to 9 KB each', "packed with Python's zipfile")}
QUIET_TOOLS = [ME, 'libdeflate, parallel', 'ripunzip', '7zz 26.06', 'unzip 6.0', ONE]
BUSY_TOOLS = [ME, 'ripunzip', '7zz 26.06', 'p7zip 16.02', 'libarchive 3.6.0', 'Python 3.10 zipfile', 'unzip 6.0', 'BusyBox 1.30.1', ONE]
DISK_TOOLS = [ME, 'ripunzip', '7zz 26.06', 'unzip 6.0']
esc = lambda t: html.escape(t).replace('&#x27;', '’').replace('1 thread', '1&nbsp;thread')
med = lambda t: statistics.median(t) * 1000
ms = lambda x: f'{x:,.0f} ms'
ratio_of = lambda r: f'{r:.1f}' if r < 9.95 else f'{r:.0f}'
times = lambda r: ratio_of(r) + 'x'
span = lambda v: f'{ratio_of(min(v))} to {ratio_of(max(v))}'


def decoders():
    """results/decode.txt: MB/s of each decoder for each archive, and how much faster than libdeflate each Silesia file was."""
    speed, gains, name = {}, [], None
    for line in open(f'{ROOT}/results/decode.txt'):
        if line.startswith('== '): name = line.split()[1][:-4]; speed[name] = {}
        elif m := re.match(r'(\S+): .* decode (\d+) MB/s', line): speed[name][{'total': ME}.get(m[1], m[1])] = int(m[2])
        elif (m := re.search(r'([+-][\d.]+)%', line)) and name.startswith('silesia'): gains.append(float(m[1]))
    return speed, gains


def table(data, tools, label, notes={}, names=ARCHIVES):
    """An HTML table: archives down, programs across, each with its median in ms and how many times as long as RattleZip it took."""
    head = ''.join(f'<th scope="col"{" class=me" if t == ME else ""}>{esc(LABEL[t])}</th>' for t in tools)
    rows = ''
    for n in names:
        if n not in data: continue
        base = med(data[n][ME]); cells = ''
        for t in tools:
            m = med(data[n][t]); note = notes.get((n, t), '')
            cells += f'<td class=me>{m:,.0f}</td>' if t == ME else f'<td>{m:,.0f}{note}<span>{ratio_of(m / base)}&times;</span></td>'
        rows += f'<tr><th scope="row">{esc(ARCHIVES[n][0])}<small>{esc(ARCHIVES[n][1])}</small></th>{cells}</tr>\n'
    return f'<div class="scroll" tabindex="0" role="region" aria-labelledby="{label}"><table class="data" aria-labelledby="{label}"><thead><tr><th scope="col">Archive</th>{head}</tr></thead><tbody>\n{rows}</tbody></table></div>'


def ruler(top, step, unit, every=1):
    """A scale as on a drawing: blocks of half a step, and a figure under each step."""
    marks = ''.join(f'<span style="left:{k * step / top * 100:.3f}%">{k * step:,}</span>' for k in range(0, round(top / step) + 1, every))
    return f'<div class="ruler" aria-hidden="true"><i></i>{marks}<em>{unit}</em></div>'


def race(data, name, tools, shown):
    """The bars for one archive, drawn to scale. Their lengths are times, so that they can be replayed as they were."""
    runs = {t: data[name][t] for t in tools}; most = max(med(v) for v in runs.values()); rows = ''
    step = next(x for x in (10, 20, 50, 100, 200, 500, 1000, 2000) if most / x <= 8); top = math.ceil(most / step) * step
    for t in tools:
        m = med(runs[t]); r = ratio_of(m / med(runs[ME])); size = ''
        tip = f'{LABEL[t]}|median {ms(m)}|best {ms(min(runs[t]) * 1000)}, {len(runs[t])} runs|{"" if t == ME else r + " times as long as RattleZip"}'
        if t == '7zz 26.06': size = f'<div class="dim{" short" if m / top < .33 else ""}" style="width:{m / top * 100:.2f}%"><span>{r} times as long as RattleZip</span></div>'
        rows += (f'<tr{" class=me" if t == ME else ""}><th scope="row">{esc(LABEL[t])}</th><td><div class="lane"><div class="bar" tabindex="0" data-tip="{esc(tip)}">'
                 f'<i style="width:{m / top * 100:.2f}%" data-ms="{m:.0f}"></i><b>{ms(m)}</b></div>{size}</div></td></tr>')
    a = ARCHIVES[name]
    return (f'<div class="plot" id="race-{name}" style="--step:{step / top * 100:.3f}%" data-top="{top}"{"" if shown else " hidden"}><p class="what"><b>{esc(a[0])}.</b> {esc(a[2])}. {esc(a[1])}, {esc(a[3])}.</p>'
            f'<table class="race" aria-label="Time to extract {esc(a[0])}"><tbody>{rows}</tbody></table>{ruler(top, step, "ms")}<div class="cursor" aria-hidden="true"></div></div>')


def dots(speed, kinds):
    """Fig. 2: each decoder's speed as a mark on a common scale."""
    top, step, rows = 4500, 500, ''
    assert max(s[ME] for s in speed.values()) < top
    at = lambda v: f'{v / top * 100:.2f}%'
    for n, k in kinds.items():
        s = speed[n]; lib = s['libdeflate']; gain = f'+{(s[ME] / lib - 1) * 100:.0f}%'
        tip = f'{k}|RattleZip {s[ME]:,} MB/s|libdeflate {lib:,}|ISA-L {s["isal"]:,}, zlib-ng {s["zlib-ng"]:,}, zlib-rs {s["zlib-rs"]:,}'
        others = ''.join(f'<i class="tick" style="left:{at(s[t])}"></i>' for t in ('isal', 'zlib-ng', 'zlib-rs'))
        rows += (f'<tr><th scope="row">{esc(k)}</th><td><div class="lane" tabindex="0" data-tip="{esc(tip)}">{others}<u style="left:{at(lib)};width:{at(s[ME] - lib)}"></u>'
                 f'<i class="ring" style="left:{at(lib)}"></i><i class="box" style="left:{at(s[ME])}"></i><b style="left:{at(s[ME])}">{gain}</b></div></td></tr>')
    return f'<div class="plot" style="--step:{step / top * 100:.3f}%"><table class="dots" aria-label="Speed of RattleZip\'s decoder against libdeflate"><tbody>{rows}</tbody></table>{ruler(top, step, "MB/s", 2)}</div>'


def markdown(data, tools, head):
    lines = ['| ' + ' | '.join(head) + ' |', '|---|' + '--:|' * len(tools)]
    for n in ARCHIVES:
        base = med(data[n][ME])
        cells = [f'**{ms(base)}**' if t == ME else f'{ms(med(data[n][t]))} ({times(med(data[n][t]) / base)})' for t in tools]
        lines.append(f'| {ARCHIVES[n][0]} ({ARCHIVES[n][1]}) | ' + ' | '.join(cells) + ' |')
    return '\n'.join(lines)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    origin = subprocess.run(['git', '-C', ROOT, 'remote', 'get-url', 'origin'], capture_output=True, text=True).stdout
    m = re.search(r'github\.com[:/]([\w-]+)/', origin)
    p.add_argument('--owner', default=m[1] if m else 'OWNER'); owner = p.parse_args().owner
    quiet, busy, disk, again = {**load('ram_1.json'), **load('ram_2.json')}, load('busy.json'), load('disk.json'), load('disk_rattle_src.json')
    # The sources were extracted to disk a second time, to see whether a slow run was an accident. All runs count.
    for t, v in again['rattle_src_zip6'].items(): disk['rattle_src_zip6'][t] += v
    speed, gains = decoders()

    # What the text says has to hold.
    for data, tools in ((quiet, QUIET_TOOLS[1:-1]), (busy, BUSY_TOOLS[1:-1]), (disk, DISK_TOOLS[1:])):
        for n in data:
            for t in tools: assert med(data[n][ME]) < med(data[n][t]), (n, t)
    # In memory, the slowest run of RattleZip was faster than the fastest of any other program.
    for data, tools in ((quiet, QUIET_TOOLS[1:-1]), (busy, BUSY_TOOLS[1:-1])):
        for n in data:
            for t in tools: assert max(data[n][ME]) < min(data[n][t]), (n, t)
    for n, s in speed.items(): assert max(s, key=s.get) == ME and sorted(s, key=s.get)[-2] == 'libdeflate', n
    assert len(gains) == 24 and min(gains) > 0
    ratio = lambda data, t, base=ME, names=ARCHIVES: [med(data[n][t]) / med(data[n][base]) for n in names if n in data]
    faster = [(s[ME] / s['libdeflate'] - 1) * 100 for s in speed.values()]
    slowed = [med(busy[n][ME]) / med(quiet[n][ME]) for n in ARCHIVES]
    seven_slowed = [med(busy[n]['7zz 26.06']) / med(quiet[n]['7zz 26.06']) for n in ARCHIVES]
    slow = max(disk['rattle_src_zip6'][ME])
    spread = max(max(v) / min(v) for t in busy.values() for v in t.values())

    # The decoder: a pair of bars for each archive, and a table with all five.
    kinds = {'silesia_zip9': 'Silesia, zip -9', 'silesia_7z5': 'Silesia, 7-Zip', 'enwik9_orig': 'enwik9', 'enwik9_zip1': 'enwik9, zip -1',
             'toolchain_zip6': 'Rust toolchain', 'mixed_zip6': 'Mixed', 'rattle_src_zip6': "Rattle's sources, zip -6",
             'rattle_src_7z9': "Rattle's sources, 7-Zip", 'many_small_zip64': 'Small files'}
    assert set(kinds) == set(speed)
    full = ''; md = ['| Archive | RattleZip | libdeflate 1.27 | | ISA-L 2.30 | zlib-ng 2.3.3 | zlib-rs 0.5.5 |', '|---|--:|--:|--:|--:|--:|--:|']
    for n, k in kinds.items():
        s = speed[n]; gain = f'+{(s[ME] / s["libdeflate"] - 1) * 100:.0f}%'
        others = [s[t] for t in ('isal', 'zlib-ng', 'zlib-rs')]
        full += f'<tr><th scope="row">{esc(k)}</th><td class=me>{s[ME]:,}</td><td>{s["libdeflate"]:,}</td>' + ''.join(f'<td>{v:,}</td>' for v in others) + '</tr>'
        md.append(f'| {k} | **{s[ME]:,}** | {s["libdeflate"]:,} | {gain} | ' + ' | '.join(f'{v:,}' for v in others) + ' |')

    dagger = {(n, 'BusyBox 1.30.1'): '&dagger;' for n in ('rattle_src_zip6', 'many_small_zip64')}
    values = {
        'OWNER': owner, 'V7': span(ratio(quiet, '7zz 26.06', names=quiet)), 'V7ONE': span(ratio(quiet, '7zz 26.06', ONE, quiet)),
        'PICK': ''.join(f'<button type="button" aria-pressed="{str(i == 0).lower()}" data-race="{n}">{esc(a[0])}</button>' for i, (n, a) in enumerate(ARCHIVES.items())),
        'RACES': ''.join(race(quiet, n, QUIET_TOOLS[:-1], i == 0) for i, n in enumerate(ARCHIVES)),
        'QUIET': table(quiet, QUIET_TOOLS, 'table1'), 'BUSY': table(busy, BUSY_TOOLS, 'table2', dagger), 'DISK': table(disk, DISK_TOOLS, 'table3'),
        'SLOWED': span(slowed), 'SLOWED7': span(seven_slowed), 'BUSY7': span(ratio(busy, '7zz 26.06')), 'SPREAD': f'{spread:.1f}',
        'BUSYNEXT': span([min(med(busy[n][t]) for t in BUSY_TOOLS[1:-1]) / med(busy[n][ME]) for n in ARCHIVES]),
        'DOTS': dots(speed, kinds), 'FULL': full, 'FASTER': f'{min(faster):.0f} to {max(faster):.0f}%', 'GAINS': f'{min(gains):.0f} to {max(gains):.0f}%',
        'DISK7': span(ratio(disk, '7zz 26.06')), 'SLOW': f'{slow:.1f} s', 'DISKRUNS': str(len(disk['rattle_src_zip6'][ME])),
        'ARCHIVES': ''.join(f'<tr><th scope="row">{esc(a[0])}</th><td>{esc(a[1])}</td><td>{esc(a[2])}</td><td>{esc(a[3][0].upper() + a[3][1:])}</td></tr>' for a in ARCHIVES.values())}
    # The fonts go into the page, so that it is one file and looks the same everywhere.
    for f in os.listdir(f'{ROOT}/scripts/fonts'):
        if f.endswith('.woff2'): values['FONT_' + f[:-6].replace('-', '_').upper()] = 'data:font/woff2;base64,' + base64.b64encode(open(f'{ROOT}/scripts/fonts/{f}', 'rb').read()).decode()
    page = open(f'{ROOT}/scripts/page.html').read()
    page = re.sub(r'\{\{(\w+)\}\}', lambda m: values[m[1]], page)
    os.makedirs(f'{ROOT}/docs', exist_ok=True)
    open(f'{ROOT}/docs/index.html', 'w').write(page)

    readme = open(f'{ROOT}/README.md').read()
    tables = {'quiet': markdown(quiet, QUIET_TOOLS[:-1], ['Archive', 'RattleZip', 'libdeflate, in parallel', 'ripunzip 2.0.3', '7-Zip 26.06', 'unzip 6.0']),
              'busy': markdown(busy, BUSY_TOOLS[:-1], ['Archive'] + [LABEL[t] for t in BUSY_TOOLS[:-1]]), 'decoder': '\n'.join(md)}
    for k, t in tables.items():
        readme, n = re.subn(rf'(<!-- {k} -->\n).*?(<!-- /{k} -->)', lambda m: m[1] + t + '\n' + m[2], readme, flags=re.S)
        assert n == 1, f'README.md has no place for the table "{k}"'
    readme = re.sub(r'https://[\w-]+\.github\.io/RattleZip/', f'https://{owner}.github.io/RattleZip/', readme)
    readme = re.sub(r'https://github\.com/[\w-]+/RattleZip', f'https://github.com/{owner}/RattleZip', readme)
    open(f'{ROOT}/README.md', 'w').write(readme)
    print(f"7-Zip {values['V7']}x (1 thread: {values['V7ONE']}x), busy {values['BUSY7']}x, disk {values['DISK7']}x; decoder +{values['FASTER']}, files +{values['GAINS']}")
    print(f"busy against quiet: RattleZip {values['SLOWED']}x, 7-Zip {values['SLOWED7']}x as long; the next best took {values['BUSYNEXT']}x as long when busy; runs differ by up to {values['SPREAD']}x")


if __name__ == '__main__': main()
