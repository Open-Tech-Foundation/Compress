# Benchmarks

**Measured:** 2026-12-02 · Intel Core i7-8700K @ 3.70 GHz, one thread ·
rustc 1.99.0, release build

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

Inputs are classic corpus files shipped with Google's Brotli test vectors:
three texts and a binary map tile.

## Summary

Ratios are ours ÷ theirs across the four inputs: above 1 is better for
speed, below 1 is better for size.

| Format | Against | Size | Encode speed | Decode speed |
|---|---|---|---|---|
| Zstandard | libzstd (C) | 0.97–1.07 | 0.13–0.51 at levels 1–9; 1.0–4.5 at 19 | 0.20–0.31 |
| Zstandard | `ruzstd` (Rust, some `unsafe`) | 0.83–0.90 at level 1 | 0.89–1.17 at level 1 | **1.17–1.34** |
| zlib | zlib (C) | 0.95–1.00 | 0.43–0.75 | 0.52–0.76 |
| zlib | `miniz_oxide` (safe Rust) | 0.79–1.00 | 0.21–0.69 | 0.44–0.60 |
| zlib | `zlib-rs` (Rust, `unsafe` + SIMD) | 0.74–1.00 | 0.19–0.50 | 0.27–0.33 |
| Brotli | Google Brotli (C) | 1.00 | 0.60–1.00 | 0.97–1.11 |
| Brotli | Dropbox `brotli` (safe Rust) | 1.00 | 0.97–1.00 | 0.99–1.04 |
| LZW | `weezl` (safe Rust) | 1.00 | **1.47–1.70** | 0.67–0.69 |
| Snappy | `snap` (Rust, `unsafe`) | 0.99 | 0.79–0.85 | 0.37–0.47 |
| LZ4 | liblz4 (C) | 1.00 at level 1; 1.00–1.03 at 9 and 12 | 0.47–0.64 at 1; 0.64–0.75 at 9; 1.07–1.14 at 12 | 0.26–0.53 |
| LZ4 | `lz4_flex` (safe Rust) | 1.00 at level 1 | 0.70–0.88 | 0.63–0.92 |

- **Zstandard** (written here): sizes within −3% to +7% of libzstd. Among the
  Rust implementations ours decodes fastest, 17–34% faster than `ruzstd`, and
  is the only one with an encoder above zstd's level 1 (`ruzstd` implements
  only its fastest level, whose output is 11–20% larger than ours). libzstd
  is still 3–5× faster at decoding: the main performance gap.
- **zlib**: our sizes match zlib's at levels 6 and 9 and are smaller at
  level 1, where `miniz_oxide` and `zlib-rs` are 6–35% larger. On speed,
  `miniz_oxide` (also safe Rust) decodes about 2× faster than ours and
  `zlib-rs`, which uses `unsafe` and SIMD, 3–4× faster, faster than C zlib
  itself (1.7–2.5×). So a safe-Rust deflate can match C, and ours has room
  to get there.
- **Brotli**: identical to the Dropbox crate it wraps, and on par with
  Google's C library for decoding; Google's encoder is 1.2–1.7× faster at
  quality 5, and level with it at 11.
- **LZW**: within 0.2% of `weezl`'s size, encoding 1.5–1.7× faster, decoding
  at about 0.7× its speed.
- **Snappy** (written here): byte for byte the output of libsnappy 1.2's portable build, about 1%
  smaller than `snap`'s; `snap` decodes 2–2.7× faster, with `unsafe`.
- **LZ4** (written here): level 1 is byte for byte liblz4's. At levels 9 and
  12 ours is 0–3% larger than liblz4's high compression, whose level 12 is
  an optimal parser where ours searches hash chains more deeply. liblz4
  decodes 2–4× faster and `lz4_flex`, also safe Rust, 1.1–1.6× faster: the
  decoder copies short runs in fixed 16-byte moves already, and closing the
  rest is for the optimization pass.

How the remaining gaps could close, in safe Rust, is in the discussion of the
next optimization pass: Zstandard's sequence execution and Huffman decoding,
an inflate fast path, and Snappy and LZ4 decoding.

## Results

### zlib

Decoders decode C zlib's stream at each level.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | level 1 | zlib | C | 65136 | 102 | 270 |
| alice29.txt (152 KB) | level 1 | **otf-compress** | safe Rust | 62191 | 44 | 171 |
| alice29.txt (152 KB) | level 1 | miniz_oxide | safe Rust | 76476 | 129 | 299 |
| alice29.txt (152 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 84234 | 228 | 622 |
| alice29.txt (152 KB) | level 6 | zlib | C | 54404 | 26 | 283 |
| alice29.txt (152 KB) | level 6 | **otf-compress** | safe Rust | 54382 | 15 | 213 |
| alice29.txt (152 KB) | level 6 | miniz_oxide | safe Rust | 54446 | 25 | 354 |
| alice29.txt (152 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 54643 | 58 | 703 |
| alice29.txt (152 KB) | level 9 | zlib | C | 54170 | 18 | 283 |
| alice29.txt (152 KB) | level 9 | **otf-compress** | safe Rust | 54183 | 12 | 214 |
| alice29.txt (152 KB) | level 9 | miniz_oxide | safe Rust | 54223 | 18 | 356 |
| alice29.txt (152 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 54226 | 29 | 705 |
| lcet10.txt (426 KB) | level 1 | zlib | C | 174130 | 104 | 284 |
| lcet10.txt (426 KB) | level 1 | **otf-compress** | safe Rust | 165494 | 47 | 177 |
| lcet10.txt (426 KB) | level 1 | miniz_oxide | safe Rust | 208646 | 130 | 314 |
| lcet10.txt (426 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 224097 | 246 | 642 |
| lcet10.txt (426 KB) | level 6 | zlib | C | 144904 | 27 | 304 |
| lcet10.txt (426 KB) | level 6 | **otf-compress** | safe Rust | 144716 | 17 | 219 |
| lcet10.txt (426 KB) | level 6 | miniz_oxide | safe Rust | 144914 | 26 | 374 |
| lcet10.txt (426 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 145651 | 60 | 712 |
| lcet10.txt (426 KB) | level 9 | zlib | C | 144439 | 20 | 297 |
| lcet10.txt (426 KB) | level 9 | **otf-compress** | safe Rust | 144269 | 13 | 217 |
| lcet10.txt (426 KB) | level 9 | miniz_oxide | safe Rust | 144444 | 21 | 375 |
| lcet10.txt (426 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 144381 | 28 | 738 |
| plrabn12.txt (481 KB) | level 1 | zlib | C | 228889 | 93 | 261 |
| plrabn12.txt (481 KB) | level 1 | **otf-compress** | safe Rust | 221882 | 41 | 155 |
| plrabn12.txt (481 KB) | level 1 | miniz_oxide | safe Rust | 264555 | 113 | 279 |
| plrabn12.txt (481 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 301326 | 198 | 563 |
| plrabn12.txt (481 KB) | level 6 | zlib | C | 195261 | 20 | 265 |
| plrabn12.txt (481 KB) | level 6 | **otf-compress** | safe Rust | 195604 | 13 | 194 |
| plrabn12.txt (481 KB) | level 6 | miniz_oxide | safe Rust | 195423 | 19 | 322 |
| plrabn12.txt (481 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 196122 | 47 | 595 |
| plrabn12.txt (481 KB) | level 9 | zlib | C | 194332 | 12 | 258 |
| plrabn12.txt (481 KB) | level 9 | **otf-compress** | safe Rust | 194649 | 9 | 194 |
| plrabn12.txt (481 KB) | level 9 | miniz_oxide | safe Rust | 194466 | 13 | 329 |
| plrabn12.txt (481 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 194775 | 23 | 602 |
| mapsdatazrh (285 KB) | level 1 | zlib | C | 188101 | 66 | 289 |
| mapsdatazrh (285 KB) | level 1 | **otf-compress** | safe Rust | 184202 | 36 | 154 |
| mapsdatazrh (285 KB) | level 1 | miniz_oxide | safe Rust | 196898 | 175 | 331 |
| mapsdatazrh (285 KB) | level 1 | zlib-rs | Rust, `unsafe` + SIMD | 202410 | 157 | 499 |
| mapsdatazrh (285 KB) | level 6 | zlib | C | 180301 | 45 | 317 |
| mapsdatazrh (285 KB) | level 6 | **otf-compress** | safe Rust | 180453 | 27 | 166 |
| mapsdatazrh (285 KB) | level 6 | miniz_oxide | safe Rust | 180220 | 40 | 381 |
| mapsdatazrh (285 KB) | level 6 | zlib-rs | Rust, `unsafe` + SIMD | 180546 | 62 | 559 |
| mapsdatazrh (285 KB) | level 9 | zlib | C | 179975 | 38 | 317 |
| mapsdatazrh (285 KB) | level 9 | **otf-compress** | safe Rust | 180270 | 24 | 168 |
| mapsdatazrh (285 KB) | level 9 | miniz_oxide | safe Rust | 180049 | 36 | 385 |
| mapsdatazrh (285 KB) | level 9 | zlib-rs | Rust, `unsafe` + SIMD | 180388 | 48 | 562 |

### Zstandard

Decoders decode libzstd's stream at each level. `ruzstd`'s encoder implements only its fastest level (about zstd's level 1), so it has no encoding figures at other levels.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | level 1 | libzstd | C | 59657 | 271 | 1094 |
| alice29.txt (152 KB) | level 1 | **otf-compress** | safe Rust | 60969 | 60 | 252 |
| alice29.txt (152 KB) | level 1 | ruzstd | Rust, some `unsafe` | 70657 | 57 | 205 |
| alice29.txt (152 KB) | level 3 | libzstd | C | 56970 | 181 | 853 |
| alice29.txt (152 KB) | level 3 | **otf-compress** | safe Rust | 56878 | 43 | 237 |
| alice29.txt (152 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 202 |
| alice29.txt (152 KB) | level 9 | libzstd | C | 52188 | 37 | 996 |
| alice29.txt (152 KB) | level 9 | **otf-compress** | safe Rust | 52480 | 19 | 267 |
| alice29.txt (152 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 216 |
| alice29.txt (152 KB) | level 19 | libzstd | C | 49211 | 4 | 909 |
| alice29.txt (152 KB) | level 19 | **otf-compress** | safe Rust | 52228 | 11 | 263 |
| alice29.txt (152 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 214 |
| lcet10.txt (426 KB) | level 1 | libzstd | C | 158520 | 298 | 1288 |
| lcet10.txt (426 KB) | level 1 | **otf-compress** | safe Rust | 158874 | 70 | 294 |
| lcet10.txt (426 KB) | level 1 | ruzstd | Rust, some `unsafe` | 191078 | 60 | 220 |
| lcet10.txt (426 KB) | level 3 | libzstd | C | 141024 | 184 | 1069 |
| lcet10.txt (426 KB) | level 3 | **otf-compress** | safe Rust | 145814 | 57 | 286 |
| lcet10.txt (426 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 214 |
| lcet10.txt (426 KB) | level 9 | libzstd | C | 130048 | 53 | 1121 |
| lcet10.txt (426 KB) | level 9 | **otf-compress** | safe Rust | 130927 | 14 | 315 |
| lcet10.txt (426 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 241 |
| lcet10.txt (426 KB) | level 19 | libzstd | C | 121336 | 5 | 1049 |
| lcet10.txt (426 KB) | level 19 | **otf-compress** | safe Rust | 129721 | 7 | 320 |
| lcet10.txt (426 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 250 |
| plrabn12.txt (481 KB) | level 1 | libzstd | C | 217841 | 284 | 1273 |
| plrabn12.txt (481 KB) | level 1 | **otf-compress** | safe Rust | 211616 | 60 | 255 |
| plrabn12.txt (481 KB) | level 1 | ruzstd | Rust, some `unsafe` | 245837 | 56 | 196 |
| plrabn12.txt (481 KB) | level 3 | libzstd | C | 191684 | 155 | 899 |
| plrabn12.txt (481 KB) | level 3 | **otf-compress** | safe Rust | 199073 | 50 | 239 |
| plrabn12.txt (481 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 186 |
| plrabn12.txt (481 KB) | level 9 | libzstd | C | 179363 | 44 | 999 |
| plrabn12.txt (481 KB) | level 9 | **otf-compress** | safe Rust | 180957 | 11 | 249 |
| plrabn12.txt (481 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 202 |
| plrabn12.txt (481 KB) | level 19 | libzstd | C | 167438 | 5 | 882 |
| plrabn12.txt (481 KB) | level 19 | **otf-compress** | safe Rust | 178753 | 5 | 265 |
| plrabn12.txt (481 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 205 |
| mapsdatazrh (285 KB) | level 1 | libzstd | C | 181194 | 393 | 1293 |
| mapsdatazrh (285 KB) | level 1 | **otf-compress** | safe Rust | 175234 | 51 | 310 |
| mapsdatazrh (285 KB) | level 1 | ruzstd | Rust, some `unsafe` | 194430 | 57 | 238 |
| mapsdatazrh (285 KB) | level 3 | libzstd | C | 174049 | 249 | 1220 |
| mapsdatazrh (285 KB) | level 3 | **otf-compress** | safe Rust | 173405 | 47 | 302 |
| mapsdatazrh (285 KB) | level 3 | ruzstd | Rust, some `unsafe` | — | — | 240 |
| mapsdatazrh (285 KB) | level 9 | libzstd | C | 170656 | 89 | 1315 |
| mapsdatazrh (285 KB) | level 9 | **otf-compress** | safe Rust | 170350 | 39 | 314 |
| mapsdatazrh (285 KB) | level 9 | ruzstd | Rust, some `unsafe` | — | — | 252 |
| mapsdatazrh (285 KB) | level 19 | libzstd | C | 167485 | 6 | 1085 |
| mapsdatazrh (285 KB) | level 19 | **otf-compress** | safe Rust | 170299 | 27 | 273 |
| mapsdatazrh (285 KB) | level 19 | ruzstd | Rust, some `unsafe` | — | — | 222 |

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
| alice29.txt (152 KB) | quality 5 | Google brotli | C | 52809 | 39 | 435 |
| alice29.txt (152 KB) | quality 5 | **otf-compress** | safe Rust | 52808 | 30 | 422 |
| alice29.txt (152 KB) | quality 5 | brotli (Dropbox) | safe Rust | 52808 | 30 | 414 |
| alice29.txt (152 KB) | quality 11 | Google brotli | C | 46487 | 1 | 380 |
| alice29.txt (152 KB) | quality 11 | **otf-compress** | safe Rust | 46493 | 1 | 373 |
| alice29.txt (152 KB) | quality 11 | brotli (Dropbox) | safe Rust | 46493 | 1 | 369 |
| lcet10.txt (426 KB) | quality 5 | Google brotli | C | 133991 | 39 | 483 |
| lcet10.txt (426 KB) | quality 5 | **otf-compress** | safe Rust | 133997 | 32 | 491 |
| lcet10.txt (426 KB) | quality 5 | brotli (Dropbox) | safe Rust | 133997 | 32 | 478 |
| lcet10.txt (426 KB) | quality 11 | Google brotli | C | 113416 | 1 | 434 |
| lcet10.txt (426 KB) | quality 11 | **otf-compress** | safe Rust | 113445 | 1 | 432 |
| lcet10.txt (426 KB) | quality 11 | brotli (Dropbox) | safe Rust | 113445 | 1 | 428 |
| plrabn12.txt (481 KB) | quality 5 | Google brotli | C | 186038 | 34 | 417 |
| plrabn12.txt (481 KB) | quality 5 | **otf-compress** | safe Rust | 186038 | 26 | 413 |
| plrabn12.txt (481 KB) | quality 5 | brotli (Dropbox) | safe Rust | 186038 | 26 | 403 |
| plrabn12.txt (481 KB) | quality 11 | Google brotli | C | 163267 | 1 | 379 |
| plrabn12.txt (481 KB) | quality 11 | **otf-compress** | safe Rust | 163158 | 1 | 380 |
| plrabn12.txt (481 KB) | quality 11 | brotli (Dropbox) | safe Rust | 163158 | 1 | 384 |
| mapsdatazrh (285 KB) | quality 5 | Google brotli | C | 167912 | 58 | 308 |
| mapsdatazrh (285 KB) | quality 5 | **otf-compress** | safe Rust | 167913 | 35 | 299 |
| mapsdatazrh (285 KB) | quality 5 | brotli (Dropbox) | safe Rust | 167913 | 36 | 287 |
| mapsdatazrh (285 KB) | quality 11 | Google brotli | C | 159339 | 1 | 216 |
| mapsdatazrh (285 KB) | quality 11 | **otf-compress** | safe Rust | 159647 | 1 | 239 |
| mapsdatazrh (285 KB) | quality 11 | brotli (Dropbox) | safe Rust | 159647 | 1 | 233 |

### Snappy (raw)

Decoders decode our stream, which is byte for byte that of libsnappy 1.2's portable build (C++), as `tests/reference_snappy.rs` checks; `snap` is the main Rust implementation.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | — | **otf-compress** | safe Rust | 86727 | 332 | 451 |
| alice29.txt (152 KB) | — | snap | Rust, `unsafe` | 88034 | 390 | 1225 |
| lcet10.txt (426 KB) | — | **otf-compress** | safe Rust | 231733 | 348 | 473 |
| lcet10.txt (426 KB) | — | snap | Rust, `unsafe` | 234661 | 409 | 1283 |
| plrabn12.txt (481 KB) | — | **otf-compress** | safe Rust | 314741 | 287 | 411 |
| plrabn12.txt (481 KB) | — | snap | Rust, `unsafe` | 319267 | 336 | 1055 |
| mapsdatazrh (285 KB) | — | **otf-compress** | safe Rust | 224966 | 981 | 2019 |
| mapsdatazrh (285 KB) | — | snap | Rust, `unsafe` | 226506 | 1239 | 4253 |

### LZ4 (block)

Decoders decode our block. At level 1 it is byte for byte liblz4's `LZ4_compress_default`; higher levels are liblz4's high compression against our hash-chain search. liblz4 is the C reference (1.10, through the `lz4` crate); `lz4_flex` is the main Rust implementation, in its default safe mode, which has one level.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | level 1 | **otf-compress** | safe Rust | 88699 | 279 | 1261 |
| alice29.txt (152 KB) | level 1 | liblz4 | C | 88699 | 441 | 3623 |
| alice29.txt (152 KB) | level 1 | lz4_flex | safe Rust | 88687 | 316 | 1958 |
| alice29.txt (152 KB) | level 9 | **otf-compress** | safe Rust | 64682 | 18 | 1116 |
| alice29.txt (152 KB) | level 9 | liblz4 | C | 63673 | 28 | 3296 |
| alice29.txt (152 KB) | level 12 | **otf-compress** | safe Rust | 64636 | 16 | 1117 |
| alice29.txt (152 KB) | level 12 | liblz4 | C | 62953 | 14 | 3297 |
| lcet10.txt (426 KB) | level 1 | **otf-compress** | safe Rust | 233213 | 286 | 1284 |
| lcet10.txt (426 KB) | level 1 | liblz4 | C | 233213 | 444 | 3585 |
| lcet10.txt (426 KB) | level 1 | lz4_flex | safe Rust | 233284 | 324 | 1967 |
| lcet10.txt (426 KB) | level 9 | **otf-compress** | safe Rust | 168657 | 19 | 1133 |
| lcet10.txt (426 KB) | level 9 | liblz4 | C | 165788 | 29 | 3429 |
| lcet10.txt (426 KB) | level 12 | **otf-compress** | safe Rust | 168507 | 16 | 1163 |
| lcet10.txt (426 KB) | level 12 | liblz4 | C | 164123 | 15 | 3429 |
| plrabn12.txt (481 KB) | level 1 | **otf-compress** | safe Rust | 325589 | 246 | 1256 |
| plrabn12.txt (481 KB) | level 1 | liblz4 | C | 325589 | 423 | 3519 |
| plrabn12.txt (481 KB) | level 1 | lz4_flex | safe Rust | 325565 | 299 | 1982 |
| plrabn12.txt (481 KB) | level 9 | **otf-compress** | safe Rust | 230882 | 15 | 974 |
| plrabn12.txt (481 KB) | level 9 | liblz4 | C | 227457 | 20 | 3066 |
| plrabn12.txt (481 KB) | level 12 | **otf-compress** | safe Rust | 230703 | 14 | 788 |
| plrabn12.txt (481 KB) | level 12 | liblz4 | C | 224655 | 13 | 3068 |
| mapsdatazrh (285 KB) | level 1 | **otf-compress** | safe Rust | 205715 | 408 | 2901 |
| mapsdatazrh (285 KB) | level 1 | liblz4 | C | 205715 | 859 | 5516 |
| mapsdatazrh (285 KB) | level 1 | lz4_flex | safe Rust | 206608 | 585 | 3140 |
| mapsdatazrh (285 KB) | level 9 | **otf-compress** | safe Rust | 181972 | 35 | 2577 |
| mapsdatazrh (285 KB) | level 9 | liblz4 | C | 181636 | 54 | 5336 |
| mapsdatazrh (285 KB) | level 12 | **otf-compress** | safe Rust | 181946 | 34 | 2571 |
| mapsdatazrh (285 KB) | level 12 | liblz4 | C | 181504 | 30 | 5443 |

### LZW (TIFF dialect)

No common C library offers LZW on its own; decoders decode `weezl`'s stream.

| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |
|---|---|---|---|---|---|---|
| alice29.txt (152 KB) | — | weezl | safe Rust | 76972 | 66 | 182 |
| alice29.txt (152 KB) | — | **otf-compress** | safe Rust | 76829 | 107 | 124 |
| lcet10.txt (426 KB) | — | weezl | safe Rust | 218379 | 65 | 182 |
| lcet10.txt (426 KB) | — | **otf-compress** | safe Rust | 218261 | 107 | 124 |
| plrabn12.txt (481 KB) | — | weezl | safe Rust | 254350 | 64 | 180 |
| plrabn12.txt (481 KB) | — | **otf-compress** | safe Rust | 254205 | 109 | 124 |
| mapsdatazrh (285 KB) | — | weezl | safe Rust | 282459 | 57 | 126 |
| mapsdatazrh (285 KB) | — | **otf-compress** | safe Rust | 282161 | 84 | 84 |
