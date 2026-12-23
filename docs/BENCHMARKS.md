# Benchmarks

**Measured:** 2026-12-24 · Intel Core i7-8700K @ 3.70 GHz, one thread ·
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
encoding speed are each encoder's own. Speeds are uncompressed MB/s, median
of repeated runs. Regenerate with `tsr bench` (after
`conformance/fetch-vectors.sh`), which prints the result tables.

| Implementation | Version | Kind |
|---|---|---|
| zlib | via `flate2` 1.1.11, `libz-sys` 1.1.33 | C |
| libzstd | 1.6.0, via `zstd-sys` 2.2.0 | C |
| Google Brotli | 1.2.1, via `brotlic` 0.8.4 | C |
| `miniz_oxide` | 0.9.1 (flate2's default backend) | safe Rust |
| `zlib-rs` | 0.6.9 (a port of zlib-ng) | Rust, `unsafe` + SIMD |
| `ruzstd` | 0.9.1 | Rust, some `unsafe` |
| Dropbox `brotli` | 9.1.3 (which ours wraps) | safe Rust in the build used |
| `weezl` | 0.1.12 | safe Rust |
| `snap` | 1.1.2 | Rust, `unsafe` |
| liblz4 | 1.10.0, via `lz4` 1.28.1, `lz4-sys` 1.11.1 | C |
| `lz4_flex` | 0.11.7, default (safe) features | safe Rust |

Inputs are classic corpus files shipped with Google's Brotli test vectors
(three texts and a binary map tile) and three images as a PNG encoder hands
them to deflate, filtered RGBA rows: a 1200×630 card, a photograph and a
screenshot. Brotli runs on the first four only.

## Summary

Ratios are ours ÷ theirs across the inputs and settings below: above 1 is
better for speed, below 1 is better for size.

| Format | Against | Size | Encode speed | Decode speed |
|---|---|---|---|---|
| Zstandard | libzstd (C) | 0.92–1.08 | 0.12–3.91 | 0.30–1.78 |
| Zstandard | `ruzstd` (Rust, some `unsafe`) | 0.44–0.90 | 0.92–2.03 | 1.78–15.44 |
| zlib | zlib (C) | 0.82–1.00 | 1.13–4.50 | 1.34–4.01 |
| zlib | `miniz_oxide` (safe Rust) | 0.75–1.00 | 0.69–2.55 | 1.10–1.82 |
| zlib | `zlib-rs` (Rust, `unsafe` + SIMD) | 0.67–1.04 | 0.53–2.74 | 0.52–0.98 |
| LZW | `weezl` (safe Rust) | 1.00–1.00 | 1.36–1.73 | 1.58–4.57 |
| Snappy | `snap` (Rust, `unsafe`) | 0.95–1.00 | 0.61–1.03 | 0.49–1.23 |
| LZ4 | liblz4 (C) | 1.00–1.11 | 0.17–1.39 | 0.34–1.29 |
| LZ4 | `lz4_flex` (safe Rust) | 1.00–1.00 | 0.69–1.20 | 1.02–2.25 |

## The 0.4 optimization pass

0.3's code (at `aa3d8c5`) and 0.4's, run in turn, section by section, on one
core. Ratios are after ÷ before; sizes changed only for deflate.

| What | Range | Median |
|---|---|---|
| zlib encoding, levels 1–9 | 1.46–3.83 | 2.60 |
| zlib decoding | 1.81–5.41 | 2.69 |
| Zstandard decoding | 1.00–13.57 | 2.02 |
| LZW decoding | 2.11–6.86 | 2.93 |
| Snappy decoding | 1.61–2.66 | 2.28 |
| LZ4 decoding | 0.62–2.20 | 1.40 |

The clock moved during the Zstandard, Snappy and LZ4 runs: encoders nobody
changed came out anywhere from half to twice their speed. Trust the
comparisons between implementations in those tables more than the MB/s, and
the medians above more than the ranges.

**Targets met.** Deflate output is no larger than `miniz_oxide`'s or 0.3's on
any input at any level, and decodes faster than `miniz_oxide` everywhere, as
LZW does than `weezl`, LZ4 than `lz4_flex`, and Zstandard than `ruzstd`.

**Targets missed, or given up:**

- **Deflate level 1 on the map tile** encodes at 0.67× `miniz_oxide`'s speed.
  Its level 1 looks at one candidate per position and ours at two, which costs
  most where little matches, and makes this output 6% smaller.
- **Deflate level 1 on the card** is level with `miniz_oxide` (0.97–0.99×),
  with output 25% smaller.
- **Zstandard decoding** is still about half libzstd's speed on most inputs.
  What is left is mostly sequence execution, where libzstd copies without
  bounds checks and uses BMI2 instructions, chosen at run time.
- **Snappy decoding** is mostly at 0.7–0.9× `snap`'s speed, which uses
  `unsafe`. No target was set.
- **LZ4 decoding of the screenshot** is slower than 0.3's, 4.7 against
  7.5 GB/s at level 1, though still twice `lz4_flex`'s. It is nearly all long
  matches, and the new decoder is built around short ones.

## Results

### zlib

Decoders decode C zlib's stream at each level.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | level 1 | zlib | C | 65136 | 95 | 269 |
| alice29.txt (152 KB) | level 1 | **otf-compress** | safe Rust | 59652 | 138 | 519 |
| alice29.txt (152 KB) | level 1 | miniz_oxide | safe Rust | 76476 | 125 | 285 |
| alice29.txt (152 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 84234 | 238 | 671 |
| alice29.txt (152 KB) | level 6 | zlib | C | 54404 | 25 | 282 |
| alice29.txt (152 KB) | level 6 | **otf-compress** | safe Rust | 54071 | 41 | 594 |
| alice29.txt (152 KB) | level 6 | miniz_oxide | safe Rust | 54446 | 23 | 355 |
| alice29.txt (152 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 54643 | 55 | 736 |
| alice29.txt (152 KB) | level 9 | zlib | C | 54170 | 14 | 277 |
| alice29.txt (152 KB) | level 9 | **otf-compress** | safe Rust | 53507 | 18 | 370 |
| alice29.txt (152 KB) | level 9 | miniz_oxide | safe Rust | 54223 | 13 | 221 |
| alice29.txt (152 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 54226 | 21 | 437 |
| lcet10.txt (426 KB) | level 1 | zlib | C | 174130 | 69 | 196 |
| lcet10.txt (426 KB) | level 1 | **otf-compress** | safe Rust | 158816 | 100 | 342 |
| lcet10.txt (426 KB) | level 1 | miniz_oxide | safe Rust | 208646 | 89 | 190 |
| lcet10.txt (426 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 224097 | 181 | 374 |
| lcet10.txt (426 KB) | level 6 | zlib | C | 144904 | 19 | 215 |
| lcet10.txt (426 KB) | level 6 | **otf-compress** | safe Rust | 144044 | 32 | 393 |
| lcet10.txt (426 KB) | level 6 | miniz_oxide | safe Rust | 144914 | 20 | 232 |
| lcet10.txt (426 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 145651 | 42 | 457 |
| lcet10.txt (426 KB) | level 9 | zlib | C | 144439 | 15 | 216 |
| lcet10.txt (426 KB) | level 9 | **otf-compress** | safe Rust | 142376 | 25 | 400 |
| lcet10.txt (426 KB) | level 9 | miniz_oxide | safe Rust | 144444 | 21 | 362 |
| lcet10.txt (426 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 144381 | 29 | 774 |
| plrabn12.txt (481 KB) | level 1 | zlib | C | 228889 | 89 | 249 |
| plrabn12.txt (481 KB) | level 1 | **otf-compress** | safe Rust | 210343 | 128 | 494 |
| plrabn12.txt (481 KB) | level 1 | miniz_oxide | safe Rust | 264555 | 112 | 272 |
| plrabn12.txt (481 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 301326 | 203 | 608 |
| plrabn12.txt (481 KB) | level 6 | zlib | C | 195261 | 17 | 236 |
| plrabn12.txt (481 KB) | level 6 | **otf-compress** | safe Rust | 193786 | 33 | 517 |
| plrabn12.txt (481 KB) | level 6 | miniz_oxide | safe Rust | 195423 | 16 | 321 |
| plrabn12.txt (481 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 196122 | 49 | 622 |
| plrabn12.txt (481 KB) | level 9 | zlib | C | 194332 | 11 | 246 |
| plrabn12.txt (481 KB) | level 9 | **otf-compress** | safe Rust | 192010 | 21 | 490 |
| plrabn12.txt (481 KB) | level 9 | miniz_oxide | safe Rust | 194466 | 10 | 315 |
| plrabn12.txt (481 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 194775 | 22 | 625 |
| mapsdatazrh (285 KB) | level 1 | zlib | C | 188101 | 68 | 288 |
| mapsdatazrh (285 KB) | level 1 | **otf-compress** | safe Rust | 184142 | 118 | 403 |
| mapsdatazrh (285 KB) | level 1 | miniz_oxide | safe Rust | 196898 | 170 | 328 |
| mapsdatazrh (285 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 202410 | 163 | 478 |
| mapsdatazrh (285 KB) | level 6 | zlib | C | 180301 | 44 | 307 |
| mapsdatazrh (285 KB) | level 6 | **otf-compress** | safe Rust | 179680 | 53 | 443 |
| mapsdatazrh (285 KB) | level 6 | miniz_oxide | safe Rust | 180220 | 38 | 378 |
| mapsdatazrh (285 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 180546 | 64 | 562 |
| mapsdatazrh (285 KB) | level 9 | zlib | C | 179975 | 38 | 318 |
| mapsdatazrh (285 KB) | level 9 | **otf-compress** | safe Rust | 179352 | 43 | 445 |
| mapsdatazrh (285 KB) | level 9 | miniz_oxide | safe Rust | 180049 | 35 | 380 |
| mapsdatazrh (285 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 180388 | 49 | 565 |
| card, PNG rows (3024 KB) | level 1 | zlib | C | 152470 | 408 | 1107 |
| card, PNG rows (3024 KB) | level 1 | **otf-compress** | safe Rust | 125023 | 902 | 2224 |
| card, PNG rows (3024 KB) | level 1 | miniz_oxide | safe Rust | 166367 | 914 | 1567 |
| card, PNG rows (3024 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 182316 | 1521 | 2427 |
| card, PNG rows (3024 KB) | level 6 | zlib | C | 116638 | 162 | 922 |
| card, PNG rows (3024 KB) | level 6 | **otf-compress** | safe Rust | 112334 | 222 | 2629 |
| card, PNG rows (3024 KB) | level 6 | miniz_oxide | safe Rust | 114159 | 190 | 2052 |
| card, PNG rows (3024 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 113177 | 274 | 3397 |
| card, PNG rows (3024 KB) | level 9 | zlib | C | 112651 | 20 | 1030 |
| card, PNG rows (3024 KB) | level 9 | **otf-compress** | safe Rust | 111405 | 90 | 2799 |
| card, PNG rows (3024 KB) | level 9 | miniz_oxide | safe Rust | 114304 | 80 | 2215 |
| card, PNG rows (3024 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 107455 | 51 | 3604 |
| photo, PNG rows (1573 KB) | level 1 | zlib | C | 712495 | 91 | 272 |
| photo, PNG rows (1573 KB) | level 1 | **otf-compress** | safe Rust | 672024 | 147 | 418 |
| photo, PNG rows (1573 KB) | level 1 | miniz_oxide | safe Rust | 779030 | 113 | 263 |
| photo, PNG rows (1573 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 1004420 | 222 | 541 |
| photo, PNG rows (1573 KB) | level 6 | zlib | C | 640212 | 12 | 267 |
| photo, PNG rows (1573 KB) | level 6 | **otf-compress** | safe Rust | 633896 | 28 | 494 |
| photo, PNG rows (1573 KB) | level 6 | miniz_oxide | safe Rust | 640781 | 11 | 318 |
| photo, PNG rows (1573 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 640508 | 36 | 572 |
| photo, PNG rows (1573 KB) | level 9 | zlib | C | 631348 | 4 | 262 |
| photo, PNG rows (1573 KB) | level 9 | **otf-compress** | safe Rust | 625562 | 13 | 499 |
| photo, PNG rows (1573 KB) | level 9 | miniz_oxide | safe Rust | 633371 | 6 | 321 |
| photo, PNG rows (1573 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 631964 | 10 | 580 |
| screenshot, PNG rows (12382 KB) | level 1 | zlib | C | 460824 | 461 | 1521 |
| screenshot, PNG rows (12382 KB) | level 1 | **otf-compress** | safe Rust | 390659 | 1022 | 2815 |
| screenshot, PNG rows (12382 KB) | level 1 | miniz_oxide | safe Rust | 477419 | 1026 | 2189 |
| screenshot, PNG rows (12382 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 527947 | 1929 | 2878 |
| screenshot, PNG rows (12382 KB) | level 6 | zlib | C | 386178 | 202 | 757 |
| screenshot, PNG rows (12382 KB) | level 6 | **otf-compress** | safe Rust | 375690 | 316 | 3025 |
| screenshot, PNG rows (12382 KB) | level 6 | miniz_oxide | safe Rust | 377737 | 227 | 2380 |
| screenshot, PNG rows (12382 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 377577 | 537 | 3390 |
| screenshot, PNG rows (12382 KB) | level 9 | zlib | C | 377483 | 36 | 782 |
| screenshot, PNG rows (12382 KB) | level 9 | **otf-compress** | safe Rust | 376334 | 145 | 3135 |
| screenshot, PNG rows (12382 KB) | level 9 | miniz_oxide | safe Rust | 380028 | 72 | 2577 |
| screenshot, PNG rows (12382 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 376422 | 53 | 3523 |

### zlib, every level

Encoding only, ours beside `miniz_oxide`: the levels the table above leaves out too.

| Input | Level | Size | `miniz_oxide` size | Encode MB/s | `miniz_oxide` encode MB/s |
|---|---|---|---|---|---|
| alice29.txt (152 KB) | 1 | 59652 | 76476 | 143 | 127 |
| alice29.txt (152 KB) | 2 | 58329 | 62771 | 118 | 98 |
| alice29.txt (152 KB) | 3 | 55965 | 57168 | 71 | 59 |
| alice29.txt (152 KB) | 4 | 55185 | 56832 | 62 | 50 |
| alice29.txt (152 KB) | 5 | 54552 | 55702 | 50 | 39 |
| alice29.txt (152 KB) | 6 | 54071 | 54446 | 39 | 24 |
| alice29.txt (152 KB) | 7 | 53646 | 54289 | 30 | 20 |
| alice29.txt (152 KB) | 8 | 53553 | 54227 | 25 | 18 |
| alice29.txt (152 KB) | 9 | 53507 | 54223 | 23 | 17 |
| lcet10.txt (426 KB) | 1 | 158816 | 208646 | 149 | 128 |
| lcet10.txt (426 KB) | 2 | 154723 | 167335 | 121 | 100 |
| lcet10.txt (426 KB) | 3 | 148212 | 151103 | 75 | 59 |
| lcet10.txt (426 KB) | 4 | 146273 | 150041 | 63 | 53 |
| lcet10.txt (426 KB) | 5 | 144876 | 147381 | 52 | 40 |
| lcet10.txt (426 KB) | 6 | 144044 | 144914 | 41 | 24 |
| lcet10.txt (426 KB) | 7 | 142716 | 144568 | 32 | 22 |
| lcet10.txt (426 KB) | 8 | 142483 | 144455 | 29 | 20 |
| lcet10.txt (426 KB) | 9 | 142376 | 144444 | 26 | 20 |
| plrabn12.txt (481 KB) | 1 | 210343 | 264555 | 126 | 108 |
| plrabn12.txt (481 KB) | 2 | 206411 | 223730 | 107 | 86 |
| plrabn12.txt (481 KB) | 3 | 199902 | 204831 | 64 | 50 |
| plrabn12.txt (481 KB) | 4 | 197382 | 203951 | 55 | 43 |
| plrabn12.txt (481 KB) | 5 | 195382 | 199786 | 45 | 31 |
| plrabn12.txt (481 KB) | 6 | 193786 | 195423 | 35 | 18 |
| plrabn12.txt (481 KB) | 7 | 192443 | 194802 | 27 | 15 |
| plrabn12.txt (481 KB) | 8 | 192114 | 194549 | 24 | 13 |
| plrabn12.txt (481 KB) | 9 | 192010 | 194466 | 22 | 12 |
| mapsdatazrh (285 KB) | 1 | 184142 | 196898 | 117 | 174 |
| mapsdatazrh (285 KB) | 2 | 182217 | 183600 | 113 | 58 |
| mapsdatazrh (285 KB) | 3 | 180502 | 182070 | 63 | 51 |
| mapsdatazrh (285 KB) | 4 | 180137 | 180985 | 59 | 48 |
| mapsdatazrh (285 KB) | 5 | 179873 | 180681 | 57 | 45 |
| mapsdatazrh (285 KB) | 6 | 179680 | 180220 | 53 | 39 |
| mapsdatazrh (285 KB) | 7 | 179432 | 180093 | 48 | 38 |
| mapsdatazrh (285 KB) | 8 | 179351 | 180053 | 45 | 36 |
| mapsdatazrh (285 KB) | 9 | 179352 | 180049 | 43 | 35 |
| card, PNG rows (3024 KB) | 1 | 125023 | 166367 | 903 | 930 |
| card, PNG rows (3024 KB) | 2 | 122365 | 126846 | 607 | 391 |
| card, PNG rows (3024 KB) | 3 | 117157 | 119569 | 345 | 331 |
| card, PNG rows (3024 KB) | 4 | 115665 | 118988 | 318 | 309 |
| card, PNG rows (3024 KB) | 5 | 113835 | 116593 | 284 | 279 |
| card, PNG rows (3024 KB) | 6 | 112334 | 114159 | 223 | 192 |
| card, PNG rows (3024 KB) | 7 | 111577 | 113963 | 169 | 147 |
| card, PNG rows (3024 KB) | 8 | 111285 | 114305 | 128 | 103 |
| card, PNG rows (3024 KB) | 9 | 111405 | 114304 | 88 | 79 |
| photo, PNG rows (1573 KB) | 1 | 672024 | 779030 | 145 | 112 |
| photo, PNG rows (1573 KB) | 2 | 667284 | 693718 | 113 | 92 |
| photo, PNG rows (1573 KB) | 3 | 656509 | 672588 | 65 | 49 |
| photo, PNG rows (1573 KB) | 4 | 648788 | 667242 | 54 | 42 |
| photo, PNG rows (1573 KB) | 5 | 641339 | 657241 | 40 | 29 |
| photo, PNG rows (1573 KB) | 6 | 633896 | 640781 | 28 | 12 |
| photo, PNG rows (1573 KB) | 7 | 628700 | 636159 | 20 | 8 |
| photo, PNG rows (1573 KB) | 8 | 626578 | 633992 | 16 | 6 |
| photo, PNG rows (1573 KB) | 9 | 625562 | 633371 | 13 | 6 |
| screenshot, PNG rows (12382 KB) | 1 | 390659 | 477419 | 1075 | 1016 |
| screenshot, PNG rows (12382 KB) | 2 | 381979 | 388866 | 901 | 421 |
| screenshot, PNG rows (12382 KB) | 3 | 375659 | 389082 | 392 | 370 |
| screenshot, PNG rows (12382 KB) | 4 | 375707 | 376411 | 372 | 353 |
| screenshot, PNG rows (12382 KB) | 5 | 375998 | 376829 | 341 | 335 |
| screenshot, PNG rows (12382 KB) | 6 | 375690 | 377737 | 319 | 219 |
| screenshot, PNG rows (12382 KB) | 7 | 375613 | 377818 | 267 | 159 |
| screenshot, PNG rows (12382 KB) | 8 | 375900 | 380552 | 209 | 99 |
| screenshot, PNG rows (12382 KB) | 9 | 376334 | 380028 | 143 | 70 |

### Zstandard

Decoders decode libzstd's stream at each level. `ruzstd`'s encoder implements only its fastest level (about zstd's level 1), so it has no encoding figures at other levels.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | level 1 | libzstd | C | 59657 | 161 | 550 |
| alice29.txt (152 KB) | level 1 | **otf-compress** | safe Rust | 60969 | 35 | 296 |
| alice29.txt (152 KB) | level 1 | ruzstd | Rust, some `unsafe` | 70657 | 33 | 115 |
| alice29.txt (152 KB) | level 3 | libzstd | C | 56970 | 113 | 439 |
| alice29.txt (152 KB) | level 3 | **otf-compress** | safe Rust | 56878 | 31 | 245 |
| alice29.txt (152 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 109 |
| alice29.txt (152 KB) | level 9 | libzstd | C | 52188 | 27 | 506 |
| alice29.txt (152 KB) | level 9 | **otf-compress** | safe Rust | 52480 | 9 | 304 |
| alice29.txt (152 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 123 |
| alice29.txt (152 KB) | level 19 | libzstd | C | 49211 | 2 | 471 |
| alice29.txt (152 KB) | level 19 | **otf-compress** | safe Rust | 52228 | 6 | 259 |
| alice29.txt (152 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 121 |
| lcet10.txt (426 KB) | level 1 | libzstd | C | 158520 | 177 | 676 |
| lcet10.txt (426 KB) | level 1 | **otf-compress** | safe Rust | 158843 | 38 | 351 |
| lcet10.txt (426 KB) | level 1 | ruzstd | Rust, some `unsafe` | 191078 | 40 | 125 |
| lcet10.txt (426 KB) | level 3 | libzstd | C | 141024 | 131 | 548 |
| lcet10.txt (426 KB) | level 3 | **otf-compress** | safe Rust | 145749 | 30 | 297 |
| lcet10.txt (426 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 134 |
| lcet10.txt (426 KB) | level 9 | libzstd | C | 130048 | 31 | 598 |
| lcet10.txt (426 KB) | level 9 | **otf-compress** | safe Rust | 130884 | 6 | 336 |
| lcet10.txt (426 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 137 |
| lcet10.txt (426 KB) | level 19 | libzstd | C | 121336 | 2 | 535 |
| lcet10.txt (426 KB) | level 19 | **otf-compress** | safe Rust | 129681 | 3 | 300 |
| lcet10.txt (426 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 137 |
| plrabn12.txt (481 KB) | level 1 | libzstd | C | 217841 | 162 | 699 |
| plrabn12.txt (481 KB) | level 1 | **otf-compress** | safe Rust | 211619 | 35 | 329 |
| plrabn12.txt (481 KB) | level 1 | ruzstd | Rust, some `unsafe` | 245837 | 29 | 171 |
| plrabn12.txt (481 KB) | level 3 | libzstd | C | 191684 | 98 | 451 |
| plrabn12.txt (481 KB) | level 3 | **otf-compress** | safe Rust | 199073 | 25 | 249 |
| plrabn12.txt (481 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 96 |
| plrabn12.txt (481 KB) | level 9 | libzstd | C | 179363 | 40 | 483 |
| plrabn12.txt (481 KB) | level 9 | **otf-compress** | safe Rust | 180957 | 7 | 481 |
| plrabn12.txt (481 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 186 |
| plrabn12.txt (481 KB) | level 19 | libzstd | C | 167438 | 3 | 853 |
| plrabn12.txt (481 KB) | level 19 | **otf-compress** | safe Rust | 178753 | 3 | 455 |
| plrabn12.txt (481 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 181 |
| mapsdatazrh (285 KB) | level 1 | libzstd | C | 181194 | 356 | 1216 |
| mapsdatazrh (285 KB) | level 1 | **otf-compress** | safe Rust | 175198 | 44 | 585 |
| mapsdatazrh (285 KB) | level 1 | ruzstd | Rust, some `unsafe` | 194430 | 48 | 216 |
| mapsdatazrh (285 KB) | level 3 | libzstd | C | 174049 | 232 | 1165 |
| mapsdatazrh (285 KB) | level 3 | **otf-compress** | safe Rust | 173370 | 36 | 567 |
| mapsdatazrh (285 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 224 |
| mapsdatazrh (285 KB) | level 9 | libzstd | C | 170656 | 69 | 1267 |
| mapsdatazrh (285 KB) | level 9 | **otf-compress** | safe Rust | 170311 | 19 | 621 |
| mapsdatazrh (285 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 228 |
| mapsdatazrh (285 KB) | level 19 | libzstd | C | 167485 | 4 | 1037 |
| mapsdatazrh (285 KB) | level 19 | **otf-compress** | safe Rust | 170249 | 8 | 311 |
| mapsdatazrh (285 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 116 |
| card, PNG rows (3024 KB) | level 1 | libzstd | C | 122725 | 829 | 1833 |
| card, PNG rows (3024 KB) | level 1 | **otf-compress** | safe Rust | 123985 | 156 | 1089 |
| card, PNG rows (3024 KB) | level 1 | ruzstd | Rust, some `unsafe` | 278206 | 77 | 340 |
| card, PNG rows (3024 KB) | level 3 | libzstd | C | 121623 | 1130 | 1646 |
| card, PNG rows (3024 KB) | level 3 | **otf-compress** | safe Rust | 117898 | 181 | 1862 |
| card, PNG rows (3024 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 395 |
| card, PNG rows (3024 KB) | level 9 | libzstd | C | 106517 | 129 | 2741 |
| card, PNG rows (3024 KB) | level 9 | **otf-compress** | safe Rust | 106221 | 42 | 1782 |
| card, PNG rows (3024 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 236 |
| card, PNG rows (3024 KB) | level 19 | libzstd | C | 96042 | 5 | 1618 |
| card, PNG rows (3024 KB) | level 19 | **otf-compress** | safe Rust | 103569 | 16 | 2873 |
| card, PNG rows (3024 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 880 |
| photo, PNG rows (1573 KB) | level 1 | libzstd | C | 651521 | 287 | 1121 |
| photo, PNG rows (1573 KB) | level 1 | **otf-compress** | safe Rust | 673151 | 59 | 535 |
| photo, PNG rows (1573 KB) | level 1 | ruzstd | Rust, some `unsafe` | 821034 | 60 | 192 |
| photo, PNG rows (1573 KB) | level 3 | libzstd | C | 649433 | 155 | 858 |
| photo, PNG rows (1573 KB) | level 3 | **otf-compress** | safe Rust | 662996 | 51 | 470 |
| photo, PNG rows (1573 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 132 |
| photo, PNG rows (1573 KB) | level 9 | libzstd | C | 614892 | 24 | 578 |
| photo, PNG rows (1573 KB) | level 9 | **otf-compress** | safe Rust | 622306 | 6 | 338 |
| photo, PNG rows (1573 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 190 |
| photo, PNG rows (1573 KB) | level 19 | libzstd | C | 571241 | 4 | 933 |
| photo, PNG rows (1573 KB) | level 19 | **otf-compress** | safe Rust | 607893 | 1 | 490 |
| photo, PNG rows (1573 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 186 |
| screenshot, PNG rows (12382 KB) | level 1 | libzstd | C | 305207 | 2452 | 5716 |
| screenshot, PNG rows (12382 KB) | level 1 | **otf-compress** | safe Rust | 279393 | 344 | 3991 |
| screenshot, PNG rows (12382 KB) | level 1 | ruzstd | Rust, some `unsafe` | 639058 | 173 | 871 |
| screenshot, PNG rows (12382 KB) | level 3 | libzstd | C | 209277 | 2458 | 6198 |
| screenshot, PNG rows (12382 KB) | level 3 | **otf-compress** | safe Rust | 198546 | 337 | 4451 |
| screenshot, PNG rows (12382 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 966 |
| screenshot, PNG rows (12382 KB) | level 9 | libzstd | C | 155502 | 467 | 7169 |
| screenshot, PNG rows (12382 KB) | level 9 | **otf-compress** | safe Rust | 148449 | 254 | 5928 |
| screenshot, PNG rows (12382 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 384 |
| screenshot, PNG rows (12382 KB) | level 19 | libzstd | C | 137149 | 22 | 7782 |
| screenshot, PNG rows (12382 KB) | level 19 | **otf-compress** | safe Rust | 138536 | 86 | 6161 |
| screenshot, PNG rows (12382 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 1185 |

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

Decoders decode Google's C Brotli stream at each quality (window 22). Ours wraps Dropbox's Rust port, so those two rows are a check that the wrapper costs nothing.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | quality 5 | Google brotli | C | 52809 | 40 | 436 |
| alice29.txt (152 KB) | quality 5 | **otf-compress** | safe Rust | 52808 | 30 | 447 |
| alice29.txt (152 KB) | quality 5 | brotli (Dropbox) | safe Rust | 52808 | 29 | 421 |
| alice29.txt (152 KB) | quality 11 | Google brotli | C | 46487 | 1 | 372 |
| alice29.txt (152 KB) | quality 11 | **otf-compress** | safe Rust | 46493 | 1 | 384 |
| alice29.txt (152 KB) | quality 11 | brotli (Dropbox) | safe Rust | 46493 | 1 | 373 |
| lcet10.txt (426 KB) | quality 5 | Google brotli | C | 133991 | 42 | 499 |
| lcet10.txt (426 KB) | quality 5 | **otf-compress** | safe Rust | 133997 | 30 | 482 |
| lcet10.txt (426 KB) | quality 5 | brotli (Dropbox) | safe Rust | 133997 | 30 | 477 |
| lcet10.txt (426 KB) | quality 11 | Google brotli | C | 113416 | 1 | 426 |
| lcet10.txt (426 KB) | quality 11 | **otf-compress** | safe Rust | 113445 | 1 | 446 |
| lcet10.txt (426 KB) | quality 11 | brotli (Dropbox) | safe Rust | 113445 | 1 | 429 |
| plrabn12.txt (481 KB) | quality 5 | Google brotli | C | 186038 | 34 | 416 |
| plrabn12.txt (481 KB) | quality 5 | **otf-compress** | safe Rust | 186038 | 26 | 436 |
| plrabn12.txt (481 KB) | quality 5 | brotli (Dropbox) | safe Rust | 186038 | 26 | 409 |
| plrabn12.txt (481 KB) | quality 11 | Google brotli | C | 163267 | 1 | 379 |
| plrabn12.txt (481 KB) | quality 11 | **otf-compress** | safe Rust | 163158 | 1 | 405 |
| plrabn12.txt (481 KB) | quality 11 | brotli (Dropbox) | safe Rust | 163158 | 1 | 387 |
| mapsdatazrh (285 KB) | quality 5 | Google brotli | C | 167912 | 60 | 313 |
| mapsdatazrh (285 KB) | quality 5 | **otf-compress** | safe Rust | 167913 | 36 | 309 |
| mapsdatazrh (285 KB) | quality 5 | brotli (Dropbox) | safe Rust | 167913 | 36 | 283 |
| mapsdatazrh (285 KB) | quality 11 | Google brotli | C | 159339 | 1 | 211 |
| mapsdatazrh (285 KB) | quality 11 | **otf-compress** | safe Rust | 159647 | 1 | 242 |
| mapsdatazrh (285 KB) | quality 11 | brotli (Dropbox) | safe Rust | 159647 | 1 | 232 |

### Snappy (raw)

Decoders decode our stream, which is byte for byte libsnappy's (C++), as `tests/reference_snappy.rs` checks; `snap` is the main Rust implementation.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | — | **otf-compress** | safe Rust | 86727 | 319 | 887 |
| alice29.txt (152 KB) | — | snap | Rust, `unsafe` | 88034 | 375 | 1186 |
| lcet10.txt (426 KB) | — | **otf-compress** | safe Rust | 231733 | 338 | 936 |
| lcet10.txt (426 KB) | — | snap | Rust, `unsafe` | 234661 | 389 | 1253 |
| plrabn12.txt (481 KB) | — | **otf-compress** | safe Rust | 314741 | 196 | 500 |
| plrabn12.txt (481 KB) | — | snap | Rust, `unsafe` | 319267 | 322 | 1013 |
| mapsdatazrh (285 KB) | — | **otf-compress** | safe Rust | 224966 | 917 | 3461 |
| mapsdatazrh (285 KB) | — | snap | Rust, `unsafe` | 226506 | 1189 | 4053 |
| card, PNG rows (3024 KB) | — | **otf-compress** | safe Rust | 265652 | 2242 | 2556 |
| card, PNG rows (3024 KB) | — | snap | Rust, `unsafe` | 266532 | 2183 | 2840 |
| photo, PNG rows (1573 KB) | — | **otf-compress** | safe Rust | 968884 | 303 | 691 |
| photo, PNG rows (1573 KB) | — | snap | Rust, `unsafe` | 1017861 | 346 | 1023 |
| screenshot, PNG rows (12382 KB) | — | **otf-compress** | safe Rust | 960320 | 3133 | 3706 |
| screenshot, PNG rows (12382 KB) | — | snap | Rust, `unsafe` | 961048 | 3194 | 3004 |

### LZ4 (block)

Decoders decode our block. At level 1 it is byte for byte liblz4's `LZ4_compress_default`; higher levels are liblz4's high compression against our hash-chain search. liblz4 is the C reference (1.10, through the `lz4` crate); `lz4_flex` is the main Rust implementation, in its default safe mode, which has one level.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | level 1 | **otf-compress** | safe Rust | 88699 | 277 | 2215 |
| alice29.txt (152 KB) | level 1 | liblz4 | C | 88699 | 456 | 3679 |
| alice29.txt (152 KB) | level 1 | lz4_flex | safe Rust | 88687 | 323 | 2037 |
| alice29.txt (152 KB) | level 9 | **otf-compress** | safe Rust | 64682 | 18 | 1997 |
| alice29.txt (152 KB) | level 9 | liblz4 | C | 63673 | 29 | 3331 |
| alice29.txt (152 KB) | level 12 | **otf-compress** | safe Rust | 64636 | 16 | 2003 |
| alice29.txt (152 KB) | level 12 | liblz4 | C | 62953 | 15 | 3330 |
| lcet10.txt (426 KB) | level 1 | **otf-compress** | safe Rust | 233213 | 282 | 2206 |
| lcet10.txt (426 KB) | level 1 | liblz4 | C | 233213 | 456 | 3649 |
| lcet10.txt (426 KB) | level 1 | lz4_flex | safe Rust | 233284 | 328 | 2017 |
| lcet10.txt (426 KB) | level 9 | **otf-compress** | safe Rust | 168657 | 20 | 2056 |
| lcet10.txt (426 KB) | level 9 | liblz4 | C | 165788 | 30 | 3377 |
| lcet10.txt (426 KB) | level 12 | **otf-compress** | safe Rust | 168507 | 17 | 2061 |
| lcet10.txt (426 KB) | level 12 | liblz4 | C | 164123 | 15 | 3404 |
| plrabn12.txt (481 KB) | level 1 | **otf-compress** | safe Rust | 325589 | 246 | 2037 |
| plrabn12.txt (481 KB) | level 1 | liblz4 | C | 325589 | 432 | 3523 |
| plrabn12.txt (481 KB) | level 1 | lz4_flex | safe Rust | 325565 | 299 | 1994 |
| plrabn12.txt (481 KB) | level 9 | **otf-compress** | safe Rust | 230882 | 15 | 1777 |
| plrabn12.txt (481 KB) | level 9 | liblz4 | C | 227457 | 20 | 3063 |
| plrabn12.txt (481 KB) | level 12 | **otf-compress** | safe Rust | 230703 | 14 | 1834 |
| plrabn12.txt (481 KB) | level 12 | liblz4 | C | 224655 | 13 | 3073 |
| mapsdatazrh (285 KB) | level 1 | **otf-compress** | safe Rust | 205715 | 402 | 3377 |
| mapsdatazrh (285 KB) | level 1 | liblz4 | C | 205715 | 864 | 5387 |
| mapsdatazrh (285 KB) | level 1 | lz4_flex | safe Rust | 206608 | 584 | 3312 |
| mapsdatazrh (285 KB) | level 9 | **otf-compress** | safe Rust | 181972 | 35 | 3246 |
| mapsdatazrh (285 KB) | level 9 | liblz4 | C | 181636 | 57 | 5388 |
| mapsdatazrh (285 KB) | level 12 | **otf-compress** | safe Rust | 181946 | 34 | 3259 |
| mapsdatazrh (285 KB) | level 12 | liblz4 | C | 181504 | 30 | 5381 |
| card, PNG rows (3024 KB) | level 1 | **otf-compress** | safe Rust | 182904 | 2362 | 4302 |
| card, PNG rows (3024 KB) | level 1 | liblz4 | C | 182904 | 2688 | 5440 |
| card, PNG rows (3024 KB) | level 1 | lz4_flex | safe Rust | 182930 | 2256 | 2174 |
| card, PNG rows (3024 KB) | level 9 | **otf-compress** | safe Rust | 138144 | 43 | 5647 |
| card, PNG rows (3024 KB) | level 9 | liblz4 | C | 124200 | 31 | 7408 |
| card, PNG rows (3024 KB) | level 12 | **otf-compress** | safe Rust | 128704 | 1 | 6675 |
| card, PNG rows (3024 KB) | level 12 | liblz4 | C | 119724 | 5 | 8021 |
| photo, PNG rows (1573 KB) | level 1 | **otf-compress** | safe Rust | 1023610 | 156 | 908 |
| photo, PNG rows (1573 KB) | level 1 | liblz4 | C | 1023610 | 297 | 1653 |
| photo, PNG rows (1573 KB) | level 1 | lz4_flex | safe Rust | 1023939 | 197 | 803 |
| photo, PNG rows (1573 KB) | level 9 | **otf-compress** | safe Rust | 761580 | 6 | 1749 |
| photo, PNG rows (1573 KB) | level 9 | liblz4 | C | 756729 | 8 | 2900 |
| photo, PNG rows (1573 KB) | level 12 | **otf-compress** | safe Rust | 756141 | 2 | 1019 |
| photo, PNG rows (1573 KB) | level 12 | liblz4 | C | 736074 | 4 | 2960 |
| screenshot, PNG rows (12382 KB) | level 1 | **otf-compress** | safe Rust | 506088 | 2786 | 4679 |
| screenshot, PNG rows (12382 KB) | level 1 | liblz4 | C | 506088 | 2921 | 5873 |
| screenshot, PNG rows (12382 KB) | level 1 | lz4_flex | safe Rust | 506273 | 2314 | 2081 |
| screenshot, PNG rows (12382 KB) | level 9 | **otf-compress** | safe Rust | 450758 | 64 | 5759 |
| screenshot, PNG rows (12382 KB) | level 9 | liblz4 | C | 429320 | 55 | 5908 |
| screenshot, PNG rows (12382 KB) | level 12 | **otf-compress** | safe Rust | 436399 | 1 | 6439 |
| screenshot, PNG rows (12382 KB) | level 12 | liblz4 | C | 426008 | 6 | 5000 |

### LZW (TIFF dialect)

No common C library offers LZW on its own; decoders decode `weezl`'s stream.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | — | weezl | safe Rust | 76972 | 62 | 172 |
| alice29.txt (152 KB) | — | **otf-compress** | safe Rust | 76829 | 91 | 361 |
| lcet10.txt (426 KB) | — | weezl | safe Rust | 218379 | 62 | 173 |
| lcet10.txt (426 KB) | — | **otf-compress** | safe Rust | 218261 | 92 | 356 |
| plrabn12.txt (481 KB) | — | weezl | safe Rust | 254350 | 60 | 171 |
| plrabn12.txt (481 KB) | — | **otf-compress** | safe Rust | 254205 | 93 | 302 |
| mapsdatazrh (285 KB) | — | weezl | safe Rust | 282459 | 53 | 118 |
| mapsdatazrh (285 KB) | — | **otf-compress** | safe Rust | 282161 | 72 | 186 |
| card, PNG rows (3024 KB) | — | weezl | safe Rust | 109672 | 173 | 665 |
| card, PNG rows (3024 KB) | — | **otf-compress** | safe Rust | 109786 | 266 | 3038 |
| photo, PNG rows (1573 KB) | — | weezl | safe Rust | 698828 | 63 | 187 |
| photo, PNG rows (1573 KB) | — | **otf-compress** | safe Rust | 698652 | 109 | 405 |
| screenshot, PNG rows (12382 KB) | — | weezl | safe Rust | 545027 | 182 | 1053 |
| screenshot, PNG rows (12382 KB) | — | **otf-compress** | safe Rust | 544716 | 247 | 3059 |
