//! A decoder of deflate streams that is as simple as can be (RFC 1951), to compare with. It is slow, and every index in it
//! is checked. It refuses what zlib refuses.

struct Reader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> Reader<'a> {
    fn bits(&mut self, count: usize) -> Option<usize> {
        let mut value = 0;
        let mut k = 0;
        while k < count {
            let byte = self.bit / 8;
            if byte >= self.data.len() {
                return None;
            }
            value |= ((self.data[byte] >> (self.bit % 8) & 1) as usize) << k;
            self.bit += 1;
            k += 1;
        }
        Some(value)
    }
}

/// How many codes each length has, and the symbols in the order of their codes.
struct Code {
    counts: [usize; 16],
    symbols: Vec<usize>,
}

impl Code {
    /// Gives the code, and how much of the code space is left: 0 if it is whole, less if there are too many codes.
    fn new(lengths: &[u8]) -> (Code, i64) {
        let mut counts = [0usize; 16];
        for &l in lengths {
            counts[l as usize] += 1;
        }
        let mut left: i64 = 1;
        let mut l = 1;
        while l < 16 {
            left = left * 2 - counts[l] as i64;
            if left < 0 {
                break;
            }
            l += 1;
        }
        let mut symbols = Vec::new();
        let mut l = 1;
        while l < 16 {
            for (symbol, &length) in lengths.iter().enumerate() {
                if length as usize == l {
                    symbols.push(symbol);
                }
            }
            l += 1;
        }
        (Code { counts, symbols }, left)
    }

    fn next(&self, r: &mut Reader) -> Option<usize> {
        let (mut code, mut first, mut index) = (0usize, 0usize, 0usize);
        let mut l = 1;
        while l < 16 {
            code |= r.bits(1)?;
            let count = self.counts[l];
            if code < first + count {
                return Some(self.symbols[index + (code - first)]);
            }
            index += count;
            first = (first + count) * 2;
            code *= 2;
            l += 1;
        }
        None
    }
}

const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

fn read_codes(r: &mut Reader) -> Option<(Code, Code)> {
    let literals = r.bits(5)? + 257;
    let distances = r.bits(5)? + 1;
    let count = r.bits(4)? + 4;
    if literals > 286 || distances > 30 {
        return None;
    }
    let mut first = [0u8; 19];
    let mut k = 0;
    while k < count {
        first[ORDER[k]] = r.bits(3)? as u8;
        k += 1;
    }
    let (code, left) = Code::new(&first);
    if left != 0 {
        return None;
    }
    let mut lengths: Vec<u8> = Vec::new();
    while lengths.len() < literals + distances {
        let symbol = code.next(r)?;
        let (value, times) = if symbol < 16 {
            (symbol as u8, 1)
        } else if symbol == 16 {
            if lengths.is_empty() {
                return None;
            }
            (lengths[lengths.len() - 1], 3 + r.bits(2)?)
        } else if symbol == 17 {
            (0, 3 + r.bits(3)?)
        } else {
            (0, 11 + r.bits(7)?)
        };
        let mut t = 0;
        while t < times {
            lengths.push(value);
            t += 1;
        }
    }
    if lengths.len() > literals + distances || lengths[256] == 0 {
        return None;
    }
    let (main, left) = Code::new(&lengths[..literals]);
    // A code that leaves room is allowed only if it is a single one of one bit.
    if left < 0 || (left > 0 && !(main.symbols.len() == 1 && main.counts[1] == 1)) {
        return None;
    }
    let (back, left) = Code::new(&lengths[literals..]);
    if left < 0 || (left > 0 && !(back.symbols.is_empty() || (back.symbols.len() == 1 && back.counts[1] == 1))) {
        return None;
    }
    Some((main, back))
}

/// What the stream at the start of `data` gives, or None if it is not valid. It must not give more than `most` bytes.
pub fn inflate(data: &[u8], most: usize) -> Option<Vec<u8>> {
    let mut r = Reader { data, bit: 0 };
    let mut out: Vec<u8> = Vec::new();
    loop {
        let last = r.bits(1)?;
        let kind = r.bits(2)?;
        if kind == 0 {
            r.bit = (r.bit + 7) / 8 * 8;
            let len = r.bits(16)?;
            if r.bits(16)? != 0xffff - len {
                return None;
            }
            let at = r.bit / 8;
            if data.len() - at < len {
                return None;
            }
            out.extend_from_slice(&data[at..at + len]);
            r.bit += 8 * len;
        } else if kind == 3 {
            return None;
        } else {
            let (main, back) = if kind == 1 {
                let mut lengths = [8u8; 288];
                let mut s = 144;
                while s < 280 {
                    lengths[s] = if s < 256 { 9 } else { 7 };
                    s += 1;
                }
                (Code::new(&lengths).0, Code::new(&[5u8; 32]).0)
            } else {
                read_codes(&mut r)?
            };
            loop {
                let symbol = main.next(&mut r)?;
                if symbol < 256 {
                    out.push(symbol as u8);
                } else if symbol == 256 {
                    break;
                } else {
                    let (base, extra) = crate::make::length_of(symbol)?;
                    let run = base + r.bits(extra)?;
                    let (base, extra) = crate::make::distance_of(back.next(&mut r)?)?;
                    let distance = base + r.bits(extra)?;
                    if distance > out.len() {
                        return None;
                    }
                    let mut k = 0;
                    while k < run {
                        out.push(out[out.len() - distance]);
                        k += 1;
                    }
                }
            }
        }
        assert!(out.len() <= most, "a test stream is too long");
        if last == 1 {
            return Some(out);
        }
    }
}
