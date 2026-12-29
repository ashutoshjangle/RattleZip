# Track "tables": small streams and table building

All times on core 26 (`taskset -c 26`), Zen 3. "warm" = best of 9 repeats of one block, "cold"/"first" = a block
decoded right after another one, which is what the extractor does (each entry is decoded once).

Probe programs are in `tmp/probe/` (not to be merged): `stats` (block statistics), `parts`, `stages` (cost of each stage
of the header), `steps` (how many steps of each kind the symbol loop makes, by table size), `levels` (table entries of
each kind per level), `bysize` (header and symbol time by class of packed size, for each table size).

## Where the time goes at the start

many_small_zip64: 51541 dynamic blocks, 31737 fixed ones (tiny). Per dynamic block: header and tables 1489 ns warm
(1907 cold), symbols 3173 warm. rattle_src_zip6: 2261 (2652) and 6322.

Stages of the header, ns per block, many_small warm (cold): first lengths 15 (31), their code 59 (67), their table 49 (48),
the lengths 271 (325), code of literals 255 (286), code of distances 76 (79), table of distances 79 (114),
table of literals 687 (1045).

## Facts about the machine and compiler

- Core 26 runs at 4.27 GHz under load. A chained lookup `w >>= t[w & 127]` takes 6 cycles with a table of bytes, and 7
  with a table of 2, 4 or 8 bytes per entry: a scaled index costs a cycle of latency. So a table of bytes for the
  number of bits (`totals`) is right.
- `if symbol == 16 { last } else { VALUES[symbol] }` becomes a branch, and it is mispredicted often.
  `core::operations::select` gives a conditional move.
- The compiler gives every static its own base register (lea rip), so a loop that uses five statics spills. Arrays in
  one struct share a base.
- Loops of a constant count up to at least 19 are unrolled completely.

Header symbols per dynamic block: many_small 93 (359 bits; 10 of them repeats), rattle_src_zip6 151, 7z9 136,
silesia_zip9 196, toolchain 255.

## Reading the lengths and sorting the symbols in one pass (lab, `lens_a`)

One loop over the header's length symbols does what read_lengths, the counting pass and the sorting pass did: each
length has a row of its own for its symbols (`sorted[length * ROW + k]`), so a symbol, or a run of up to six, is put in
its place at once, with one 16-byte store from a table of 0, 1, 2, ... A run of zeros goes to row 0, which nobody reads.
Counts are the ends of the rows. No array of lengths is needed; the length of symbol 256 is the value of the run that
covers it. Result, per block (many_small, warm / cold): from the start to both codes sorted 725/836 -> 289/345 ns;
rattle_src_zip6 1207/1415 -> 435/495.

Widening (doubling) alone, in isolation, aligned: 9 bits 30 ns, 10: 65, 11: 130, 12: 280 (1 store of 32 bytes per
cycle is the limit; 9 bytes per entry). Copying steps and totals in one loop is 1.3 to 2 times slower than one after
the other. `copy_from_slice` is as good as anything.

Cold, pairs of literals cost 210 ns and short matches 265 ns per block of many_small, but warm only 95 and 70: the
nested loops with few turns each are mispredicted. So the extractor, which decodes everything once, loses more there
than `rz b -r 7` shows.

Scattered stores run at one per cycle on this core, whatever their size. So an entry that is patched into a table
costs two cycles, since step and total are apart, and one cycle in a format with one word per entry.

Tried, no gain: making a list of what a level adds (places, steps, totals) with 8-wide vectors and then storing it in one
flat loop. Lists cost as much as the nested loops, and the stores are the limit: 729 ns warm / 976 cold against 540-580 /
830-850 for the plain nested loops (main table, many_small).
`Simd<u16, 8> << splat(x)` is spelled with vpsllvd and packing, and is slow; shift 64-bit lanes and mask.

