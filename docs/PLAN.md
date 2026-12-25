# otf-compress — Plan

**Status:** Draft · 2026-12-01

---

## 1. Why this project exists

Compression is needed across the OTF projects, and today it is either inside
Pixels or an external crate:

| Project | Needs | Today |
|---|---|---|
| Pixels | Deflate/zlib (PNG, TIFF), LZW (GIF, TIFF), PackBits (TIFF), Brotli (JPEG XL `brob` boxes) | `otf-pixels-compress` |
| otf-fonts | zlib (WOFF), Brotli (WOFF2) | Nothing |
| PDF | Flate, LZW, RunLength filters | `flate2` |
| ES-Runtime | gzip/deflate, Brotli, Zstandard (HTTP, `CompressionStream`, archives) | `brotli` and other crates |

A fonts crate depending on `otf-pixels-compress` would be wrong, and four
projects should not keep four answers. This is Pixels ADR-0012's "move it out on
the third consumer" rule, applied across projects.

The repository is general-purpose: anyone can use it, not just OTF projects.

---

## 2. Scope

### In scope
- Lossless general-purpose compression formats and their framing (§4).
- The checksums those formats carry (CRC-32, CRC-32C, CRC-64, Adler-32, XXH64,
  and SHA-256 for xz only), because a decoder must verify them.
- One-shot and streaming APIs.

### Out of scope

| Not here | Belongs to |
|---|---|
| Image codecs, even when PDF or TIFF use them: CCITT fax, JBIG2, JPEG, JPEG 2000 | Pixels codecs |
| Text encodings: ASCIIHex, ASCII85, base64 | The project that uses them (PDF, ES-Runtime) |
| Colour quantization (`quantize.rs` in `otf-pixels-compress`) | Stays in Pixels |
| Archive containers: zip, tar | ES-Runtime (uses this crate for the compression inside) |
| Cryptographic hashes | Crypto libraries |

---

## 3. Principles

**P1 — No dependencies, with one narrow exception.** We write the code
ourselves unless a crate meets *all* of these:

- pure Rust, with `unsafe` forbidden in the configuration we build;
- maintained by a top-tier provider (e.g. Google, Dropbox) rather than an
  individual or community project;
- proven in that provider's production.

A crate that qualifies sits behind its format's feature, so a user who does not
enable that format still compiles no dependencies, and is wrapped in our API,
output limit, error type, fuzz target and conformance tests like our own code.
Today only Brotli's encoder qualifies: Dropbox's `brotli`, a port of Google's C
implementation, which brings its own `brotli-decompressor` and `alloc-no-stdlib`.
Brotli decoding was wrapped too until 0.4, and is now ours. Zstandard's official implementation is C, and the
pure-Rust ones are community projects, so we write it. Reference tools and
reference crates are used by the test harness (`tests/`, `conformance/`) only,
never by the shipped crate.

**P2 — Hostile input is normal.** `#![forbid(unsafe_code)]`. Every decoder takes
an output limit. Malformed, truncated or oversized input is an `Error`, never a
panic, never unbounded memory.

**P3 — Verified, not trusted.** Every format is round-tripped against its
reference tool and checked on that tool's test vectors. Every decoder has a fuzz
target.

**P4 — Streaming where the format allows.** Decode in chunks with bounded memory.
One-shot helpers sit on top.

**P5 — Feature per format.** One crate, `otf-compress`. Each format is a Cargo
feature, so a user of zlib does not compile Brotli or its dependencies.

**P6 — Stable API.** Format modules (`deflate`, `gzip`, `lzw`, `brotli`, `zstd`,
…) share the same shape: `decompress(data, limit)`, a streaming decoder, and for
formats with an encoder, `compress(data, level)`.

**P7 — `no_std` + `alloc`.** The crate never does I/O; the caller reads and
writes, and hands over bytes or chunks. It builds without `std`, so it works in
embedded, wasm and kernels too. `std` is an optional feature for conveniences
only (e.g. `std::io` adapters); no format needs it. CI builds for a `no_std`
target.

**P8 — Performance is measured.** Benchmarks against zlib, `brotli` and `zstd`
from the first release of each format; the gap is recorded, not guessed.

---

## 4. Phases

Each phase ends with a release that a consumer can adopt.

### C0 — Move from `otf-pixels-compress`
Move deflate, zlib, LZW and the checksums with their tests and the inflate fuzz
target. Keep the current API names working, and make the crate `no_std` + `alloc` (P7):
the old code only needs `std` for the error trait (`core::error::Error`) and in tests.

**Done when**
- `otf-compress` 0.1.0 passes every test the old crate had.
- Pixels' PNG, GIF and TIFF codecs use `otf-compress`; their tests pass unchanged.
- `otf-pixels-compress` becomes a thin re-export (plus `quantize`) for one
  release, then is retired (Q-02).

### C1 — gzip and PackBits
gzip framing (RFC 1952, multi-member) over the existing deflate. PackBits
(TIFF) and PDF RunLength.

**Done when** output decodes with `gzip`, and `gzip` output decodes here,
including multi-member files and every header flag. ✅ Done: also checked
against `flate2`; PackBits against libtiff, RunLength byte for byte against
Ghostscript.

### C2 — Brotli decode
RFC 7932, our own since 0.4 (0.1 to 0.3 wrapped Dropbox's
`brotli-decompressor`): the output limit, streaming with bounded memory, our
`Error`. The dictionary, its transformations and the context tables are
generated from the RFC's text by `scripts/gen-brotli-tables.py`.

**Done when**
- The reference test vectors decode exactly.
- Output of the `brotli` tool at every quality (0–11) and window size decodes exactly.
- Truncated and corrupt input is an error; a fuzz target runs in CI.
- **Unlocks:** WOFF2 in otf-fonts, `brob` boxes in Pixels JPEG XL.
- ✅ Done: Google's v1.2.0 test vectors, every quality and window through the
  reference encoder, and the `brotli` tool (in CI). Large-window streams,
  outside RFC 7932, are refused so input cannot demand a 1 GiB window.
- ✅ Our own decoder (0.4): all of the above; the tables against the RFC's text;
  and the same answer as Dropbox's decoder, now a test reference only, on the
  vectors, the corpus, 60,000 damaged streams and in the fuzz target.

### C3 — Zstandard decode
RFC 8878: frames, FSE and Huffman tables, sequences, XXH64 checksums,
dictionaries.

**Done when** output of the `zstd` tool at every level, including long-distance
mode, decodes exactly, and the reference test vectors pass.
**Unlocks:** HTTP `zstd` in ES-Runtime, zstd in TIFF and zip.
✅ Done: libzstd (C, via the `zstd` crate) at every level −7…22, window logs
10–27, long-distance matching and trained and raw dictionaries; the `zstd`
tool including `--ultra` and `--long`; the zstd v1.5.7 golden files; RFC
8878 Appendix A cell by cell. One deviation, toward the reference: Huffman
codes of 12 bits are accepted as libzstd accepts them, where §4.2.1 says 11.

### C4 — Brotli encode
For ES-Runtime HTTP responses, through Dropbox's `brotli` (P1), qualities 0–11
and every window size. Output decodes with the `brotli` tool; size and speed
against it are recorded.
✅ Done, behind `brotli-encode`: byte-identical to Dropbox's encoder given the
same settings, decoded by the `brotli` tool at every quality and window (CI),
streaming with `flush` for responses served as they are made.

### C5 — Zstandard encode
Same gates as C4, against the `zstd` tool.
✅ Done: levels 1–22, one-shot (with content size) and streaming; decoded by
the `zstd` tool and libzstd at every level. Not written: dictionaries and
long-distance matching (decoding supports both).

### C6 — Streaming deflate, zlib and gzip encoders
`Encoder` for each (`push` / `flush` / `finish`), as Brotli's and Zstandard's.
`flush` takes a mode: **sync** (an empty stored block, `00 00 FF FF`, so the
peer can decode everything so far) and **full** (sync, and the window is
forgotten, so decoding can restart there). A raw-deflate encoder can limit its
window to 2^8…2^15 bytes, as RFC 7692 permessage-deflate negotiates with
`*_max_window_bits`.

**Done when**
- Any split of the input into pushes and flushes decodes, with zlib and
  `flate2`, to the input; with no flushes the output equals one-shot
  `compress`, byte for byte.
- After a sync flush, zlib's inflate with `Z_SYNC_FLUSH` returns every byte
  pushed so far; after a full flush, a fresh raw inflater started at that point
  decodes the rest.
- With a window of 2^n, no match reaches back more than 2^n bytes (checked by
  decoding with zlib at `windowBits` n).
- gzip streams decode with the `gzip` tool.
- **Unlocks:** `CompressionStream` and archive writing in ES-Runtime without
  `flate2`; WebSocket permessage-deflate.
- ✅ Done: `deflate::Encoder`, `zlib::Encoder`, `gzip::Encoder`, with
  `Flush::Sync` and `Flush::Full`, and raw-deflate windows of 8–15 bits.
  Identical to one-shot without flushes, at every level and any split;
  decoded by zlib flush by flush (through Python's `zlib` and `flate2`), by
  `miniz_oxide` and by GNU gzip; zlib with a window of 2^n decodes our
  window-n streams. Memory under 1 MiB: a block's input past 64 KiB is not
  kept, since a block that long is never cheapest stored.

### C7 — Snappy
Raw block format and the framing format (`sNaPpY`, masked CRC-32C), both
directions; Kafka's xerial framing decoded.

**Done when** the C++ library (through the `snap` crate's reference tests) and
`snap` decode ours and we decode theirs, including the framing format's
reference files; a fuzz target per decoder.
**Unlocks:** MongoDB `OP_COMPRESSED` in ES-Runtime; Kafka, Parquet,
Prometheus remote-write.
✅ Done, with a stronger reference than planned: libsnappy itself (C++,
through its C API from Python's `ctypes`), whose output ours equals byte for
byte (portable builds of 1.2 and later; 1.1's smaller hash table, and
the CRC32-instruction hash of builds for SSE4.2, find other matches), and which agrees with us on every stream of a corrupted-stream run;
`snap` both ways, raw and framed. Decoding was about 2.5× slower than
`snap`'s (which uses `unsafe`); since the 0.4 optimization pass it is at
most 1.5× slower (`docs/BENCHMARKS.md`).

### C8 — LZ4
Block format and frame format (content checksum, block checksums, linked and
independent blocks, content size), both directions.

**Done when** the `lz4` tool and liblz4 decode ours and we decode theirs at
every compression level and block size; a fuzz target per decoder.
**Unlocks:** Kafka, Cassandra, ClickHouse, Parquet.
✅ Done. liblz4 (through its C API from Python's `ctypes`) decodes our
blocks at every level and our frames with every option, and we decode its
blocks (`LZ4_compress_default`, `LZ4_compress_HC` at 3–12) and frames
(`LZ4F_compressFrame` at every block size, block mode and checksum); our
level 1 is its output byte for byte. Over corrupted blocks we accept
whatever liblz4 accepts, with the same output, except offset 0, which the
format calls invalid; over corrupted frames we agree on every one. The `lz4`
tool tests (every level and block size, both ways; linked blocks, both
checksums, content size, legacy `-l`) skip where the tool is absent and run
in CI, which now installs it; they have not yet run on this machine.
`lz4_flex` both ways. Dictionary frames are refused as unsupported. Levels
9–12 are 0–3% larger than liblz4's on text. Decoding was 1.1–1.6× slower
than `lz4_flex` (safe Rust); since the 0.4 optimization pass it is faster on
every benchmark input, and still slower than liblz4.

### C9 — Zstandard: flush and dictionaries
`Encoder::flush` (end the block so the peer can decode what it has), and
compressing with a dictionary, raw and trained.

**Done when** libzstd decodes flushed and dictionary-compressed streams,
including with dictionaries trained by `zstd --train`; sizes with a dictionary
are recorded against libzstd's.
**Unlocks:** HTTP Compression Dictionary Transport (`dcz`, RFC 9842) in C11.
✅ Done. `Encoder::flush`, checked flush by flush with libzstd's streaming
decoder at levels 1–19 and with a dictionary. `compress_with_dictionary`
and `Encoder::with_dictionary` take raw content or formatted dictionaries:
the content is history, the ID goes in the header, and the dictionary's
repeat offsets and Huffman and FSE tables carry into the first block (and
any block may now reuse the previous one's tables). The `zstd` tool and
libzstd decode ours, with dictionaries from `zstd --train`, libzstd's
trainer, and raw content up to 200 KB. Sizes with a dictionary, in
`docs/BENCHMARKS.md`: within 2% of libzstd's at levels 1–3, smaller at 9
and 19. Training dictionaries ourselves is not part of this phase.

### C10 — xz / LZMA2 decode, then bzip2
The xz container (the xz file format 1.2.1), LZMA and LZMA2, with
CRC-32, CRC-64 and SHA-256 checks (SHA-256 written here, for this check only).
Then bzip2 both directions.

**Done when** output of `xz` at every preset (and `--extreme`), `lzma`
(`.lzma`), and the xz test files decode exactly; `bzip2` decodes ours and we
decode its output at every block size, including multi-stream files.
**Unlocks:** `.tar.xz` and `.tar.bz2` in Win-CLI's `tar.exe` and ES-Runtime's
archives.

### C11 — Integration features
- `std::io::Read` / `Write` adapters behind the `std` feature.
- ✅ Decoding into a buffer the caller supplies: `decode_into` on every
  streaming decoder (0.4).
- xz / LZMA2 encoding.
- Brotli and zstd compression with a shared dictionary for HTTP's
  Compression Dictionary Transport (`dcb`, `dcz`).

---

## 5. Adoption by consumers

| Consumer | Switches after | What changes |
|---|---|---|
| Pixels | C0 | Codecs depend on `otf-compress` |
| otf-fonts | C2 | WOFF and WOFF2 decoding |
| PDF | C1 | Replace `flate2`, own LZW and RunLength filters |
| ES-Runtime | C1–C6 | Replace external crates one format at a time, each switch benchmarked; Snappy (C7) for MongoDB compression |
| PDF | C6 (0.3.0) | Its own LZW filter, now that `EarlyChange 0` decodes here |
| Win-CLI | C10 | `bzip2` crate; xz in `tar.exe` |
| WorkerOS, release | C6 | `miniz_oxide`, `flate2` |

---

## 6. Open questions

| # | Question | Recommendation |
|---|---|---|
| Q-01 | MSRV | 1.85, the lowest of its consumers (Pixels) |
| Q-02 | How long `otf-pixels-compress` stays as a re-export | One Pixels release, then deprecate |
| ~~Q-03~~ | ~~`no_std` + `alloc` support~~ | **Closed:** yes, from C0 (P7); the consumer does the I/O |
| ~~Q-04~~ | ~~Embedding the Brotli dictionary~~ | **Closed:** we carry it, 120 KB, generated from the RFC (C2) |
