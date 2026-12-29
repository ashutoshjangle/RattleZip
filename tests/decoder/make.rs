//! Makes random deflate streams, with codes that no usual encoder makes, and damages some of them.

pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Random {
        let mut r = Random(seed | 1);
        let mut k = 0;
        while k < 8 {
            r.next();
            k += 1;
        }
        r
    }
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11
    }
    /// A number below `n`, or 0 if that is 0.
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next() % n as u64) as usize }
    }
}

/// The base and the extra bits of a length symbol.
pub fn length_of(symbol: usize) -> Option<(usize, usize)> {
    if symbol < 257 || symbol > 285 {
        return None;
    }
    if symbol == 285 {
        return Some((258, 0));
    }
    let k = symbol - 257;
    if k < 8 {
        return Some((k + 3, 0));
    }
    let extra = (k - 4) / 4;
    Some((3 + ((4 + k % 4) << extra), extra))
}

pub fn distance_of(symbol: usize) -> Option<(usize, usize)> {
    if symbol > 29 {
        return None;
    }
    if symbol < 4 {
        return Some((symbol + 1, 0));
    }
    let extra = symbol / 2 - 1;
    Some((1 + ((2 + symbol % 2) << extra), extra))
}

struct Writer {
    bytes: Vec<u8>,
    bits: usize,
}

impl Writer {
    fn put(&mut self, value: usize, count: usize) {
        let mut k = 0;
        while k < count {
            if self.bits % 8 == 0 {
                self.bytes.push(0);
            }
            let last = self.bytes.len() - 1;
            self.bytes[last] |= ((value >> k & 1) as u8) << (self.bits % 8);
            self.bits += 1;
            k += 1;
        }
    }
    /// A code goes from its highest bit on.
    fn code(&mut self, c: (usize, usize)) {
        let mut k = c.1;
        while k > 0 {
            k -= 1;
            self.put(c.0 >> k & 1, 1);
        }
    }
}

/// The code of each symbol, and its length.
fn codes(lengths: &[u8]) -> Vec<(usize, usize)> {
    let mut all = vec![(0, 0); lengths.len()];
    let mut code = 0;
    let mut l = 1;
    while l < 16 {
        for (s, &length) in lengths.iter().enumerate() {
            if length as usize == l {
                all[s] = (code, l);
                code += 1;
            }
        }
        code *= 2;
        l += 1;
    }
    all
}

/// Gives `symbols` lengths that make a whole code, of up to `most` bits: a random leaf is split until there are enough.
fn whole_lengths(r: &mut Random, symbols: &[usize], total: usize, most: usize) -> Vec<u8> {
    let mut lengths = vec![0u8; total];
    if symbols.len() == 1 {
        lengths[symbols[0]] = 1;
        return lengths;
    }
    let mut leaves = vec![1usize, 1];
    // Some codes are deep, and some flat.
    let deep = r.below(3);
    while leaves.len() < symbols.len() {
        let mut at = r.below(leaves.len());
        if deep == 0 {
            at = leaves.len() - 1 - r.below(3.min(leaves.len()));
        } else if deep == 1 {
            // The shortest of a few.
            let mut t = 0;
            while t < 4 {
                let b = r.below(leaves.len());
                if leaves[b] < leaves[at] {
                    at = b;
                }
                t += 1;
            }
        }
        if leaves[at] >= most {
            // Any that can still be split.
            at = 0;
            while leaves[at] >= most {
                at += 1;
            }
        }
        leaves[at] += 1;
        let l = leaves[at];
        leaves.push(l);
    }
    // Shuffled over the symbols.
    let mut k = leaves.len();
    while k > 1 {
        let b = r.below(k);
        k -= 1;
        leaves.swap(k, b);
    }
    for (k, &s) in symbols.iter().enumerate() {
        lengths[s] = leaves[k] as u8;
    }
    lengths
}

/// Writes the header of a dynamic block for these lengths, with runs here and there.
fn write_header(r: &mut Random, w: &mut Writer, main: &[u8], back: &[u8]) {
    const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    let mut all: Vec<u8> = main.to_vec();
    all.extend_from_slice(back);
    let mut items: Vec<(usize, usize, usize)> = Vec::new();
    let mut at = 0;
    while at < all.len() {
        let mut run = 1;
        while at + run < all.len() && all[at + run] == all[at] {
            run += 1;
        }
        if all[at] == 0 && run >= 3 && r.below(8) != 0 {
            if run >= 11 {
                let n = run.min(138);
                items.push((18, n - 11, 7));
                at += n;
            } else {
                items.push((17, run - 3, 3));
                at += run;
            }
        } else if at > 0 && all[at] == all[at - 1] && run >= 3 && r.below(8) != 0 {
            let n = run.min(6);
            items.push((16, n - 3, 2));
            at += n;
        } else {
            items.push((all[at] as usize, 0, 0));
            at += 1;
        }
    }
    let mut used: Vec<usize> = Vec::new();
    let mut s = 0;
    while s < 19 {
        if items.iter().any(|it| it.0 == s) || r.below(12) == 0 {
            used.push(s);
        }
        s += 1;
    }
    // A whole code has two symbols at least.
    if used.len() == 1 {
        used.push(if used[0] == 5 { 6 } else { 5 });
        used.sort();
    }
    let first = whole_lengths(r, &used, 19, 7);
    let mut count = 19;
    while count > 4 && first[ORDER[count - 1]] == 0 {
        count -= 1;
    }
    w.put(main.len() - 257, 5);
    w.put(back.len() - 1, 5);
    w.put(count - 4, 4);
    let mut k = 0;
    while k < count {
        w.put(first[ORDER[k]] as usize, 3);
        k += 1;
    }
    let c = codes(&first);
    for &(s, value, bits) in &items {
        w.code(c[s]);
        w.put(value, bits);
    }
}

/// Lengths that make too many codes or too few, in ways that a check may miss.
fn misfit(r: &mut Random, lengths: &[u8]) -> Vec<u8> {
    let mut all = lengths.to_vec();
    let kind = r.below(5);
    if kind == 0 {
        // Each code one bit longer: they take exactly half of the code space.
        for l in all.iter_mut() {
            if *l != 0 && *l < 15 {
                *l += 1;
            }
        }
        return all;
    }
    if kind == 1 {
        // A single code that is not of one bit.
        let at = r.below(all.len());
        for l in all.iter_mut() {
            *l = 0;
        }
        all[at] = 1 + r.below(15) as u8;
        return all;
    }
    let mut tries = 0;
    while tries < 50 {
        tries += 1;
        let at = r.below(all.len());
        if all[at] != 0 {
            if kind == 2 {
                all[at] = 0;
            } else if kind == 3 && all[at] < 15 {
                all[at] += 1;
            } else if kind == 4 && all[at] > 1 {
                all[at] -= 1;
            }
            break;
        }
    }
    all
}

fn pick_symbols(r: &mut Random, count: usize, below: usize, must: Option<usize>) -> Vec<usize> {
    let mut chosen = vec![false; below];
    if let Some(m) = must {
        chosen[m] = true;
    }
    let mut k = 0;
    while k < count {
        chosen[r.below(below)] = true;
        k += 1;
    }
    (0..below).filter(|&s| chosen[s]).collect()
}

/// Writes symbols of a block, and gives the size of the output after it.
fn write_items(r: &mut Random, w: &mut Writer, main: &[u8], back: &[u8], size: usize) -> usize {
    let (mc, bc) = (codes(main), codes(back));
    let literals: Vec<usize> = (0..main.len().min(256)).filter(|&s| main[s] != 0).collect();
    let lengths: Vec<usize> = (257..main.len()).filter(|&s| main[s] != 0 && s < 286).collect();
    let distances: Vec<usize> = (0..back.len()).filter(|&s| back[s] != 0 && s < 30).collect();
    let mut size = size;
    let most = if r.below(3) == 0 { 20000 } else { 600 };
    let count = r.below(most);
    let matches = r.below(101);
    // Often the same few distances.
    let near = r.below(3) == 0;
    let mut k = 0;
    while k < count && size < 1_500_000 {
        k += 1;
        if !lengths.is_empty() && !distances.is_empty() && size > 0 && r.below(100) < matches {
            if r.below(4000) == 0 {
                // A distance that is one too far, or a few.
                let aim = size + 1 + r.below(3) * r.below(200);
                let d = distances.iter().copied().filter(|&d| {
                    let (base, bits) = distance_of(d).unwrap();
                    base <= aim && aim < base + (1 << bits)
                }).next();
                if let Some(d) = d {
                    let s = lengths[r.below(lengths.len())];
                    let (base, bits) = distance_of(d).unwrap();
                    w.code(mc[s]);
                    w.put(0, length_of(s).unwrap().1);
                    w.code(bc[d]);
                    w.put(aim - base, bits);
                    size += length_of(s).unwrap().0;
                    continue;
                }
            }
            let s = lengths[r.below(lengths.len())];
            let (_, extra) = length_of(s).unwrap();
            let value = r.below(1 << extra);
            let d = distances[if near { 0 } else { r.below(distances.len()) }];
            let (base, bits) = distance_of(d).unwrap();
            let mut back_value = r.below(1 << bits);
            if base + back_value > size {
                if base <= size {
                    back_value = r.below((size - base + 1).min(1 << bits));
                } else if r.below(3000) != 0 {
                    // Too far: only now and then.
                    continue;
                }
            }
            w.code(mc[s]);
            w.put(value, extra);
            w.code(bc[d]);
            w.put(back_value, bits);
            size += length_of(s).unwrap().0 + value;
        } else if !literals.is_empty() {
            w.code(mc[literals[r.below(literals.len())]]);
            size += 1;
        }
    }
    if r.below(300) != 0 {
        w.code(mc[256]);
    }
    size
}

pub fn make_stream(r: &mut Random) -> Vec<u8> {
    if r.below(40) == 0 {
        let n = r.below(2000);
        return (0..n).map(|_| r.next() as u8).collect();
    }
    let mut w = Writer { bytes: Vec::new(), bits: 0 };
    let blocks = 1 + r.below(7);
    let mut size = 0;
    let mut b = 0;
    while b < blocks {
        b += 1;
        w.put((b == blocks) as usize, 1);
        match r.below(10) {
            0 | 1 => {
                w.put(0, 2);
                while w.bits % 8 != 0 {
                    w.put(r.below(2), 1);
                }
                let n = match r.below(4) {
                    0 => 0,
                    1 => 65535,
                    2 => r.below(40000),
                    _ => r.below(300),
                };
                w.put(n, 16);
                w.put(0xffff - n, 16);
                let mut k = 0;
                while k < n {
                    w.bytes.push(r.next() as u8);
                    w.bits += 8;
                    k += 1;
                }
                size += n;
            }
            2 => {
                w.put(1, 2);
                let mut main = [8u8; 288];
                let mut s = 144;
                while s < 280 {
                    main[s] = if s < 256 { 9 } else { 7 };
                    s += 1;
                }
                size = write_items(r, &mut w, &main, &[5u8; 32], size);
            }
            _ => {
                w.put(2, 2);
                let count = match r.below(5) {
                    0 => 0,
                    1 => 1 + r.below(4),
                    2 => 600,
                    _ => r.below(200),
                };
                let below = 257 + r.below(30);
                let mut symbols = pick_symbols(r, count, below, Some(256));
                if r.below(4) == 0 {
                    // Many lengths.
                    symbols = pick_symbols(r, count, 286, Some(256)).into_iter().filter(|&s| s >= 256 || s % 9 == 0).collect();
                }
                let total = symbols[symbols.len() - 1].max(256) + 1;
                let deepest = 9 + r.below(7);
                let main = whole_lengths(r, &symbols, total, if symbols.len() > 1 << deepest.min(9) { 15 } else { deepest });
                let n = match r.below(4) {
                    0 => 0,
                    1 => 1,
                    2 => 90,
                    _ => 1 + r.below(12),
                };
                let below = 1 + r.below(30);
                let back = if n == 0 {
                    vec![0u8; below]
                } else {
                    let symbols = pick_symbols(r, n, below, None);
                    whole_lengths(r, &symbols, below, 15)
                };
                let (main, back) = match r.below(40) {
                    0 => (misfit(r, &main), back),
                    1 => (main, misfit(r, &back)),
                    _ => (main, back),
                };
                write_header(r, &mut w, &main, &back);
                size = write_items(r, &mut w, &main, &back, size);
            }
        }
    }
    let mut data = w.bytes;
    // Damage.
    if r.below(2) == 0 {
        let mut k = 0;
        let times = 1 + r.below(3);
        while k < times && data.len() > 4 {
            k += 1;
            let at = if r.below(2) == 0 { r.below(data.len()) } else { r.below(data.len().min(200)) };
            match r.below(6) {
                0 | 1 | 2 => data[at] ^= 1 << r.below(8),
                3 => data[at] = r.next() as u8,
                4 => data.truncate(at),
                _ => {
                    data.remove(at);
                }
            }
        }
    } else if r.below(4) == 0 {
        // Bytes after the end are not looked at.
        let n = r.below(1500);
        let mut k = 0;
        while k < n {
            data.push(r.next() as u8);
            k += 1;
        }
    }
    data
}
