//! `rattlezip b ARCHIVE [-r REPEATS]`: how fast the decoder and the CRC run in memory, on one thread.
//! Every entry is read first. Each is then decoded REPEATS times, and its best time counts.

use crate::engine::{Archive, data_start, refuse};
use crate::memory::Blocks;
use crate::sys;
use rzflate::{Pause, SLACK, Stream, WINDOW};
use std::time::Instant;

fn rate(bytes: u64, nanos: u64) -> u64 {
    if nanos == 0 { 0 } else { bytes * 1000 / nanos }
}

pub fn run(a: &Archive, repeats: usize, quiet: bool) -> u8 {
    let mut decoder = rzflate::Decoder::new(Blocks::new(false).take());
    let mut output: Vec<u8> = Vec::new();
    let (mut bytes, mut packed_bytes, mut decode_nanos, mut crc_nanos) = (0u64, 0u64, 0u64, 0u64);
    let mut count = 0;
    let mut bad = 0;
    let mut i = 0;
    while i < a.d.len() {
        let e = a.d.entry(i);
        i += 1;
        if e.method != 8 || e.flags & 1 != 0 || e.size == 0 {
            continue;
        }
        if refuse(a, e).is_some() {
            bad += 1;
            continue;
        }
        let start = match data_start(a, e) {
            Ok(s) => s,
            Err(_) => {
                bad += 1;
                continue;
            }
        };
        let packed = e.packed as usize;
        let size = e.size as usize;
        let mut input = vec![0u8; packed];
        match sys::pread_full(a.fd, &mut input, start) {
            Ok(n) if n == packed => {}
            _ => {
                bad += 1;
                continue;
            }
        }
        if output.len() < WINDOW + size + SLACK {
            // Every page is touched here, so that no fault is timed.
            output = vec![1u8; WINDOW + size + SLACK];
        }
        let mut best = u64::MAX;
        let mut best_crc = u64::MAX;
        let mut ok = true;
        let mut k = 0;
        while k < repeats {
            let clock = Instant::now();
            decoder.expect(packed);
            let mut s = Stream::at(&input, 0);
            let got = decoder.run(&mut s, &input, false, usize::MAX, &mut output[..WINDOW + size + SLACK], WINDOW, WINDOW);
            let took = clock.elapsed().as_nanos() as u64;
            match got {
                Ok((end, Pause::End)) if end == WINDOW + size => {}
                _ => ok = false,
            }
            if took < best {
                best = took;
            }
            let clock = Instant::now();
            let c = a.crc.update(0, &output[WINDOW..WINDOW + size]);
            let took = clock.elapsed().as_nanos() as u64;
            if took < best_crc {
                best_crc = took;
            }
            ok = ok && c == e.crc;
            k += 1;
        }
        if !ok {
            bad += 1;
            sys::say(format!("rattlezip: {}: does not decode to the right bytes", a.d.text(e)));
            continue;
        }
        count += 1;
        bytes += e.size;
        packed_bytes += e.packed;
        decode_nanos += best;
        crc_nanos += best_crc;
        if !quiet {
            println!(
                "{:>12} {:>12} {:>6} MB/s  crc {:>6} MB/s  {}",
                e.size,
                e.packed,
                rate(e.size, best),
                rate(e.size, best_crc),
                a.d.text(e)
            );
        }
    }
    println!(
        "total: {} entries, {} bytes from {}, decode {} MB/s ({}.{:03} ms), crc {} MB/s",
        count,
        bytes,
        packed_bytes,
        rate(bytes, decode_nanos),
        decode_nanos / 1_000_000,
        decode_nanos / 1000 % 1000,
        rate(bytes, crc_nanos)
    );
    if bad != 0 { 2 } else { 0 }
}
