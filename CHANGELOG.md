# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0] - 2026-12-25

### Added

- `decode_into(input, output)` on every streaming decoder (deflate, zlib,
  gzip, Brotli, Zstandard, LZ4 frames and Snappy frames): decode into a buffer
  the caller gives, and stop when it is full. It returns a `Progress`: how much
  input was used, how much output produced, and a `Status`, whether the decoder
  needs input, needs room for more output, or has finished. What is left stays
  for the next call. `push` still returns everything its input expands to,
  which for a decompression bomb handed over whole was the entire bomb. The
  output, and any error after it, are the same however input and output are
  cut. No decoder holds more meanwhile than its window and about one block:
  `conformance/tests/memory.rs` measures it on a 64 MiB bomb in each format.
- `exact()` on the streaming deflate, zlib and gzip decoders holds the input
  to exactly one stream: a byte after it is a `Malformed` error. By default
  deflate and zlib ignore what follows the stream, as PDF's Flate streams
  need, and gzip reads it as a further member, as `gzip -d` does; neither
  suits a transport whose input *is* one stream, such as HTTP's
  `Content-Encoding` or the web's `DecompressionStream`, where bytes one
  reader ignores are bytes another may read. The default is unchanged.
  Brotli already refuses trailing input. Tested in `tests/exact_streams.rs`
  and fuzzed by the new `exact_streams` target.

### Changed

- **Brotli decoding is our own code**, written from RFC 7932, and the `brotli`
  feature no longer has any dependency. `brotli-decompressor` and
  `alloc-no-stdlib` leave the crate unless `brotli-encode` is on, whose encoder,
  Dropbox's, needs them. The API is unchanged. The dictionary, transformations
  and context tables are generated from the RFC's text
  (`scripts/gen-brotli-tables.py`) and tested against it. The decoder gives the
  same answer as Dropbox's, now a test reference only, on Google's vectors, on
  the corpus and on 60,000 damaged streams. It decodes at 0.88–1.23 times the
  speed of Dropbox's, median 0.95: faster on flat images, up to 12% slower on
  text ([docs/BENCHMARKS.md](docs/BENCHMARKS.md)).
- Brotli errors now say what is wrong with a stream, and one that ends early is
  `Truncated` only if nothing before that was invalid. A meta-block that would
  pass the output limit is refused at its header. The window held is now
  capped by the output limit.
- zlib's Adler-32 is checked when its last byte arrives, not in `finish`, so a
  mismatch may now be `push`'s error. A gzip or zlib decoder holds only a
  few bytes of input between calls, no longer up to 64 KiB.
- Deflate, zlib and gzip compress 1.4–4 times as fast at every level, and
  smaller at every level on every benchmark input. Levels 1 and 2 look at two
  candidates per position and skip most of the inside of flat image rows;
  levels 3 to 9 follow chains of four-byte matches, waiting for a better one
  as before. A block now ends where the statistics of the data change, from
  4K to 36K symbols, rather than every 16K. **The bytes differ from 0.3's**;
  what they decode to does not.
- Huffman code lengths come from Huffman's algorithm, and package-merge runs
  only when that passes the length limit. The codes cost the same.
- Deflate, zlib and gzip decode 2.4–3.2 times as fast, faster than
  `miniz_oxide` on every benchmark input. Away from the ends of the input
  and output, several symbols are decoded per 64-bit refill, through tables
  that give up to two literals, or a length or distance with its extra
  bits, per lookup, and matches are copied sixteen bytes at a time. One-shot
  decoding writes straight into the buffer it returns. What decodes, and
  the kind of error for what does not, are unchanged.
- Zstandard decodes about twice as fast. Four Huffman streams are decoded side
  by side, five symbols per stream for each refill; sequence tables hold each
  code's base and extra bits; and sequences are decoded in batches and carried
  out straight into the output with fixed-size copies. A damaged frame that
  also passes the output limit may now report `LimitExceeded` where it
  reported `Malformed`, since output is written before the block's last
  sequence is read.
- LZ4 and Snappy decode about twice as fast on text, LZ4 faster than
  `lz4_flex` on every benchmark input: one bounds check per short sequence,
  and copies of fixed sizes into a buffer already there. LZ4 data that is
  nearly all long matches, such as the screenshot, decodes up to 5% slower
  than before. What they compress to is unchanged.
- LZW decodes 2–7 times as fast, faster than `weezl` on every benchmark
  input. The table now says where in the output each entry's string is, not
  how to spell it out backwards, so a code decodes to a single copy.
- Adler-32 is computed in lanes the compiler can vectorize, over four times
  as fast.
- Every fuzz target reports what share of its inputs reached the codec, and
  `tsr fuzz` fails one under 20%. Besides raw input, the decoder targets now
  decode streams made from it by our encoders and then damaged, and the
  round-trip targets also expand it to as much as 200 KB. Targets run in
  parallel, and what they find no longer lands in the checked-in corpus.
- The benchmarks also compress images as a PNG encoder hands them to
  deflate, filtered RGBA rows: a 1200×630 card, a photograph and a
  screenshot, pinned by hash in `conformance/vectors/images.sha256`. `bench`
  takes the sections to run as arguments, and a new one, `levels`, sets
  every zlib level beside `miniz_oxide`.

### Fixed

- Zstandard: a Huffman tree with no code of its greatest length, which no
  encoder writes and libzstd refuses, is now `Malformed`. It was decoded.
- The libsnappy test compared bytes against whatever libsnappy was
  installed, and failed on CI's Ubuntu 26.04: its libsnappy 1.2.2 is built
  for SSE4.2 and hashes with the CRC32 instruction, so it finds different,
  equally valid matches than the portable build, which our encoder follows
  (as 1.1 does too, with its smaller hash table). The test now checks
  decoding both ways against any libsnappy, and compares bytes only with
  `OTF_REQUIRE_LIBSNAPPY_BYTES` set, as the new task `tsr test:snappy-bytes`
  sets it. CI runs that task on Debian 13, whose portable libsnappy 1.2.2
  ours matches; it fails if the libsnappy found is older. On a mismatch the
  test names the libsnappy file and gives both outputs' sizes and CRC-32s.
- The `lz4`-tool test piped its input to `lz4 --content-size FILE`, which
  reads the file and not stdin, so the write failed with a broken pipe; it
  now sends nothing on stdin when the tool reads a file.

## [0.3.0] - 2026-12-02

### Added

- Streaming encoders for deflate, zlib and gzip (`deflate::Encoder`,
  `zlib::Encoder`, `gzip::Encoder`), with `push`, `flush` and `finish`.
  Without flushes the output is byte for byte the one-shot `compress`
  output; memory stays under 1 MiB whatever the input. `Flush::Sync` makes
  everything so far decodable and ends on `00 00 FF FF`; `Flush::Full` also
  lets decoding restart there. `deflate::Encoder::with_window_bits` keeps
  matches within 2^8…2^15 bytes, for WebSocket permessage-deflate (RFC 7692).
  Checked against zlib (flush by flush), GNU gzip and `miniz_oxide`; a new
  fuzz target, `deflate_stream`, drives pushes and flushes.
- Snappy, as the `snappy` feature (default): the raw format both ways,
  byte for byte what Google's libsnappy produces; the framing format (`.sz`)
  both ways, with a streaming decoder that holds one chunk and a streaming
  encoder with `flush`; and decoding of snappy-java's framing, which Kafka
  uses. Checked against libsnappy (including a differential run over
  corrupted streams) and `snap`; fuzzed by `snappy_decode`,
  `snappy_roundtrip` and `streaming_state`.
- `Crc32c`, the Castagnoli CRC that Snappy's framing format carries.
- LZ4, as the `lz4` feature (default): the block format both ways, at
  levels 1–12, level 1 byte for byte what liblz4's `LZ4_compress_default`
  produces; and the frame format (`.lz4`) both ways: 64 KiB to 4 MiB
  blocks, linked or independent, block and content checksums, the content
  size, with a streaming decoder and a streaming encoder with `flush`.
  Decoding also takes concatenated and skippable frames and the legacy
  format (`lz4 -l`). Checked against liblz4 (blocks and frames, both ways,
  and differential runs over corrupted blocks and frames), the `lz4` tool,
  and `lz4_flex`; fuzzed by `lz4_decode`, `lz4_roundtrip` and
  `streaming_state`.
- Zstandard: `Encoder::flush` ends a block so the receiver can decode
  everything pushed so far, and the frame goes on; for HTTP streaming and
  WebSocket-style messages. Checked flush by flush with libzstd's streaming
  decoder.
- Zstandard compression with a dictionary: `zstd::compress_with_dictionary`
  and `zstd::Encoder::with_dictionary`, with raw content or a formatted
  dictionary (`zstd --train`), whose ID the frame names and whose repeat
  offsets and entropy tables the first blocks reuse. libzstd and the `zstd`
  tool decode ours; sizes are within 2% of libzstd's and often smaller
  (`docs/BENCHMARKS.md`).
- The Zstandard encoder reuses the previous block's tables (treeless
  literals, repeat-mode sequences) when they cost less than new ones.
- `Xxh32`, the 32-bit xxHash that LZ4's frame format carries.
- `Xxh3`, XXH3's 64-bit hash (`XXH3_64bits`, seeded or not, one-shot or
  incremental), for cache keys, `ETag`s and sharding. Checked against the
  xxHash library at every length to 2,100 bytes and beyond, as are `Xxh32`
  and `Xxh64`.
- `docs/PLAN.md` gains phases C6–C11: streaming encoders, Snappy, LZ4,
  Zstandard flush and dictionaries, xz and bzip2, and integration features.
- `LzwDecoder::with_early_change` and `LzwEncoder::with_early_change` select
  when the code width grows, independently of the bit order. PDF streams with
  `/EarlyChange 0` now decode, with `LzwDecoder::tiff().with_early_change(false)`;
  checked both ways against Ghostscript.

### Changed

- CRC-32 and CRC-32C are about 5× faster (0.56 to 3.0 GB/s), computed
  sixteen bytes per step from tables (slicing-by-16), still safe Rust. gzip
  and framed Snappy gain with them.

### Fixed

- The `brotli`-tool test passed each flag's value joined to it (`-q0`), which
  the tool rejects; it now passes them as separate arguments (`-q 0`).

## [0.2.0] - 2026-12-02

### Changed

- `Error`'s message names its kind: `truncated zstd data: …`, `corrupt gzip
  data: …`, `invalid deflate setting: …` and so on; malformed data reads as
  before. The deflate level error now names its format `deflate`, not `level`.
- README: streaming decoders hold their window *and* a small fixed amount
  besides, not only the window as it said; the figures are in `SECURITY.md`.
- The crates.io description and keywords name every format: the old ones
  listed only deflate, zlib and LZW, and said "No dependencies", which no
  longer holds with the `brotli` feature.

### Added

- Benchmarks set every format beside the C reference and the leading
  pure-Rust crates (`miniz_oxide`, `zlib-rs`, `ruzstd`, Google's C Brotli via
  `brotlic`), each labelled C, safe Rust, or Rust using `unsafe`/SIMD, and
  every decoder now decodes the same stream for a fair comparison.
- `ErrorKind` and `Error::kind()`, so a caller can act on a failure without
  reading its message: `Malformed`, `Truncated`, `LimitExceeded`,
  `CheckMismatch`, `Unsupported`, `Dictionary`, `InvalidArgument`, `Usage`.
  The enum is non-exhaustive. `Error::new` builds one of any kind;
  `Error::malformed` remains. Checked by `tests/error_kinds.rs`, including that
  every truncation of every format's stream is `Truncated`, and by the
  `streaming_state` fuzz target, which checks one-shot and streamed decoding
  fail with the same kind.
- `SECURITY.md`: how to report a vulnerability, and the security model: what
  each decoder guarantees and holds between calls, what is left to the caller
  (input size, time, the limit), integrity per format, and what testing does
  and does not establish.
- One contract for every streaming decoder (deflate, zlib, gzip, Brotli,
  Zstandard): `push(&[])` returns nothing; after an error every call returns
  that error; after `finish`, more input is an error and `finish` again returns
  nothing. Checked by `tests/streaming_contract.rs` and the new
  `streaming_state` fuzz target, which also drives random chunk boundaries,
  empty pushes and calls after the end.
- `tests/resource_bounds.rs`: decoding work grows linearly with input plus
  output, checked on inputs built to make per-unit overhead dominate (empty
  gzip members, deflate and Zstandard blocks, skippable frames, LZW clear
  codes, Brotli meta-blocks, byte-at-a-time pushes).
- Memory-bound tests for the deflate, gzip and Zstandard streaming decoders.

### Fixed

- The deflate encoder writes dynamic Huffman blocks, with lazy matching from
  level 4: each block of up to 16K symbols is dynamic, fixed or stored,
  whichever is smallest. Output is now within ±0.2% of zlib's at levels 6 and
  9 and 2–5% smaller at level 1, where it was 19–30% larger on text; zlib and
  gzip gain it too. Its hash chains are a fixed 32 KiB ring rather than eight
  bytes per input byte. Fuzz target `deflate_roundtrip`.
- Zstandard decoding is 20–28% faster: every read of an entropy-coded
  stream now loads eight bytes in one step when they are all present, rather
  than through a variable-length copy. libzstd's lead in decoding falls from
  4–8× to 3.3–6× (`docs/BENCHMARKS.md`).
- gzip: many members in one input took quadratic time, as each member's end
  copied all remaining input; 400 KB of empty members did not finish in five
  minutes. Now linear (about 70 ms).
- Streaming decoders held all the output one push expanded to, as well as
  returning it: deflate, zlib and gzip now drain every 64 KiB, pausing mid-block
  if need be, and Zstandard block by block, so each holds its window plus one
  drain's worth however far a push expands.
- deflate rebuilt the fixed Huffman tables for every fixed block, so input of
  many tiny blocks cost about 3 µs per 10 bits; they are now built once per
  stream (about 340× faster on that input).
- Brotli allocated a 64 KiB output buffer on every `push`; it is now kept, so
  byte-at-a-time input is about 17× faster.

- Two Zstandard encoder unit tests overflowed `u32` while generating their
  input, which panics in debug builds (`tsr test`); they now use
  `wrapping_mul`. Test code only: the library was not affected.

## [0.1.0] - 2026-12-01

### Added

- Project plan (`docs/PLAN.md`): scope, principles and phases C0–C5, from
  moving `otf-pixels-compress` to Brotli and Zstandard.
- README and agent rules. The crate is `no_std` + `alloc`; the caller does the I/O.
- `otf-compress` 0.1.0 (C0): deflate, zlib, LZW and the CRC-32 and Adler-32
  checksums, moved from `otf-pixels-compress` with their tests and API names.
  The crate is `no_std` + `alloc` with no dependencies; `deflate` and `lzw` are
  default features, and `std` is optional.
- Reference tests: our zlib and raw deflate against Python's zlib both ways at
  every level, and TIFF-dialect LZW against libtiff's encoder byte for byte.
- Fuzz targets `inflate` (moved, now also checking streaming against one-shot)
  and `lzw_decode` (new).
- `conformance/`, a separate unpublished crate testing against other
  implementations: LZW both ways against `weezl` in both dialects and every GIF
  width, deflate and zlib both ways against the C zlib at every level.
- PDF LZW against Ghostscript's `LZWEncode`/`LZWDecode`: both ways, and byte
  for byte until the table can fill.
- `tsr` tasks and CI: fmt, clippy, tests, docs, every feature combination, a
  `no_std` target build, MSRV 1.85 and fuzzing.

- C1: `gzip` (RFC 1952): multi-member decoding with every header field
  (FTEXT, FHCRC, FEXTRA, FNAME, FCOMMENT) parsed and verified, CRC-32 and
  length checked per member, a streaming `Decoder` with bounded memory, and
  `compress`/`compress_with` writing any header. Checked both ways against GNU
  `gzip` and `flate2`.
- C1: `packbits` (TIFF, Apple) and `runlength` (PDF `RunLengthDecode`), both
  ways. Checked against libtiff and, byte for byte, against Ghostscript.
- One module per format with the same shape (P6): `deflate`, `zlib`, `gzip`,
  `lzw`, `packbits`, `runlength`, each with `decompress(data, limit)` and
  `compress`, and a streaming `Decoder` where the format allows. The old root
  names remain.
- Fuzz targets `gzip_decode` and `rle_decode`.

- C2: `brotli` decoding (RFC 7932), behind the opt-in `brotli` feature, through
  Dropbox's `brotli-decompressor` with `unsafe` off and no `std`, under our API:
  output limit, streaming `Decoder`, our `Error`. Non-standard large-window
  streams are refused. Checked against Google's test vectors (fetched and
  hash-verified by `conformance/fetch-vectors.sh`), the reference encoder at
  every quality and window, and the `brotli` tool. Fuzz target
  `brotli_decode`.

- C3: `zstd` decoding (RFC 8878), written here: every block and literals type,
  FSE and Huffman tables with repeat modes, repeat offsets, content checksum,
  multiple and skippable frames, and raw and formatted dictionaries; a
  streaming `Decoder` that holds one block of input and the window of output.
  Checked against libzstd at every level, window and long mode, the `zstd`
  tool, the zstd golden files, and RFC 8878 Appendix A cell by cell. Huffman
  codes up to 12 bits are accepted, as libzstd does, though §4.2.1 says 11
  (the golden dictionary needs 12). Fuzz target `zstd_decode`.
- C4: `brotli` encoding behind the opt-in `brotli-encode` feature, through
  Dropbox's `brotli` with no `std`: `compress`, `compress_with` (quality 0–11,
  window 10–24 bits) and a streaming `Encoder` with `flush`. Byte-identical to
  Dropbox's encoder given the same settings, and decoded by the `brotli` tool at
  every quality and window. Fuzz target `brotli_roundtrip`.
- C5: `zstd` encoding, written here: levels 1–22 (`Level`), `compress`,
  `compress_with` (checksum on or off) and a streaming `Encoder` whose tables
  grow with the stream. Hash-chain LZ77 with repeat offsets and lazy matching,
  package-merge Huffman literals limited to 11 bits, FSE sequences with a
  per-block choice of predefined, RLE or custom tables, and stored or RLE
  blocks where those are smaller. Decoded by the `zstd` tool and libzstd at
  every level. Fuzz target `zstd_roundtrip`.
- Release setup: `release.toml` and its generated workflow, publishing
  `otf-compress` to crates.io with tags `otf-compress@<version>` and notes from
  this changelog; a `NOTICE` for the RFC 8878 tables.
- Benchmarks against zlib, libzstd, `weezl` and Dropbox's Brotli
  (`docs/BENCHMARKS.md`, `tsr bench`), per P8.
- `Xxh64`, the 64-bit xxHash, beside `Crc32` and `Adler32`.

### Changed

- README rewritten in the Pixels layout: why, comparison with the usual
  crates, speed against the references, features, formats, the shared API,
  what each format is checked against, and planned adopters.
- P1 allows one kind of dependency: a pure-Rust crate from a top-tier
  provider, proven in its production, with `unsafe` off, behind its format's
  feature. Brotli (C2, C4) will use Dropbox's crates; everything else is
  written here.
- The LZW encoder's string table is a fixed open-addressing table instead of
  `HashMap`, which needs `std`. Its output is byte-identical.

### Fixed

- LZW in MSB-first order (TIFF, PDF) wrote the end code one bit too narrow
  when the last data code took the table exactly to a width boundary, so a
  decoder that reads the end code rejected the stream. The encoder now widens
  before the end code as libtiff does. Found by the new `lzw_decode` fuzz target;
  the bug was in `otf-pixels-compress` too.
- LZW in MSB-first order now clears the table when it reaches entry 4094, as
  TIFF 6.0 §13 requires ("If we wait any longer to write the ClearCode, the
  decompressor might try to interpret the ClearCode as a 13-bit code"). It
  used all 4096 entries, which lenient decoders accept. Output now matches
  libtiff byte for byte across table resets.
