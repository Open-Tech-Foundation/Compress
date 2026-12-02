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
  uses an optimal parser there and we use lazy matching, but encodes up to
  4.5× faster. At levels 1–9 libzstd encodes 2–7× faster, and it decodes
  3.3–6× faster (4–8× before the decoder's bit reads got a fast path). That
  is the main performance gap; closing more of it needs structural work:
  decoding and executing sequences in one loop, copying with slack past each
  run, and Huffman tables that decode two symbols at a time.
- **zlib**: the encoder moved from `otf-pixels-compress` writes only fixed
  Huffman blocks, a deliberate simplification noted in its source, so its
  output is 19–30% larger on text (3–7% on binary). Dynamic Huffman blocks
  would close most of that. Decoding runs at 0.55–0.75× zlib.
- **LZW**: within 0.2% of `weezl`'s size (smaller), encoding 1.4–1.7× faster,
  decoding at about 0.7× its speed.
- **Brotli**: identical size and speed to Dropbox's crate, as it should be.
  Against Google's C `brotli`, sizes are identical by construction (same
  algorithm, same settings); speed was not measured here because the C tool
  was not available on this machine.

## Results

| Format | Setting | Input | Size: ours / ref | Encode MB/s: ours / ref | Decode MB/s: ours / ref |
|---|---|---|---|---|---|
| zlib | level 1 | alice29.txt (152 KB) | 78233 / 65136 (+20.1%) | 42 / 102 | 175 / 270 |
| zlib | level 6 | alice29.txt (152 KB) | 67847 / 54404 (+24.7%) | 13 / 25 | 218 / 283 |
| zlib | level 9 | alice29.txt (152 KB) | 67566 / 54170 (+24.7%) | 10 / 17 | 219 / 284 |
| LZW (TIFF) | - | alice29.txt (152 KB) | 76829 / 76972 (-0.2%) | 107 / 65 | 123 / 183 |
| Zstandard | level 1 | alice29.txt (152 KB) | 60969 / 59657 (+2.2%) | 65 / 273 | 229 / 1092 |
| Zstandard | level 3 | alice29.txt (152 KB) | 56878 / 56970 (-0.2%) | 57 / 185 | 253 / 852 |
| Zstandard | level 9 | alice29.txt (152 KB) | 52480 / 52188 (+0.6%) | 19 / 37 | 271 / 995 |
| Zstandard | level 19 | alice29.txt (152 KB) | 52228 / 49211 (+6.1%) | 11 / 4 | 278 / 908 |
| Brotli | quality 5 | alice29.txt (152 KB) | 52808 / 52808 (+0.0%) | 30 / 30 | 449 / 422 |
| Brotli | quality 11 | alice29.txt (152 KB) | 46493 / 46493 (+0.0%) | 1 / 1 | 386 / 361 |
| zlib | level 1 | lcet10.txt (426 KB) | 206738 / 174130 (+18.7%) | 43 / 104 | 184 / 281 |
| zlib | level 6 | lcet10.txt (426 KB) | 179921 / 144904 (+24.2%) | 14 / 26 | 221 / 304 |
| zlib | level 9 | lcet10.txt (426 KB) | 179388 / 144439 (+24.2%) | 11 / 20 | 228 / 304 |
| LZW (TIFF) | - | lcet10.txt (426 KB) | 218261 / 218379 (-0.1%) | 107 / 65 | 121 / 181 |
| Zstandard | level 1 | lcet10.txt (426 KB) | 158874 / 158520 (+0.2%) | 73 / 297 | 250 / 1285 |
| Zstandard | level 3 | lcet10.txt (426 KB) | 145814 / 141024 (+3.4%) | 62 / 193 | 280 / 1071 |
| Zstandard | level 9 | lcet10.txt (426 KB) | 130927 / 130048 (+0.7%) | 14 / 54 | 320 / 1173 |
| Zstandard | level 19 | lcet10.txt (426 KB) | 129721 / 121336 (+6.9%) | 7 / 5 | 319 / 1064 |
| Brotli | quality 5 | lcet10.txt (426 KB) | 133997 / 133997 (+0.0%) | 32 / 32 | 489 / 486 |
| Brotli | quality 11 | lcet10.txt (426 KB) | 113445 / 113445 (+0.0%) | 1 / 1 | 415 / 427 |
| zlib | level 1 | plrabn12.txt (481 KB) | 288108 / 228889 (+25.9%) | 39 / 91 | 151 / 256 |
| zlib | level 6 | plrabn12.txt (481 KB) | 253088 / 195261 (+29.6%) | 11 / 20 | 198 / 260 |
| zlib | level 9 | plrabn12.txt (481 KB) | 251921 / 194332 (+29.6%) | 9 / 12 | 200 / 264 |
| LZW (TIFF) | - | plrabn12.txt (481 KB) | 254205 / 254350 (-0.1%) | 109 / 63 | 122 / 177 |
| Zstandard | level 1 | plrabn12.txt (481 KB) | 211616 / 217841 (-2.9%) | 64 / 287 | 214 / 1279 |
| Zstandard | level 3 | plrabn12.txt (481 KB) | 199073 / 191684 (+3.9%) | 53 / 158 | 242 / 927 |
| Zstandard | level 9 | plrabn12.txt (481 KB) | 180957 / 179363 (+0.9%) | 11 / 47 | 261 / 1004 |
| Zstandard | level 19 | plrabn12.txt (481 KB) | 178753 / 167438 (+6.8%) | 5 / 5 | 269 / 909 |
| Brotli | quality 5 | plrabn12.txt (481 KB) | 186038 / 186038 (+0.0%) | 25 / 25 | 416 / 410 |
| Brotli | quality 11 | plrabn12.txt (481 KB) | 163158 / 163158 (+0.0%) | 1 / 1 | 383 / 375 |
| zlib | level 1 | mapsdatazrh (285 KB) | 194390 / 188101 (+3.3%) | 39 / 68 | 176 / 288 |
| zlib | level 6 | mapsdatazrh (285 KB) | 192250 / 180301 (+6.6%) | 30 / 45 | 180 / 311 |
| zlib | level 9 | mapsdatazrh (285 KB) | 192093 / 179975 (+6.7%) | 27 / 38 | 181 / 318 |
| LZW (TIFF) | - | mapsdatazrh (285 KB) | 282161 / 282459 (-0.1%) | 85 / 57 | 84 / 123 |
| Zstandard | level 1 | mapsdatazrh (285 KB) | 175234 / 181194 (-3.3%) | 55 / 394 | 281 / 1296 |
| Zstandard | level 3 | mapsdatazrh (285 KB) | 173405 / 174049 (-0.4%) | 49 / 247 | 288 / 1214 |
| Zstandard | level 9 | mapsdatazrh (285 KB) | 170350 / 170656 (-0.2%) | 40 / 87 | 303 / 1310 |
| Zstandard | level 19 | mapsdatazrh (285 KB) | 170299 / 167485 (+1.7%) | 27 / 6 | 306 / 1081 |
| Brotli | quality 5 | mapsdatazrh (285 KB) | 167913 / 167913 (+0.0%) | 36 / 36 | 304 / 275 |
| Brotli | quality 11 | mapsdatazrh (285 KB) | 159647 / 159647 (+0.0%) | 1 / 1 | 239 / 230 |
