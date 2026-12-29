//! The work of extracting, and who does it.
//!
//! Small entries are done in batches, in the order that they have in the archive: one read gets a batch, and a thread
//! stays in few folders. Larger ones are streamed through buffers that stay in a core's cache. An entry so large that
//! the others would have to wait for it is a job for several threads:
//!
//! - Its data is cut into pieces. A scout looks for the first block that starts in a piece, and decodes from there to
//!   the first block it could find past the piece. The bytes before its start are not known yet, so it writes markers
//!   for them (see rzflate). It keeps only where it started and ended, how much came out, and the last 32 KiB.
//! - The pieces are chained: where one ends, the next has to start. So the place of each in the output becomes known,
//!   and the window before it. Where a scout found nothing that fits, a thread decodes from the end of the chain on.
//! - A piece whose window is known is decoded again, for good, and its output is checked and written.
//!
//! The kernel lets one thread at a time write to a file. So only as many threads decode for a file as it takes to keep
//! it busy, and they take turns to write, each from its own cache. The first bytes are written at once, since the first
//! piece needs no scout.

use crate::crc::Crc;
use crate::files::{Report, Target};
use crate::format::{Directory, Entry, KIND_DIR, KIND_LINK, KIND_LOST, KIND_NONE, le16};
use crate::memory;
use crate::memory::Blocks;
use crate::pool::Pool;
use crate::sys;
use rzflate::{Decoder, Pause, SLACK, Stream, WINDOW};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Instant;

const PAGE: usize = 4096;

/// Huge pages are used if there are more than this. That is many times what the threads need, since other programs may
/// ask for some too.
const HUGE_PAGES: usize = 512;

/// The memory of a thread's buffers. Four threads share a huge page, and a share is no larger than the second cache of a
/// core.
const SHARE: usize = memory::BLOCK / 4;

/// A window of the output, with room for new bytes.
const BUFFER: usize = 160 << 10;
const ROOM: usize = BUFFER - WINDOW - SLACK;

/// How much of an entry's data is read at a time.
const FEED: usize = 64 << 10;

/// Room for the decoder's tables.
const TABLES: usize = (Decoder::MEMORY + PAGE - 1) & !(PAGE - 1);

/// The rest of the share: room for a batch of small entries, or for the window of a scout, in 16-bit values.
const SPARE: usize = SHARE - BUFFER - FEED - TABLES;

/// Entries up to this size, packed or not, are done in batches of up to `BATCH` bytes and `CROWD` entries.
const SMALL: u64 = 96 << 10;
const BATCH: u64 = 128 << 10;
const CROWD: usize = 64;

/// The least size of an entry that several threads work on, and the sizes of the pieces of its output.
const LEAST_JOB: u64 = 4 << 20;
const FIRST_PIECE: u64 = 1 << 20;
const LEAST_PIECE: u64 = 2 << 20;
const MOST_PIECE: u64 = 8 << 20;
/// A piece is at most this part of what comes before it, but for the first ones.
const GROWTH: u64 = 4;
/// The least data that a piece has.
const LEAST_INPUT: u64 = 16 << 10;

/// A scout looks this far into its piece, at most.
const SEARCH: u64 = 1 << 20;
/// A decoding that fails after this much output did start at a block.
const TRUSTED: u64 = 256 << 10;

/// A thread that does an entry alone takes this many times as long per byte as the kernel takes to write it.
const PACE: u64 = 5;

/// What a byte of an entry costs a thread, in tenths of a nanosecond, if it is stored and if it is not. In a job, it is
/// decoded twice.
const JOB_COST: [u64; 2] = [10, 15];
const ALONE_COST: [u64; 2] = [10, 10];
/// What a small entry costs, and what the kernel takes to write a byte.
const FILE_COST: u64 = 250_000;
const WRITE_COST: u64 = 37;
/// Threads beyond those that should be enough.
const SPARE_THREADS: u64 = 8;

/// How many threads decode for one file, at most. Decoding takes several times as long as writing.
const FEEDERS: usize = 6;
/// A thread that waits for its turn to write gives up its core after it has looked this often.
const PATIENCE: usize = 4000;

pub struct Archive<'a> {
    pub fd: u32,
    pub size: u64,
    pub crc: &'a Crc,
    pub d: &'a Directory,
}

/// Reads an entry's data part by part.
struct Feed {
    buffer: &'static mut [u8],
    /// Where the part starts in the data, and its length.
    base: u64,
    len: usize,
    fd: u32,
    /// Where the data starts in the archive, and its size.
    start: u64,
    size: u64,
}

impl Feed {
    fn new(buffer: &'static mut [u8]) -> Feed {
        Feed { buffer, base: 0, len: 0, fd: 0, start: 0, size: 0 }
    }

    /// Starts to read the data from byte `from` on.
    fn open(&mut self, fd: u32, start: u64, size: u64, from: u64) -> bool {
        self.fd = fd;
        self.start = start;
        self.size = size;
        self.base = from;
        self.len = 0;
        self.fill()
    }

    fn fill(&mut self) -> bool {
        let at = self.base + self.len as u64;
        let mut want = FEED - self.len;
        if self.size - at < want as u64 {
            want = (self.size - at) as usize;
        }
        if want == 0 {
            return true;
        }
        let ok = matches!(sys::pread_full(self.fd, &mut self.buffer[self.len..self.len + want], self.start + at), Ok(n) if n == want);
        self.len += want;
        ok
    }

    /// Drops what the stream has taken, and reads on.
    fn slide(&mut self, s: &mut Stream) -> bool {
        let by = s.needs();
        self.buffer.copy_within(by..self.len, 0);
        self.base += by as u64;
        self.len -= by;
        s.moved(by);
        self.fill()
    }

    fn bytes(&self) -> &[u8] {
        &self.buffer[..self.len]
    }

    fn more(&self) -> bool {
        self.base + (self.len as u64) < self.size
    }

    /// A bit of the data, counted from the start of the part.
    fn local(&self, bit: u64) -> usize {
        if bit == u64::MAX { usize::MAX } else { bit.saturating_sub(self.base * 8) as usize }
    }

    /// The bit of the data that the stream has reached.
    fn reached(&self, s: &Stream) -> u64 {
        self.base * 8 + s.position() as u64
    }
}

/// What a thread keeps from entry to entry.
struct Worker {
    decoder: Decoder,
    feed: Feed,
    window: &'static mut [u8],
    /// For a batch, or for a scout's window.
    spare: &'static mut [u8],
    path: Vec<u8>,
}

impl Worker {
    /// A worker with its buffers in `share`, which has `SHARE` bytes.
    fn new(share: &'static mut [u8]) -> Worker {
        let (window, rest) = share.split_at_mut(BUFFER);
        let (feed, rest) = rest.split_at_mut(FEED);
        let (tables, spare) = rest.split_at_mut(TABLES);
        Worker { decoder: Decoder::new(tables), feed: Feed::new(feed), window, spare, path: Vec::with_capacity(1024) }
    }
}

/// Memory for windows, which tasks take and give back.
struct Windows {
    bytes: Vec<&'static mut [u8]>,
    values: Vec<&'static mut [u16]>,
}

impl Windows {
    fn new() -> Windows {
        Windows { bytes: Vec::with_capacity(512), values: Vec::with_capacity(512) }
    }

    fn take_bytes(&mut self, blocks: &Blocks) -> &'static mut [u8] {
        if self.bytes.is_empty() {
            for window in blocks.take().chunks_exact_mut(WINDOW) {
                self.bytes.push(window);
            }
        }
        self.bytes.pop().unwrap()
    }

    fn take_values(&mut self, blocks: &Blocks) -> &'static mut [u16] {
        if self.values.is_empty() {
            for window in blocks.take().chunks_exact_mut(2 * WINDOW) {
                self.values.push(memory::as_values(window));
            }
        }
        self.values.pop().unwrap()
    }
}

/// Entries `first` up to `last` of the small ones, whose data is in bytes `from` to `to` of the archive.
struct Batch {
    first: usize,
    last: usize,
    from: u64,
    to: u64,
}

/// An entry that several threads work on.
struct Job {
    entry: usize,
    fd: Option<u32>,
    path: Vec<u8>,
    /// Where its data starts in the archive.
    start: u64,
    /// Where its pieces start in the data, and the size of the data.
    cuts: Vec<u64>,
    /// Its scouts need not go on.
    chained: AtomicBool,
    /// It has failed, so nothing of it need go on.
    stopped: AtomicBool,
    /// A thread is writing to the file.
    writing: AtomicBool,
}

/// A part of a job whose place in the output is known, with the window before it.
struct Piece {
    /// Where its first block starts in the data.
    bit: u64,
    /// The bit where it ends. If it is `direct`, it ends at the first block from there on that a scout can find.
    stop: u64,
    offset: u64,
    size: u64,
    /// Its end is not known yet, and the chain waits for it.
    direct: bool,
    /// None at the start of the stream.
    window: Option<&'static mut [u8]>,
}

/// What a scout found.
struct Found {
    start: u64,
    end: u64,
    size: u64,
    /// It reached the end of the stream.
    last: bool,
    /// The last bytes, or if there may still be markers in them, values.
    tail: Tail,
}

enum Tail {
    Bytes(&'static mut [u8]),
    Values(&'static mut [u16]),
}

/// What came of a piece: its CRC and size, the bit after it, and whether the stream ended.
type Decoded = (u32, u64, u64, bool);

enum Slot {
    Waiting,
    Found(Found),
    Gone,
}

struct Progress {
    /// What the scout of each piece found, and the piece that is next in the chain.
    found: Vec<Slot>,
    next: usize,
    /// The end of the chain: its bit in the data, its place in the output, and the window there.
    bit: u64,
    offset: u64,
    window: Option<&'static mut [u8]>,
    /// The chain has reached the end of the stream.
    last: bool,
    /// A thread is at work on the chain.
    chaining: bool,
    /// The chain waits for a direct piece.
    direct: bool,
    ready: VecDeque<Piece>,
    /// Pieces at work.
    active: usize,
    /// The place, size and CRC of each part of the output.
    sums: Vec<(u64, u64, u32)>,
    failed: Option<String>,
    closed: bool,
}

enum Task {
    Piece(usize, Piece),
    Scout(usize, usize),
    Whole(usize),
    Batch(usize),
}

struct State {
    jobs: Vec<Progress>,
    /// Jobs that are not closed.
    open: usize,
    /// The next scout to send out: its job and its piece.
    scout: (usize, usize),
    whole: usize,
    batch: usize,
    windows: Windows,
}

/// A task that was done: its kind, its entry, its piece or batch, and when it started and ended, in nanoseconds.
struct Span {
    kind: &'static str,
    entry: usize,
    part: u64,
    start: u64,
    end: u64,
}

pub struct Engine<'a> {
    a: &'a Archive<'a>,
    /// None when only testing.
    target: Option<&'a Target<'a>>,
    report: &'a Report,
    threads: usize,
    /// How many of them have something to do.
    workers: usize,
    small: Vec<usize>,
    batches: Vec<Batch>,
    /// Entries for one thread each, the largest first.
    whole: Vec<usize>,
    jobs: Vec<Job>,
    blocks: Blocks,
    state: Mutex<State>,
    /// What each task took, if asked for.
    trace: Option<Mutex<Vec<Span>>>,
    clock: Instant,
    /// Told when there may be a new task.
    work: Condvar,
}

fn wrong_size(got: u64, size: u64) -> String {
    format!("wrong size: {} bytes instead of {}", got, size)
}

const INVALID: &str = "invalid deflate data";
const TOO_LARGE: &str = "the data is larger than the archive says";
const UNREADABLE: &str = "cannot read the entry's data";
const UNWRITABLE: &str = "cannot write the file";

/// Where the entry's data starts, from its local header.
pub fn data_start(a: &Archive, e: &Entry) -> Result<u64, String> {
    let mut header = [0u8; 30];
    if e.local > a.size || a.size - e.local < 30 {
        return Err(String::from("its header is past the end of the archive"));
    }
    match sys::pread_full(a.fd, &mut header, e.local) {
        Ok(30) => {}
        _ => return Err(String::from("cannot read its header")),
    }
    if !is_local(&header) {
        return Err(String::from("bad local header"));
    }
    let start = e.local + 30 + le16(&header, 26) + le16(&header, 28);
    if start > a.size || e.packed > a.size - start {
        return Err(String::from("its data runs past the end of the archive"));
    }
    Ok(start)
}

fn is_local(b: &[u8]) -> bool {
    b[0] == b'P' && b[1] == b'K' && b[2] == 3 && b[3] == 4
}

/// Why the entry can't be extracted, from its central header alone. This also bounds the sizes that the work is planned
/// by, which an archive may give as it likes.
pub fn refuse(a: &Archive, e: &Entry) -> Option<String> {
    if e.flags & 1 != 0 {
        return Some(String::from("encrypted entries are not supported"));
    }
    if e.method != 0 && e.method != 8 {
        return Some(format!("compression method {} is not supported", e.method));
    }
    if e.method == 0 && e.packed != e.size {
        return Some(String::from("a stored entry with two different sizes"));
    }
    if e.packed > a.size {
        return Some(String::from("its data runs past the end of the archive"));
    }
    // No code of deflate stands for more than 258 bytes per two bits.
    if e.method == 8 && e.size / 1032 > e.packed {
        return Some(String::from("it cannot be as large as the archive says"));
    }
    None
}

impl<'a> Engine<'a> {
    /// Plans the work.
    pub fn new(
        a: &'a Archive<'a>,
        target: Option<&'a Target<'a>>,
        report: &'a Report,
        threads: usize,
        tracing: bool,
    ) -> Engine<'a> {
        let d = a.d;
        let mut small: Vec<usize> = Vec::with_capacity(d.len());
        let mut whole: Vec<usize> = Vec::new();
        let mut total: u64 = 0;
        let mut largest: u64 = 0;
        let mut sorted = true;
        let mut before = 0;
        let mut i = 0;
        while i < d.len() {
            let e = d.entry(i);
            let index = i;
            i += 1;
            if e.kind == KIND_NONE {
                continue;
            }
            if e.kind == KIND_LOST {
                report.fail(index, String::from("its name has no part that can be used"));
                continue;
            }
            if e.kind != KIND_DIR {
                if let Some(m) = refuse(a, e) {
                    report.fail(index, m);
                    continue;
                }
                total = total.saturating_add(e.size);
                if e.size > SMALL || e.packed > SMALL {
                    if e.kind == KIND_LINK {
                        report.fail(index, String::from("not a valid link"));
                        continue;
                    }
                    if e.size > largest {
                        largest = e.size;
                    }
                    whole.push(index);
                    continue;
                }
            }
            if e.local < before {
                sorted = false;
            }
            before = e.local;
            small.push(index);
        }
        if !sorted {
            small.sort_by_key(|&i| d.entry(i).local);
        }
        let batches = plan_batches(a, &small);
        whole.sort_by_key(|&i| u64::MAX - d.entry(i).size);

        // One thread does a byte of a file in the time in which the kernel takes several from a writer. An entry gets more
        // threads if one would need longer for it than all of them for everything, or than the largest file needs to be
        // written. A small file costs as much as some more bytes.
        let mut jobs = Vec::new();
        if threads > 1 {
            let mut limit = total.saturating_add(small.len() as u64 * 6000) / threads as u64;
            if target.is_some() && limit < largest / PACE {
                limit = largest / PACE;
            }
            if limit < LEAST_JOB {
                limit = LEAST_JOB;
            }
            let mut rest = Vec::with_capacity(whole.len());
            for &i in &whole {
                let e = d.entry(i);
                let cuts = if e.size > limit { cut(e, threads) } else { Vec::new() };
                if cuts.len() <= 2 {
                    rest.push(i);
                    continue;
                }
                match plan_job(a, target, i, cuts) {
                    Ok(job) => jobs.push(job),
                    Err(m) => report.fail(i, m),
                }
            }
            whole = rest;
        }
        let mut state = State {
            jobs: Vec::new(),
            open: jobs.len(),
            scout: (0, 1),
            whole: 0,
            batch: 0,
            windows: Windows::new(),
        };
        for job in &jobs {
            state.jobs.push(first_progress(d.entry(job.entry), job));
        }
        let tasks = batches.len() + whole.len();
        let mut workers = if jobs.is_empty() && tasks < threads { tasks } else { threads };
        if target.is_some() && largest > 0 {
            // The largest file takes its time to be written, however many threads there are. So only as many work as
            // it takes to be done with the rest by then, and some more: any others would only slow down the one that
            // writes, whose core they share.
            let mut work = small.len() as u64 * FILE_COST;
            for job in &jobs {
                let e = d.entry(job.entry);
                work = work.saturating_add(e.size.saturating_mul(JOB_COST[(e.method != 0) as usize]));
            }
            for &i in &whole {
                let e = d.entry(i);
                work = work.saturating_add(e.size.saturating_mul(ALONE_COST[(e.method != 0) as usize]));
            }
            let enough = (work / (largest.saturating_mul(WRITE_COST) / 10).max(1)) * 3 / 2 + SPARE_THREADS;
            if enough < workers as u64 {
                workers = enough as usize;
            }
        }
        Engine {
            a,
            target,
            report,
            threads,
            workers,
            small,
            batches,
            whole,
            jobs,
            blocks: Blocks::new(sys::free_huge_pages() > HUGE_PAGES),
            state: Mutex::new(state),
            trace: if tracing { Some(Mutex::new(Vec::new())) } else { None },
            clock: Instant::now(),
            work: Condvar::new(),
        }
    }

    /// Does all of it, with the pool's threads.
    pub fn run(&self, pool: &'static Pool) {
        pool.grow(self.workers);
        let mut shares = Vec::with_capacity(self.workers + 4);
        while shares.len() < self.workers {
            for share in self.blocks.take().chunks_exact_mut(SHARE) {
                shares.push(Mutex::new(Some(share)));
            }
        }
        pool.run(self.workers, &|k: usize| {
            let share = shares[k].lock().unwrap().take();
            if let Some(share) = share {
                if self.workers > 1 {
                    // Not before now: the copy has to have the output folder and the files of the jobs.
                    sys::own_descriptors();
                }
                self.work(share);
            }
        });
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn work(&self, share: &'static mut [u8]) {
        let mut w = Worker::new(share);
        self.note("start", 0, 0, self.time());
        loop {
            let task = match self.next() {
                Some(task) => task,
                None => return,
            };
            let start = self.time();
            match task {
                Task::Piece(j, piece) => {
                    let (kind, offset) = (if piece.direct { "direct" } else { "piece" }, piece.offset);
                    self.piece(j, piece, &mut w);
                    self.note(kind, self.jobs[j].entry, offset, start);
                }
                Task::Scout(j, k) => {
                    self.scout(j, k, &mut w);
                    self.note("scout", self.jobs[j].entry, k as u64, start);
                }
                Task::Whole(i) => {
                    self.whole(i, &mut w);
                    self.note("whole", i, 0, start);
                }
                Task::Batch(b) => {
                    self.batch(&self.batches[b], &mut w);
                    self.note("batch", self.small[self.batches[b].first], b as u64, start);
                }
            }
        }
    }

    fn time(&self) -> u64 {
        if self.trace.is_some() { self.clock.elapsed().as_nanos() as u64 } else { 0 }
    }

    fn note(&self, kind: &'static str, entry: usize, part: u64, start: u64) {
        if let Some(trace) = &self.trace {
            let end = self.time();
            trace.lock().unwrap().push(Span { kind, entry, part, start, end });
        }
    }

    /// Prints what each task took, in the order in which they started.
    pub fn print_trace(&self) {
        if let Some(trace) = &self.trace {
            let mut spans = trace.lock().unwrap();
            spans.sort_by_key(|it| it.start);
            for it in spans.iter() {
                let name = self.a.d.text(self.a.d.entry(it.entry));
                let (start, took) = (it.start / 1000, (it.end - it.start) / 1000);
                sys::say(format!("{:>9} {:>9} us {:>7} {:>12} {}", start, took, it.kind, it.part, name));
            }
        }
    }

    /// The most urgent task. It waits if there may still be one later, and gives None when all is done.
    fn next(&self) -> Option<Task> {
        let mut st = self.lock();
        loop {
            let feeders = if self.target.is_some() { FEEDERS } else { self.threads };
            let mut j = 0;
            while j < st.jobs.len() {
                let job = &mut st.jobs[j];
                let urgent = match job.ready.front() {
                    Some(piece) => piece.direct || job.active < feeders,
                    None => false,
                };
                if urgent {
                    if let Some(piece) = job.ready.pop_front() {
                        job.active += 1;
                        return Some(Task::Piece(j, piece));
                    }
                }
                j += 1;
            }
            while st.scout.0 < st.jobs.len() {
                let (j, k) = st.scout;
                let job = &st.jobs[j];
                if k >= job.found.len() || job.last || job.failed.is_some() {
                    st.scout = (j + 1, 1);
                } else if st.whole < self.whole.len() && self.a.d.entry(self.whole[st.whole]).size * PACE > self.size(j) {
                    // One thread needs longer for this entry than it takes to write the file of the job.
                    st.whole += 1;
                    return Some(Task::Whole(self.whole[st.whole - 1]));
                } else {
                    st.scout = (j, k + 1);
                    return Some(Task::Scout(j, k));
                }
            }
            if st.whole < self.whole.len() {
                st.whole += 1;
                return Some(Task::Whole(self.whole[st.whole - 1]));
            }
            if st.batch < self.batches.len() {
                st.batch += 1;
                return Some(Task::Batch(st.batch - 1));
            }
            if st.open == 0 {
                return None;
            }
            st = self.work.wait(st).unwrap();
        }
    }

    // ---- Entries that one thread does

    fn batch(&self, b: &Batch, w: &mut Worker) {
        let len = (b.to - b.from) as usize;
        let got = match sys::pread_full(self.a.fd, &mut w.spare[..len], b.from) {
            Ok(n) => n,
            Err(_) => 0,
        };
        let mut k = b.first;
        while k < b.last {
            let i = self.small[k];
            let e = self.a.d.entry(i);
            let result = if e.kind == KIND_DIR {
                match self.target {
                    Some(t) => t.folder(i, e, &mut w.path),
                    None => Ok(()),
                }
            } else {
                self.small(i, e, b.from, got, w)
            };
            if let Err(m) = result {
                self.report.fail(i, m);
            }
            k += 1;
        }
    }

    /// Does a small entry. The first `got` bytes of `w.spare` are those of the archive from `from` on.
    fn small(&self, i: usize, e: &Entry, from: u64, got: usize, w: &mut Worker) -> Result<(), String> {
        let packed = e.packed as usize;
        let head = (e.local - from) as usize;
        if head + 30 <= got && is_local(&w.spare[head..]) {
            let at = head + 30 + (le16(&w.spare, head + 26) + le16(&w.spare, head + 28)) as usize;
            if at + packed <= got {
                let batch = std::mem::take(&mut w.spare);
                let result = self.small_data(i, e, &batch[at..at + packed], w);
                w.spare = batch;
                return result;
            }
        }
        // Its header is not what was to be expected, so it is read apart.
        let start = data_start(self.a, e)?;
        let mut data: Vec<u8> = Vec::zeroed(packed);
        if !matches!(sys::pread_full(self.a.fd, &mut data, start), Ok(n) if n == packed) {
            return Err(String::from(UNREADABLE));
        }
        self.small_data(i, e, &data, w)
    }

    fn small_data(&self, i: usize, e: &Entry, input: &[u8], w: &mut Worker) -> Result<(), String> {
        if e.method == 0 {
            return self.small_out(i, e, input, &mut w.path);
        }
        w.decoder.expect(input.len());
        let mut s = Stream::at(input, 0);
        let end = match w.decoder.run(&mut s, input, false, usize::MAX, &mut *w.window, WINDOW, WINDOW) {
            Ok((end, Pause::End)) => end,
            Ok(_) => return Err(String::from(TOO_LARGE)),
            Err(_) => return Err(String::from(INVALID)),
        };
        let size = (end - WINDOW) as u64;
        if size != e.size {
            return Err(wrong_size(size, e.size));
        }
        self.small_out(i, e, &w.window[WINDOW..end], &mut w.path)
    }

    fn small_out(&self, i: usize, e: &Entry, data: &[u8], path: &mut Vec<u8>) -> Result<(), String> {
        let good = self.a.crc.update(0, data) == e.crc;
        if let Some(t) = self.target {
            if e.kind == KIND_LINK {
                if good {
                    t.link(i, data.to_vec());
                }
            } else if let Some(fd) = t.file(i, e, path)? {
                let written = data.is_empty() || sys::pwrite_full(fd, data, 0).is_ok();
                t.close(fd, e, path);
                if !written {
                    return Err(String::from(UNWRITABLE));
                }
            }
        }
        if good { Ok(()) } else { Err(String::from("CRC mismatch")) }
    }

    /// Does an entry of any size.
    fn whole(&self, i: usize, w: &mut Worker) {
        let e = self.a.d.entry(i);
        let result = match data_start(self.a, e) {
            Ok(start) => {
                let made = match self.target {
                    Some(t) => t.file(i, e, &mut w.path),
                    None => Ok(None),
                };
                match made {
                    Ok(fd) => {
                        let got = if e.method == 0 {
                            self.copy(start, e.size, fd, w)
                        } else {
                            self.inflate(e, start, fd, w)
                        };
                        if let (Some(fd), Some(t)) = (fd, self.target) {
                            t.close(fd, e, &w.path);
                        }
                        got
                    }
                    Err(m) => Err(m),
                }
            }
            Err(m) => Err(m),
        };
        match result {
            Ok(c) => {
                if c != e.crc {
                    self.report.fail(i, String::from("CRC mismatch"));
                }
            }
            Err(m) => self.report.fail(i, m),
        }
    }

    /// Checks a run of output and writes it. Gives the CRC so far.
    fn put(&self, crc: u32, data: &[u8], fd: Option<u32>, offset: u64) -> Result<u32, String> {
        let crc = self.a.crc.update(crc, data);
        if let Some(fd) = fd {
            if sys::pwrite_full(fd, data, offset).is_err() {
                return Err(String::from(UNWRITABLE));
            }
        }
        Ok(crc)
    }

    fn copy(&self, start: u64, size: u64, fd: Option<u32>, w: &mut Worker) -> Result<u32, String> {
        let mut crc = 0;
        let mut offset = 0;
        let most = (BUFFER & !(PAGE - 1)) as u64;
        while offset < size {
            let n = if size - offset < most { size - offset } else { most } as usize;
            if !matches!(sys::pread_full(self.a.fd, &mut w.window[..n], start + offset), Ok(got) if got == n) {
                return Err(String::from(UNREADABLE));
            }
            crc = self.put(crc, &w.window[..n], fd, offset)?;
            offset += n as u64;
        }
        Ok(crc)
    }

    fn inflate(&self, e: &Entry, start: u64, fd: Option<u32>, w: &mut Worker) -> Result<u32, String> {
        if !w.feed.open(self.a.fd, start, e.packed, 0) {
            return Err(String::from(UNREADABLE));
        }
        w.decoder.expect(e.packed as usize);
        let mut s = Stream::at(w.feed.bytes(), 0);
        // The stream's bytes in the window start at `from`, and those up to `taken` are written.
        let (mut from, mut taken, mut end) = (WINDOW, WINDOW, WINDOW);
        let mut offset = 0;
        let mut crc = 0;
        loop {
            let run = w.decoder.run(&mut s, w.feed.bytes(), w.feed.more(), usize::MAX, &mut *w.window, from, end);
            let (reached, pause) = match run {
                Ok(it) => it,
                Err(_) => return Err(String::from(INVALID)),
            };
            end = reached;
            let done = match pause {
                Pause::Input => {
                    if !w.feed.slide(&mut s) {
                        return Err(String::from(UNREADABLE));
                    }
                    continue;
                }
                Pause::Room => false,
                _ => true,
            };
            let new = (end - taken) as u64;
            if new > e.size - offset {
                return Err(String::from(TOO_LARGE));
            }
            let to = if done { end } else { end - ((offset + new) % PAGE as u64) as usize };
            crc = self.put(crc, &w.window[taken..to], fd, offset)?;
            offset += (to - taken) as u64;
            if done {
                break;
            }
            w.window.copy_within(end - WINDOW..end, 0);
            taken = WINDOW - (end - to);
            end = WINDOW;
            from = 0;
        }
        if offset != e.size {
            return Err(wrong_size(offset, e.size));
        }
        Ok(crc)
    }

    // ---- Jobs

    fn size(&self, j: usize) -> u64 {
        self.a.d.entry(self.jobs[j].entry).size
    }

    /// Looks for the first block that starts in piece `k`, and decodes from there on.
    fn scout(&self, j: usize, k: usize, w: &mut Worker) {
        let found = self.look(j, k, w);
        {
            let mut st = self.lock();
            st.jobs[j].found[k] = match found {
                Some(found) => Slot::Found(found),
                None => Slot::Gone,
            };
        }
        self.chain(j);
        self.settle(j);
    }

    fn look(&self, j: usize, k: usize, w: &mut Worker) -> Option<Found> {
        let job = &self.jobs[j];
        let size = job.cuts[job.cuts.len() - 1];
        let (first, stop) = (job.cuts[k], job.cuts[k + 1]);
        let limit = if stop - first < SEARCH { stop * 8 } else { (first + SEARCH) * 8 };
        // The last piece ends with the stream.
        let stop = if k + 2 == job.cuts.len() { u64::MAX } else { stop * 8 };
        let mut bit = first * 8;
        if !w.feed.open(self.a.fd, job.start, size, first) {
            return None;
        }
        loop {
            if job.chained.load(Ordering::Relaxed) {
                return None;
            }
            let (from, to) = (w.feed.local(bit), w.feed.local(limit));
            match w.decoder.find(w.feed.bytes(), w.feed.more(), from, to) {
                Ok(at) => {
                    let start = w.feed.base * 8 + at as u64;
                    match self.follow(job, start, stop, w) {
                        Ok(found) => return Some(found),
                        Err(true) => bit = start + 1,
                        Err(false) => return None,
                    }
                }
                Err(at) => {
                    bit = w.feed.base * 8 + at as u64;
                    if bit >= limit || !w.feed.more() {
                        return None;
                    }
                }
            }
            if !w.feed.open(self.a.fd, job.start, size, bit / 8) {
                return None;
            }
        }
    }

    /// Decodes from the block that may start at `start` to the first block at or past `stop` that a scout can find.
    /// If that fails, it gives whether to look further.
    fn follow(&self, job: &Job, start: u64, stop: u64, w: &mut Worker) -> Result<Found, bool> {
        let wide = memory::as_values(&mut *w.spare);
        let mut s = Stream::at(w.feed.bytes(), w.feed.local(start));
        rzflate::mark(&mut *wide);
        let mut end = WINDOW;
        let mut size = 0;
        // The place after the last marker, and how far that was looked for.
        let (mut marked, mut seen) = (WINDOW, WINDOW);
        loop {
            let run = w.decoder.run_wide(&mut s, w.feed.bytes(), w.feed.more(), w.feed.local(stop), &mut *wide, end);
            let (reached, pause) = match run {
                Ok(it) => it,
                Err(_) => return Err(size < TRUSTED),
            };
            size += (reached - end) as u64;
            end = reached;
            match pause {
                Pause::Input => {
                    if !w.feed.slide(&mut s) || job.chained.load(Ordering::Relaxed) {
                        return Err(false);
                    }
                }
                Pause::Room => {
                    let after = rzflate::last_marker(&*wide, seen, end);
                    if after > seen {
                        marked = after;
                    }
                    if end - marked >= WINDOW {
                        break;
                    }
                    wide.copy_within(end - WINDOW..end, 0);
                    marked = marked.saturating_sub(end - WINDOW);
                    end = WINDOW;
                    seen = WINDOW;
                }
                Pause::Stop | Pause::End => {
                    let last = matches!(pause, Pause::End);
                    let values = self.lock().windows.take_values(&self.blocks);
                    values.copy_from_slice(&wide[end - WINDOW..end]);
                    return Ok(Found { start, end: w.feed.reached(&s), size, last, tail: Tail::Values(values) });
                }
            }
        }
        // All of the window is known now, so the rest can be bytes.
        rzflate::narrow(&wide[end - WINDOW..end], &mut w.window[..WINDOW]);
        end = WINDOW;
        loop {
            let run = w.decoder.run(&mut s, w.feed.bytes(), w.feed.more(), w.feed.local(stop), &mut *w.window, 0, end);
            let (reached, pause) = match run {
                Ok(it) => it,
                Err(_) => return Err(false),
            };
            size += (reached - end) as u64;
            end = reached;
            match pause {
                Pause::Input => {
                    if !w.feed.slide(&mut s) || job.chained.load(Ordering::Relaxed) {
                        return Err(false);
                    }
                }
                Pause::Room => {
                    w.window.copy_within(end - WINDOW..end, 0);
                    end = WINDOW;
                }
                Pause::Stop | Pause::End => {
                    let last = matches!(pause, Pause::End);
                    let bytes = self.lock().windows.take_bytes(&self.blocks);
                    bytes.copy_from_slice(&w.window[end - WINDOW..end]);
                    return Ok(Found { start, end: w.feed.reached(&s), size, last, tail: Tail::Bytes(bytes) });
                }
            }
        }
    }

    /// Adds to the job's chain what the scouts have found so far.
    fn chain(&self, j: usize) {
        let mut st = self.lock();
        if st.jobs[j].chaining {
            // The thread at work on it looks again before it stops.
            return;
        }
        loop {
            let job = &mut st.jobs[j];
            if job.direct || job.last || job.failed.is_some() {
                return;
            }
            // What starts before the end of the chain was no block.
            while job.next < job.found.len() {
                let skip = match &job.found[job.next] {
                    Slot::Gone => true,
                    Slot::Found(found) => found.start < job.bit,
                    Slot::Waiting => false,
                };
                if !skip {
                    break;
                }
                job.found[job.next] = Slot::Gone;
                job.next += 1;
            }
            let mut stop = u64::MAX;
            if job.next < job.found.len() {
                match &job.found[job.next] {
                    Slot::Found(found) => stop = found.start,
                    _ => return,
                }
            }
            if stop != job.bit {
                // Nothing starts where the chain ends, so a thread decodes on from there.
                job.direct = true;
                let piece = Piece {
                    bit: job.bit,
                    stop,
                    offset: job.offset,
                    size: 0,
                    direct: true,
                    window: job.window.take(),
                };
                job.ready.push_front(piece);
                self.work.notify_one();
                return;
            }
            let found = match std::mem::replace(&mut job.found[job.next], Slot::Gone) {
                Slot::Found(found) => found,
                _ => return,
            };
            job.next += 1;
            job.chaining = true;
            let before = job.window.take();
            let after = match found.tail {
                Tail::Bytes(bytes) => {
                    drop(st);
                    bytes
                }
                Tail::Values(values) => {
                    let bytes = st.windows.take_bytes(&self.blocks);
                    drop(st);
                    // Every piece but the first has a window before it.
                    if let Some(before) = &before {
                        rzflate::resolve(&*values, &**before, &mut *bytes);
                    }
                    self.lock().windows.values.push(values);
                    bytes
                }
            };
            st = self.lock();
            let size = self.size(j);
            let job = &mut st.jobs[j];
            job.chaining = false;
            if job.failed.is_some() {
                return;
            }
            if found.size > size - job.offset {
                self.fail(job, j, TOO_LARGE);
                return;
            }
            job.ready.push_back(Piece {
                bit: job.bit,
                stop: found.end,
                offset: job.offset,
                size: found.size,
                direct: false,
                window: before,
            });
            job.bit = found.end;
            job.offset += found.size;
            job.window = Some(after);
            job.last = found.last;
            if found.last {
                self.jobs[j].chained.store(true, Ordering::Relaxed);
            }
            self.work.notify_one();
        }
    }

    fn fail(&self, job: &mut Progress, j: usize, message: &str) {
        if job.failed.is_none() {
            job.failed = Some(String::from(message));
        }
        if job.ready.iter().any(|piece| piece.direct) {
            job.direct = false;
        }
        job.ready.clear();
        self.jobs[j].chained.store(true, Ordering::Relaxed);
        self.jobs[j].stopped.store(true, Ordering::Relaxed);
    }

    /// Decodes a piece for good.
    fn piece(&self, j: usize, piece: Piece, w: &mut Worker) {
        let mut piece = piece;
        let before = piece.window.take();
        if let Some(before) = &before {
            w.window[..WINDOW].copy_from_slice(&**before);
        }
        let stored = self.a.d.entry(self.jobs[j].entry).method == 0;
        let result = if stored { self.copy_piece(j, &piece, w) } else { self.decode_piece(j, &piece, w) };
        {
            let mut st = self.lock();
            let mut left = before;
            if piece.direct && left.is_none() {
                left = Some(st.windows.take_bytes(&self.blocks));
            }
            let job = &mut st.jobs[j];
            job.active -= 1;
            match result {
                Ok((sum, size, bit, last)) => {
                    job.sums.push((piece.offset, size, sum));
                    if piece.direct {
                        if let Some(window) = left.take() {
                            window.copy_from_slice(&w.window[..WINDOW]);
                            job.window = Some(window);
                        }
                        job.direct = false;
                        job.bit = bit;
                        job.offset += size;
                        job.last = last;
                        if last {
                            self.jobs[j].chained.store(true, Ordering::Relaxed);
                        }
                    }
                }
                Err(message) => {
                    job.direct = false;
                    self.fail(job, j, message);
                }
            }
            if let Some(window) = left {
                st.windows.bytes.push(window);
            }
        }
        if piece.direct {
            self.chain(j);
        }
        self.settle(j);
    }

    /// Writes a run of a job's output, once no other thread writes to its file.
    fn write(&self, job: &Job, data: &[u8], offset: u64) -> bool {
        let fd = match job.fd {
            Some(fd) => fd,
            None => return true,
        };
        // The kernel would make the threads wait too, but it takes longer to pass a file from one to the next.
        let asked = self.time();
        let mut looks = 0;
        while job.writing.load(Ordering::Relaxed) || job.writing.swap(true, Ordering::Acquire) {
            looks += 1;
            if looks < PATIENCE {
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
        self.note("wait", job.entry, offset, asked);
        let start = self.time();
        let ok = sys::pwrite_full(fd, data, offset).is_ok();
        job.writing.store(false, Ordering::Release);
        self.note("write", job.entry, offset, start);
        ok
    }

    /// Decodes a piece. The bytes before it are in the thread's window, which in the end starts with the piece's last
    /// `WINDOW` bytes.
    fn decode_piece(&self, j: usize, piece: &Piece, w: &mut Worker) -> Result<Decoded, &'static str> {
        let job = &self.jobs[j];
        // What it may give at most.
        let most = if piece.direct { self.size(j) - piece.offset } else { piece.size };
        // Where the stream's bytes start in the window. While fewer than `WINDOW` came out, those before them are not the
        // stream's, and no match may reach them.
        let mut from = if piece.offset < WINDOW as u64 { WINDOW - piece.offset as usize } else { 0 };
        let (mut taken, mut end) = (WINDOW, WINDOW);
        let mut size = 0;
        let mut sum = 0;
        if !w.feed.open(self.a.fd, job.start, job.cuts[job.cuts.len() - 1], piece.bit / 8) {
            return Err(UNREADABLE);
        }
        w.decoder.expect(usize::MAX);
        let mut s = Stream::at(w.feed.bytes(), (piece.bit % 8) as usize);
        loop {
            let run = w.decoder.run(&mut s, w.feed.bytes(), w.feed.more(), w.feed.local(piece.stop), &mut *w.window, from, end);
            let (reached, pause) = match run {
                Ok(it) => it,
                Err(_) => return Err(INVALID),
            };
            end = reached;
            let (done, last) = match pause {
                Pause::Input => {
                    if !w.feed.slide(&mut s) {
                        return Err(UNREADABLE);
                    }
                    continue;
                }
                Pause::Room => (false, false),
                Pause::Stop => (true, false),
                Pause::End => (true, true),
            };
            let new = (end - taken) as u64;
            if new > most - size {
                return Err(TOO_LARGE);
            }
            if job.stopped.load(Ordering::Relaxed) {
                return Err(INVALID);
            }
            // Whole pages of the file, but for the ends of the piece.
            let mut to = end;
            if !done {
                let over = ((piece.offset + size + new) % PAGE as u64) as usize;
                if over < end - taken {
                    to = end - over;
                }
            }
            sum = self.a.crc.update(sum, &w.window[taken..to]);
            if !self.write(job, &w.window[taken..to], piece.offset + size) {
                return Err(UNWRITABLE);
            }
            w.window.copy_within(end - WINDOW..end, 0);
            size += (to - taken) as u64;
            taken = WINDOW - (end - to);
            end = WINDOW;
            from = 0;
            if done {
                let bit = w.feed.reached(&s);
                if !piece.direct && (bit != piece.stop || size != piece.size) {
                    return Err(INVALID);
                }
                return Ok((sum, size, bit, last));
            }
        }
    }

    /// The same for a part of a stored entry.
    fn copy_piece(&self, j: usize, piece: &Piece, w: &mut Worker) -> Result<Decoded, &'static str> {
        let job = &self.jobs[j];
        let most = (ROOM & !(PAGE - 1)) as u64;
        let mut size = 0;
        let mut sum = 0;
        while size < piece.size {
            let left = piece.size - size;
            let n = if left < most { left } else { most } as usize;
            let offset = piece.offset + size;
            if !matches!(sys::pread_full(self.a.fd, &mut w.window[WINDOW..WINDOW + n], job.start + offset), Ok(got) if got == n) {
                return Err(UNREADABLE);
            }
            if job.stopped.load(Ordering::Relaxed) {
                return Err(UNWRITABLE);
            }
            sum = self.a.crc.update(sum, &w.window[WINDOW..WINDOW + n]);
            if !self.write(job, &w.window[WINDOW..WINDOW + n], offset) {
                return Err(UNWRITABLE);
            }
            size += n as u64;
        }
        Ok((sum, size, 0, true))
    }

    /// Closes the job if nothing of it is left to do.
    fn settle(&self, j: usize) {
        let (failed, mut sums) = {
            let mut st = self.lock();
            let job = &mut st.jobs[j];
            if job.closed || job.chaining || job.direct || job.active > 0 {
                return;
            }
            if job.failed.is_none() && !(job.last && job.ready.is_empty()) {
                return;
            }
            job.closed = true;
            (job.failed.take(), std::mem::take(&mut job.sums))
        };
        let job = &self.jobs[j];
        let e = self.a.d.entry(job.entry);
        if let (Some(fd), Some(t)) = (job.fd, self.target) {
            t.close(fd, e, &job.path);
        }
        let mut error = failed;
        if error.is_none() {
            sums.sort_unstable();
            let mut size = 0;
            let mut crc = 0;
            for &(_, len, sum) in &sums {
                crc = self.a.crc.combine(crc, sum, len);
                size += len;
            }
            if size != e.size {
                error = Some(wrong_size(size, e.size));
            } else if crc != e.crc {
                error = Some(String::from("CRC mismatch"));
            }
        }
        if let Some(m) = error {
            self.report.fail(job.entry, m);
        }
        let mut st = self.lock();
        st.open -= 1;
        if st.open == 0 {
            self.work.notify_all();
        }
    }
}

/// Puts small entries, given in the order of their headers, into batches.
fn plan_batches(a: &Archive, small: &[usize]) -> Vec<Batch> {
    let mut batches: Vec<Batch> = Vec::new();
    let mut k = 0;
    while k < small.len() {
        let from = a.d.entry(small[k]).local;
        let mut batch = Batch { first: k, last: k, from, to: from };
        while k < small.len() && k - batch.first < CROWD {
            let e = a.d.entry(small[k]);
            // Its local header may have a somewhat longer extra field than the central one.
            let packed = if e.kind == KIND_DIR { 0 } else { e.packed };
            let to = e.local.saturating_add(30 + 64 + e.name_len() as u64 + packed);
            let to = if to < a.size { to } else { a.size };
            // A larger entry may be in between, whose data is not to be read.
            // Offsets may be anything, up to the last that there is.
            if k > batch.first && (to > batch.from.saturating_add(BATCH) || e.local > batch.to.saturating_add(PAGE as u64)) {
                break;
            }
            if to > batch.to {
                batch.to = to;
            }
            k += 1;
        }
        batch.last = k;
        // What does not fit is read apart.
        if batch.to - batch.from > SPARE as u64 {
            batch.to = batch.from + SPARE as u64;
        }
        batches.push(batch);
    }
    batches
}

/// Where the pieces of a large entry start in its data, for `threads` threads, and at last the size of the data. No more
/// than one piece means that a single thread should do it.
///
/// The first pieces are small, so that the first windows are known soon. From then on each piece is a share of what
/// comes before it: while that is written, the scouts have time for the pieces that follow.
fn cut(e: &Entry, threads: usize) -> Vec<u64> {
    let mut cuts = vec![0];
    // Data that hardly shrank is mostly in stored blocks, which a scout can't find. And each piece is decoded twice,
    // which few threads can't make up for.
    let single = e.method == 8 && (e.size < e.packed + e.packed / 8 || threads < 4);
    if !single && e.packed > 0 {
        let most = (e.size / (2 * threads as u64)).clamp(LEAST_PIECE, MOST_PIECE);
        let least = if e.method == 8 { LEAST_INPUT } else { PAGE as u64 };
        let mut at = FIRST_PIECE;
        while at < e.size {
            // Whole pages, for the pieces of stored entries. The product fits: a size is below 2^50 here.
            let cut = (at as f64 / e.size as f64 * e.packed as f64) as u64 & !(PAGE as u64 - 1);
            let last = cuts[cuts.len() - 1];
            if cut >= last + least && cut + least <= e.packed {
                cuts.push(cut);
            }
            at += (at / GROWTH).clamp(FIRST_PIECE, most);
        }
    }
    cuts.push(e.packed);
    cuts
}

/// Makes the file of a large entry, whose pieces start at `cuts`.
fn plan_job(a: &Archive, target: Option<&Target>, i: usize, cuts: Vec<u64>) -> Result<Job, String> {
    let e = a.d.entry(i);
    let start = data_start(a, e)?;
    let mut path = Vec::new();
    let mut fd = None;
    if let Some(t) = target {
        fd = t.file(i, e, &mut path)?;
    }
    Ok(Job {
        entry: i,
        fd,
        path,
        start,
        cuts,
        chained: AtomicBool::new(false),
        stopped: AtomicBool::new(false),
        writing: AtomicBool::new(false),
    })
}

/// A job at its start: the first piece of a deflate stream needs no scout, and the pieces of a stored entry are known.
fn first_progress(e: &Entry, job: &Job) -> Progress {
    let count = job.cuts.len() - 1;
    let mut ready = VecDeque::new();
    let mut found = Vec::new();
    let stored = e.method == 0;
    if stored {
        let mut k = 0;
        while k < count {
            let offset = job.cuts[k];
            ready.push_back(Piece { bit: 0, stop: 0, offset, size: job.cuts[k + 1] - offset, direct: false, window: None });
            k += 1;
        }
    } else {
        let stop = if count > 1 { job.cuts[1] * 8 } else { u64::MAX };
        ready.push_back(Piece { bit: 0, stop, offset: 0, size: 0, direct: true, window: None });
        found.push(Slot::Gone);
        let mut k = 1;
        while k < count {
            found.push(Slot::Waiting);
            k += 1;
        }
    }
    Progress {
        found,
        next: 1,
        bit: 0,
        offset: 0,
        window: None,
        last: stored,
        chaining: false,
        direct: !stored,
        ready,
        active: 0,
        sums: Vec::with_capacity(2 * count),
        failed: None,
        closed: false,
    }
}
