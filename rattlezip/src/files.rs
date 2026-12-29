//! Making the output's files, folders and links, and giving them their times and modes.
//!
//! A new file is made so that it fails if its name is taken, so nothing is ever written through a link or into a file
//! that was there. What was there is removed first, except by an entry whose name a later entry has too: of those the
//! last one counts, whatever order the threads come in. Links are made after all files, so no file goes through one.
//!
//! An archive may also use one name for a file and for a folder. Then the folder stays if something is in it or its
//! entry is the last one, and the file fails. Such clashes are looked for only once a name was found taken.

use crate::format::{Directory, Entry, KIND_DIR, KIND_FILE, KIND_LINK};
use crate::pool::Pool;
use crate::sys;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

/// What happened to a folder entry.
const NOT_MADE: u8 = 0;
/// It was made with its own mode.
const MADE: u8 = 1;
/// The folder was there already.
const FOUND: u8 = 2;

pub struct Report {
    errors: Mutex<Vec<(usize, String)>>,
}

impl Report {
    pub fn new() -> Report {
        Report { errors: Mutex::new(Vec::new()) }
    }
    /// Notes that entry `i` failed.
    pub fn fail(&self, i: usize, message: String) {
        self.errors.lock().unwrap().push((i, message));
    }
    /// The failures, in the order of the entries.
    pub fn take(&self) -> Vec<(usize, String)> {
        let mut errors = std::mem::take(&mut *self.errors.lock().unwrap());
        errors.sort_by_key(|it| it.0);
        // One entry fails once.
        errors.dedup_by_key(|it| it.0);
        errors
    }
}

pub struct Target<'a> {
    /// The output folder.
    root: u32,
    d: &'a Directory,
    /// The permission bits that new files and folders may have.
    allowed: u32,
    /// Whether links may point outside the output folder.
    any_links: bool,
    made: Vec<AtomicU8>,
    links: Mutex<Vec<(usize, Vec<u8>)>>,
    clashes: OnceLock<Clashes>,
}

/// Entries that can't have their names, in order.
struct Clashes {
    /// Another entry with the same name comes later, and counts.
    superseded: Vec<usize>,
    /// Files and links whose name is that of a folder, which stays: something is in it, or its entry comes later.
    blocked: Vec<usize>,
    /// The paths of the blocked ones, sorted.
    names: Vec<Vec<u8>>,
}

const TAKEN: &str = "a folder has its name";

/// Makes the folder at `path`, which ends with a zero, and those above it. Gives what the kernel said of the first one
/// that could not be made, or of the last.
fn make_all(folder: u32, path: &[u8]) -> isize {
    let mut path = path.to_vec();
    // Up to a folder that is there or can be made, and then down again. `ends` are the places after the names.
    let mut ends: Vec<usize> = Vec::new();
    let mut end = path.len() - 1;
    let mut got;
    loop {
        let after = std::mem::replace(&mut path[end], 0);
        got = sys::mkdir(folder, &path[..end + 1], 0o777);
        path[end] = after;
        if got != -sys::ENOENT {
            break;
        }
        ends.push(end);
        // Slashes at the end belong to the last part.
        while end > 0 && path[end - 1] == b'/' {
            end -= 1;
        }
        while end > 0 && path[end - 1] != b'/' {
            end -= 1;
        }
        while end > 0 && path[end - 1] == b'/' {
            end -= 1;
        }
        if end == 0 {
            return got;
        }
    }
    while let Some(end) = ends.pop() {
        if got < 0 && got != -sys::EEXIST {
            break;
        }
        path[end] = 0;
        got = sys::mkdir(folder, &path[..end + 1], 0o777);
        if !ends.is_empty() {
            path[end] = b'/';
        }
    }
    got
}

/// Whether a link in a folder `depth` levels below the output folder stays inside it. Only its first parts may be "..",
/// so that this also holds if a later part is a link itself.
fn stays_inside(target: &[u8], depth: usize) -> bool {
    if target.is_empty() || target[0] == b'/' {
        return false;
    }
    let mut ups = 0;
    let mut down = false;
    for part in target.split(|&c| c == b'/') {
        if part == b".." {
            if down {
                return false;
            }
            ups += 1;
        } else if !part.is_empty() && part != b"." {
            down = true;
        }
    }
    ups <= depth
}

/// A step of a hash of a path, so that those of all folders above it come on the way.
fn hash_step(h: u64, c: u8) -> u64 {
    (h ^ c as u64).wrapping_mul(0x0000_0100_0000_01b3)
}

const HASH_START: u64 = 0xcbf2_9ce4_8422_2325;

fn find_clashes(d: &Directory) -> Clashes {
    let path_of = |i: usize| {
        let mut path = Vec::new();
        d.path(d.entry(i), &mut path);
        path
    };
    let is_folder = |i: usize| d.entry(i).kind == KIND_DIR;
    // Every entry that has a path, by a hash of it.
    let mut all: Vec<(u64, usize)> = Vec::with_capacity(d.len());
    let mut path = Vec::new();
    for i in 0..d.len() {
        path.clear();
        d.path(d.entry(i), &mut path);
        if !path.is_empty() {
            all.push((path.iter().fold(HASH_START, |h, &c| hash_step(h, c)), i));
        }
    }
    all.sort_unstable();

    // Files and links with something below them, so that a folder is needed.
    let mut above: Vec<usize> = Vec::new();
    let mut before: Vec<u8> = Vec::new();
    for i in 0..d.len() {
        path.clear();
        d.path(d.entry(i), &mut path);
        // The folders that this path shares with the last one were looked for then.
        let shared = path.iter().zip(before.iter()).take_while(|(a, b)| a == b).count();
        let mut h = HASH_START;
        for (k, &c) in path.iter().enumerate() {
            if c == b'/' && k >= shared {
                let mut at = all.partition_point(|it| it.0 < h);
                while at < all.len() && all[at].0 == h {
                    if !is_folder(all[at].1) && path_of(all[at].1)[..] == path[..k] {
                        above.push(all[at].1);
                    }
                    at += 1;
                }
            }
            h = hash_step(h, c);
        }
        std::mem::swap(&mut path, &mut before);
    }
    above.sort_unstable();
    above.dedup();

    let mut superseded: Vec<usize> = Vec::new();
    let mut blocked = above.clone();
    let mut k = 0;
    while k < all.len() {
        let mut end = k + 1;
        while end < all.len() && all[end].0 == all[k].0 {
            end += 1;
        }
        if end - k > 1 {
            let mut same: Vec<(Vec<u8>, usize)> = all[k..end].iter().map(|it| (path_of(it.1), it.1)).collect();
            same.sort_unstable();
            // Those with one path, the last entry first.
            while let Some((path, last)) = same.pop() {
                let mut group = vec![last];
                while same.len() > 0 && same[same.len() - 1].0 == path {
                    group.push(same.pop().unwrap().1);
                }
                let folder_stays = is_folder(last) || group.iter().any(|i| above.binary_search(i).is_ok());
                let mut found = false;
                for i in group {
                    if is_folder(i) == folder_stays && !found {
                        // This one counts.
                        found = true;
                    } else if folder_stays && !is_folder(i) {
                        blocked.push(i);
                    } else {
                        superseded.push(i);
                    }
                }
            }
        }
        k = end;
    }
    superseded.sort_unstable();
    blocked.sort_unstable();
    blocked.dedup();
    let mut names: Vec<Vec<u8>> = blocked.iter().map(|&i| path_of(i)).collect();
    names.sort_unstable();
    Clashes { superseded, blocked, names }
}

impl<'a> Target<'a> {
    /// Opens the output folder, and makes it first if needed.
    pub fn open(path: &[u8], d: &'a Directory, any_links: bool) -> Result<Target<'a>, String> {
        let mut root = path.to_vec();
        root.push(0);
        let mut fd = sys::open_folder(&root);
        if fd < 0 {
            make_all(sys::AT_FDCWD, &root);
            fd = sys::open_folder(&root);
        }
        if fd < 0 {
            return Err(format!("cannot open the output folder (errno {})", -fd));
        }
        let mut made = Vec::with_capacity(d.len());
        let mut i = 0;
        while i < d.len() {
            made.push(AtomicU8::new(NOT_MADE));
            i += 1;
        }
        Ok(Target {
            root: fd as u32,
            d,
            allowed: 0o777 & !sys::umask(),
            any_links,
            made,
            links: Mutex::new(Vec::new()),
            clashes: OnceLock::new(),
        })
    }

    /// The entry's path for the kernel, in `path`.
    fn path(&self, e: &Entry, path: &mut Vec<u8>) {
        path.clear();
        self.d.path(e, path);
        path.push(0);
    }

    fn clashes(&self) -> &Clashes {
        self.clashes.get_or_init(|| find_clashes(self.d))
    }

    /// Makes the folders above `path`. Gives what the kernel said.
    fn make_above(&self, path: &[u8]) -> isize {
        let mut k = path.len() - 1;
        while k > 0 && path[k - 1] != b'/' {
            k -= 1;
        }
        if k <= 1 {
            return 0;
        }
        let mut above = path[..k - 1].to_vec();
        above.push(0);
        make_all(self.root, &above)
    }

    /// Makes folders of the blocked files above `path`. False if there are none.
    fn clear_above(&self, path: &[u8]) -> bool {
        let clashes = self.clashes();
        let mut any = false;
        for (k, &c) in path.iter().enumerate() {
            if c == b'/' && clashes.names.binary_search_by(|it| it[..].cmp(&path[..k])).is_ok() {
                let mut above = path[..k].to_vec();
                above.push(0);
                // If it is a folder by now, both calls do nothing.
                sys::unlink(self.root, &above);
                sys::mkdir(self.root, &above, 0o777);
                any = true;
            }
        }
        any
    }

    /// Removes what has the path of entry `i`, but no folder that is needed or not empty.
    fn clear(&self, i: usize, path: &[u8]) -> Result<(), String> {
        let mut got = sys::unlink(self.root, path);
        if got == -sys::EISDIR {
            if self.clashes().blocked.binary_search(&i).is_ok() {
                return Err(String::from(TAKEN));
            }
            got = sys::rmdir(self.root, path);
            if got == -sys::ENOTEMPTY {
                return Err(String::from(TAKEN));
            }
        }
        if got < 0 && got != -sys::ENOENT {
            return Err(format!("cannot replace what has its name (errno {})", -got));
        }
        Ok(())
    }

    /// Makes room for entry `i`, after the kernel said `got` when it was to be made for the `turn`th time. False if that
    /// is hopeless.
    fn make_room(&self, i: usize, path: &[u8], got: isize, turn: usize) -> Result<bool, String> {
        if got == -sys::ENOENT && turn < 5 {
            let got = self.make_above(path);
            if got < 0 && got != -sys::EEXIST && got != -sys::ENOTDIR && got != -sys::ENOENT {
                return Err(format!("cannot create the folder above it (errno {})", -got));
            }
            Ok(true)
        } else if got == -sys::ENOTDIR && turn < 20 {
            Ok(self.clear_above(path))
        } else if got == -sys::EEXIST && turn < 100 {
            self.clear(i, path)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Makes the file of entry `i`. Gives its descriptor, or None if a later entry has its name.
    pub fn file(&self, i: usize, e: &Entry, path: &mut Vec<u8>) -> Result<Option<u32>, String> {
        self.path(e, path);
        // The kernel takes the process's mask off.
        let mode = if e.mode != 0 { e.mode & 0o777 } else { 0o666 };
        let mut turn = 0;
        loop {
            let fd = sys::create_new(self.root, path, mode);
            if fd >= 0 {
                return Ok(Some(fd as u32));
            }
            if fd == -sys::EEXIST && self.clashes().superseded.binary_search(&i).is_ok() {
                return Ok(None);
            }
            turn += 1;
            if !self.make_room(i, path, fd, turn)? {
                return Err(format!("cannot create the file (errno {})", -fd));
            }
        }
    }

    /// Sets the file's time, and closes it. `path` is what `file` left.
    pub fn close(&self, fd: u32, e: &Entry, path: &[u8]) {
        if sys::set_fd_mtime(fd, e.mtime, e.nanos) == -sys::EINVAL {
            sys::set_mtime(self.root, path, e.mtime, e.nanos, false);
        }
        sys::close(fd);
    }

    /// Makes the folder of entry `i`.
    pub fn folder(&self, i: usize, e: &Entry, path: &mut Vec<u8>) -> Result<(), String> {
        self.path(e, path);
        let mode = if e.mode != 0 { e.mode & 0o777 | 0o700 } else { 0o777 };
        let mut turn = 0;
        loop {
            let got = sys::mkdir(self.root, path, mode);
            if got == 0 || got == -sys::EEXIST {
                self.made[i].store(if got == 0 { MADE } else { FOUND }, Ordering::Relaxed);
                return Ok(());
            }
            turn += 1;
            if !self.make_room(i, path, got, turn)? {
                return Err(format!("cannot create the folder (errno {})", -got));
            }
        }
    }

    /// Keeps a link for later.
    pub fn link(&self, i: usize, target: Vec<u8>) {
        self.links.lock().unwrap().push((i, target));
    }

    /// Makes the links, and then gives the folders their times, which each new file in them has changed.
    pub fn finish(&self, r: &Report, pool: &Pool) {
        let mut links = std::mem::take(&mut *self.links.lock().unwrap());
        links.sort_unstable();
        let mut path = Vec::new();
        for (i, target) in links {
            if let Err(m) = self.make_link(i, target, &mut path) {
                r.fail(i, m);
            }
        }
        let mut folders: Vec<usize> = Vec::new();
        let mut i = 0;
        while i < self.d.len() {
            if self.d.entry(i).kind == KIND_DIR && self.made[i].load(Ordering::Relaxed) != NOT_MADE {
                folders.push(i);
            }
            i += 1;
        }
        pool.each(folders.len(), 64, &|k: usize| {
            let mut path = Vec::with_capacity(256);
            if let Err(m) = self.finish_folder(folders[k], &mut path) {
                r.fail(folders[k], m);
            }
        });
        // A blocked file may have been made before its folder was, which then took its place.
        if let Some(clashes) = self.clashes.get() {
            for &i in &clashes.blocked {
                let e = self.d.entry(i);
                self.path(e, &mut path);
                if e.kind == KIND_FILE && sys::is_folder(self.root, &path) {
                    r.fail(i, String::from(TAKEN));
                }
            }
        }
    }

    fn finish_folder(&self, i: usize, path: &mut Vec<u8>) -> Result<(), String> {
        let e = self.d.entry(i);
        path.clear();
        self.d.path(e, path);
        // The slash makes the calls fail if something else has the name.
        path.push(b'/');
        path.push(0);
        let superseded = |clashes: &Clashes| clashes.superseded.binary_search(&i).is_ok();
        let mut turn = 0;
        loop {
            if matches!(self.clashes.get(), Some(clashes) if superseded(clashes)) {
                return Ok(());
            }
            if self.made[i].load(Ordering::Relaxed) == FOUND && e.mode != 0 {
                sys::chmod(self.root, path, (e.mode | 0o700) & self.allowed);
            }
            let got = sys::set_mtime(self.root, path, e.mtime, e.nanos, true);
            // A file of the archive may have the name, or a file or link that leads nowhere that was there before.
            if got != -sys::ENOTDIR && got != -sys::ENOENT && got != -sys::ELOOP {
                return Ok(());
            }
            if turn > 0 || (!superseded(self.clashes()) && !self.clear_above(path)) {
                return Err(String::from("cannot create the folder: a file or link has its name"));
            }
            turn += 1;
        }
    }

    fn make_link(&self, i: usize, target: Vec<u8>, path: &mut Vec<u8>) -> Result<(), String> {
        let e = self.d.entry(i);
        self.path(e, path);
        if target.is_empty() || target.iter().any(|&c| c == 0) {
            return Err(String::from("not a valid link"));
        }
        if !self.any_links {
            // Its depth says where the target leads only if the folders above it are real ones.
            let depth = path.iter().filter(|&&c| c == b'/').count();
            if !stays_inside(&target, depth) {
                return Err(String::from("the link points outside the output folder (-L makes it anyway)"));
            }
            let mut k = 0;
            while k < path.len() {
                if path[k] == b'/' {
                    path[k] = 0;
                    let link_above = sys::is_link(self.root, &path[..k + 1]);
                    path[k] = b'/';
                    if link_above {
                        return Err(String::from("a folder above the link is a link itself (-L makes it anyway)"));
                    }
                }
                k += 1;
            }
        }
        let mut target = target;
        target.push(0);
        let mut turn = 0;
        loop {
            let got = sys::symlink(&target, self.root, path);
            if got == 0 {
                break;
            }
            if got == -sys::EEXIST && self.clashes().superseded.binary_search(&i).is_ok() {
                return Ok(());
            }
            turn += 1;
            if !self.make_room(i, path, got, turn)? {
                return Err(format!("cannot create the link (errno {})", -got));
            }
        }
        sys::set_mtime(self.root, path, e.mtime, e.nanos, false);
        Ok(())
    }
}
