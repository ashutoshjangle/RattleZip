# Log of the hot-loop work (track "loops")

All numbers: core 25, in-memory decode, total over silesia_zip9 unless a file is named. Base = 1440 MB/s.

## What limits the loop (clock is 4.27 GHz under load)
- Chain: shrx, and, load of the total = 6 cycles for a step. The base loop took 11.7 to 13 cycles for each step on all
  files, also where nothing is mispredicted (sao, x-ray, dickens). So most of the time was not the chain and not branches.
- Test builds with wrong output (only the time counts): no stores at all 2173; only the 2-byte store 2100;
  2-byte store and 16-byte copy 1619; one 16-byte copy alone 1685; one 8-byte copy alone 1749;
  2-byte store and two 16-byte stores of a constant 1774; the copy reading always from 128 back 1716.
  So each store, and each load that misses L1, slows the chain. (A synthetic loop in C shows the same.)
- Decoding into a 256 KiB window that slides, as the engine does, gives the same speed as into one large buffer.
- MOST = 11: -2.9% in total (sao, x-ray +0.5%). MOST = 10: -11%. MOST = 9: -30%.
- Addressing on Zen 3: a load from [base + index] has 4 cycles; any displacement (also the zero one that rbp and r13
  need as a base) or a scaled index makes it 5. So totals must be read as [reg + reg], and not with r13 or rbp as base.
- Two 16-byte moves only become one 32-byte move if their basic block has at least four 16-byte stores.
- Table building and headers: 10 to 16 thousand cycles for a block, 9.4% of the whole time on silesia_zip9 with the p2 loop
  (osdb 25%, mozilla 15%, mr 10%). Measured by reading each header twice.
- A larger table (13, 14 bits) or entries of literal+match or three literals save few steps: 2 to 5% at 13 bits, and the
  build cost doubles. Not worth it.
- Synthetic loop (tmp/ana/syn*.c): the step without its copy 6.6 cycles; with one copy of 8 bytes 8.0, 16 bytes 8.4,
  32 bytes as one move 9.2, as two moves 9.9 or more; one test for two steps does not help by itself; loading the entry
  once and shifting the fields out is slower than loading each field (9.0); a bit position instead of the count is
  slower (9.7).

## Steps in the real loop (total over silesia_zip9, base 1440)
- p1: whole steps have at most 16 bytes, one 16-byte copy for each step, and literals are copied from the entry itself
  (source chosen by a conditional move, so no store of 2 bytes): 1682.
- p2: p1 with raw pointers for the input and the output (fewer registers): 1724.
- What a store costs on Zen 3 (synthetic, 8 bytes, one for each step): nothing if its place is a multiple of 4; 0.4 cycles
  at any other place; 1.2 if it crosses a 32-byte boundary, 1.5 if it crosses a line. So 8 bytes cost less than 16, and 32
  cost most (they nearly always cross). This is why the width of the copy matters.
- p3a: both lookups of an iteration first, then one test for both, then both copies: 1737 (p2: 1726).
- p3: the same with whole steps and copies of 32 bytes: 1679. Better on reymont, webster, osdb, nci, xml, samba
  (+2 to +7%), worse on the rest (-6 to -9%). So the width should depend on the block.
- p3b: 8 bytes: x-ray +4%, sao +0%, all others much worse (-2 to -39%).
- p4: p3a with a constant mask for 12 bits: -1.3%, since totals got r13 as a base (5 cycles instead of 4).
- p5: p4 with all four tables in one block of memory at constant distances, so one register serves them all: 1759.
- q16, q32, q64: p5 with whole steps of up to 16, 32 or 64 bytes: 1759, 1700, 1497 in total. By file the best is:
  nci 64 (5421, libdeflate 4848), reymont webster osdb xml samba 32, the rest 16.
- 13-bit tables (whole steps limited so that two steps and the next lookup fit in 64 bits): 5 to 7% slower with any width,
  since tables cost twice as much to build and no longer fit in L1. 11-bit tables with the new loop: -0.8% in total, but
  sao, x-ray, osdb +2.5 to +3% and reymont +1.7%.
- p4b: writing the table address as index + base does not change the registers: the compiler puts it back in order.
