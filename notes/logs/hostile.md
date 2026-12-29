# Log: hostile and odd archives

Copy: work/hostile. Tool under test: work/hostile/rz. Test: work/hostile/hostile_test.py.

## Suspicions from reading the sources (before any test)
1. format.rs, ZIP64 locator: `z64_off + 56 <= size` overflows for an offset near 2^64 (SIGILL).
2. engine.rs, plan_batches: `batch.from + BATCH`, `batch.to + PAGE` overflow when local offsets are near 2^64.
3. files.rs, make_link: the depth of a link is counted from its name. If a parent in that name is a link made just
   before, the real depth is less, so "a/b/c" -> "../.." and then "a/b/c/l" -> "../../../x" leaves the output folder.
4. format.rs: mode 0 stands for "no mode", so a Unix file with mode 0000 gets 0666.
5. engine.rs, decode_piece: `from = 0` for every piece but the first, also when less than 32 KiB came out before it, so a
   distance that reaches before the start is not refused, and copies what the buffer held before.
6. file against folder of the same name: which one is made depends on the order of the threads.
7. an entry whose name has no usable part (".." as a file) is left out without an error.
8. threads: Scope::spawn aborts if the kernel refuses a thread.
9. bench.rs: no check of the size that the archive claims (`WINDOW + size + SLACK`).

## First full run of hostile_test.py on the unchanged sources: 229 passed, 29 failed, 16 s
Confirmed: 1 (SIGILL, format.rs:361), 2 (SIGILL, engine.rs:1302), 3 (a link three levels above the output folder was
made without -L), 4, 6, 7, 8 (SIGTRAP with RLIMIT_NPROC or little address space), 9 (SIGTRAP).
New: 10. a folder entry whose name is a dangling link is not made and not reported. 11. two folder entries with one name:
the mode is that of either (race). 12. UT times after 2038 are read as before 1970. 13. NTFS time loses against a UT time
that comes later in the extra field. 14. the read-only bit of DOS entries is not used. 15. eprintln! panics (SIGILL) if
stderr can't be written (2>/dev/full). 16. a comment that holds a second end record hides the real one (7-Zip copes).
Not confirmed by the first test for 5: the bad block was in the first piece. The test has to put it in a later one.

What others do (hostile_test.py --compare):
- file and folder of the same name: 7-Zip, unzip and Python keep the first and give an error for the other, except that
  7-Zip replaces an empty folder by a file (exit 0).
- unzip (Debian) and Python refuse entries that overlap ("possible zip bomb"); 7-Zip extracts them.
- 7-Zip gives an error for bytes after the end of the deflate stream; unzip and Python don't.
- 7-Zip goes through the local headers if there is no end record (exit 2); unzip and Python refuse.
- 7-Zip refuses entries whose local header differs (method, flags, sizes, CRC); unzip warns; Python refuses other names.

## Fixes in the copy (each is described in the report)
format.rs: overflow in the locator's offset; end records that lead nowhere are passed over; directory looked for at its
stated offset if it is not before the end record; a cut directory keeps the entries before the cut; NTFS time first, 0 is no
time; UT time unsigned if the header's date is past 2037; mode 0; DOS read-only bit; names without a usable part fail
(KIND_LOST); control bytes in shown names become '?'.
engine.rs: overflow in plan_batches; window before a piece may be short (invalid streams were ACCEPTED: exit 0, output made
from the buffer's old bytes; confirmed with large/*_before_late on the old build); threads may be refused.
files.rs: links below links refused; file/folder clashes; dangling link in the place of a folder reported; mkdir errors
shown instead of ENOENT; make_all without recursion.
main.rt, sys.rs: messages that can't be written don't end the program (`say`); `l` gives 1 if stdout can't be written.
bench.rs: sizes that can't be are refused.
parallel.rs: 1 MiB stacks, threads may be refused.
Suite: old build 27+ failures, new build none so far.
