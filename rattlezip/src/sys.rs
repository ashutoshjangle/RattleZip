//! Thin wrappers over the Linux system calls that the extractor makes.
//! Paths are byte strings that end with their only zero byte.

use std::io::Write;
use std::os::linux;

pub const AT_FDCWD: u32 = 0xffff_ff9c;
pub const AT_SYMLINK_NOFOLLOW: u32 = 0x100;
pub const AT_REMOVEDIR: u32 = 0x200;

pub const O_RDONLY: u32 = 0;
pub const O_WRONLY: u32 = 1;
pub const O_CREAT: u32 = 0o100;
pub const O_EXCL: u32 = 0o200;
pub const O_NOCTTY: u32 = 0o400;
pub const O_DIRECTORY: u32 = 0o200000;
pub const O_PATH: u32 = 0o10000000;
pub const O_NOFOLLOW: u32 = 0o400000;
pub const O_CLOEXEC: u32 = 0o2000000;

pub const ENOENT: isize = 2;
pub const EEXIST: isize = 17;
pub const EINTR: isize = 4;
pub const ENOTDIR: isize = 20;
pub const EISDIR: isize = 21;
pub const EINVAL: isize = 22;
pub const ENOTEMPTY: isize = 39;
pub const ELOOP: isize = 40;

/// Shows a line of text on the standard error. `eprintln!` would end the program if that can't be written.
pub fn say(line: String) {
    let mut line = line;
    line.push('\n');
    let _ = std::io::stderr().write_all(line.as_bytes());
}

/// Opens for reading. Gives the descriptor, or minus an error's number.
pub fn open_read(path: &[u8]) -> isize {
    linux::openat(AT_FDCWD, path, O_RDONLY | O_NOCTTY | O_CLOEXEC, 0)
}

/// Makes a regular file for writing. It fails if the name is taken, also by a link. A path that does not start with a
/// slash is below `folder`.
pub fn create_new(folder: u32, path: &[u8], mode: u32) -> isize {
    linux::openat(folder, path, O_WRONLY | O_CREAT | O_EXCL | O_NOCTTY | O_CLOEXEC | O_NOFOLLOW, mode)
}

/// Opens a folder, to make things below it.
pub fn open_folder(path: &[u8]) -> isize {
    let fd = linux::openat(AT_FDCWD, path, O_RDONLY | O_DIRECTORY | O_NOCTTY | O_CLOEXEC, 0);
    if fd >= 0 {
        return fd;
    }
    // A folder that can be entered but not listed.
    linux::openat(AT_FDCWD, path, O_PATH | O_DIRECTORY | O_NOCTTY | O_CLOEXEC, 0)
}

pub fn close(fd: u32) {
    unsafe { linux::close(fd) };
}

/// Gives this thread a table of descriptors of its own, which starts as a copy of the process's. Threads that share one
/// wait for each other whenever they open or close a file. Older kernels refuse this (before Linux 5.11), which does no
/// harm.
pub fn own_descriptors() {
    const UNSHARE: u32 = 2;
    const CLOEXEC: u32 = 4;
    linux::close_range_cloexec(3, u32::MAX, UNSHARE | CLOEXEC);
}

/// The size of an open file, from fstat.
pub fn file_size(fd: u32) -> Option<u64> {
    let mut stat = [0u8; 144];
    if linux::fstat(fd, &mut stat) < 0 {
        return None;
    }
    let mut size: u64 = 0;
    let mut i = 0;
    while i < 8 {
        size |= (stat[48 + i] as u64) << (8 * i);
        i += 1;
    }
    Some(size)
}

/// Fills all of `buffer` from `offset`, unless the file ends first. Gives the count read.
pub fn pread_full(fd: u32, buffer: &mut [u8], offset: u64) -> Result<usize, isize> {
    let mut done = 0;
    while done < buffer.len() {
        let got = linux::pread64(fd, &mut buffer[done..], offset as usize + done);
        if got < 0 {
            if got == -EINTR {
                continue;
            }
            return Err(-got);
        }
        if got == 0 {
            break;
        }
        done += got as usize;
    }
    Ok(done)
}

/// Writes all of `bytes` at `offset`.
pub fn pwrite_full(fd: u32, bytes: &[u8], offset: u64) -> Result<(), isize> {
    let mut done = 0;
    while done < bytes.len() {
        let put = linux::pwrite64(fd, &bytes[done..], offset as usize + done);
        if put < 0 {
            if put == -EINTR {
                continue;
            }
            return Err(-put);
        }
        if put == 0 {
            return Err(5);
        }
        done += put as usize;
    }
    Ok(())
}

pub fn mkdir(folder: u32, path: &[u8], mode: u32) -> isize {
    linux::mkdirat(folder, path, mode)
}

pub fn chmod(folder: u32, path: &[u8], mode: u32) -> isize {
    linux::fchmodat(folder, path, mode)
}

pub fn unlink(folder: u32, path: &[u8]) -> isize {
    linux::unlinkat(folder, path, 0)
}

/// Removes an empty folder.
pub fn rmdir(folder: u32, path: &[u8]) -> isize {
    linux::unlinkat(folder, path, AT_REMOVEDIR)
}

/// Whether a link has the path. The folders above it may be links.
pub fn is_link(folder: u32, path: &[u8]) -> bool {
    let mut target = [0u8; 1];
    linux::readlinkat(folder, path, &mut target, 1) >= 0
}

/// Whether a folder has the path, or a link to one.
pub fn is_folder(folder: u32, path: &[u8]) -> bool {
    let fd = linux::openat(folder, path, O_PATH | O_DIRECTORY | O_CLOEXEC, 0);
    if fd >= 0 {
        close(fd as u32);
    }
    fd >= 0
}

pub fn symlink(target: &[u8], folder: u32, path: &[u8]) -> isize {
    linux::symlinkat(target, folder, path)
}

/// The process's mask of permission bits.
pub fn umask() -> u32 {
    let mask = linux::umask(0o22);
    linux::umask(mask as u32);
    mask as u32
}

fn times(seconds: i64, nanos: u32) -> [u8; 32] {
    // Two timespecs: access time (left alone with UTIME_OMIT), then modification time.
    let mut t = [0u8; 32];
    let omit: u64 = (1u64 << 30) - 2;
    let secs = seconds as u64;
    let mut i = 0;
    while i < 8 {
        t[8 + i] = (omit >> (8 * i)) as u8;
        t[16 + i] = (secs >> (8 * i)) as u8;
        t[24 + i] = ((nanos as u64) >> (8 * i)) as u8;
        i += 1;
    }
    t
}

/// Sets the modification time (seconds since 1970, UTC) and leaves the access time alone.
/// `follow` false acts on a link itself.
pub fn set_mtime(folder: u32, path: &[u8], seconds: i64, nanos: u32, follow: bool) -> isize {
    let t = times(seconds, nanos);
    let flags = if follow { 0 } else { AT_SYMLINK_NOFOLLOW };
    linux::utimensat(folder, path, Some(&t[..]), flags)
}

/// The same on an open file. It needs Linux 5.8 (AT_EMPTY_PATH), and fails with EINVAL before that.
pub fn set_fd_mtime(fd: u32, seconds: i64, nanos: u32) -> isize {
    let t = times(seconds, nanos);
    let empty = [0u8; 1];
    linux::utimensat(fd, &empty, Some(&t[..]), 0x1000)
}

/// How many huge pages of 2 MiB the kernel has at hand, in memory that any program may have. It lists the free blocks of
/// each zone by their size, from one page to 4 MiB.
pub fn free_huge_pages() -> usize {
    let fd = open_read(b"/proc/buddyinfo\0");
    if fd < 0 {
        return 0;
    }
    let mut text = [0u8; 4096];
    let got = match pread_full(fd as u32, &mut text, 0) {
        Ok(n) => n,
        Err(_) => 0,
    };
    close(fd as u32);
    let mut pages = 0;
    for line in text[..got].split(|&c| c == b'\n') {
        // Such as "Node 0, zone   Normal  88091   8605 ...".
        let mut words = line.split(|&c| c == b' ').filter(|word| !word.is_empty()).skip(3);
        match words.next() {
            Some(zone) if zone == b"Normal" || zone == b"Movable" => {}
            _ => continue,
        }
        for (order, word) in words.enumerate() {
            let mut count: usize = 0;
            for &c in word {
                if c >= b'0' && c <= b'9' && count < 1 << 40 {
                    count = count * 10 + (c - b'0') as usize;
                }
            }
            if order >= 9 {
                pages += count << (order - 9);
            }
        }
    }
    pages
}

/// The number of processors this thread may run on.
pub fn processors() -> usize {
    let mut mask = [0u8; 128];
    let got = linux::sched_getaffinity(0, 128, &mut mask);
    if got <= 0 {
        return 1;
    }
    let mut count = 0;
    let mut i = 0;
    while i < got as usize && i < 128 {
        count += mask[i].count_ones() as usize;
        i += 1;
    }
    if count == 0 { 1 } else { count }
}
