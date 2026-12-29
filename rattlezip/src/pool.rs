//! Threads that wait for work, and are never joined: they end with the process. To start a thread takes some 50
//! microseconds of the thread that starts it, and to end 64 of them takes milliseconds, since each unmaps its stack and
//! its heap. So there is one pool for all that the program does.

use crate::sys;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

type Work = &'static (dyn Fn(usize) + Sync);

struct State {
    /// What to do, how many parts it has, and the next part.
    work: Option<Work>,
    parts: usize,
    next: usize,
    /// Parts that threads are at.
    running: usize,
}

pub struct Pool {
    /// The threads that were started, or will be soon, and the main thread.
    threads: AtomicUsize,
    state: Mutex<State>,
    /// Told when there is work, and when it is done.
    work: Condvar,
    done: Condvar,
}

impl Pool {
    /// A pool that has only the calling thread.
    pub fn new() -> &'static Pool {
        let state = State { work: None, parts: 0, next: 0, running: 0 };
        Box::leak(Box::new(Pool {
            threads: AtomicUsize::new(1),
            state: Mutex::new(state),
            work: Condvar::new(),
            done: Condvar::new(),
        }))
    }

    /// Sees that there are `threads` threads, this one included. New ones start by and by, while this one goes on.
    pub fn grow(&'static self, threads: usize) {
        let there = self.threads.load(Ordering::Relaxed);
        if threads > there {
            self.threads.store(threads, Ordering::Relaxed);
            // This thread starts only one, and that one the others.
            spawn(move || self.multiply(threads - there));
        }
    }

    /// Makes `count` threads of this one: it starts a thread for half of them, which does the same, and so on.
    fn multiply(&'static self, count: usize) {
        let mut count = count;
        while count > 1 {
            let half = count / 2;
            spawn(move || self.multiply(half));
            count -= half;
        }
        self.serve();
    }

    fn serve(&self) {
        let mut st = self.state.lock().unwrap();
        loop {
            let work = match st.work {
                Some(work) if st.next < st.parts => work,
                _ => {
                    st = self.work.wait(st).unwrap();
                    continue;
                }
            };
            let part = st.next;
            st.next += 1;
            st.running += 1;
            drop(st);
            work(part);
            st = self.state.lock().unwrap();
            st.running -= 1;
            if st.running == 0 && st.next == st.parts {
                self.done.notify_one();
            }
        }
    }

    /// Runs `f(0)` to `f(parts - 1)` on the pool's threads and this one, and comes back when all are done.
    pub fn run(&self, parts: usize, f: &(dyn Fn(usize) + Sync)) {
        if parts <= 1 || self.threads.load(Ordering::Relaxed) == 1 {
            let mut i = 0;
            while i < parts {
                f(i);
                i += 1;
            }
            return;
        }
        // No thread uses it once this function has returned.
        let work: Work = unsafe { std::mem::transmute::<&(dyn Fn(usize) + Sync), Work>(f) };
        let mut st = self.state.lock().unwrap();
        st.work = Some(work);
        st.parts = parts;
        st.next = 0;
        drop(st);
        self.work.notify_all();
        st = self.state.lock().unwrap();
        while st.next < st.parts {
            let part = st.next;
            st.next += 1;
            st.running += 1;
            drop(st);
            work(part);
            st = self.state.lock().unwrap();
            st.running -= 1;
        }
        while st.running > 0 {
            st = self.done.wait(st).unwrap();
        }
        st.work = None;
    }

    /// The same for many small parts, of which each thread takes `share` at a time.
    pub fn each(&self, parts: usize, share: usize, f: &(dyn Fn(usize) + Sync)) {
        let shares = (parts + share - 1) / share;
        let next = AtomicUsize::new(0);
        let threads = self.threads.load(Ordering::Relaxed);
        let threads = if shares < threads { shares } else { threads };
        self.run(threads, &|_: usize| loop {
            let first = next.fetch_add(1, Ordering::Relaxed) * share;
            if first >= parts {
                break;
            }
            let mut i = first;
            while i < first + share && i < parts {
                f(i);
                i += 1;
            }
        });
    }

    /// Fills `buffer` from the file at `offset`. False if the file ends first or cannot be read.
    pub fn read(&self, fd: u32, buffer: &mut [u8], offset: u64) -> bool {
        const CHUNK: usize = 512 << 10;
        let mut chunks: Vec<Mutex<(&mut [u8], bool)>> = Vec::new();
        for chunk in buffer.chunks_mut(CHUNK) {
            chunks.push(Mutex::new((chunk, false)));
        }
        self.run(chunks.len(), &|i: usize| {
            let mut slot = chunks[i].lock().unwrap();
            let want = slot.0.len();
            slot.1 = matches!(sys::pread_full(fd, &mut *slot.0, offset + (i * CHUNK) as u64), Ok(got) if got == want);
        });
        chunks.iter().all(|it| it.lock().unwrap().1)
    }
}

/// The stack of each thread. Without it, each gets as much address space as `ulimit -s` says, which may be too much for
/// many threads. No call here goes deep.
const STACK: usize = 1 << 20;

fn spawn<F: FnOnce() + Send + 'static>(f: F) {
    // The handle is dropped, so nobody waits for the thread. If the kernel refuses one, those that there are do all of
    // the work.
    let _ = std::thread::Builder::new().stack_size(STACK).spawn(f);
}
