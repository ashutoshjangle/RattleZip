//! Reading a zip archive's directory: the end record (and its ZIP64 form), then every central header. The headers are
//! found one after another, which is quick, and then read in groups on several threads.
//! This file is in the Rust dialect, so a bad index aborts instead of reading out of bounds.

use crate::pool::Pool;
use crate::sys;
use std::sync::Mutex;

pub const KIND_FILE: u8 = 0;
pub const KIND_DIR: u8 = 1;
pub const KIND_LINK: u8 = 2;
/// A folder whose name has no part to use, such as "/" or "./". There is nothing to make.
pub const KIND_NONE: u8 = 3;
/// A file or link whose name has no part to use, such as "..". Its data has no place.
pub const KIND_LOST: u8 = 4;

/// The name can be used as it is, but for a slash at its end.
const CLEAN: u8 = 0;
/// The name has a part that must not be used.
const ODD: u8 = 1;
/// The same, and backslashes are slashes: the archive is from DOS or Windows, and the name has no slash.
const DOS: u8 = 2;

#[derive(Clone, Copy)]
pub struct Entry {
    /// Where the name is in the directory's bytes.
    name: usize,
    name_len: usize,
    style: u8,
    pub kind: u8,
    pub method: u16,
    pub flags: u16,
    pub crc: u32,
    pub packed: u64,
    pub size: u64,
    /// The offset of the local header, already corrected for bytes before the archive.
    pub local: u64,
    pub mtime: i64,
    pub nanos: u32,
    /// The Unix type and permission bits, or 0 when the archive gives none.
    pub mode: u32,
}

impl Entry {
    pub fn name_len(&self) -> usize {
        self.name_len
    }
}

/// A directory longer than this is read by several threads.
const LONG: u64 = 256 << 10;

/// The entries are kept in groups of this many.
const GROUP_BITS: usize = 10;
const GROUP: usize = 1 << GROUP_BITS;

pub struct Directory {
    bytes: Vec<u8>,
    groups: Vec<Vec<Entry>>,
    count: usize,
    /// Where the directory starts in the file, which is where the entries' data ends.
    pub start: u64,
    /// Names that were changed to stay inside the output folder.
    pub renamed: usize,
    /// The end record gives another number of entries than there are, or the directory breaks off.
    pub miscounted: bool,
}

impl Directory {
    pub fn len(&self) -> usize {
        self.count
    }

    pub fn entry(&self, i: usize) -> &Entry {
        &self.groups[i >> GROUP_BITS][i & (GROUP - 1)]
    }

    /// Adds the entry's path below the output folder to `out`: it has no empty, "." or ".." part, no slash at either
    /// end, and no zero byte.
    pub fn path(&self, e: &Entry, out: &mut Vec<u8>) {
        let name = &self.bytes[e.name..e.name + e.name_len];
        if e.style == CLEAN {
            let n = if name[name.len() - 1] == b'/' { name.len() - 1 } else { name.len() };
            out.extend_from_slice(&name[..n]);
        } else {
            sanitize(name, e.style == DOS, out);
        }
    }

    /// Adds the entry's path to `out` as it is to be shown, or its name if that gives no path. With the control bytes of
    /// a name an archive could give a terminal commands, so there are question marks in their place.
    pub fn show(&self, e: &Entry, out: &mut Vec<u8>) {
        let start = out.len();
        self.path(e, out);
        if out.len() == start {
            out.extend_from_slice(&self.bytes[e.name..e.name + e.name_len]);
        }
        for c in out[start..].iter_mut() {
            if *c < 32 || *c == 127 {
                *c = b'?';
            }
        }
    }

    pub fn text(&self, e: &Entry) -> String {
        let mut path = Vec::new();
        self.show(e, &mut path);
        String::from_utf8_lossy(&path).to_string()
    }
}

pub fn le16(b: &[u8], at: usize) -> u64 {
    (b[at] as u64) | (b[at + 1] as u64) << 8
}

pub fn le32(b: &[u8], at: usize) -> u64 {
    le16(b, at) | le16(b, at + 2) << 16
}

pub fn le64(b: &[u8], at: usize) -> u64 {
    le32(b, at) | le32(b, at + 4) << 32
}

fn is_sig(b: &[u8], at: usize, c: u8, d: u8) -> bool {
    at + 4 <= b.len() && b[at] == b'P' && b[at + 1] == b'K' && b[at + 2] == c && b[at + 3] == d
}

/// Local time offsets from /etc/localtime, to read MS-DOS times as 7-Zip does (they are local times).
pub struct Zone {
    /// (transition time in UTC seconds, offset in seconds that applies from then on)
    changes: Vec<(i64, i64)>,
    first: i64,
}

impl Zone {
    pub fn utc() -> Zone {
        Zone { changes: Vec::new(), first: 0 }
    }

    /// Reads the TZif file's first (32-bit) block, which covers every year a zip can name (1980 to 2107)
    /// for zones whose rules have not changed since 2037; later times use the last offset.
    pub fn load() -> Zone {
        let path = b"/etc/localtime\0";
        let fd = sys::open_read(path);
        if fd < 0 {
            return Zone::utc();
        }
        let fd = fd as u32;
        let mut data = vec![0u8; 1 << 16];
        let got = match sys::pread_full(fd, &mut data, 0) {
            Ok(n) => n,
            Err(_) => 0,
        };
        sys::close(fd);
        Zone::parse(&data[..got]).unwrap_or(Zone::utc())
    }

    fn parse(d: &[u8]) -> Option<Zone> {
        if d.len() < 44 || &d[0..4] != b"TZif" {
            return None;
        }
        let be = |at: usize| -> u64 {
            ((d[at] as u64) << 24) | ((d[at + 1] as u64) << 16) | ((d[at + 2] as u64) << 8) | (d[at + 3] as u64)
        };
        let isutcnt = be(20) as usize;
        let isstdcnt = be(24) as usize;
        let leapcnt = be(28) as usize;
        let timecnt = be(32) as usize;
        let typecnt = be(36) as usize;
        let charcnt = be(40) as usize;
        let times = 44;
        let idx = times + 4 * timecnt;
        let types = idx + timecnt;
        let end = types + 6 * typecnt + charcnt + 8 * leapcnt + isstdcnt + isutcnt;
        if end > d.len() || typecnt == 0 {
            return None;
        }
        let offset_of = |t: usize| -> i64 { be(types + 6 * t) as u32 as i32 as i64 };
        // Before the first transition: the first type that is not daylight time, else type 0.
        let mut first_type = 0;
        let mut t = 0;
        while t < typecnt {
            if d[types + 6 * t + 4] == 0 {
                first_type = t;
                break;
            }
            t += 1;
        }
        let mut changes = Vec::new();
        let mut i = 0;
        while i < timecnt {
            let at = be(times + 4 * i) as u32 as i32 as i64;
            let ty = d[idx + i] as usize;
            if ty < typecnt {
                changes.push((at, offset_of(ty)));
            }
            i += 1;
        }
        Some(Zone { changes, first: offset_of(first_type) })
    }

    /// The UTC time of a local time.
    pub fn to_utc(&self, local: i64) -> i64 {
        // Find the last change whose start, in local time, is not after `local`.
        let mut offset = self.first;
        let mut lo = 0;
        let mut hi = self.changes.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            let (at, off) = self.changes[mid];
            if at + off <= local {
                offset = off;
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        local - offset
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// MS-DOS date and time fields, as a local time in seconds since 1970.
pub fn dos_local(time: u64, date: u64) -> i64 {
    let sec = ((time & 31) * 2) as i64;
    let min = ((time >> 5) & 63) as i64;
    let hour = ((time >> 11) & 31) as i64;
    let mut day = (date & 31) as i64;
    let mut mon = ((date >> 5) & 15) as i64;
    let year = ((date >> 9) & 127) as i64 + 1980;
    if mon < 1 {
        mon = 1;
    }
    if mon > 12 {
        mon = 12;
    }
    if day < 1 {
        day = 1;
    }
    days_from_civil(year, mon, day) * 86400 + hour * 3600 + min * 60 + sec
}

/// How a name has to be treated, given whether the archive is from DOS.
fn style_of(name: &[u8], dos: bool) -> u8 {
    let mut odd = name.is_empty();
    let mut slashes = false;
    let mut backslashes = false;
    // The length of this part, and how many dots it has.
    let mut part = 0;
    let mut dots = 0;
    for &c in name {
        if c == b'/' {
            slashes = true;
            if part == 0 || (part == dots && dots <= 2) {
                odd = true;
            }
            part = 0;
            dots = 0;
        } else {
            part += 1;
            if c == b'.' {
                dots += 1;
            } else if c == b'\\' {
                backslashes = true;
            } else if c == 0 {
                odd = true;
            }
        }
    }
    if part != 0 && part == dots && dots <= 2 {
        odd = true;
    }
    if dos && backslashes && !slashes {
        DOS
    } else if odd {
        ODD
    } else {
        CLEAN
    }
}

/// Adds a name to `out` so that it stays inside the output folder: empty, "." and ".." parts are left out, and so are
/// slashes at the start. A zero byte becomes '_'. It gives whether a part was left out or changed.
fn sanitize(name: &[u8], dos: bool, out: &mut Vec<u8>) -> bool {
    let start = out.len();
    let mut changed = false;
    let mut i = 0;
    while i < name.len() {
        let mut j = i;
        while j < name.len() && name[j] != b'/' && !(dos && name[j] == b'\\') {
            j += 1;
        }
        let part = &name[i..j];
        let dots = part == b".." || part == b".";
        if part.is_empty() || dots {
            if dots || i == 0 {
                changed = true;
            }
        } else {
            if out.len() > start {
                out.push(b'/');
            }
            for &c in part {
                if c == 0 {
                    out.push(b'_');
                    changed = true;
                } else {
                    out.push(c);
                }
            }
        }
        i = j + 1;
    }
    changed
}

/// Whether a central header starts at `at`.
fn is_header(fd: u32, at: u64) -> bool {
    let mut head = [0u8; 4];
    matches!(sys::pread_full(fd, &mut head, at), Ok(4)) && is_sig(&head, 0, 1, 2)
}

/// Whether the end record at `e` in the file's last bytes is that of an archive: a central header is where it says, or
/// it says that there is none. If a ZIP64 record has the numbers, the locator before it is enough.
fn leads_to_directory(fd: u32, size: u64, tail: &[u8], e: usize) -> bool {
    let place = size - (tail.len() - e) as u64;
    let (cd_size, cd_off) = (le32(tail, e + 12), le32(tail, e + 16));
    if cd_size == 0 || (e >= 20 && is_sig(tail, e - 20, 6, 7)) {
        return true;
    }
    (cd_size <= place && is_header(fd, place - cd_size)) || is_header(fd, cd_off)
}

/// Reads the directory of the archive open as `fd`, of `size` bytes. The pool may have up to `threads` threads.
pub fn read_directory(fd: u32, size: u64, zone: &Zone, pool: &'static Pool, threads: usize) -> Result<Directory, &'static str> {
    let tail_len = if size < 65557 + 20 { size } else { 65557 + 20 };
    if tail_len < 22 {
        return Err("not a zip archive (too small)");
    }
    let mut tail = vec![0u8; tail_len as usize];
    match sys::pread_full(fd, &mut tail, size - tail_len) {
        Ok(n) if n == tail.len() => {}
        _ => return Err("cannot read the end of the archive"),
    }
    // The end record is the last "PK\5\6" whose comment reaches the end of the file, and that leads to a directory: a
    // comment may hold such bytes too. Failing that, it is the last one at all.
    let mut found: Option<usize> = None;
    let mut loose: Option<usize> = None;
    let mut p = tail.len() - 22;
    loop {
        if is_sig(&tail, p, 5, 6) {
            if loose.is_none() {
                loose = Some(p);
            }
            let comment = le16(&tail, p + 20) as usize;
            if p + 22 + comment == tail.len() && leads_to_directory(fd, size, &tail, p) {
                found = Some(p);
                break;
            }
        }
        if p == 0 {
            break;
        }
        p -= 1;
    }
    let e = match found.or(loose) {
        Some(e) => e,
        None => return Err("not a zip archive (no end of central directory)"),
    };
    let eocd_pos = size - tail_len + e as u64;
    let mut total = le16(&tail, e + 10);
    let mut cd_size = le32(&tail, e + 12);
    let mut cd_off = le32(&tail, e + 16);
    let mut cd_end = eocd_pos;
    let mut wide = false;
    if e >= 20 && is_sig(&tail, e - 20, 6, 7) {
        let z64_off = le64(&tail, e - 20 + 8);
        let mut rec = [0u8; 56];
        let mut ok = false;
        if eocd_pos >= 76 {
            let guess = eocd_pos - 76;
            if let Ok(56) = sys::pread_full(fd, &mut rec, guess) {
                if is_sig(&rec, 0, 6, 6) {
                    ok = true;
                    cd_end = guess;
                }
            }
        }
        if !ok && z64_off < size && size - z64_off >= 56 {
            if let Ok(56) = sys::pread_full(fd, &mut rec, z64_off) {
                if is_sig(&rec, 0, 6, 6) {
                    ok = true;
                    cd_end = z64_off;
                }
            }
        }
        if ok {
            wide = true;
            total = le64(&rec, 32);
            cd_size = le64(&rec, 40);
            cd_off = le64(&rec, 48);
        }
    }
    if cd_size > cd_end {
        return Err("bad central directory size");
    }
    let mut real_cd = cd_end - cd_size;
    // Bytes before the archive (as in a self-extractor) shift every offset by the same amount.
    let mut base = if real_cd >= cd_off { real_cd - cd_off } else { 0 };
    if cd_size > LONG {
        // It takes many threads to read this, and to do what it lists.
        pool.grow(threads);
    }
    let mut cd: Vec<u8> = Vec::zeroed(cd_size as usize);
    let mut whole = pool.read(fd, &mut cd, real_cd);
    if !is_sig(&cd, 0, 1, 2) && cd_off < size && cd_size <= size - cd_off && is_header(fd, cd_off) {
        // There are other bytes between the directory and the end record. It is where that says.
        real_cd = cd_off;
        base = 0;
        whole = pool.read(fd, &mut cd, real_cd);
    }
    if !whole {
        return Err("cannot read the central directory");
    }
    // Where each group of entries starts.
    let mut starts: Vec<usize> = Vec::new();
    let mut count = 0;
    let mut at = 0usize;
    // A header that goes past the end of the directory is lost, but not those before it.
    let mut cut = false;
    while at + 46 <= cd.len() && is_sig(&cd, at, 1, 2) {
        let next = at + 46 + (le16(&cd, at + 28) + le16(&cd, at + 30) + le16(&cd, at + 32)) as usize;
        if next > cd.len() {
            cut = true;
            break;
        }
        if count & (GROUP - 1) == 0 {
            starts.push(at);
        }
        count += 1;
        at = next;
    }
    // Without a ZIP64 record, the count has only 16 bits.
    let miscounted = cut || if wide { total != count as u64 } else { total != (count & 0xffff) as u64 };
    let slots: Vec<Mutex<(Vec<Entry>, usize)>> = starts.iter().map(|_| Mutex::new((Vec::new(), 0))).collect();
    pool.each(starts.len(), 1, &|g: usize| {
        let n = if g + 1 < starts.len() { GROUP } else { count - g * GROUP };
        let mut group: Vec<Entry> = Vec::with_capacity(n);
        let mut renamed = 0;
        let mut at = starts[g];
        let mut k = 0;
        while k < n {
            let (entry, next) = read_header(&cd, at, base, zone, &mut renamed);
            group.push(entry);
            at = next;
            k += 1;
        }
        *slots[g].lock().unwrap() = (group, renamed);
    });
    let mut groups: Vec<Vec<Entry>> = Vec::with_capacity(slots.len());
    let mut renamed = 0;
    for slot in slots {
        let (group, n) = slot.into_inner().unwrap();
        groups.push(group);
        renamed += n;
    }
    Ok(Directory { bytes: cd, groups, count, start: real_cd, renamed, miscounted })
}

/// Reads the central header at `at`, which is whole. Gives the entry and where the next header starts.
fn read_header(cd: &[u8], at: usize, base: u64, zone: &Zone, renamed: &mut usize) -> (Entry, usize) {
    let head = &cd[at..at + 46];
    let made_by = le16(head, 4);
    let flags = le16(head, 8) as u16;
    let method = le16(head, 10) as u16;
    let dtime = le16(head, 12);
    let ddate = le16(head, 14);
    let crc = le32(head, 16) as u32;
    let mut packed = le32(head, 20);
    let mut size = le32(head, 24);
    let nlen = le16(head, 28) as usize;
    let xlen = le16(head, 30) as usize;
    let clen = le16(head, 32) as usize;
    let external = le32(head, 38);
    let mut local = le32(head, 42);
    let name = &cd[at + 46..at + 46 + nlen];
    let mut mtime = 0;
    let mut nanos: u32 = 0;
    let mut timed = false;
    let mut exact = false;
    let mut x = at + 46 + nlen;
    let xend = x + xlen;
    while x + 4 <= xend {
        let id = le16(cd, x);
        let sz = le16(cd, x + 2) as usize;
        let d = x + 4;
        if d + sz > xend {
            break;
        }
        if id == 1 {
            let mut k = d;
            if size == 0xFFFF_FFFF && k + 8 <= d + sz {
                size = le64(cd, k);
                k += 8;
            }
            if packed == 0xFFFF_FFFF && k + 8 <= d + sz {
                packed = le64(cd, k);
                k += 8;
            }
            if local == 0xFFFF_FFFF && k + 8 <= d + sz {
                local = le64(cd, k);
            }
        } else if id == 0x000a && sz >= 32 && !exact {
            // NTFS: 4 reserved bytes, then attribute 1 of 24 bytes: mtime, atime, ctime. It counts before other times.
            let mut k = d + 4;
            while k + 4 <= d + sz {
                let tag = le16(cd, k);
                let tsz = le16(cd, k + 2) as usize;
                if tag == 1 && tsz >= 24 && k + 4 + 24 <= d + sz {
                    let ft = le64(cd, k + 4);
                    // 0 stands for no time.
                    if ft != 0 {
                        mtime = (ft / 10_000_000) as i64 - 11_644_473_600;
                        nanos = ((ft % 10_000_000) * 100) as u32;
                        timed = true;
                        exact = true;
                    }
                    break;
                }
                k += 4 + tsz;
            }
        } else if id == 0x5455 && sz >= 5 && cd[d] & 1 != 0 && !timed {
            // Its 32 bits have a sign for times before 1970, but not if the other date says that this is after 2037.
            let seconds = le32(cd, d + 1);
            mtime = if ddate >> 9 >= 2038 - 1980 { seconds as i64 } else { seconds as u32 as i32 as i64 };
            timed = true;
        }
        x = d + sz;
    }
    if !timed {
        mtime = zone.to_utc(dos_local(dtime, ddate));
    }
    let host = made_by >> 8;
    let unix = if host == 3 || host == 19 { (external >> 16) as u32 } else { 0 };
    // As 7-Zip: the high word is a Unix mode only if it names a file type.
    let class = unix & 0o170000;
    let typed = class != 0;
    let style = style_of(name, host == 0);
    let last = if nlen > 0 { name[nlen - 1] } else { 0 };
    let is_dir = last == b'/'
        || (style == DOS && last == b'\\')
        || class == 0o040000
        || (external & 0x10 != 0 && !typed);
    let is_link = class == 0o120000;
    // The type stays in the mode, so that none is 0.
    let mode = if class == (if is_dir { 0o040000 } else { 0o100000 }) {
        unix
    } else if !is_dir && external & 1 != 0 && (host == 0 || host == 10 || host == 11 || host == 14) {
        // The read-only bit of DOS and Windows.
        0o100444
    } else {
        0
    };
    let mut kind = if is_dir {
        KIND_DIR
    } else if is_link {
        KIND_LINK
    } else {
        KIND_FILE
    };
    if style != CLEAN {
        let mut path = Vec::new();
        if sanitize(name, style == DOS, &mut path) {
            *renamed += 1;
        }
        if path.is_empty() {
            kind = if is_dir { KIND_NONE } else { KIND_LOST };
        }
    }
    let entry = Entry {
        name: at + 46,
        name_len: nlen,
        style,
        kind,
        method,
        flags,
        crc,
        packed,
        size,
        local: local.saturating_add(base),
        mtime,
        nanos,
        mode,
    };
    (entry, at + 46 + nlen + xlen + clen)
}
