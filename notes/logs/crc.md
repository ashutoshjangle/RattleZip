# CRC-32 log (core 27, 4.28 GHz while measuring)

## Baseline (slicing-by-16, two lanes)
- `rz b`: silesia_zip9 4364 MB/s, rattle_src_zip6 4182, enwik9_zip1 4367.

## The machine (tmp/mb/mb.c), cycles per instruction
- 256-bit xor 0.25; vpalignr, vpshufb and shifts 0.5; vinserti128 and vextracti128 1.0 each, on one shared port;
  vpermq 1.27.
- Loads: 32 bytes aligned 0.5; at an odd offset 1.0 on average, since every second one crosses a cache line. 32-byte store 1.0.
- Store then load of the same 32 bytes, plus xor: 11 cycles. A load that spans two recent stores: 22 cycles.
- vpalignr followed by vxorps costs 1 extra cycle of latency each way (the compiler always writes xor as vxorps).

## What the compiler makes of vector code (tmp/t1)
- xor of loaded 32-byte chunks: ymm code with memory operands, loop unrolled twice. Nothing to gain by hand.
- `a.shuffle(b, [..])` with constant indices that stay in lanes of 16 bytes: one ymm vpalignr.
  Across the lanes: two xmm vpalignr (it did not pair them into ymm in a loop with two shifts).
- `swizzle_dyn_within::<16>` on Simd<u8, 32>: one ymm vpshufb. So run-time byte lookups DO work at O3.

## Sparse relations (tmp/search)
- `min.c`: sets of distances with x^-d1 + ... + x^-dw = 1 mod P. Smallest: 4 distances within 300 units, 5 within 203,
  6 within 137 (123 needs weight 7 of P's multiple), 7 within 89, 8 within 71.
- `tail.c`: byte distances for a loop on 32-byte vectors with in-lane shifts. The cheap one:
  32 69 76 96 138 169 224 (three plain xors, four shifts), which leaves 8 vectors.

## Eight-vector folding loop in contiguous 32-byte vectors (tmp/t2, tmp/t3): correct, but slow
- Each shift across the lanes needs (previous.high, current.low). The pass that joins 128-bit pairs into ymm charges that
  move once per shift, so it mostly stays with xmm code, which spills: 9 to 12 cycles a vector.
- Only one form came out as ymm (last vector carried twice): 7.3 cycles a vector at 1 KiB, 9.2 at 16 KiB.
- Tried: by hand unrolled 2, 3, 4, 7 times; explicit shifted vector; xor with a run-time zero; pipelined form. None is better.
