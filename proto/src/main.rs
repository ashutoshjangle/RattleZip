// Rust prototype of the RattleZip architecture (design validation + performance ceiling reference).
// The deliverable is the Rattle implementation; this mirrors its structure in a Rattle-portable style.
mod pinflate;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::os::unix::io::AsRawFd;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const POLY: u32 = 0xEDB88320;
const SLACK: usize = 1024;
const BIG: u64 = 16 << 20;

struct Crc {
    t: Vec<[u32; 256]>,
    x2n: [u32; 32],
}

impl Crc {
    fn new() -> Crc {
        let mut t = vec![[0u32; 256]; 16];
        for i in 0..256u32 {
            let mut c = i;
            for _ in 0..8 {
                c = if c & 1 != 0 { (c >> 1) ^ POLY } else { c >> 1 };
            }
            t[0][i as usize] = c;
        }
        for k in 1..16 {
            for i in 0..256 {
                let prev = t[k - 1][i];
                t[k][i] = (prev >> 8) ^ t[0][(prev & 0xff) as usize];
            }
        }
        let mut x2n = [0u32; 32];
        let mut p: u32 = 1 << 30;
        x2n[0] = p;
        for n in 1..32 {
            p = multmodp(p, p);
            x2n[n] = p;
        }
        Crc { t, x2n }
    }
    #[inline(always)]
    fn step16(&self, c: u32, d: &[u8]) -> u32 {
        let t = &self.t;
        let a = u32::from_le_bytes([d[0], d[1], d[2], d[3]]) ^ c;
        let b = u32::from_le_bytes([d[4], d[5], d[6], d[7]]);
        let x = u32::from_le_bytes([d[8], d[9], d[10], d[11]]);
        let e = u32::from_le_bytes([d[12], d[13], d[14], d[15]]);
        t[15][(a & 0xff) as usize] ^ t[14][((a >> 8) & 0xff) as usize] ^ t[13][((a >> 16) & 0xff) as usize] ^ t[12][(a >> 24) as usize]
            ^ t[11][(b & 0xff) as usize] ^ t[10][((b >> 8) & 0xff) as usize] ^ t[9][((b >> 16) & 0xff) as usize] ^ t[8][(b >> 24) as usize]
            ^ t[7][(x & 0xff) as usize] ^ t[6][((x >> 8) & 0xff) as usize] ^ t[5][((x >> 16) & 0xff) as usize] ^ t[4][(x >> 24) as usize]
            ^ t[3][(e & 0xff) as usize] ^ t[2][((e >> 8) & 0xff) as usize] ^ t[1][((e >> 16) & 0xff) as usize] ^ t[0][(e >> 24) as usize]
    }
    fn update(&self, crc: u32, data: &[u8]) -> u32 {
        let mut c = !crc;
        let n = data.len();
        let lane = (n / 2) & !15;
        let mut i = 0;
        if lane >= 256 {
            let mut c2 = !0u32;
            while i < lane {
                c = self.step16(c, &data[i..i + 16]);
                c2 = self.step16(c2, &data[lane + i..lane + i + 16]);
                i += 16;
            }
            let first = self.combine(!c, !c2, lane as u64);
            c = !first;
            i = 2 * lane;
        }
        while i + 16 <= n {
            c = self.step16(c, &data[i..i + 16]);
            i += 16;
        }
        while i < n {
            c = (c >> 8) ^ self.t[0][((c ^ data[i] as u32) & 0xff) as usize];
            i += 1;
        }
        !c
    }
    fn combine(&self, crc1: u32, crc2: u32, len2: u64) -> u32 {
        let mut p: u32 = 1 << 31;
        let mut n = len2;
        let mut k = 3u32;
        while n != 0 {
            if n & 1 != 0 {
                p = multmodp(self.x2n[(k & 31) as usize], p);
            }
            n >>= 1;
            k += 1;
        }
        multmodp(p, crc1) ^ crc2
    }
}

fn multmodp(a: u32, mut b: u32) -> u32 {
    let mut m: u32 = 1 << 31;
    let mut p: u32 = 0;
    loop {
        if a & m != 0 {
            p ^= b;
            if a & (m - 1) == 0 {
                break;
            }
        }
        m >>= 1;
        b = if b & 1 != 0 { (b >> 1) ^ POLY } else { b >> 1 };
    }
    p
}

fn le16(b: &[u8], at: usize) -> u64 {
    (b[at] as u64) | (b[at + 1] as u64) << 8
}
fn le32(b: &[u8], at: usize) -> u64 {
    le16(b, at) | le16(b, at + 2) << 16
}
fn le64(b: &[u8], at: usize) -> u64 {
    le32(b, at) | le32(b, at + 4) << 32
}

const KIND_FILE: u8 = 0;
const KIND_DIR: u8 = 1;
const KIND_LINK: u8 = 2;

struct Entry {
    path: Vec<u8>, // sanitized, relative, NUL-free
    method: u16,
    flags: u16,
    crc: u32,
    csize: u64,
    usize_: u64,
    local: u64,
    mtime: i64,
    has_mtime: bool,
    mode: u32,
    kind: u8,
}

fn dos_to_unix(time: u64, date: u64) -> i64 {
    // Treated as UTC here (the Rattle version uses the same rule); UT/NTFS extras take priority.
    let sec = ((time & 31) * 2) as i64;
    let min = ((time >> 5) & 63) as i64;
    let hour = ((time >> 11) & 31) as i64;
    let day = (date & 31) as i64;
    let mon = ((date >> 5) & 15) as i64;
    let year = ((date >> 9) & 127) as i64 + 1980;
    days_from_civil(year, mon.max(1), day.max(1)) * 86400 + hour * 3600 + min * 60 + sec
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

/// Drops empty, "." and ".." components and leading slashes; turns backslashes into slashes.
fn sanitize(name: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(name.len());
    let mut i = 0;
    while i < name.len() {
        let mut j = i;
        while j < name.len() && name[j] != b'/' && name[j] != b'\\' {
            j += 1;
        }
        let comp = &name[i..j];
        let skip = comp.is_empty() || comp == b"." || comp == b"..";
        if !skip {
            if !out.is_empty() {
                out.push(b'/');
            }
            for &c in comp {
                out.push(if c == 0 { b'_' } else { c });
            }
        }
        i = j + 1;
    }
    out
}

fn parse(file: &File, size: u64) -> Result<Vec<Entry>, String> {
    let tail_len = size.min(65535 + 22 + 20);
    let mut tail = vec![0u8; tail_len as usize];
    file.read_exact_at(&mut tail, size - tail_len).map_err(|e| e.to_string())?;
    let mut p = tail.len() as isize - 22;
    let mut found = None;
    while p >= 0 {
        let q = p as usize;
        if tail[q] == b'P' && tail[q + 1] == b'K' && tail[q + 2] == 5 && tail[q + 3] == 6 {
            found = Some(q);
            break;
        }
        p -= 1;
    }
    let e = found.ok_or("end of central directory not found")?;
    let eocd_pos = size - tail_len + e as u64;
    let mut total = le16(&tail, e + 10);
    let mut cd_size = le32(&tail, e + 12);
    let mut cd_off = le32(&tail, e + 16);
    let mut cd_end = eocd_pos;
    if e >= 20 && tail[e - 20..e - 16] == [b'P', b'K', 6, 7] {
        let z64_off = le64(&tail, e - 20 + 8);
        let mut rec = [0u8; 56];
        // The record may sit elsewhere if data was prepended; try its expected place first.
        let guess = eocd_pos - 20 - 56;
        file.read_exact_at(&mut rec, guess).map_err(|e| e.to_string())?;
        if rec[0..4] != [b'P', b'K', 6, 6] {
            file.read_exact_at(&mut rec, z64_off).map_err(|e| e.to_string())?;
        }
        if rec[0..4] == [b'P', b'K', 6, 6] {
            total = le64(&rec, 32);
            cd_size = le64(&rec, 40);
            cd_off = le64(&rec, 48);
            cd_end = guess;
        }
    }
    if cd_size > cd_end {
        return Err("bad central directory size".into());
    }
    let real_cd = cd_end - cd_size;
    let base = real_cd.wrapping_sub(cd_off); // bytes prepended (SFX stub), usually 0
    let mut cd = vec![0u8; cd_size as usize];
    file.read_exact_at(&mut cd, real_cd).map_err(|e| e.to_string())?;
    let mut entries = Vec::with_capacity(total.min(1 << 24) as usize);
    let mut at = 0usize;
    while at + 46 <= cd.len() {
        if cd[at..at + 4] != [b'P', b'K', 1, 2] {
            break;
        }
        let made_by = le16(&cd, at + 4);
        let flags = le16(&cd, at + 8) as u16;
        let method = le16(&cd, at + 10) as u16;
        let dtime = le16(&cd, at + 12);
        let ddate = le16(&cd, at + 14);
        let crc = le32(&cd, at + 16) as u32;
        let mut csize = le32(&cd, at + 20);
        let mut usize_ = le32(&cd, at + 24);
        let nlen = le16(&cd, at + 28) as usize;
        let xlen = le16(&cd, at + 30) as usize;
        let clen = le16(&cd, at + 32) as usize;
        let ext = le32(&cd, at + 38);
        let mut local = le32(&cd, at + 42);
        if at + 46 + nlen + xlen + clen > cd.len() {
            return Err("truncated central directory".into());
        }
        let name = &cd[at + 46..at + 46 + nlen];
        let mut mtime = dos_to_unix(dtime, ddate);
        let mut x = at + 46 + nlen;
        let xend = x + xlen;
        while x + 4 <= xend {
            let id = le16(&cd, x);
            let sz = le16(&cd, x + 2) as usize;
            let d = x + 4;
            if d + sz > xend {
                break;
            }
            if id == 1 {
                let mut k = d;
                if usize_ == 0xFFFF_FFFF && k + 8 <= d + sz {
                    usize_ = le64(&cd, k);
                    k += 8;
                }
                if csize == 0xFFFF_FFFF && k + 8 <= d + sz {
                    csize = le64(&cd, k);
                    k += 8;
                }
                if local == 0xFFFF_FFFF && k + 8 <= d + sz {
                    local = le64(&cd, k);
                }
            } else if id == 0x5455 && sz >= 5 && cd[d] & 1 != 0 {
                mtime = le32(&cd, d + 1) as u32 as i32 as i64;
            } else if id == 0x000a && sz >= 32 {
                // NTFS: 4 reserved, then tag 1 (size 24): mtime first
                if le16(&cd, d + 4) == 1 && le16(&cd, d + 6) >= 24 {
                    let ft = le64(&cd, d + 8) as i64;
                    mtime = ft / 10_000_000 - 11_644_473_600;
                }
            }
            x = d + sz;
        }
        let host = made_by >> 8;
        let unix_mode = if host == 3 { (ext >> 16) as u32 } else { 0 };
        let is_dir = name.last() == Some(&b'/') || name.last() == Some(&b'\\')
            || (unix_mode & 0o170000) == 0o040000 || (host != 3 && ext & 0x10 != 0);
        let is_link = (unix_mode & 0o170000) == 0o120000;
        let path = sanitize(name);
        if !path.is_empty() {
            entries.push(Entry {
                path,
                method,
                flags,
                crc,
                csize,
                usize_,
                local: local.wrapping_add(base),
                mtime,
                has_mtime: true,
                mode: unix_mode & 0o7777,
                kind: if is_dir { KIND_DIR } else if is_link { KIND_LINK } else { KIND_FILE },
            });
        }
        at += 46 + nlen + xlen + clen;
    }
    Ok(entries)
}

fn cpath(root: &[u8], rel: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(root.len() + rel.len() + 2);
    p.extend_from_slice(root);
    p.push(b'/');
    p.extend_from_slice(rel);
    p.push(0);
    p
}

fn set_times(fd: i32, mtime: i64) {
    let ts = [
        libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT },
        libc::timespec { tv_sec: mtime, tv_nsec: 0 },
    ];
    unsafe { libc::futimens(fd, ts.as_ptr()) };
}

struct Worker {
    input: Vec<u8>,
    output: Vec<u8>,
    dec: libdeflater::Decompressor,
}

fn extract_one(file: &File, size: u64, e: &Entry, root: &[u8], crc: &Crc, w: &mut Worker, threads: usize) -> Result<(), String> {
    if e.flags & 1 != 0 {
        return Err("encrypted entries are not supported".into());
    }
    if e.method != 0 && e.method != 8 {
        return Err(format!("unsupported compression method {}", e.method));
    }
    let mut hdr = [0u8; 30];
    file.read_exact_at(&mut hdr, e.local).map_err(|x| x.to_string())?;
    if hdr[0..4] != [b'P', b'K', 3, 4] {
        return Err("bad local header".into());
    }
    let data = e.local + 30 + le16(&hdr, 26) + le16(&hdr, 28);
    if data + e.csize > size {
        return Err("data past end of archive".into());
    }
    let want = (e.csize + 8).min(size - data) as usize;
    if w.input.len() < want {
        w.input.resize(want, 0);
    }
    file.read_exact_at(&mut w.input[..want], data).map_err(|x| x.to_string())?;
    let n = e.usize_ as usize;
    let out: &[u8] = if e.method == 0 {
        if e.csize != e.usize_ {
            return Err("stored sizes differ".into());
        }
        &w.input[..n]
    } else {
        if w.output.len() < n + SLACK {
            w.output.resize(n + SLACK, 0);
        }
        let got = w
            .dec
            .deflate_decompress(&w.input[..e.csize as usize], &mut w.output[..n])
            .map_err(|x| format!("{:?}", x))?;
        if got != n {
            return Err("size mismatch".into());
        }
        &w.output[..n]
    };
    if e.kind == KIND_LINK {
        // Links are made last, after every file.
        return if crc.update(0, out) == e.crc { Ok(()) } else { Err("CRC mismatch".into()) };
    }
    let path = cpath(root, &e.path);
    let mode = if e.mode != 0 { e.mode } else { 0o644 };
    let fd = unsafe {
        libc::open(path.as_ptr() as *const libc::c_char, libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC | libc::O_NOFOLLOW, mode)
    };
    if fd < 0 {
        return Err(format!("cannot create file: {}", std::io::Error::last_os_error()));
    }
    let ok;
    if n as u64 >= BIG && threads > 1 {
        let parts = threads.min(n / (4 << 20)).max(1);
        let crcs: Vec<u32> = std::thread::scope(|s| {
            let mut hs = Vec::new();
            for k in 0..parts {
                let lo = n * k / parts;
                let hi = n * (k + 1) / parts;
                let slice = &out[lo..hi];
                hs.push(s.spawn(move || {
                    let c = crc.update(0, slice);
                    let mut off = 0;
                    while off < slice.len() {
                        let r = unsafe { libc::pwrite(fd, slice[off..].as_ptr() as *const libc::c_void, slice.len() - off, (lo + off) as i64) };
                        if r <= 0 {
                            break;
                        }
                        off += r as usize;
                    }
                    c
                }));
            }
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let mut c = crcs[0];
        for k in 1..parts {
            let lo = n * k / parts;
            let hi = n * (k + 1) / parts;
            c = crc.combine(c, crcs[k], (hi - lo) as u64);
        }
        ok = c == e.crc;
    } else {
        ok = crc.update(0, out) == e.crc;
        let mut off = 0;
        while off < n {
            let r = unsafe { libc::write(fd, out[off..].as_ptr() as *const libc::c_void, n - off) };
            if r <= 0 {
                break;
            }
            off += r as usize;
        }
    }
    if e.mode != 0 {
        unsafe { libc::fchmod(fd, e.mode) };
    }
    if e.has_mtime {
        set_times(fd, e.mtime);
    }
    unsafe { libc::close(fd) };
    if ok { Ok(()) } else { Err("CRC mismatch".into()) }
}

fn bench_raw(args: &[String]) {
    // protozip bench ZIP : time libdeflate raw decode and the parallel prototype on the largest entry
    let file = File::open(&args[2]).unwrap();
    let size = file.metadata().unwrap().len();
    let entries = parse(&file, size).unwrap();
    let e = entries.iter().max_by_key(|e| e.csize).unwrap();
    let mut hdr = [0u8; 30];
    file.read_exact_at(&mut hdr, e.local).unwrap();
    let data_off = e.local + 30 + le16(&hdr, 26) + le16(&hdr, 28);
    let mut input = vec![0u8; e.csize as usize];
    file.read_exact_at(&mut input, data_off).unwrap();
    let n = e.usize_ as usize;
    let mut out = vec![0u8; n];
    let mut d = libdeflater::Decompressor::new();
    let mut best = f64::MAX;
    for _ in 0..3 {
        let t = std::time::Instant::now();
        d.deflate_decompress(&input, &mut out).unwrap();
        best = best.min(t.elapsed().as_secs_f64());
    }
    let crc = Crc::new();
    println!("libdeflate raw: {:.3} s = {:.0} MB/s (crc ok {})", best, n as f64 / best / 1e6, crc.update(0, &out) == e.crc);
    let k: usize = args.get(3).map(|s| s.parse().unwrap()).unwrap_or(32);
    let mut best = f64::MAX;
    let mut good = false;
    for _ in 0..3 {
        let t = std::time::Instant::now();
        let r = pinflate::parallel_inflate(&input, k, n);
        best = best.min(t.elapsed().as_secs_f64());
        good = match &r { Some(v) => v.len() == n && v[..] == out[..], None => false };
    }
    println!("parallel x{}: {:.3} s = {:.0} MB/s (identical {})", k, best, n as f64 / best / 1e6, good);
    let t = std::time::Instant::now();
    let r = pinflate::parallel_inflate(&input, 1, n);
    let dt = t.elapsed().as_secs_f64();
    println!("prototype decoder x1: {:.3} s = {:.0} MB/s (identical {})", dt, n as f64 / dt / 1e6, r.map(|v| v == out).unwrap_or(false));
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 2 && args[1] == "bench" {
        bench_raw(&args);
        return;
    }
    let mut zip = None;
    let mut out = String::from(".");
    let mut threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let mut i = 2;
    while i < args.len() {
        if args[i] == "-o" {
            out = args[i + 1].clone();
            i += 2;
        } else if args[i] == "-j" {
            threads = args[i + 1].parse().unwrap();
            i += 2;
        } else {
            zip = Some(args[i].clone());
            i += 1;
        }
    }
    let zip = zip.expect("usage: protozip x ZIP -o DIR [-j N]");
    let file = File::open(&zip).expect("open");
    let size = file.metadata().unwrap().len();
    let entries = match parse(&file, size) {
        Ok(e) => e,
        Err(m) => {
            eprintln!("error: {}", m);
            std::process::exit(2);
        }
    };
    let root = out.as_bytes().to_vec();
    // Directories: parents of files plus explicit dirs, with all their ancestors.
    let mut dirs: Vec<&[u8]> = Vec::new();
    let mut last: &[u8] = b"";
    for e in &entries {
        let p: &[u8] = if e.kind == KIND_DIR {
            &e.path
        } else {
            match e.path.iter().rposition(|&c| c == b'/') {
                Some(k) => &e.path[..k],
                None => b"",
            }
        };
        if p.is_empty() || p == last {
            continue;
        }
        last = p;
        let mut k = 0;
        while k < p.len() {
            if p[k] == b'/' {
                dirs.push(&p[..k]);
            }
            k += 1;
        }
        dirs.push(p);
    }
    dirs.sort_unstable();
    dirs.dedup();
    unsafe { libc::mkdir(cpath(&root, b"").as_ptr() as *const libc::c_char, 0o777) };
    for d in &dirs {
        unsafe { libc::mkdir(cpath(&root, d).as_ptr() as *const libc::c_char, 0o777) };
    }
    let mut order: Vec<usize> = (0..entries.len()).filter(|&k| entries[k].kind != KIND_DIR).collect();
    order.sort_by(|&a, &b| entries[b].csize.cmp(&entries[a].csize));
    let crc = Crc::new();
    let next = AtomicUsize::new(0);
    let errors = Mutex::new(Vec::<String>::new());
    let nthreads = threads.max(1).min(order.len().max(1));
    std::thread::scope(|s| {
        for _ in 0..nthreads {
            s.spawn(|| {
                let mut w = Worker { input: Vec::new(), output: Vec::new(), dec: libdeflater::Decompressor::new() };
                loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    if k >= order.len() {
                        break;
                    }
                    let e = &entries[order[k]];
                    if let Err(m) = extract_one(&file, size, e, &root, &crc, &mut w, threads) {
                        errors.lock().unwrap().push(format!("{}: {}", String::from_utf8_lossy(&e.path), m));
                    }
                }
            });
        }
    });
    // Symlinks last.
    for e in &entries {
        if e.kind == KIND_LINK {
            let mut target = vec![0u8; e.usize_ as usize];
            // re-read (small)
            let mut hdr = [0u8; 30];
            if file.read_exact_at(&mut hdr, e.local).is_ok() {
                let data = e.local + 30 + le16(&hdr, 26) + le16(&hdr, 28);
                if e.method == 0 {
                    let _ = file.read_exact_at(&mut target, data);
                } else {
                    let mut inb = vec![0u8; e.csize as usize];
                    let _ = file.read_exact_at(&mut inb, data);
                    let _ = libdeflater::Decompressor::new().deflate_decompress(&inb, &mut target);
                }
                target.push(0);
                let p = cpath(&root, &e.path);
                unsafe {
                    libc::unlink(p.as_ptr() as *const libc::c_char);
                    libc::symlink(target.as_ptr() as *const libc::c_char, p.as_ptr() as *const libc::c_char);
                }
            }
        }
    }
    // Directory times, deepest first.
    let mut k = entries.len();
    while k > 0 {
        k -= 1;
        let e = &entries[k];
        if e.kind == KIND_DIR && e.has_mtime {
            let p = cpath(&root, &e.path);
            let ts = [
                libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT },
                libc::timespec { tv_sec: e.mtime, tv_nsec: 0 },
            ];
            unsafe { libc::utimensat(libc::AT_FDCWD, p.as_ptr() as *const libc::c_char, ts.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
        }
    }
    let errs = errors.into_inner().unwrap();
    for m in errs.iter().take(20) {
        eprintln!("error: {}", m);
    }
    if !errs.is_empty() {
        eprintln!("{} errors", errs.len());
        std::process::exit(2);
    }
    let _ = file.as_raw_fd();
}
