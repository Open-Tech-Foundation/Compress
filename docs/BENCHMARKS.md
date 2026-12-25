# Benchmarks

**Measured:** 2026-12-24, Brotli 2026-12-25 · Intel Core i7-8700K @ 3.70 GHz, one thread ·
rustc 1.100.1, release build

P8: each format is measured against its reference from the first release,
and the gap is recorded rather than guessed. Each comparison sets us beside
the **C reference** and the **leading pure-Rust crates**, labelled by kind,
because the kinds are not alike:

- **C**: the reference implementations, with hand-tuned code and, in places,
  assembly and run-time CPU dispatch.
- **safe Rust**: no `unsafe`, as this crate (`#![forbid(unsafe_code)]`).
- **Rust with `unsafe`**: Rust that uses `unsafe`, and in `zlib-rs`'s case
  explicit SIMD, the techniques this crate rules out for safety.

For a fair comparison of decoders, every decoder in a row decodes **the same
stream**: the C reference's output (the Rust reference's for LZW; ours for
Snappy and LZ4, which at LZ4's level 1 and for Snappy is the C reference's
byte for byte). Size and
encoding speed are each encoder's own. Speeds are uncompressed MB/s: the median
of repeated runs, and the best of three to six passes over the whole table,
since other work on the machine slowed some. Regenerate with `tsr bench` (after
`conformance/fetch-vectors.sh`), which prints the result tables.

| Implementation | Version | Kind |
|---|---|---|
| zlib | via `flate2` 1.1.11, `libz-sys` 1.1.33 | C |
| libzstd | 1.6.0, via `zstd-sys` 2.2.0 | C |
| Google Brotli | 1.2.1, via `brotlic` 0.8.4 | C |
| `miniz_oxide` | 0.9.1 (flate2's default backend) | safe Rust |
| `zlib-rs` | 0.6.9 (a port of zlib-ng) | Rust, `unsafe` + SIMD |
| `ruzstd` | 0.9.1 | Rust, some `unsafe` |
| Dropbox `brotli` | 9.1.3 (our encoder wraps it) | safe Rust in the build used |
| `weezl` | 0.1.12 | safe Rust |
| `snap` | 1.1.2 | Rust, `unsafe` |
| liblz4 | 1.10.0, via `lz4` 1.28.1, `lz4-sys` 1.11.1 | C |
| `lz4_flex` | 0.11.7, default (safe) features | safe Rust |

Inputs are classic corpus files shipped with Google's Brotli test vectors
(three texts and a binary map tile) and three images as a PNG encoder hands
them to deflate, filtered RGBA rows: a 1200×630 card, a photograph and a
screenshot. Brotli runs on the images at quality 5 only: 11 takes minutes to
encode them.

## Summary

Ratios are ours ÷ theirs across the inputs and settings below: above 1 is
better for speed, below 1 is better for size.

| Format | Against | Size | Encode speed | Decode speed |
|---|---|---|---|---|
| Zstandard | libzstd (C) | 0.92–1.08 | 0.13–4.67 | 0.45–0.75 |
| Zstandard | `ruzstd` (Rust, some `unsafe`) | 0.44–0.90 | 0.93–1.93 | 2.29–16.17 |
| zlib | zlib (C) | 0.82–1.00 | 1.13–4.40 | 1.38–4.06 |
| zlib | `miniz_oxide` (safe Rust) | 0.75–1.00 | 0.71–2.33 | 1.16–1.80 |
| zlib | `zlib-rs` (Rust, `unsafe` + SIMD) | 0.67–1.04 | 0.51–2.72 | 0.78–1.00 |
| Brotli | Google Brotli (C) | 1.00–1.03 | 0.46–0.76 | 0.93–2.52 |
| Brotli | Dropbox `brotli` (safe Rust) | 1.00–1.00 | 0.94–1.06 | 0.88–1.23 |
| LZW | `weezl` (safe Rust) | 1.00–1.00 | 1.36–1.74 | 1.54–4.52 |
| Snappy | `snap` (Rust, `unsafe`) | 0.95–1.00 | 0.78–0.91 | 0.73–1.18 |
| LZ4 | liblz4 (C) | 1.00–1.11 | 0.10–1.39 | 0.59–1.00 |
| LZ4 | `lz4_flex` (safe Rust) | 1.00–1.00 | 0.69–1.05 | 1.02–3.25 |

## The 0.4 optimization pass

0.3's code (at `aa3d8c5`) and 0.4's, run in turn on one core until the codecs
that did not change scored within 8% of each other. Ratios are after ÷
before.

| What | Range | Median |
|---|---|---|
| zlib encoding, levels 1–9 | 1.40–4.14 | 2.67 |
| zlib decoding | 2.42–3.19 | 2.71 |
| Zstandard decoding | 1.72–7.53 | 2.12 |
| LZW decoding | 2.09–7.04 | 2.94 |
| Snappy decoding | 1.60–1.99 | 1.80 |
| LZ4 decoding | 0.95–2.06 | 1.92 |

Deflate output became smaller at every level on every input, and never larger
than `miniz_oxide`'s. No other format's output changed.

**Targets met.** Deflate decodes faster than `miniz_oxide`, LZW than `weezl`,
LZ4 than `lz4_flex` and Zstandard than `ruzstd`, on every input. Deflate
encodes at least as fast as `miniz_oxide`, but for the cases below.

**Targets missed, or given up:**

- **Deflate level 1 on the map tile** encodes at 0.7× `miniz_oxide`'s speed.
  Its level 1 looks at one candidate per position and ours at two, which costs
  most where little matches, and makes this output 6% smaller.
- **Deflate levels 1 and 5 on the card** are level with `miniz_oxide`, within
  3% either way, rather than clearly ahead. Level 1's output is 25% smaller.
- **Zstandard decoding** is at 0.45–0.75× libzstd's speed, from
  0.2–0.3× on text. What is left is mostly sequence execution, where libzstd
  copies without bounds checks and uses BMI2 instructions, chosen at run time.
- **Snappy decoding** is at 0.73–1.18× the speed of `snap`, which uses
  `unsafe`. No target was set.
- **LZ4 decoding of the screenshot** is 5% slower than 0.3's at levels 1 and
  12, though over three times `lz4_flex`'s speed. It is nearly all long
  matches, which gain nothing from faster short ones; the likely cost is
  clearing the output buffer before writing it.

## Our own Brotli decoder

0.4 replaces the wrapper around Dropbox's decoder with our own. The build
before (`729a882`) and the one after ran in turn on one core, the best of three
passes each. Decoding, MB/s:

| Input | Quality | Before (wrapper) | After | After ÷ before | After ÷ Dropbox | After ÷ Google |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | 5 | 447 | 405 | 0.91 | 0.88 | 0.93 |
| alice29.txt (152 KB) | 11 | 385 | 383 | 0.99 | 0.99 | 1.01 |
| lcet10.txt (426 KB) | 5 | 521 | 481 | 0.92 | 0.91 | 0.96 |
| lcet10.txt (426 KB) | 11 | 446 | 464 | 1.04 | 1.05 | 1.06 |
| plrabn12.txt (481 KB) | 5 | 439 | 398 | 0.91 | 0.90 | 0.96 |
| plrabn12.txt (481 KB) | 11 | 404 | 386 | 0.96 | 0.95 | 0.98 |
| mapsdatazrh (285 KB) | 5 | 308 | 314 | 1.02 | 1.09 | 1.01 |
| mapsdatazrh (285 KB) | 11 | 243 | 219 | 0.90 | 0.94 | 1.03 |
| card, PNG rows (3024 KB) | 5 | 2735 | 2862 | 1.05 | 1.07 | 1.27 |
| photo, PNG rows (1573 KB) | 5 | 416 | 400 | 0.96 | 0.95 | 1.01 |
| screenshot, PNG rows (12382 KB) | 5 | 5242 | 6580 | 1.26 | 1.23 | 2.52 |

**Target missed.** It was at least the speed of Dropbox's decoder on every
input. Ours is at 0.88–1.23× of it, median 0.95×: ahead on the card, the
screenshot and two of the eight text and map cases, up to 12% behind on the
rest. Against what 0.3 shipped the median is 0.96×, and against Google's C
1.01×. What is left is spread over the loop for literals and short matches,
where each table lookup and copy is still bounds-checked. Small
differences mean little: moving code around in the program is enough to change
them. Dropbox's own unchanged decoder is up to 9% faster in the after build than
in the before, and in a separate check unchanged code of ours moved by up to 17%
between builds.

Every other streaming decoder now goes through one driver, for `decode_into`.
Decoding speed of the one-shot functions, after ÷ before, median of the
benchmark's inputs: zlib 1.05, Zstandard 1.01, Snappy 1.12, LZ4 0.97. All are
within that effect, so the tables below keep the figures of the optimization
pass for them.

## Results

### zlib

Decoders decode C zlib's stream at each level.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | level 1 | zlib | C | 65136 | 103 | 271 |
| alice29.txt (152 KB) | level 1 | **otf-compress** | safe Rust | 59652 | 143 | 533 |
| alice29.txt (152 KB) | level 1 | miniz_oxide | safe Rust | 76476 | 127 | 302 |
| alice29.txt (152 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 84234 | 242 | 672 |
| alice29.txt (152 KB) | level 6 | zlib | C | 54404 | 25 | 284 |
| alice29.txt (152 KB) | level 6 | **otf-compress** | safe Rust | 54071 | 42 | 595 |
| alice29.txt (152 KB) | level 6 | miniz_oxide | safe Rust | 54446 | 25 | 357 |
| alice29.txt (152 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 54643 | 57 | 737 |
| alice29.txt (152 KB) | level 9 | zlib | C | 54170 | 18 | 283 |
| alice29.txt (152 KB) | level 9 | **otf-compress** | safe Rust | 53507 | 25 | 588 |
| alice29.txt (152 KB) | level 9 | miniz_oxide | safe Rust | 54223 | 18 | 356 |
| alice29.txt (152 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 54226 | 29 | 742 |
| lcet10.txt (426 KB) | level 1 | zlib | C | 174130 | 104 | 285 |
| lcet10.txt (426 KB) | level 1 | **otf-compress** | safe Rust | 158816 | 148 | 566 |
| lcet10.txt (426 KB) | level 1 | miniz_oxide | safe Rust | 208646 | 130 | 314 |
| lcet10.txt (426 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 224097 | 249 | 692 |
| lcet10.txt (426 KB) | level 6 | zlib | C | 144904 | 27 | 304 |
| lcet10.txt (426 KB) | level 6 | **otf-compress** | safe Rust | 144044 | 44 | 625 |
| lcet10.txt (426 KB) | level 6 | miniz_oxide | safe Rust | 144914 | 26 | 372 |
| lcet10.txt (426 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 145651 | 60 | 769 |
| lcet10.txt (426 KB) | level 9 | zlib | C | 144439 | 21 | 305 |
| lcet10.txt (426 KB) | level 9 | **otf-compress** | safe Rust | 142376 | 28 | 628 |
| lcet10.txt (426 KB) | level 9 | miniz_oxide | safe Rust | 144444 | 21 | 374 |
| lcet10.txt (426 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 144381 | 31 | 773 |
| plrabn12.txt (481 KB) | level 1 | zlib | C | 228889 | 93 | 261 |
| plrabn12.txt (481 KB) | level 1 | **otf-compress** | safe Rust | 210343 | 131 | 494 |
| plrabn12.txt (481 KB) | level 1 | miniz_oxide | safe Rust | 264555 | 112 | 279 |
| plrabn12.txt (481 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 301326 | 201 | 594 |
| plrabn12.txt (481 KB) | level 6 | zlib | C | 195261 | 20 | 260 |
| plrabn12.txt (481 KB) | level 6 | **otf-compress** | safe Rust | 193786 | 35 | 521 |
| plrabn12.txt (481 KB) | level 6 | miniz_oxide | safe Rust | 195423 | 19 | 329 |
| plrabn12.txt (481 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 196122 | 49 | 631 |
| plrabn12.txt (481 KB) | level 9 | zlib | C | 194332 | 12 | 266 |
| plrabn12.txt (481 KB) | level 9 | **otf-compress** | safe Rust | 192010 | 22 | 524 |
| plrabn12.txt (481 KB) | level 9 | miniz_oxide | safe Rust | 194466 | 12 | 330 |
| plrabn12.txt (481 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 194775 | 23 | 601 |
| mapsdatazrh (285 KB) | level 1 | zlib | C | 188101 | 69 | 288 |
| mapsdatazrh (285 KB) | level 1 | **otf-compress** | safe Rust | 184142 | 118 | 406 |
| mapsdatazrh (285 KB) | level 1 | miniz_oxide | safe Rust | 196898 | 166 | 334 |
| mapsdatazrh (285 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 202410 | 165 | 491 |
| mapsdatazrh (285 KB) | level 6 | zlib | C | 180301 | 44 | 317 |
| mapsdatazrh (285 KB) | level 6 | **otf-compress** | safe Rust | 179680 | 54 | 438 |
| mapsdatazrh (285 KB) | level 6 | miniz_oxide | safe Rust | 180220 | 39 | 376 |
| mapsdatazrh (285 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 180546 | 62 | 561 |
| mapsdatazrh (285 KB) | level 9 | zlib | C | 179975 | 39 | 312 |
| mapsdatazrh (285 KB) | level 9 | **otf-compress** | safe Rust | 179352 | 44 | 446 |
| mapsdatazrh (285 KB) | level 9 | miniz_oxide | safe Rust | 180049 | 36 | 379 |
| mapsdatazrh (285 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 180388 | 47 | 564 |
| card, PNG rows (3024 KB) | level 1 | zlib | C | 152470 | 402 | 1067 |
| card, PNG rows (3024 KB) | level 1 | **otf-compress** | safe Rust | 125023 | 866 | 2094 |
| card, PNG rows (3024 KB) | level 1 | miniz_oxide | safe Rust | 166367 | 861 | 1525 |
| card, PNG rows (3024 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 182316 | 1366 | 2191 |
| card, PNG rows (3024 KB) | level 6 | zlib | C | 116638 | 155 | 889 |
| card, PNG rows (3024 KB) | level 6 | **otf-compress** | safe Rust | 112334 | 212 | 2539 |
| card, PNG rows (3024 KB) | level 6 | miniz_oxide | safe Rust | 114159 | 184 | 1922 |
| card, PNG rows (3024 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 113177 | 269 | 3230 |
| card, PNG rows (3024 KB) | level 9 | zlib | C | 112651 | 20 | 1027 |
| card, PNG rows (3024 KB) | level 9 | **otf-compress** | safe Rust | 111405 | 88 | 2780 |
| card, PNG rows (3024 KB) | level 9 | miniz_oxide | safe Rust | 114304 | 79 | 2152 |
| card, PNG rows (3024 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 107455 | 50 | 3426 |
| photo, PNG rows (1573 KB) | level 1 | zlib | C | 712495 | 90 | 268 |
| photo, PNG rows (1573 KB) | level 1 | **otf-compress** | safe Rust | 672024 | 146 | 412 |
| photo, PNG rows (1573 KB) | level 1 | miniz_oxide | safe Rust | 779030 | 112 | 260 |
| photo, PNG rows (1573 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 1004420 | 228 | 529 |
| photo, PNG rows (1573 KB) | level 6 | zlib | C | 640212 | 13 | 262 |
| photo, PNG rows (1573 KB) | level 6 | **otf-compress** | safe Rust | 633896 | 28 | 494 |
| photo, PNG rows (1573 KB) | level 6 | miniz_oxide | safe Rust | 640781 | 12 | 313 |
| photo, PNG rows (1573 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 640508 | 37 | 565 |
| photo, PNG rows (1573 KB) | level 9 | zlib | C | 631348 | 4 | 268 |
| photo, PNG rows (1573 KB) | level 9 | **otf-compress** | safe Rust | 625562 | 13 | 501 |
| photo, PNG rows (1573 KB) | level 9 | miniz_oxide | safe Rust | 633371 | 6 | 321 |
| photo, PNG rows (1573 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 631964 | 10 | 569 |
| screenshot, PNG rows (12382 KB) | level 1 | zlib | C | 460824 | 464 | 1520 |
| screenshot, PNG rows (12382 KB) | level 1 | **otf-compress** | safe Rust | 390659 | 1048 | 2886 |
| screenshot, PNG rows (12382 KB) | level 1 | miniz_oxide | safe Rust | 477419 | 1050 | 2167 |
| screenshot, PNG rows (12382 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 527947 | 2042 | 2881 |
| screenshot, PNG rows (12382 KB) | level 6 | zlib | C | 386178 | 207 | 764 |
| screenshot, PNG rows (12382 KB) | level 6 | **otf-compress** | safe Rust | 375690 | 311 | 3099 |
| screenshot, PNG rows (12382 KB) | level 6 | miniz_oxide | safe Rust | 377737 | 225 | 2439 |
| screenshot, PNG rows (12382 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 377577 | 532 | 3355 |
| screenshot, PNG rows (12382 KB) | level 9 | zlib | C | 377483 | 36 | 793 |
| screenshot, PNG rows (12382 KB) | level 9 | **otf-compress** | safe Rust | 376334 | 147 | 3214 |
| screenshot, PNG rows (12382 KB) | level 9 | miniz_oxide | safe Rust | 380028 | 72 | 2566 |
| screenshot, PNG rows (12382 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 376422 | 54 | 3575 |

### zlib, every level

Encoding only, ours beside `miniz_oxide`: the levels the table above leaves out too.

| Input | Level | Size | `miniz_oxide` size | Encode MB/s | `miniz_oxide` encode MB/s |
|---|---|---|---|---|---|
| alice29.txt (152 KB) | 1 | 59652 | 76476 | 144 | 126 |
| alice29.txt (152 KB) | 2 | 58329 | 62771 | 119 | 99 |
| alice29.txt (152 KB) | 3 | 55965 | 57168 | 75 | 61 |
| alice29.txt (152 KB) | 4 | 55185 | 56832 | 64 | 53 |
| alice29.txt (152 KB) | 5 | 54552 | 55702 | 53 | 40 |
| alice29.txt (152 KB) | 6 | 54071 | 54446 | 42 | 24 |
| alice29.txt (152 KB) | 7 | 53646 | 54289 | 32 | 21 |
| alice29.txt (152 KB) | 8 | 53553 | 54227 | 28 | 18 |
| alice29.txt (152 KB) | 9 | 53507 | 54223 | 25 | 18 |
| lcet10.txt (426 KB) | 1 | 158816 | 208646 | 151 | 128 |
| lcet10.txt (426 KB) | 2 | 154723 | 167335 | 124 | 104 |
| lcet10.txt (426 KB) | 3 | 148212 | 151103 | 79 | 63 |
| lcet10.txt (426 KB) | 4 | 146273 | 150041 | 67 | 55 |
| lcet10.txt (426 KB) | 5 | 144876 | 147381 | 55 | 42 |
| lcet10.txt (426 KB) | 6 | 144044 | 144914 | 45 | 26 |
| lcet10.txt (426 KB) | 7 | 142716 | 144568 | 35 | 23 |
| lcet10.txt (426 KB) | 8 | 142483 | 144455 | 31 | 21 |
| lcet10.txt (426 KB) | 9 | 142376 | 144444 | 28 | 21 |
| plrabn12.txt (481 KB) | 1 | 210343 | 264555 | 134 | 111 |
| plrabn12.txt (481 KB) | 2 | 206411 | 223730 | 111 | 89 |
| plrabn12.txt (481 KB) | 3 | 199902 | 204831 | 66 | 52 |
| plrabn12.txt (481 KB) | 4 | 197382 | 203951 | 56 | 45 |
| plrabn12.txt (481 KB) | 5 | 195382 | 199786 | 46 | 33 |
| plrabn12.txt (481 KB) | 6 | 193786 | 195423 | 36 | 19 |
| plrabn12.txt (481 KB) | 7 | 192443 | 194802 | 28 | 16 |
| plrabn12.txt (481 KB) | 8 | 192114 | 194549 | 24 | 14 |
| plrabn12.txt (481 KB) | 9 | 192010 | 194466 | 22 | 13 |
| mapsdatazrh (285 KB) | 1 | 184142 | 196898 | 121 | 175 |
| mapsdatazrh (285 KB) | 2 | 182217 | 183600 | 115 | 61 |
| mapsdatazrh (285 KB) | 3 | 180502 | 182070 | 63 | 52 |
| mapsdatazrh (285 KB) | 4 | 180137 | 180985 | 61 | 50 |
| mapsdatazrh (285 KB) | 5 | 179873 | 180681 | 58 | 47 |
| mapsdatazrh (285 KB) | 6 | 179680 | 180220 | 55 | 41 |
| mapsdatazrh (285 KB) | 7 | 179432 | 180093 | 50 | 39 |
| mapsdatazrh (285 KB) | 8 | 179351 | 180053 | 47 | 37 |
| mapsdatazrh (285 KB) | 9 | 179352 | 180049 | 44 | 36 |
| card, PNG rows (3024 KB) | 1 | 125023 | 166367 | 915 | 939 |
| card, PNG rows (3024 KB) | 2 | 122365 | 126846 | 610 | 400 |
| card, PNG rows (3024 KB) | 3 | 117157 | 119569 | 346 | 334 |
| card, PNG rows (3024 KB) | 4 | 115665 | 118988 | 327 | 317 |
| card, PNG rows (3024 KB) | 5 | 113835 | 116593 | 286 | 288 |
| card, PNG rows (3024 KB) | 6 | 112334 | 114159 | 225 | 195 |
| card, PNG rows (3024 KB) | 7 | 111577 | 113963 | 175 | 147 |
| card, PNG rows (3024 KB) | 8 | 111285 | 114305 | 130 | 104 |
| card, PNG rows (3024 KB) | 9 | 111405 | 114304 | 91 | 81 |
| photo, PNG rows (1573 KB) | 1 | 672024 | 779030 | 149 | 115 |
| photo, PNG rows (1573 KB) | 2 | 667284 | 693718 | 117 | 93 |
| photo, PNG rows (1573 KB) | 3 | 656509 | 672588 | 67 | 49 |
| photo, PNG rows (1573 KB) | 4 | 648788 | 667242 | 55 | 43 |
| photo, PNG rows (1573 KB) | 5 | 641339 | 657241 | 41 | 29 |
| photo, PNG rows (1573 KB) | 6 | 633896 | 640781 | 27 | 12 |
| photo, PNG rows (1573 KB) | 7 | 628700 | 636159 | 20 | 8 |
| photo, PNG rows (1573 KB) | 8 | 626578 | 633992 | 16 | 7 |
| photo, PNG rows (1573 KB) | 9 | 625562 | 633371 | 13 | 6 |
| screenshot, PNG rows (12382 KB) | 1 | 390659 | 477419 | 1086 | 1064 |
| screenshot, PNG rows (12382 KB) | 2 | 381979 | 388866 | 936 | 423 |
| screenshot, PNG rows (12382 KB) | 3 | 375659 | 389082 | 394 | 368 |
| screenshot, PNG rows (12382 KB) | 4 | 375707 | 376411 | 385 | 367 |
| screenshot, PNG rows (12382 KB) | 5 | 375998 | 376829 | 366 | 343 |
| screenshot, PNG rows (12382 KB) | 6 | 375690 | 377737 | 320 | 230 |
| screenshot, PNG rows (12382 KB) | 7 | 375613 | 377818 | 275 | 161 |
| screenshot, PNG rows (12382 KB) | 8 | 375900 | 380552 | 211 | 100 |
| screenshot, PNG rows (12382 KB) | 9 | 376334 | 380028 | 148 | 73 |

### Zstandard

Decoders decode libzstd's stream at each level. `ruzstd`'s encoder implements only its fastest level (about zstd's level 1), so it has no encoding figures at other levels.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | level 1 | libzstd | C | 59657 | 272 | 1095 |
| alice29.txt (152 KB) | level 1 | **otf-compress** | safe Rust | 60969 | 67 | 554 |
| alice29.txt (152 KB) | level 1 | ruzstd | Rust, some `unsafe` | 70657 | 58 | 206 |
| alice29.txt (152 KB) | level 3 | libzstd | C | 56970 | 184 | 854 |
| alice29.txt (152 KB) | level 3 | **otf-compress** | safe Rust | 56878 | 59 | 472 |
| alice29.txt (152 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 199 |
| alice29.txt (152 KB) | level 9 | libzstd | C | 52188 | 38 | 997 |
| alice29.txt (152 KB) | level 9 | **otf-compress** | safe Rust | 52480 | 20 | 546 |
| alice29.txt (152 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 216 |
| alice29.txt (152 KB) | level 19 | libzstd | C | 49211 | 4 | 910 |
| alice29.txt (152 KB) | level 19 | **otf-compress** | safe Rust | 52228 | 11 | 492 |
| alice29.txt (152 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 215 |
| lcet10.txt (426 KB) | level 1 | libzstd | C | 158520 | 304 | 1292 |
| lcet10.txt (426 KB) | level 1 | **otf-compress** | safe Rust | 158843 | 75 | 635 |
| lcet10.txt (426 KB) | level 1 | ruzstd | Rust, some `unsafe` | 191078 | 63 | 221 |
| lcet10.txt (426 KB) | level 3 | libzstd | C | 141024 | 198 | 1073 |
| lcet10.txt (426 KB) | level 3 | **otf-compress** | safe Rust | 145749 | 65 | 581 |
| lcet10.txt (426 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 228 |
| lcet10.txt (426 KB) | level 9 | libzstd | C | 130048 | 54 | 1175 |
| lcet10.txt (426 KB) | level 9 | **otf-compress** | safe Rust | 130884 | 15 | 638 |
| lcet10.txt (426 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 242 |
| lcet10.txt (426 KB) | level 19 | libzstd | C | 121336 | 5 | 1065 |
| lcet10.txt (426 KB) | level 19 | **otf-compress** | safe Rust | 129681 | 7 | 578 |
| lcet10.txt (426 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 246 |
| plrabn12.txt (481 KB) | level 1 | libzstd | C | 217841 | 291 | 1282 |
| plrabn12.txt (481 KB) | level 1 | **otf-compress** | safe Rust | 211619 | 65 | 579 |
| plrabn12.txt (481 KB) | level 1 | ruzstd | Rust, some `unsafe` | 245837 | 57 | 198 |
| plrabn12.txt (481 KB) | level 3 | libzstd | C | 191684 | 161 | 929 |
| plrabn12.txt (481 KB) | level 3 | **otf-compress** | safe Rust | 199073 | 55 | 503 |
| plrabn12.txt (481 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 192 |
| plrabn12.txt (481 KB) | level 9 | libzstd | C | 179363 | 47 | 1006 |
| plrabn12.txt (481 KB) | level 9 | **otf-compress** | safe Rust | 180957 | 11 | 543 |
| plrabn12.txt (481 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 204 |
| plrabn12.txt (481 KB) | level 19 | libzstd | C | 167438 | 5 | 910 |
| plrabn12.txt (481 KB) | level 19 | **otf-compress** | safe Rust | 178753 | 5 | 493 |
| plrabn12.txt (481 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 208 |
| mapsdatazrh (285 KB) | level 1 | libzstd | C | 181194 | 394 | 1298 |
| mapsdatazrh (285 KB) | level 1 | **otf-compress** | safe Rust | 175198 | 53 | 646 |
| mapsdatazrh (285 KB) | level 1 | ruzstd | Rust, some `unsafe` | 194430 | 57 | 243 |
| mapsdatazrh (285 KB) | level 3 | libzstd | C | 174049 | 250 | 1216 |
| mapsdatazrh (285 KB) | level 3 | **otf-compress** | safe Rust | 173370 | 48 | 608 |
| mapsdatazrh (285 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 239 |
| mapsdatazrh (285 KB) | level 9 | libzstd | C | 170656 | 90 | 1313 |
| mapsdatazrh (285 KB) | level 9 | **otf-compress** | safe Rust | 170311 | 39 | 666 |
| mapsdatazrh (285 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 251 |
| mapsdatazrh (285 KB) | level 19 | libzstd | C | 167485 | 6 | 1083 |
| mapsdatazrh (285 KB) | level 19 | **otf-compress** | safe Rust | 170249 | 28 | 575 |
| mapsdatazrh (285 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 220 |
| card, PNG rows (3024 KB) | level 1 | libzstd | C | 122725 | 1538 | 3368 |
| card, PNG rows (3024 KB) | level 1 | **otf-compress** | safe Rust | 123985 | 298 | 2036 |
| card, PNG rows (3024 KB) | level 1 | ruzstd | Rust, some `unsafe` | 278206 | 164 | 686 |
| card, PNG rows (3024 KB) | level 3 | libzstd | C | 121623 | 1340 | 3302 |
| card, PNG rows (3024 KB) | level 3 | **otf-compress** | safe Rust | 117898 | 271 | 2029 |
| card, PNG rows (3024 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 743 |
| card, PNG rows (3024 KB) | level 9 | libzstd | C | 106517 | 223 | 4873 |
| card, PNG rows (3024 KB) | level 9 | **otf-compress** | safe Rust | 106221 | 89 | 2946 |
| card, PNG rows (3024 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 540 |
| card, PNG rows (3024 KB) | level 19 | libzstd | C | 96042 | 6 | 5521 |
| card, PNG rows (3024 KB) | level 19 | **otf-compress** | safe Rust | 103569 | 19 | 3188 |
| card, PNG rows (3024 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 969 |
| photo, PNG rows (1573 KB) | level 1 | libzstd | C | 651521 | 290 | 1154 |
| photo, PNG rows (1573 KB) | level 1 | **otf-compress** | safe Rust | 673151 | 61 | 544 |
| photo, PNG rows (1573 KB) | level 1 | ruzstd | Rust, some `unsafe` | 821034 | 61 | 197 |
| photo, PNG rows (1573 KB) | level 3 | libzstd | C | 649433 | 159 | 874 |
| photo, PNG rows (1573 KB) | level 3 | **otf-compress** | safe Rust | 662996 | 53 | 477 |
| photo, PNG rows (1573 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 189 |
| photo, PNG rows (1573 KB) | level 9 | libzstd | C | 614892 | 42 | 941 |
| photo, PNG rows (1573 KB) | level 9 | **otf-compress** | safe Rust | 622306 | 8 | 512 |
| photo, PNG rows (1573 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 195 |
| photo, PNG rows (1573 KB) | level 19 | libzstd | C | 571241 | 4 | 954 |
| photo, PNG rows (1573 KB) | level 19 | **otf-compress** | safe Rust | 607893 | 2 | 516 |
| photo, PNG rows (1573 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 206 |
| screenshot, PNG rows (12382 KB) | level 1 | libzstd | C | 305207 | 2536 | 6323 |
| screenshot, PNG rows (12382 KB) | level 1 | **otf-compress** | safe Rust | 279393 | 356 | 4189 |
| screenshot, PNG rows (12382 KB) | level 1 | ruzstd | Rust, some `unsafe` | 639058 | 184 | 899 |
| screenshot, PNG rows (12382 KB) | level 3 | libzstd | C | 209277 | 2629 | 6810 |
| screenshot, PNG rows (12382 KB) | level 3 | **otf-compress** | safe Rust | 198546 | 365 | 4791 |
| screenshot, PNG rows (12382 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 1027 |
| screenshot, PNG rows (12382 KB) | level 9 | libzstd | C | 155502 | 623 | 8451 |
| screenshot, PNG rows (12382 KB) | level 9 | **otf-compress** | safe Rust | 148449 | 255 | 6321 |
| screenshot, PNG rows (12382 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 391 |
| screenshot, PNG rows (12382 KB) | level 19 | libzstd | C | 137149 | 24 | 10457 |
| screenshot, PNG rows (12382 KB) | level 19 | **otf-compress** | safe Rust | 138536 | 106 | 6910 |
| screenshot, PNG rows (12382 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 1297 |

### Zstandard with a dictionary

Many small records, each compressed as its own frame, with a dictionary
trained on records like them: total compressed bytes, ours beside
libzstd's with the same dictionary, level and checksum setting. From
`zstd_decodes_our_dictionary_compressed_frames` (`tests/reference_zstd.rs`)
and `libzstd_decodes_our_dictionary_compressed_frames`
(`conformance/tests/zstd.rs`), which print them.

| Records | Dictionary | Level | **otf-compress** | libzstd |
|---|---|---|---|---|
| 31 JSON objects, 2,377 B (with checksums) | 4 KiB, `zstd --train` | 1 | 1,103 | 1,083 |
| | | 3 | 1,064 | 1,062 |
| | | 9 | 1,015 | 1,017 |
| | | 19 | 1,015 | 1,060 |
| 46 HTTP requests (no checksums) | 8 KiB, libzstd's `ZDICT_trainFromBuffer` | 1 | 1,413 | 1,428 |
| | | 3 | 1,392 | 1,416 |
| | | 9 | 1,354 | 1,497 |
| | | 19 | 1,352 | 1,532 |

Without a dictionary the same 31 JSON objects take 2,780 bytes at level 1,
more than their 2,377: each frame is too small to compress on its own.

### Brotli

Decoders decode Google's C Brotli stream at each quality (window 22). Our
decoder is our own; our encoder is Dropbox's Rust port, so for encoding those two
rows are a check that wrapping it costs nothing.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | quality 5 | Google brotli | C | 52809 | 38 | 435 |
| alice29.txt (152 KB) | quality 5 | **otf-compress** | safe Rust | 52808 | 29 | 405 |
| alice29.txt (152 KB) | quality 5 | brotli (Dropbox) | safe Rust | 52808 | 30 | 458 |
| alice29.txt (152 KB) | quality 11 | Google brotli | C | 46487 | 1 | 380 |
| alice29.txt (152 KB) | quality 11 | **otf-compress** | safe Rust | 46493 | 1 | 383 |
| alice29.txt (152 KB) | quality 11 | brotli (Dropbox) | safe Rust | 46493 | 1 | 387 |
| lcet10.txt (426 KB) | quality 5 | Google brotli | C | 133991 | 41 | 503 |
| lcet10.txt (426 KB) | quality 5 | **otf-compress** | safe Rust | 133997 | 31 | 481 |
| lcet10.txt (426 KB) | quality 5 | brotli (Dropbox) | safe Rust | 133997 | 33 | 529 |
| lcet10.txt (426 KB) | quality 11 | Google brotli | C | 113416 | 1 | 438 |
| lcet10.txt (426 KB) | quality 11 | **otf-compress** | safe Rust | 113445 | 1 | 464 |
| lcet10.txt (426 KB) | quality 11 | brotli (Dropbox) | safe Rust | 113445 | 1 | 442 |
| plrabn12.txt (481 KB) | quality 5 | Google brotli | C | 186038 | 35 | 416 |
| plrabn12.txt (481 KB) | quality 5 | **otf-compress** | safe Rust | 186038 | 25 | 398 |
| plrabn12.txt (481 KB) | quality 5 | brotli (Dropbox) | safe Rust | 186038 | 26 | 444 |
| plrabn12.txt (481 KB) | quality 11 | Google brotli | C | 163267 | 1 | 395 |
| plrabn12.txt (481 KB) | quality 11 | **otf-compress** | safe Rust | 163158 | 1 | 386 |
| plrabn12.txt (481 KB) | quality 11 | brotli (Dropbox) | safe Rust | 163158 | 1 | 406 |
| mapsdatazrh (285 KB) | quality 5 | Google brotli | C | 167912 | 60 | 312 |
| mapsdatazrh (285 KB) | quality 5 | **otf-compress** | safe Rust | 167913 | 36 | 314 |
| mapsdatazrh (285 KB) | quality 5 | brotli (Dropbox) | safe Rust | 167913 | 36 | 287 |
| mapsdatazrh (285 KB) | quality 11 | Google brotli | C | 159339 | 1 | 213 |
| mapsdatazrh (285 KB) | quality 11 | **otf-compress** | safe Rust | 159647 | 1 | 219 |
| mapsdatazrh (285 KB) | quality 11 | brotli (Dropbox) | safe Rust | 159647 | 1 | 232 |
| card, PNG rows (3024 KB) | quality 5 | Google brotli | C | 104811 | 202 | 2247 |
| card, PNG rows (3024 KB) | quality 5 | **otf-compress** | safe Rust | 106217 | 131 | 2862 |
| card, PNG rows (3024 KB) | quality 5 | brotli (Dropbox) | safe Rust | 106217 | 126 | 2683 |
| photo, PNG rows (1573 KB) | quality 5 | Google brotli | C | 617526 | 34 | 397 |
| photo, PNG rows (1573 KB) | quality 5 | **otf-compress** | safe Rust | 636056 | 19 | 400 |
| photo, PNG rows (1573 KB) | quality 5 | brotli (Dropbox) | safe Rust | 636056 | 18 | 423 |
| screenshot, PNG rows (12382 KB) | quality 5 | Google brotli | C | 145325 | 344 | 2608 |
| screenshot, PNG rows (12382 KB) | quality 5 | **otf-compress** | safe Rust | 145346 | 158 | 6580 |
| screenshot, PNG rows (12382 KB) | quality 5 | brotli (Dropbox) | safe Rust | 145346 | 153 | 5348 |

### Snappy (raw)

Decoders decode our stream, which is byte for byte libsnappy's (C++), as `tests/reference_snappy.rs` checks; `snap` is the main Rust implementation.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | — | **otf-compress** | safe Rust | 86727 | 333 | 916 |
| alice29.txt (152 KB) | — | snap | Rust, `unsafe` | 88034 | 390 | 1227 |
| lcet10.txt (426 KB) | — | **otf-compress** | safe Rust | 231733 | 350 | 965 |
| lcet10.txt (426 KB) | — | snap | Rust, `unsafe` | 234661 | 410 | 1289 |
| plrabn12.txt (481 KB) | — | **otf-compress** | safe Rust | 314741 | 286 | 788 |
| plrabn12.txt (481 KB) | — | snap | Rust, `unsafe` | 319267 | 339 | 1052 |
| mapsdatazrh (285 KB) | — | **otf-compress** | safe Rust | 224966 | 965 | 3584 |
| mapsdatazrh (285 KB) | — | snap | Rust, `unsafe` | 226506 | 1244 | 4195 |
| card, PNG rows (3024 KB) | — | **otf-compress** | safe Rust | 265652 | 2455 | 3084 |
| card, PNG rows (3024 KB) | — | snap | Rust, `unsafe` | 266532 | 2728 | 3230 |
| photo, PNG rows (1573 KB) | — | **otf-compress** | safe Rust | 968884 | 338 | 781 |
| photo, PNG rows (1573 KB) | — | snap | Rust, `unsafe` | 1017861 | 371 | 1075 |
| screenshot, PNG rows (12382 KB) | — | **otf-compress** | safe Rust | 960320 | 3525 | 4045 |
| screenshot, PNG rows (12382 KB) | — | snap | Rust, `unsafe` | 961048 | 3970 | 3421 |

### LZ4 (block)

Decoders decode our block. At level 1 it is byte for byte liblz4's `LZ4_compress_default`; higher levels are liblz4's high compression against our hash-chain search. liblz4 is the C reference (1.10, through the `lz4` crate); `lz4_flex` is the main Rust implementation, in its default safe mode, which has one level.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | level 1 | **otf-compress** | safe Rust | 88699 | 278 | 2216 |
| alice29.txt (152 KB) | level 1 | liblz4 | C | 88699 | 457 | 3686 |
| alice29.txt (152 KB) | level 1 | lz4_flex | safe Rust | 88687 | 332 | 2037 |
| alice29.txt (152 KB) | level 9 | **otf-compress** | safe Rust | 64682 | 18 | 1997 |
| alice29.txt (152 KB) | level 9 | liblz4 | C | 63673 | 29 | 3344 |
| alice29.txt (152 KB) | level 12 | **otf-compress** | safe Rust | 64636 | 16 | 2002 |
| alice29.txt (152 KB) | level 12 | liblz4 | C | 62953 | 15 | 3345 |
| lcet10.txt (426 KB) | level 1 | **otf-compress** | safe Rust | 233213 | 289 | 2207 |
| lcet10.txt (426 KB) | level 1 | liblz4 | C | 233213 | 458 | 3649 |
| lcet10.txt (426 KB) | level 1 | lz4_flex | safe Rust | 233284 | 340 | 2018 |
| lcet10.txt (426 KB) | level 9 | **otf-compress** | safe Rust | 168657 | 20 | 2057 |
| lcet10.txt (426 KB) | level 9 | liblz4 | C | 165788 | 29 | 3394 |
| lcet10.txt (426 KB) | level 12 | **otf-compress** | safe Rust | 168507 | 17 | 2060 |
| lcet10.txt (426 KB) | level 12 | liblz4 | C | 164123 | 15 | 3406 |
| plrabn12.txt (481 KB) | level 1 | **otf-compress** | safe Rust | 325589 | 251 | 2178 |
| plrabn12.txt (481 KB) | level 1 | liblz4 | C | 325589 | 441 | 3525 |
| plrabn12.txt (481 KB) | level 1 | lz4_flex | safe Rust | 325565 | 312 | 1997 |
| plrabn12.txt (481 KB) | level 9 | **otf-compress** | safe Rust | 230882 | 15 | 1833 |
| plrabn12.txt (481 KB) | level 9 | liblz4 | C | 227457 | 22 | 3069 |
| plrabn12.txt (481 KB) | level 12 | **otf-compress** | safe Rust | 230703 | 13 | 1834 |
| plrabn12.txt (481 KB) | level 12 | liblz4 | C | 224655 | 13 | 3071 |
| mapsdatazrh (285 KB) | level 1 | **otf-compress** | safe Rust | 205715 | 406 | 3406 |
| mapsdatazrh (285 KB) | level 1 | liblz4 | C | 205715 | 869 | 5514 |
| mapsdatazrh (285 KB) | level 1 | lz4_flex | safe Rust | 206608 | 589 | 3330 |
| mapsdatazrh (285 KB) | level 9 | **otf-compress** | safe Rust | 181972 | 36 | 3242 |
| mapsdatazrh (285 KB) | level 9 | liblz4 | C | 181636 | 57 | 5454 |
| mapsdatazrh (285 KB) | level 12 | **otf-compress** | safe Rust | 181946 | 34 | 3248 |
| mapsdatazrh (285 KB) | level 12 | liblz4 | C | 181504 | 30 | 5428 |
| card, PNG rows (3024 KB) | level 1 | **otf-compress** | safe Rust | 182904 | 2472 | 4424 |
| card, PNG rows (3024 KB) | level 1 | liblz4 | C | 182904 | 2941 | 5861 |
| card, PNG rows (3024 KB) | level 1 | lz4_flex | safe Rust | 182930 | 2381 | 2348 |
| card, PNG rows (3024 KB) | level 9 | **otf-compress** | safe Rust | 138144 | 46 | 5993 |
| card, PNG rows (3024 KB) | level 9 | liblz4 | C | 124200 | 33 | 7597 |
| card, PNG rows (3024 KB) | level 12 | **otf-compress** | safe Rust | 128704 | 1 | 6905 |
| card, PNG rows (3024 KB) | level 12 | liblz4 | C | 119724 | 7 | 8665 |
| photo, PNG rows (1573 KB) | level 1 | **otf-compress** | safe Rust | 1023610 | 267 | 1707 |
| photo, PNG rows (1573 KB) | level 1 | liblz4 | C | 1023610 | 429 | 2843 |
| photo, PNG rows (1573 KB) | level 1 | lz4_flex | safe Rust | 1023939 | 322 | 1583 |
| photo, PNG rows (1573 KB) | level 9 | **otf-compress** | safe Rust | 761580 | 8 | 1889 |
| photo, PNG rows (1573 KB) | level 9 | liblz4 | C | 756729 | 9 | 3136 |
| photo, PNG rows (1573 KB) | level 12 | **otf-compress** | safe Rust | 756141 | 3 | 1920 |
| photo, PNG rows (1573 KB) | level 12 | liblz4 | C | 736074 | 5 | 3187 |
| screenshot, PNG rows (12382 KB) | level 1 | **otf-compress** | safe Rust | 506088 | 3181 | 7783 |
| screenshot, PNG rows (12382 KB) | level 1 | liblz4 | C | 506088 | 3701 | 8738 |
| screenshot, PNG rows (12382 KB) | level 1 | lz4_flex | safe Rust | 506273 | 3034 | 2396 |
| screenshot, PNG rows (12382 KB) | level 9 | **otf-compress** | safe Rust | 450758 | 78 | 8199 |
| screenshot, PNG rows (12382 KB) | level 9 | liblz4 | C | 429320 | 65 | 8878 |
| screenshot, PNG rows (12382 KB) | level 12 | **otf-compress** | safe Rust | 436399 | 1 | 9041 |
| screenshot, PNG rows (12382 KB) | level 12 | liblz4 | C | 426008 | 10 | 9046 |

### LZW (TIFF dialect)

No common C library offers LZW on its own; decoders decode `weezl`'s stream.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | — | weezl | safe Rust | 76972 | 66 | 181 |
| alice29.txt (152 KB) | — | **otf-compress** | safe Rust | 76829 | 98 | 376 |
| lcet10.txt (426 KB) | — | weezl | safe Rust | 218379 | 66 | 181 |
| lcet10.txt (426 KB) | — | **otf-compress** | safe Rust | 218261 | 98 | 368 |
| plrabn12.txt (481 KB) | — | weezl | safe Rust | 254350 | 64 | 181 |
| plrabn12.txt (481 KB) | — | **otf-compress** | safe Rust | 254205 | 99 | 359 |
| mapsdatazrh (285 KB) | — | weezl | safe Rust | 282459 | 56 | 125 |
| mapsdatazrh (285 KB) | — | **otf-compress** | safe Rust | 282161 | 76 | 192 |
| card, PNG rows (3024 KB) | — | weezl | safe Rust | 109672 | 190 | 712 |
| card, PNG rows (3024 KB) | — | **otf-compress** | safe Rust | 109786 | 280 | 3221 |
| photo, PNG rows (1573 KB) | — | weezl | safe Rust | 698828 | 66 | 198 |
| photo, PNG rows (1573 KB) | — | **otf-compress** | safe Rust | 698652 | 115 | 426 |
| screenshot, PNG rows (12382 KB) | — | weezl | safe Rust | 545027 | 193 | 1114 |
| screenshot, PNG rows (12382 KB) | — | **otf-compress** | safe Rust | 544716 | 262 | 3307 |
