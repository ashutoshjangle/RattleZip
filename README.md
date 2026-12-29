# RattleZip

**The fastest zip extractor\*, written in [Rattle](https://github.com/anthropics/rattle).** On a quiet machine with 32 cores it extracted zip archives 6.6 to 68 times as fast as 7-Zip. Its decoder is 25 to 68% faster than libdeflate on one thread.

**[See the benchmarks](https://ashutoshjangle.github.io/RattleZip/)**

<sub>\* Of the nine programs that we measured on 25 and 29 December 2026, all on one machine: a 32-core AMD Threadripper PRO 5975WX with Linux 6.8. The others were 7-Zip 26.06, p7zip 16.02, unzip 6.0, libarchive 3.6.0, Python 3.10, BusyBox 1.30.1, ripunzip 2.0.3, and an extractor of our own that runs libdeflate 1.27 in parallel. We did not measure programs for Windows or macOS, such as WinRAR, WinZip and Bandizip, or less common parallel ones, such as pzip. RattleZip only extracts zip files; it can't create them.</sub>

## Using it

The program in `bin` runs on x86-64 Linux with AVX2 and needs no libraries.

```sh
bin/rattlezip x ARCHIVE.zip -o FOLDER     # extract
bin/rattlezip t ARCHIVE.zip               # test: decode and check every CRC, write nothing
bin/rattlezip l ARCHIVE.zip               # list
bin/rattlezip b ARCHIVE.zip               # benchmark the decoder in memory, on one thread
```

| Option | Meaning |
|---|---|
| `-o FOLDER` | where to extract to (default: the current folder) |
| `-j N` | use N threads (default: all) |
| `-a` | show all failures, not only the first 20 |
| `-L` | also make links that point outside the output folder |
| `-v`, `-vv` | show how long each phase, or every task, took |

The exit status is 0 if every entry was extracted and its CRC matched, 2 if any failed, and 1 if the archive can't be read.

## Results

**On a quiet machine.** Time to extract to memory (tmpfs), from the start of the program to its end, and in brackets how many times as long as RattleZip that is. 25 December 2026. Medians of 11 runs, or 3 for programs that take over a second; the runs of all programs were interleaved.

<!-- quiet -->
| Archive | RattleZip | libdeflate, in parallel | ripunzip 2.0.3 | 7-Zip 26.06 | unzip 6.0 |
|---|--:|--:|--:|--:|--:|
| Silesia (12 files, 212 MB) | **28 ms** | 116 ms (4.1x) | 128 ms (4.5x) | 775 ms (28x) | 1,029 ms (37x) |
| Silesia, stored (12 files, 212 MB) | **24 ms** | 70 ms (3.0x) | 112 ms (4.7x) | 156 ms (6.6x) | 760 ms (32x) |
| enwik9 (1 file, 1 GB) | **386 ms** | 1,865 ms (4.8x) | 2,301 ms (6.0x) | 4,244 ms (11x) | 5,208 ms (13x) |
| Rust toolchain (238 files, 879 MB) | **94 ms** | 464 ms (4.9x) | 483 ms (5.1x) | 3,220 ms (34x) | 4,418 ms (47x) |
| Mixed (2,008 files, 582 MB) | **107 ms** | 414 ms (3.9x) | 537 ms (5.0x) | 1,868 ms (17x) | 2,728 ms (25x) |
| Rattle's sources (71,267 files, 1.04 GB) | **86 ms** | 233 ms (2.7x) | 783 ms (9.1x) | 5,887 ms (68x) | 7,259 ms (84x) |
| Small files (100,000 files, 192 MB) | **56 ms** | 126 ms (2.3x) | 1,191 ms (21x) | 3,692 ms (66x) | 3,909 ms (70x) |
<!-- /quiet -->

"libdeflate, in parallel" is `proto/`, an extractor in Rust that was written for this comparison.

On one thread (`-j 1`) RattleZip was 1.4 times (stored) to 4.9 times (enwik9, `zip -1`) as fast as 7-Zip. To an ext4 file system on a hard disk it was 7.4 times (enwik9) to 38 times (Rattle's sources) as fast; there, one of its 11 runs on the sources took 2.2 s instead of 0.2 s, and we don't know why.

**More programs, on a busy machine.** 29 December 2026, while another job kept half of the threads busy, so these times can't be set against those above. RattleZip lost the most from that, and was still 3.6 to 23 times as fast as 7-Zip. Medians of 7 runs, or 3 for programs that take over a second. Runs of the same program differed by up to 2.8 times, so small differences mean nothing. But RattleZip's slowest run was faster than the fastest of any other program, on every archive and on both days.

<!-- busy -->
| Archive | RattleZip | ripunzip 2.0.3 | 7-Zip 26.06 | p7zip 16.02 | libarchive 3.6.0 | Python 3.10 | unzip 6.0 | BusyBox 1.30.1 |
|---|--:|--:|--:|--:|--:|--:|--:|--:|
| Silesia (12 files, 212 MB) | **131 ms** | 421 ms (3.2x) | 1,843 ms (14x) | 1,163 ms (8.9x) | 840 ms (6.4x) | 995 ms (7.6x) | 1,972 ms (15x) | 1,452 ms (11x) |
| Silesia, stored (12 files, 212 MB) | **105 ms** | 609 ms (5.8x) | 431 ms (4.1x) | 711 ms (6.8x) | 762 ms (7.3x) | 899 ms (8.6x) | 1,026 ms (9.8x) | 362 ms (3.5x) |
| enwik9 (1 file, 1 GB) | **1,452 ms** | 3,134 ms (2.2x) | 5,172 ms (3.6x) | 8,579 ms (5.9x) | 4,091 ms (2.8x) | 4,896 ms (3.4x) | 10,860 ms (7.5x) | 10,145 ms (7.0x) |
| Rust toolchain (238 files, 879 MB) | **450 ms** | 1,612 ms (3.6x) | 5,599 ms (12x) | 5,706 ms (13x) | 3,563 ms (7.9x) | 5,798 ms (13x) | 6,323 ms (14x) | 11,303 ms (25x) |
| Mixed (2,008 files, 582 MB) | **575 ms** | 1,272 ms (2.2x) | 2,418 ms (4.2x) | 2,483 ms (4.3x) | 2,131 ms (3.7x) | 2,471 ms (4.3x) | 3,194 ms (5.6x) | 3,701 ms (6.4x) |
| Rattle's sources (71,267 files, 1.04 GB) | **367 ms** | 3,781 ms (10x) | 8,538 ms (23x) | 9,336 ms (25x) | 6,104 ms (17x) | 9,886 ms (27x) | 10,353 ms (28x) | 9,259 ms (25x) |
| Small files (100,000 files, 192 MB) | **238 ms** | 3,998 ms (17x) | 4,928 ms (21x) | 21,622 ms (91x) | 8,807 ms (37x) | 18,264 ms (77x) | 6,277 ms (26x) | 7,384 ms (31x) |
<!-- /busy -->

BusyBox extracts everything, but ends with an error if there are more than 65,535 entries, as in the last two archives.

**The decoder alone.** One thread, in memory, MB/s of output, best of several runs. 25 December 2026.

<!-- decoder -->
| Archive | RattleZip | libdeflate 1.27 | | ISA-L 2.30 | zlib-ng 2.3.3 | zlib-rs 0.5.5 |
|---|--:|--:|--:|--:|--:|--:|
| Silesia, zip -9 | **1,922** | 1,285 | +50% | 1,081 | 926 | 937 |
| Silesia, 7-Zip | **1,903** | 1,292 | +47% | 1,079 | 901 | 922 |
| enwik9 | **2,104** | 1,319 | +60% | 1,087 | 854 | 880 |
| enwik9, zip -1 | **2,021** | 1,202 | +68% | 946 | 810 | 868 |
| Rust toolchain | **1,700** | 1,079 | +58% | 967 | 877 | 869 |
| Mixed | **4,266** | 2,756 | +55% | 1,905 | 1,822 | 1,921 |
| Rattle's sources, zip -6 | **2,392** | 1,917 | +25% | 1,339 | 1,346 | 1,303 |
| Rattle's sources, 7-Zip | **2,174** | 1,682 | +29% | 1,174 | 1,250 | 1,207 |
| Small files | **1,075** | 782 | +37% | 564 | 519 | 489 |
<!-- /decoder -->

It was faster than libdeflate on each of the 24 files in the two Silesia archives, by 4% (`nci` as packed by 7-Zip) to 84%.

**How to read this.**
- All of it was measured on one machine, and RattleZip was tuned there. The lead over programs that use one thread shrinks with fewer cores, or with other work on them.
- Other people use the machine too, so differences of a few percent mean nothing.
- 7-Zip was built from source with gcc. Its optional assembly was left out: it has none for deflate, and what it has for CRC could save it at most 9% here.
- ISA-L is version 2.30, since newer ones need an assembler that wasn't there.
- With one huge file, the time is that which Linux takes to write it: one thread at a time may write to a file, at about 2.8 GB/s here.

## Building

It needs the compiler of Rattle, which has to be [built from source](https://github.com/anthropics/rattle/blob/main/rattle/README.md#building-from-source) with rustup and 32 GB of memory. That took two hours on 32 cores, and Rattle's README says four to six on 12.

```sh
git clone https://github.com/anthropics/rattle ext/rattle
git -C ext/rattle checkout 3237c1496bb7566637d2bacf51c67d8c984d4e56   # the version that was used here
(cd ext/rattle/antt && rustup target add x86_64-unknown-linux-musl)
(cd ext/rattle/rattle && ./bootstrap.sh)

./build.sh            # makes bin/rattlezip, in a few seconds
```

If Rattle is somewhere else, `RATTLE=DIR ./build.sh` finds it: `DIR` is the folder that has `build/rattle` in it.

**It is built without proofs** (`rattle build --unproved`). Rattle can prove programs correct, and the decoder began as Anthropic's verified one, but it has changed too much for those proofs, and there are no new ones. The parts that handle an archive's structure check every index at run time. The inner loops don't, so they rest on the tests below.

## Tests

| Test | What it covers |
|---|---|
| `scripts/check_all.sh` | 12 archives, compared with 7-Zip's extraction: contents, types, links, modes, times |
| `tests/run_decoder_test.sh` | the compiled decoder against a simple one, on random and damaged streams, paused at random places, with missing pages around its buffers so that one byte too far is a crash |
| `tests/run_crc_test.sh` | the CRC against one that goes bit by bit, at all lengths and alignments |
| `tests/hostile_test.py` | 270 broken, hostile and odd archives, on 1, 4 and all threads |
| `tests/fuzz_streams.py` | damaged deflate streams: the same verdict and the same bytes as zlib |
| `tests/fuzz_directory.py` | damaged directories: no crash, no hang, nothing written outside the output folder |

`tests/run_all.sh` builds the program and runs them all in a few minutes. They need the archives in memory, and 7-Zip:

```sh
git clone https://github.com/ip7z/7zip ext/7zip
make -C ext/7zip/CPP/7zip/Bundles/Alone2 -j -f ../../cmpl_gcc.mak
scripts/make_corpus.sh     # downloads 390 MB and makes the archives in corpus/, 6 GB in all
scripts/setup_ram.sh       # copies them to /dev/shm/rz and extracts them there with 7-Zip, about 10 GB of memory
tests/run_all.sh           # and up to 4 GB more
```

<details><summary>Repeating the benchmarks</summary>

```sh
(cd proto && cargo build --release)                                          # libdeflate, in parallel
cargo install ripunzip --version 2.0.3 --locked --root tools/ripunzip
scripts/bench.py --all --json results/ram_1.json                             # programs that aren't there are left out

git clone --branch v2.30.0 https://github.com/intel/isa-l tools/isa-l-2.30   # the decoders
(cd tools/isa-l-2.30 && ./autogen.sh && ./configure AS=yasm --disable-shared --prefix="$PWD/out" && make install)
(cd proto/decoders && cargo build --release)
LIBS="libdeflate isal zlib-ng zlib-rs" scripts/decode_compare.sh /dev/shm/rz/zips/silesia_zip9.zip
```

`scripts/make_page.py` makes the page and the tables above from the numbers in `results`.

</details>

## How it works

- **Decoder** (`rattlezip/rzflate`). It started from the inflate of Rattle's zlib example, which follows libdeflate and fdeflate. A table entry is one or two literals or a whole short match, taken without a branch on which it is, two for each load of the input. How wide matches are copied depends on each block's codes, and how large the tables are on the size of the block before. Headers are read and sorted in one pass.
- **One stream on many threads.** Threads start in the middle of a deflate stream, find a block there, and decode with markers for the bytes that they don't know yet, as [rapidgzip](https://github.com/mxmlnkn/rapidgzip) does. That gives the place and the window of each piece, which is then decoded again for good. So no more than a small buffer for each thread is needed: peak memory was under 50 MB in all tests.
- **CRC-32** at 10 to 30 GB/s. Rattle's optimizer doesn't support carryless multiplication, so 32-byte words are folded into later ones with byte lookups, and long runs with nothing but XOR.
- **Files.** Small ones are done in batches, with four system calls each and one read for the batch. Every thread has a file descriptor table of its own, which nearly doubled the speed at which files are created. Threads that decode for one large file take turns to write it, each from its own cache.
- **Threads** are started once and never joined. Their number follows from the work, since more threads than it takes only slow down the one that writes.

`notes/logs` has what was tried for the decoder, the tables, the CRC and the search for blocks, also without success.

## What it does not do

- It extracts stored and deflated entries. Encrypted ones and other methods (Deflate64, LZMA, Zstandard and so on) are reported as failed, and the rest is still extracted.
- It doesn't create archives, and it needs a file that it can seek in, not a pipe.
- It runs on x86-64 Linux with AVX2 only, like Rattle itself.

Where tools differ, it does this: of entries with the same name, the last one counts. Names can't lead outside the output folder. Links that could are refused unless `-L` is given, and links are made last, so that no file is written through one. Modes are `mode & 0777 & ~umask`, as with 7-Zip. A file whose CRC is wrong is still written, and the exit status is 2.

## Layout

| Folder | Contents |
|---|---|
| `bin` | the program, ready to run |
| `rattlezip/src`, `rattlezip/rzflate` | its sources, and the decoder as a crate of its own |
| `tests`, `scripts` | the tests above; benchmarks and tools for tuning |
| `results` | the raw numbers behind the tables |
| `docs` | the page with the benchmarks |
| `notes/logs` | what was tried |
| `proto` | the programs in Rust that it is compared with |
| `third_party` | the licenses of the projects that parts of it come from |

`ext`, `tools` and `corpus`, for other people's programs and the test archives, are made by the commands above and aren't in the repository.

## Licenses

RattleZip is under the [Apache License 2.0](LICENSE). Its decoder is a modified version of Anthropic's, which has code from fdeflate, zlib-ng and zlib-rs and follows libdeflate. [NOTICE](NOTICE) says which parts, and `third_party` has the licenses.
