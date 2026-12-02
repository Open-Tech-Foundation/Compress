# Benchmarks

**Measured:** 2026-12-02 · Intel Core i7-8700K @ 3.70 GHz, one thread ·
rustc 1.99.0, release build

P8: each format is measured against its reference from the first release,
and the gap is recorded rather than guessed. Regenerate with `tsr bench`
(after `conformance/fetch-vectors.sh`), which prints the table below.

| Reference | Version |
|---|---|
| C zlib | via `flate2` 1.1.11, `libz-sys` 1.1.33 (`zlib` backend) |
| libzstd (C) | 1.6.0, via `zstd-sys` 2.2.0 |
| LZW | `weezl` 0.1.12 |
| Brotli | Dropbox's `brotli` 9.1.3 (which ours wraps: a check that the wrapper costs nothing) |

Inputs are classic corpus files shipped with Google's Brotli test vectors:
three texts and a binary map tile. Speeds are uncompressed MB/s, median of
repeated runs. Size differences are ours relative to the reference.

## Summary

- **Zstandard** (written here): sizes within −3% to +7% of libzstd, smaller
  as often as not at levels 1–9. At level 19 ours is 2–7% larger, as libzstd
  uses an optimal parser there and we use lazy matching, and encodes at 0.8×
  to 4.2× libzstd's speed. At levels 1–9 libzstd encodes 2–8× faster, and it
  decodes 3.2–6× faster (4–8× before the decoder's bit reads got a fast
  path). That is the main performance gap; closing more of it needs
  structural work: decoding and executing sequences in one loop, copying with
  slack past each run, and Huffman tables that decode two symbols at a time.
- **zlib**: sizes within ±0.2% of zlib at levels 6 and 9, and 2–5% smaller at
  level 1, with dynamic Huffman blocks and lazy matching (the encoder moved
  from `otf-pixels-compress` wrote only fixed blocks, 19–30% larger on text).
  Encoding runs at 0.4–0.7× zlib's speed, decoding at 0.5–0.75×.
- **LZW**: within 0.2% of `weezl`'s size (smaller), encoding 1.5–1.7× faster,
  decoding at about 0.7× its speed.
- **Brotli**: identical size and speed to Dropbox's crate, as it should be.
  Against Google's C `brotli`, sizes are identical by construction (same
  algorithm, same settings); speed was not measured here because the C tool
  was not available on this machine.

## Results

| Format | Setting | Input | Size: ours / ref | Encode MB/s: ours / ref | Decode MB/s: ours / ref |
|---|---|---|---|---|---|
| zlib | level 1 | alice29.txt (152 KB) | 62191 / 65136 (-4.5%) | 41 / 98 | 166 / 270 |
| zlib | level 6 | alice29.txt (152 KB) | 54382 / 54404 (-0.0%) | 15 / 25 | 214 / 283 |
| zlib | level 9 | alice29.txt (152 KB) | 54183 / 54170 (+0.0%) | 11 / 17 | 205 / 282 |
| LZW (TIFF) | - | alice29.txt (152 KB) | 76829 / 76972 (-0.2%) | 104 / 63 | 125 / 166 |
| Zstandard | level 1 | alice29.txt (152 KB) | 60969 / 59657 (+2.2%) | 51 / 272 | 229 / 1095 |
| Zstandard | level 3 | alice29.txt (152 KB) | 56878 / 56970 (-0.2%) | 47 / 183 | 253 / 854 |
| Zstandard | level 9 | alice29.txt (152 KB) | 52480 / 52188 (+0.6%) | 19 / 37 | 259 / 998 |
| Zstandard | level 19 | alice29.txt (152 KB) | 52228 / 49211 (+6.1%) | 11 / 4 | 270 / 910 |
| Brotli | quality 5 | alice29.txt (152 KB) | 52808 / 52808 (+0.0%) | 29 / 29 | 447 / 417 |
| Brotli | quality 11 | alice29.txt (152 KB) | 46493 / 46493 (+0.0%) | 1 / 1 | 388 / 371 |
| zlib | level 1 | lcet10.txt (426 KB) | 165494 / 174130 (-5.0%) | 46 / 99 | 173 / 271 |
| zlib | level 6 | lcet10.txt (426 KB) | 144716 / 144904 (-0.1%) | 16 / 26 | 216 / 300 |
| zlib | level 9 | lcet10.txt (426 KB) | 144269 / 144439 (-0.1%) | 13 / 20 | 222 / 304 |
| LZW (TIFF) | - | lcet10.txt (426 KB) | 218261 / 218379 (-0.1%) | 106 / 63 | 124 / 176 |
| Zstandard | level 1 | lcet10.txt (426 KB) | 158874 / 158520 (+0.2%) | 70 / 292 | 246 / 1292 |
| Zstandard | level 3 | lcet10.txt (426 KB) | 145814 / 141024 (+3.4%) | 61 / 183 | 277 / 1021 |
| Zstandard | level 9 | lcet10.txt (426 KB) | 130927 / 130048 (+0.7%) | 13 / 51 | 310 / 1173 |
| Zstandard | level 19 | lcet10.txt (426 KB) | 129721 / 121336 (+6.9%) | 7 / 4 | 328 / 1064 |
| Brotli | quality 5 | lcet10.txt (426 KB) | 133997 / 133997 (+0.0%) | 31 / 32 | 491 / 469 |
| Brotli | quality 11 | lcet10.txt (426 KB) | 113445 / 113445 (+0.0%) | 1 / 1 | 444 / 428 |
| zlib | level 1 | plrabn12.txt (481 KB) | 221882 / 228889 (-3.1%) | 40 / 91 | 154 / 255 |
| zlib | level 6 | plrabn12.txt (481 KB) | 195604 / 195261 (+0.2%) | 12 / 20 | 197 / 259 |
| zlib | level 9 | plrabn12.txt (481 KB) | 194649 / 194332 (+0.2%) | 8 / 12 | 194 / 259 |
| LZW (TIFF) | - | plrabn12.txt (481 KB) | 254205 / 254350 (-0.1%) | 107 / 64 | 124 / 183 |
| Zstandard | level 1 | plrabn12.txt (481 KB) | 211616 / 217841 (-2.9%) | 63 / 283 | 220 / 1282 |
| Zstandard | level 3 | plrabn12.txt (481 KB) | 199073 / 191684 (+3.9%) | 52 / 158 | 246 / 929 |
| Zstandard | level 9 | plrabn12.txt (481 KB) | 180957 / 179363 (+0.9%) | 11 / 46 | 262 / 1001 |
| Zstandard | level 19 | plrabn12.txt (481 KB) | 178753 / 167438 (+6.8%) | 4 / 5 | 143 / 883 |
| Brotli | quality 5 | plrabn12.txt (481 KB) | 186038 / 186038 (+0.0%) | 25 / 26 | 430 / 409 |
| Brotli | quality 11 | plrabn12.txt (481 KB) | 163158 / 163158 (+0.0%) | 1 / 1 | 383 / 372 |
| zlib | level 1 | mapsdatazrh (285 KB) | 184202 / 188101 (-2.1%) | 33 / 67 | 154 / 275 |
| zlib | level 6 | mapsdatazrh (285 KB) | 180453 / 180301 (+0.1%) | 25 / 45 | 165 / 317 |
| zlib | level 9 | mapsdatazrh (285 KB) | 180270 / 179975 (+0.2%) | 23 / 39 | 165 / 318 |
| LZW (TIFF) | - | mapsdatazrh (285 KB) | 282161 / 282459 (-0.1%) | 85 / 57 | 84 / 123 |
| Zstandard | level 1 | mapsdatazrh (285 KB) | 175234 / 181194 (-3.3%) | 53 / 395 | 286 / 1295 |
| Zstandard | level 3 | mapsdatazrh (285 KB) | 173405 / 174049 (-0.4%) | 47 / 247 | 292 / 1217 |
| Zstandard | level 9 | mapsdatazrh (285 KB) | 170350 / 170656 (-0.2%) | 39 / 89 | 305 / 1311 |
| Zstandard | level 19 | mapsdatazrh (285 KB) | 170299 / 167485 (+1.7%) | 25 / 6 | 307 / 1080 |
| Brotli | quality 5 | mapsdatazrh (285 KB) | 167913 / 167913 (+0.0%) | 35 / 34 | 296 / 272 |
| Brotli | quality 11 | mapsdatazrh (285 KB) | 159647 / 159647 (+0.0%) | 1 / 1 | 228 / 230 |
