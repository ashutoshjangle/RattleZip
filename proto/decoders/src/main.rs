// Raw deflate decode speed of other libraries, measured as `rattlezip b` measures its own: every entry is read into
// memory first, decoded REPEATS times into a buffer whose pages are already there, and its best time counts.
use std::time::Instant;

fn le16(b: &[u8], at: usize) -> usize { b[at] as usize | (b[at + 1] as usize) << 8 }
fn le32(b: &[u8], at: usize) -> u64 { le16(b, at) as u64 | (le16(b, at + 2) as u64) << 16 }
fn le64(b: &[u8], at: usize) -> u64 { le32(b, at) | le32(b, at + 4) << 32 }

struct Entry { name: String, crc: u32, packed: usize, size: usize, data: usize }

fn entries(z: &[u8]) -> Vec<Entry> {
    let mut e = z.len() - 22;
    while &z[e..e + 4] != b"PK\x05\x06" { e -= 1; }
    let mut at = le32(z, e + 16);
    let mut n = le16(z, e + 10) as u64;
    if e >= 20 && &z[e - 20..e - 16] == b"PK\x06\x07" {
        let r = le64(z, e - 12) as usize;
        n = le64(z, r + 32);
        at = le64(z, r + 48);
    }
    let mut at = at as usize;
    let mut out = Vec::new();
    for _ in 0..n {
        let method = le16(z, at + 10);
        let crc = le32(z, at + 16) as u32;
        let (mut packed, mut size, mut local) = (le32(z, at + 20), le32(z, at + 24), le32(z, at + 42));
        let (nl, xl, cl) = (le16(z, at + 28), le16(z, at + 30), le16(z, at + 32));
        let name = String::from_utf8_lossy(&z[at + 46..at + 46 + nl]).to_string();
        let mut x = at + 46 + nl;
        let xe = x + xl;
        while x + 4 <= xe {
            let (id, sz) = (le16(z, x), le16(z, x + 2));
            if id == 1 {
                let mut k = x + 4;
                if size == 0xffff_ffff { size = le64(z, k); k += 8; }
                if packed == 0xffff_ffff { packed = le64(z, k); k += 8; }
                if local == 0xffff_ffff { local = le64(z, k); }
            }
            x += 4 + sz;
        }
        let l = local as usize;
        let data = l + 30 + le16(z, l + 26) + le16(z, l + 28);
        if method == 8 && size > 0 {
            out.push(Entry { name, crc, packed: packed as usize, size: size as usize, data });
        }
        at += 46 + nl + xl + cl;
    }
    out
}

#[cfg(feature = "isal")]
mod isal;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let lib = args[1].as_str();
    let z = std::fs::read(&args[2]).unwrap();
    let repeats: usize = args.get(3).map(|s| s.parse().unwrap()).unwrap_or(5);
    let quiet = args.get(4).is_some();
    let list = entries(&z);
    let biggest = list.iter().map(|e| e.size).max().unwrap_or(0);
    let mut out = vec![1u8; biggest + 1024];
    let mut ld = libdeflater::Decompressor::new();
    #[cfg(feature = "isal")]
    let mut is = isal::State::new();
    let (mut bytes, mut packed, mut nanos) = (0u64, 0u64, 0u64);
    for e in &list {
        // A copy of its own, as the Rattle program has.
        let input = z[e.data..e.data + e.packed].to_vec();
        let mut best = u64::MAX;
        for _ in 0..repeats {
            let clock = Instant::now();
            let got = match lib {
                "libdeflate" => ld.deflate_decompress(&input, &mut out[..e.size]).unwrap_or(0),
                "zlib-ng" => unsafe {
                    let mut s = std::mem::MaybeUninit::<libz_ng_sys::z_stream>::zeroed(); let s = s.as_mut_ptr();
                    libz_ng_sys::inflateInit2_(s, -15, libz_ng_sys::zlibVersion(), std::mem::size_of::<libz_ng_sys::z_stream>() as i32);
                    (*s).next_in = input.as_ptr() as *mut u8;
                    (*s).avail_in = input.len() as u32;
                    (*s).next_out = out.as_mut_ptr();
                    (*s).avail_out = e.size as u32;
                    libz_ng_sys::inflate(s, libz_ng_sys::Z_FINISH);
                    let n = (*s).total_out as usize;
                    libz_ng_sys::inflateEnd(s);
                    n
                },
                "zlib-rs" => unsafe {
                    let mut st = std::mem::MaybeUninit::<libz_rs_sys::z_stream>::zeroed(); let st = st.as_mut_ptr();
                    libz_rs_sys::inflateInit2_(st, -15, libz_rs_sys::zlibVersion(), std::mem::size_of::<libz_rs_sys::z_stream>() as i32);
                    (*st).next_in = input.as_ptr() as *mut u8;
                    (*st).avail_in = input.len() as u32;
                    (*st).next_out = out.as_mut_ptr();
                    (*st).avail_out = e.size as u32;
                    libz_rs_sys::inflate(st, libz_rs_sys::Z_FINISH);
                    let n = (*st).total_out as usize;
                    libz_rs_sys::inflateEnd(st);
                    n
                },
                "zune" => {
                    let options = zune_inflate::DeflateOptions::default().set_size_hint(e.size).set_limit(usize::MAX).set_confirm_checksum(false);
                    let v = zune_inflate::DeflateDecoder::new_with_options(&input, options).decode_deflate().unwrap_or_default();
                    let n = v.len();
                    if n <= out.len() { out[..n].copy_from_slice(&v); }
                    n
                }
                "miniz_oxide" => miniz_oxide::inflate::decompress_slice_iter_to_slice(&mut out[..e.size], std::iter::once(&input[..]), false, true).unwrap_or(0),
                #[cfg(feature = "isal")]
                "isal" => is.inflate(&input, &mut out[..e.size]),
                _ => panic!("unknown library"),
            };
            let took = clock.elapsed().as_nanos() as u64;
            assert_eq!(got, e.size, "{}", e.name);
            best = best.min(took);
        }
        assert_eq!(libdeflater::crc32(&out[..e.size]), e.crc, "{}", e.name);
        bytes += e.size as u64;
        packed += e.packed as u64;
        nanos += best;
        if !quiet {
            println!("{:>12} {:>12} {:>6} MB/s  {}", e.size, e.packed, e.size as u64 * 1000 / best.max(1), e.name);
        }
    }
    println!("{}: {} entries, {} bytes from {}, decode {} MB/s ({:.3} ms)", lib, list.len(), bytes, packed, bytes * 1000 / nanos.max(1), nanos as f64 / 1e6);
}
