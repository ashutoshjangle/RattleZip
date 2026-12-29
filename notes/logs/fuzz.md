# Log of the fuzzing work

All times are from this machine. "base" is the version of the sources that this copy started from.

## Bugs found

1. **engine.rs, decode_piece: a match may reach before the start of the output** (accepts invalid data). Found by reading,
   confirmed with poc/far_start.py. If the pieces before one gave less than 32 KiB, its window starts with bytes that are
   not the stream's, but `from` was 0, which means that all of the window is. With 4 threads or more, `t` and `x` took a
   stream that zlib, 7-Zip and our own `-j 1` refuse, and what it copies is whatever the buffer held before. Fixed: `from`
   is `WINDOW - offset` there.
2. **format.rs, read_directory: abort on a ZIP64 locator that points to the end of the address space** (`z64_off + 56`
   overflows). Found by reading, confirmed with poc/overflow.py. Fixed.
3. **engine.rs, plan_batches: abort on two entries whose offsets are near 2^64** (`batch.from + BATCH`, `batch.to + PAGE`).
   Found by reading, confirmed with poc/overflow.py. Fixed.
