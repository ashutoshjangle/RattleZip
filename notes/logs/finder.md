# Log: scouts (finder, marker mode)

All times on core 14 (CPUs 28 and 29). "paired" = two copies at once on both threads of the core, as with -j 64.
Tools: bench/make.sh, tmp/ab.py (variants of rzflate in var/), bench/scouts.rt (twin of look/follow with times by part).

## Baseline (silesia_zip9, 2 MB pieces, 82 pieces, averages for a piece of 2.2 MB)
- alone: find 381 us (144253 bits, 2.64 ns per bit), markers 1191 us (1.70 MB, 1430 MB/s), bytes 401 us (0.52 MB). Sum 1.98 ms.
- paired: find 571, markers 1790, bytes 597: 2.96 ms. In a real run with -j 64 a scout takes 4.7 ms.
- Markers last long: webster, nci, dickens, osdb, mr, sao, xml, reymont never get a clean window within 2 MB
  (share of markers in the last 32K after 2 MB: nci 79%, webster 38%, dickens 21%, sao 17%, mozilla 2%).
  enwik9: 18% after 1 MB, 1.4% after 8 MB; 64% of the pieces are clean after 8 MB.

## Finder (find.rt), silesia_zip9 with 2 MB pieces; time to find one block, after 144253 bits, 15467 of which pass the
## 13-bit test, 62 the code length code test (reference counts: bench/stats.rt)
- old, bit by bit: 370-380 us (2.6 ns per bit), without the feed.
- f1: bit-parallel 13-bit test on 48 positions of a 64-bit word at a time, code length code test with five lookups of
  12 bits (4 KB table): 79 us.
- f2: + own header check without the full tables (small 7-bit table made by doubling, sums of the code space): 70 us.
- f3: + fewer instructions per candidate (loads relative to the word, 15-HCLEN trick for the shift): 63 us, of which
  about 48 is the scan and 15 the 62 header checks (0.25 us each).
- Pitfall: moving the lengths to the top with one shift leaves up to 7 bits of the header below them; two shifts needed.

## Marker mode: memory
- Windows in huge pages (wide window, feed, byte window): no change (within 0.5%), alone and paired. TLB is no limit.
- Window of 64 K values instead of 128 K: 3% slower (more slides); 80 K and 96 K: 1% slower or the same.

## Marker mode: what the time goes to (bench/wideb.rt: whole files, no feed; silesia_zip9 total; f3 = the loop as it was)
Steps by file: bench/steps.rt. Most steps are single literals (mozilla 483 of 530 per KB) or matches of up to 16 values.
- f3 (as it was): markers 1395 MB/s, bytes 1430 MB/s: the marker mode is no slower than the byte mode.
- w1: copy 16 values, and 16 more only if run > 16: 1420.
- e1: branch around the copy for literals: 1168 (mispredicted).
- w5: one copy of 16 values, from the entry itself (literals as 16-bit values there) or from the window, by a select: 1500.
- e2: no output at all (what a loop that only counts would do): 2250. So the output costs 40%.
- e3: matches all from nearby: as w5. e4: all stores to one place: as w5. So caches and stores are no limit.
- e5: w5 without the copies of long matches: 1580.
- So the loop is limited by its number of instructions (28 to 30 a step now). Each one less gives nearly 2%.
- The compiler has no way to write pext, pdep, bzhi or bextr (MIR has BitExtract, no source form).
- Headers and tables: 3 to 4 us a block, 3 to 14% of the time (osdb 25%) in zip -9 files, 8 to 13% in 7-Zip's.
