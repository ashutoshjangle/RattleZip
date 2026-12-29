// Prototype of parallel decoding of ONE raw deflate stream (rapidgzip-style, simplified).
//
// The compressed stream is cut into K pieces at byte offsets. Piece 0 decodes from bit 0. Every other
// piece searches for the first dynamic-Huffman block header at or after its offset, and decodes from
// there without knowing the 32 KiB that came before: output is u16, where values >= 256 are markers
// naming a byte of the unknown window. Once the last 32 KiB of output hold no marker, the piece
// continues in byte mode. A piece stops after the first block that ends at or past the next piece's
// offset. Pieces are then chained: piece k's end bit must equal piece k+1's start bit, else piece k+1
// is decoded again from piece k's end (always correct, only slower).

pub const WSIZE: usize = 32768;
const MARK: u16 = 256; // marker = MARK + index into previous 32 KiB window (0..32767)

const LBASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEXT: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DBASE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
const DEXT: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
const CLORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

#[inline(always)]
fn peek(data: &[u8], pos: usize) -> u64 {
    // 64 bits starting at bit `pos`; zeros past the end.
    let byte = pos >> 3;
    let mut w = 0u64;
    if byte + 8 <= data.len() {
        w = u64::from_le_bytes(data[byte..byte + 8].try_into().unwrap());
    } else {
        let mut i = 0;
        while byte + i < data.len() && i < 8 {
            w |= (data[byte + i] as u64) << (8 * i);
            i += 1;
        }
    }
    w >> (pos & 7)
}

const FAST: usize = 10;

/// A canonical Huffman decoder: a 2^10 table for short codes, and counts for the rest.
pub struct Huff {
    fast: Vec<u32>, // (symbol << 8) | length, 0 = no short code
    count: [u16; 16],
    symbol: Vec<u16>, // symbols in canonical order
    pub max: usize,
}

impl Huff {
    pub fn new() -> Huff {
        Huff { fast: vec![0; 1 << FAST], count: [0; 16], symbol: vec![0; 320], max: 0 }
    }
    /// Builds from code lengths. `complete`: require a complete code (else allow one lone code).
    /// Returns false if the code is over-subscribed or not allowed incomplete.
    pub fn build(&mut self, lens: &[u8], complete_required: bool) -> bool {
        let mut count = [0u16; 16];
        for &l in lens {
            count[l as usize] += 1;
        }
        count[0] = 0;
        let mut left: i32 = 1;
        let mut max = 0;
        for len in 1..16 {
            left <<= 1;
            left -= count[len] as i32;
            if left < 0 {
                return false;
            }
            if count[len] != 0 {
                max = len;
            }
        }
        if left > 0 {
            // incomplete: zlib allows it only for a code with a single symbol of length 1
            let used: u16 = count.iter().sum();
            if complete_required || !(used == 1 && count[1] == 1) && used != 0 {
                return false;
            }
        }
        let mut offs = [0u16; 16];
        for len in 1..15 {
            offs[len + 1] = offs[len] + count[len];
        }
        for (s, &l) in lens.iter().enumerate() {
            if l != 0 {
                self.symbol[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        self.count = count;
        self.max = max;
        // fast table: walk codes in canonical order
        for e in self.fast.iter_mut() {
            *e = 0;
        }
        let mut code: u32 = 0;
        let mut k = 0usize;
        for len in 1..=FAST.min(15) {
            for _ in 0..count[len] {
                let sym = self.symbol[k] as u32;
                // reverse `len` bits of code
                let mut rev = 0u32;
                for b in 0..len {
                    if code & (1 << b) != 0 {
                        rev |= 1 << (len - 1 - b);
                    }
                }
                let mut r = rev as usize;
                while r < (1 << FAST) {
                    self.fast[r] = (sym << 8) | len as u32;
                    r += 1 << len;
                }
                code += 1;
                k += 1;
            }
            code <<= 1;
        }
        true
    }
    /// Decodes one symbol from `bits` (LSB first). Returns (symbol, length) or None.
    #[inline(always)]
    pub fn decode(&self, bits: u64) -> Option<(u16, u32)> {
        let e = self.fast[(bits as usize) & ((1 << FAST) - 1)];
        if e != 0 {
            return Some(((e >> 8) as u16, e & 0xff));
        }
        // slow canonical decode
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        let mut b = bits;
        for len in 1..16 {
            code |= (b & 1) as i32;
            b >>= 1;
            let count = self.count[len] as i32;
            if code - count < first {
                return Some((self.symbol[(index + (code - first)) as usize], len as u32));
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        None
    }
}

pub struct Tables {
    pub lit: Huff,
    pub dist: Huff,
    pre: Huff,
}

impl Tables {
    pub fn new() -> Tables {
        Tables { lit: Huff::new(), dist: Huff::new(), pre: Huff::new() }
    }
    pub fn fixed(&mut self) {
        let mut l = [0u8; 288];
        for i in 0..144 { l[i] = 8; }
        for i in 144..256 { l[i] = 9; }
        for i in 256..280 { l[i] = 7; }
        for i in 280..288 { l[i] = 8; }
        self.lit.build(&l, false);
        let d = [5u8; 30];
        self.dist.build(&d, false);
    }
    /// Reads a dynamic header at `pos` (just after the 3 header bits). Returns the position after it.
    pub fn dynamic(&mut self, data: &[u8], mut pos: usize) -> Option<usize> {
        let w = peek(data, pos);
        let hlit = (w & 31) as usize + 257;
        let hdist = ((w >> 5) & 31) as usize + 1;
        let hclen = ((w >> 10) & 15) as usize + 4;
        if hlit > 286 || hdist > 30 {
            return None;
        }
        pos += 14;
        let mut cl = [0u8; 19];
        for i in 0..hclen {
            cl[CLORDER[i]] = ((peek(data, pos + 3 * i)) & 7) as u8;
        }
        pos += 3 * hclen;
        if !self.pre.build(&cl, true) {
            return None;
        }
        let mut lens = [0u8; 320];
        let total = hlit + hdist;
        let mut i = 0;
        while i < total {
            let w = peek(data, pos);
            let (sym, len) = self.pre.decode(w)?;
            pos += len as usize;
            let w = w >> len;
            match sym {
                0..=15 => {
                    lens[i] = sym as u8;
                    i += 1;
                }
                16 => {
                    if i == 0 {
                        return None;
                    }
                    let prev = lens[i - 1];
                    let rep = 3 + (w & 3) as usize;
                    pos += 2;
                    if i + rep > total {
                        return None;
                    }
                    for _ in 0..rep {
                        lens[i] = prev;
                        i += 1;
                    }
                }
                17 => {
                    let rep = 3 + (w & 7) as usize;
                    pos += 3;
                    if i + rep > total {
                        return None;
                    }
                    i += rep;
                }
                _ => {
                    let rep = 11 + (w & 127) as usize;
                    pos += 7;
                    if i + rep > total {
                        return None;
                    }
                    i += rep;
                }
            }
        }
        if lens[256] == 0 {
            return None;
        }
        if !self.lit.build(&lens[..hlit], false) {
            return None;
        }
        if !self.dist.build(&lens[hlit..total], false) {
            return None;
        }
        if pos > data.len() * 8 {
            return None;
        }
        Some(pos)
    }
}

/// Decodes one block's symbols at `pos` into `out` (u16 with markers). `base` is the index in `out`
/// of the chunk's first output (window markers refer to positions before it).
/// Returns the position after end-of-block.
fn symbols16(t: &Tables, data: &[u8], mut pos: usize, out: &mut Vec<u16>, base: usize) -> Option<usize> {
    let end_bits = data.len() * 8 + 64;
    loop {
        if pos > end_bits {
            return None;
        }
        let w = peek(data, pos);
        let (sym, len) = t.lit.decode(w)?;
        pos += len as usize;
        if sym < 256 {
            out.push(sym);
            continue;
        }
        if sym == 256 {
            return Some(pos);
        }
        let s = (sym - 257) as usize;
        if s >= 29 {
            return None;
        }
        let w = w >> len;
        let length = LBASE[s] as usize + (w & ((1u64 << LEXT[s]) - 1)) as usize;
        pos += LEXT[s] as usize;
        let w = peek(data, pos);
        let (ds, dl) = t.dist.decode(w)?;
        if ds >= 30 {
            return None;
        }
        let ds = ds as usize;
        let dist = DBASE[ds] as usize + ((w >> dl) & ((1u64 << DEXT[ds]) - 1)) as usize;
        pos += (dl + DEXT[ds] as u32) as usize;
        let at = out.len() - base; // output produced in this chunk so far
        for _ in 0..length {
            let cur = out.len() - base;
            let v = if dist <= cur {
                out[out.len() - dist]
            } else {
                let back = dist - cur; // 1..=32768 into the unknown window
                if back > WSIZE {
                    return None;
                }
                MARK + (WSIZE - back) as u16
            };
            out.push(v);
        }
        let _ = at;
    }
}

/// Same for bytes, with a window already in `out` (all output so far is real bytes).
fn symbols8(t: &Tables, data: &[u8], mut pos: usize, out: &mut Vec<u8>) -> Option<usize> {
    let end_bits = data.len() * 8 + 64;
    loop {
        if pos > end_bits {
            return None;
        }
        let w = peek(data, pos);
        let (sym, len) = t.lit.decode(w)?;
        pos += len as usize;
        if sym < 256 {
            out.push(sym as u8);
            continue;
        }
        if sym == 256 {
            return Some(pos);
        }
        let s = (sym - 257) as usize;
        if s >= 29 {
            return None;
        }
        let w = w >> len;
        let length = LBASE[s] as usize + (w & ((1u64 << LEXT[s]) - 1)) as usize;
        pos += LEXT[s] as usize;
        let w = peek(data, pos);
        let (ds, dl) = t.dist.decode(w)?;
        if ds >= 30 {
            return None;
        }
        let ds = ds as usize;
        let dist = DBASE[ds] as usize + ((w >> dl) & ((1u64 << DEXT[ds]) - 1)) as usize;
        pos += (dl + DEXT[ds] as u32) as usize;
        if dist > out.len() {
            return None;
        }
        let from = out.len() - dist;
        for k in 0..length {
            let v = out[from + k];
            out.push(v);
        }
    }
}

/// A stored block at `pos` (after the 3 header bits): returns (data start byte, len).
fn stored(data: &[u8], pos: usize) -> Option<(usize, usize)> {
    let byte = (pos + 7) / 8;
    if byte + 4 > data.len() {
        return None;
    }
    let len = data[byte] as usize | (data[byte + 1] as usize) << 8;
    let nlen = data[byte + 2] as usize | (data[byte + 3] as usize) << 8;
    if len != (!nlen & 0xffff) || byte + 4 + len > data.len() {
        return None;
    }
    Some((byte + 4, len))
}

/// Is there a plausible dynamic block at bit `pos`? (header and tables valid, first block decodes)
pub fn plausible(data: &[u8], pos: usize, t: &mut Tables, scratch: &mut Vec<u16>) -> bool {
    let w = peek(data, pos);
    if (w >> 1) & 3 != 2 || w & 1 != 0 {
        return false;
    }
    // cheap rejection on HLIT / HDIST before building anything
    if ((w >> 3) & 31) > 29 || ((w >> 8) & 31) > 29 {
        return false;
    }
    let Some(after) = t.dynamic(data, pos + 3) else { return false };
    scratch.clear();
    symbols16(t, data, after, scratch, 0).is_some()
}

pub fn find_start(data: &[u8], from: usize, to: usize) -> Option<usize> {
    let mut t = Tables::new();
    let mut scratch = Vec::new();
    let mut p = from;
    while p < to {
        if plausible(data, p, &mut t, &mut scratch) {
            return Some(p);
        }
        p += 1;
    }
    None
}

pub struct Piece {
    pub start: usize,      // bit
    pub end: usize,        // bit after last block decoded
    pub last: bool,        // the final block was decoded
    pub marked: Vec<u16>,  // first part, with markers (output before switching to bytes)
    pub bytes: Vec<u8>,    // WSIZE bytes of window copied from the end of `marked`, then the rest
    pub switched: bool,    // bytes holds the rest (its first WSIZE bytes repeat the end of marked)
    pub ok: bool,
}

impl Piece {
    pub fn len(&self) -> usize {
        if self.switched { self.marked.len() + self.bytes.len() - WSIZE } else { self.marked.len() }
    }
}

/// Decodes blocks from bit `start` until a block ends at or past `stop` (or the last block).
/// `window`: Some(previous 32 KiB) if known (then decode in byte mode directly).
pub fn decode_piece(data: &[u8], start: usize, stop: usize, window: Option<&[u8]>, hint: usize) -> Piece {
    let mut t = Tables::new();
    let mut pos = start;
    let mut marked: Vec<u16> = Vec::new();
    let mut bytes: Vec<u8> = Vec::with_capacity(hint + WSIZE);
    let mut switched = false;
    if let Some(w) = window {
        bytes.extend_from_slice(w);
        if w.len() < WSIZE {
            // start of stream: pad the window position so lengths line up
        }
        switched = true;
    }
    let pad = if let Some(w) = window { w.len() } else { 0 };
    let mut last = false;
    let mut last_mark: usize = 0; // index in marked after the last marker (0 = none yet seen... start counts as unknown)
    loop {
        if pos >= stop && pos != start {
            break;
        }
        let w = peek(data, pos);
        let fin = w & 1 == 1;
        let kind = (w >> 1) & 3;
        pos += 3;
        let ok = match kind {
            0 => {
                if let Some((at, len)) = stored(data, pos) {
                    if switched {
                        bytes.extend_from_slice(&data[at..at + len]);
                    } else {
                        for &b in &data[at..at + len] {
                            marked.push(b as u16);
                        }
                    }
                    pos = (at + len) * 8;
                    true
                } else {
                    false
                }
            }
            1 | 2 => {
                let ready = if kind == 1 {
                    t.fixed();
                    Some(pos)
                } else {
                    t.dynamic(data, pos)
                };
                match ready {
                    None => false,
                    Some(p) => {
                        let r = if switched {
                            symbols8(&t, data, p, &mut bytes)
                        } else {
                            let before = marked.len();
                            let r = symbols16(&t, data, p, &mut marked, 0);
                            // track the last marker
                            let mut k = marked.len();
                            while k > before {
                                if marked[k - 1] >= MARK {
                                    last_mark = k;
                                    break;
                                }
                                k -= 1;
                            }
                            r
                        };
                        match r {
                            None => false,
                            Some(q) => {
                                pos = q;
                                true
                            }
                        }
                    }
                }
            }
            _ => false,
        };
        if !ok {
            return Piece { start, end: pos, last: false, marked, bytes, switched, ok: false };
        }
        if !switched && marked.len() >= last_mark + WSIZE {
            // the last 32 KiB hold no marker: go on with bytes
            let tail = &marked[marked.len() - WSIZE..];
            for &v in tail {
                bytes.push(v as u8);
            }
            switched = true;
        }
        if fin {
            last = true;
            break;
        }
    }
    let _ = pad;
    Piece { start, end: pos, last, marked, bytes, switched, ok: true }
}

/// Decodes a whole raw deflate stream with `k` pieces in parallel. Returns the bytes, or None if invalid.
pub fn parallel_inflate(data: &[u8], k: usize, expect: usize) -> Option<Vec<u8>> {
    let n = data.len();
    let k = k.max(1).min((n / (1 << 20)).max(1));
    let cuts: Vec<usize> = (0..=k).map(|i| n * i / k * 8).collect();
    let pieces: Vec<Piece> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..k)
            .map(|i| {
                let cuts = &cuts;
                s.spawn(move || {
                    let hint = expect / k + expect / (4 * k);
                    if i == 0 {
                        decode_piece(data, 0, cuts[1], Some(&[]), hint)
                    } else {
                        // search inside this piece's range only
                        match find_start(data, cuts[i], cuts[i + 1]) {
                            Some(st) => decode_piece(data, st, cuts[i + 1], None, hint),
                            None => Piece { start: usize::MAX, end: 0, last: false, marked: vec![], bytes: vec![], switched: false, ok: false },
                        }
                    }
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let t_phase1 = std::time::Instant::now();
    let total_marked: usize = pieces.iter().map(|p| p.marked.len()).sum();
    let unswitched = pieces.iter().filter(|p| !p.switched).count();
    eprintln!("pieces={} marked_total={} ({:.2}% of output) unswitched={}", k, total_marked, 100.0 * total_marked as f64 / expect.max(1) as f64, unswitched);
    for (i, p) in pieces.iter().enumerate().take(6) { eprintln!("  piece {} start={} end={} marked={} len={}", i, p.start, p.end, p.marked.len(), p.len()); }
    // Chain the pieces.
    let mut out: Vec<u8> = Vec::with_capacity(expect + 64);
    let mut pos = 0usize; // bit position where the next piece must start
    let mut i = 0;
    let mut done = false;
    let mut redo = 0;
    while i < k && !done {
        let p = &pieces[i];
        if p.ok && p.start == pos {
            // resolve markers against the last 32 KiB of out
            let wlen = out.len().min(WSIZE);
            let wstart = out.len() - wlen;
            for &v in &p.marked {
                let b = if v < MARK {
                    v as u8
                } else {
                    let idx = (v - MARK) as usize; // index into a 32 KiB window
                    if idx < WSIZE - wlen { return None; }
                    out[wstart + idx - (WSIZE - wlen)]
                };
                out.push(b);
            }
            if p.switched {
                if p.marked.is_empty() {
                    // piece 0 started in byte mode with an empty window
                    out.extend_from_slice(&p.bytes);
                } else {
                    out.extend_from_slice(&p.bytes[WSIZE..]);
                }
            }
            pos = p.end;
            done = p.last;
            i += 1;
        } else {
            // decode sequentially from `pos` with the known window until a later piece's start matches
            redo += 1;
            let wlen = out.len().min(WSIZE);
            let window = out[out.len() - wlen..].to_vec();
            // stop at the next piece boundary
            let stop = cuts[i + 1];
            let q = decode_piece(data, pos, stop, Some(&window), 0);
            if !q.ok {
                return None;
            }
            out.extend_from_slice(&q.bytes[wlen..]);
            pos = q.end;
            done = q.last;
            i += 1;
        }
    }
    if !done {
        // keep decoding sequentially past the last piece (should not happen for a valid stream)
        while !done {
            let wlen = out.len().min(WSIZE);
            let window = out[out.len() - wlen..].to_vec();
            let q = decode_piece(data, pos, usize::MAX, Some(&window), 0);
            if !q.ok { return None; }
            out.extend_from_slice(&q.bytes[wlen..]);
            pos = q.end;
            done = q.last;
        }
    }
    if redo > 0 {
        eprintln!("parallel_inflate: {} pieces redone sequentially", redo);
    }
    eprintln!("stitch: {:.3} s", t_phase1.elapsed().as_secs_f64());
    Some(out)
}
