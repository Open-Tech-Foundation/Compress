<div align="center">

# Compress

***Compression for Rust: deflate, gzip, LZW, Brotli, Zstandard, Snappy, LZ4 and more, built for untrusted input***

[crates.io](https://crates.io/crates/otf-compress) | [Docs](https://docs.rs/otf-compress) | [Benchmarks](docs/BENCHMARKS.md) | [Plan](docs/PLAN.md)

</div>

<div align="right">

*An [Open Tech Foundation](https://opentechf.org/) project*

</div>

> One crate, one API, every common lossless format. Every decoder takes an
> output limit, so a decompression bomb is an error rather than an
> out-of-memory, and malformed input is an error, never a panic.

```rust
use otf_compress::{gzip, zstd};

let data = b"hello hello hello hello".repeat(100);

// Every decoder takes an output limit, so a decompression bomb is an error.
let packed = zstd::compress(&data, zstd::Level::DEFAULT)?;
assert_eq!(zstd::decompress(&packed, 1 << 20)?, data);

// Every format has the same shape.
let gz = gzip::compress(&data, otf_compress::Level::DEFAULT)?;
assert_eq!(gzip::decompress(&gz, 1 << 20)?, data);
```

The crate never does I/O. Streaming decoders take bytes as they arrive and
hand back what they decoded. Between calls each holds its format's window and
a small, fixed amount besides, however far one push expands; the
[security model](SECURITY.md) gives the figures per format:

```rust
let mut decoder = zstd::Decoder::new(64 << 20); // at most 64 MiB out
for chunk in chunks {
    sink.write_all(&decoder.push(chunk)?)?;
}
sink.write_all(&decoder.finish()?)?;
```

> [!NOTE]
> **Pre-1.0.** The API can change between minor versions; see the
> [changelog](CHANGELOG.md).

## Why Compress

| Need | How Compress meets it |
| --- | --- |
| 🧰 **One API for every format** | `decompress(data, limit)`, a streaming `Decoder`, and `compress`, the same in every module. One crate instead of one per format. |
| 🔒 **Safe on hostile input** | `#![forbid(unsafe_code)]`; every decoder takes an output limit; malformed or truncated input is an error, never a panic; work is linear in input plus output. Every decoder is fuzzed. What is and is not bounded is in [SECURITY.md](SECURITY.md). |
| 🦀 **Pure Rust, `no_std`** | Builds without `std`, so it runs in embedded, wasm and kernels. No C toolchain, no system libraries. |
| 📦 **No dependencies by default** | Everything is written here, except Brotli, which uses Dropbox's pure-Rust crates behind an opt-in feature ([P1](docs/PLAN.md#3-principles)). |
| 🧪 **Checked against references** | Each format is cross-checked, in both directions, against zlib, GNU gzip, libtiff, Ghostscript, Google's brotli, libzstd, libsnappy and liblz4. |

## Compared with other crates

The usual way to cover these formats in Rust is one crate each:

| Format | **Compress** | Usual alternative | The alternative is |
| --- | --- | --- | --- |
| Deflate, zlib, gzip | Written here | `flate2` | A `std::io` wrapper over `miniz_oxide` (Rust) or zlib (C) |
| LZW (GIF, TIFF, PDF) | Written here | `weezl` | Pure Rust, LZW only |
| PackBits, RunLength | Written here | Usually hand-rolled per project | — |
| Brotli | Dropbox's crates, wrapped | `brotli` (Dropbox) | The same codec, with its own API and allocator traits |
| Zstandard | Written here | `zstd` | Bindings to Meta's C libzstd: needs a C toolchain |
| Snappy | Written here | `snap` | Pure Rust, with `unsafe` |
| LZ4 | Written here | `lz4_flex`, `lz4` | Pure Rust (safe by default); bindings to the C liblz4 |

What Compress adds is the same shape and the same guarantees across all of
them: an output limit on every decoder, one error type, bounded-memory
streaming, and `no_std`.

### Speed today

`lcet10.txt` (426 KB of text), one thread, i7-8700K. Size, then MB/s
compressing and decompressing; every decoder in a row decodes the same
stream. The full tables, across four inputs, are in
[docs/BENCHMARKS.md](docs/BENCHMARKS.md).

| Format | **otf-compress** (safe Rust) | C reference | Other Rust |
| --- | --- | --- | --- |
| Zstandard, level 3 | 145,814 B · 57 / 286 | libzstd: 141,024 B · 184 / 1,069 | `ruzstd`: decode only · — / 214 |
| zlib, level 6 | 144,716 B · 17 / 219 | zlib: 144,904 B · 27 / 304 | `miniz_oxide`: 144,914 B · 26 / 374; `zlib-rs`¹: 145,651 B · 60 / 712 |
| Brotli, quality 5 | 133,997 B · 32 / 491 | Google: 133,991 B · 39 / 483 | Dropbox (which ours wraps): same as ours |
| LZW (TIFF) | 218,261 B · 107 / 124 | — | `weezl`: 218,379 B · 65 / 182 |
| Snappy | 231,733 B · 347 / 473 | — (ours is byte for byte libsnappy 1.2's, portable build) | `snap`¹: 234,661 B · 413 / 1,283 |
| LZ4, level 1 | 233,213 B · 286 / 1,284 | liblz4: 233,213 B · 444 / 3,585 (the same bytes) | `lz4_flex`: 233,284 B · 324 / 1,967 |

¹ `zlib-rs` uses `unsafe` and SIMD, and `snap` uses `unsafe`, which this crate forbids.

Sizes are within a few percent of the references. Among pure-Rust crates,
our Zstandard decodes fastest and is the only one that encodes above level 1.
Speed is where the gap is: libzstd decodes 3–5× faster than ours, and the
safe-Rust `miniz_oxide` decodes deflate about 2× faster and `lz4_flex` LZ4
about 1.5× faster, which shows ours can improve without `unsafe`. Those are the next things to work on.

## Install

```sh
cargo add otf-compress
```

Requires Rust 1.85+. Each format is a Cargo feature:

| Feature | Module | Default |
| --- | --- | --- |
| `deflate` | `deflate`, `zlib` | ✅ |
| `gzip` | `gzip` | ✅ |
| `lzw` | `lzw` | ✅ |
| `packbits` | `packbits` | ✅ |
| `runlength` | `runlength` | ✅ |
| `lz4` | `lz4` | ✅ |
| `snappy` | `snappy` | ✅ |
| `zstd` | `zstd` | ✅ |
| `brotli` | `brotli` (decoding) | — |
| `brotli-encode` | `brotli` (encoding too) | — |
| `std` | Conveniences only; no format needs it | — |

Brotli is opt-in because it is the one format with dependencies; decoding and
encoding are separate features because the encoder is much larger to build.

## Formats

| Format | Decode | Encode |
| --- | --- | --- |
| **Deflate, zlib** (RFC 1951, 1950) | Streaming, Adler-32 checked; input after the stream is ignored, or refused with `exact()` | Levels 0–9; each block dynamic, fixed or stored, whichever is smallest; streaming with sync and full flush, and windows of 8–15 bits for WebSocket permessage-deflate |
| **gzip** (RFC 1952) | Multi-member, or exactly one with `exact()`; every header field parsed and verified, header CRC included | Any header: name, comment, extra, mtime, header CRC; one-shot or streaming |
| **LZW** | GIF (LSB-first), TIFF and PDF (MSB-first; PDF's `EarlyChange` 1 or 0) | Both dialects; TIFF output byte-identical to libtiff |
| **PackBits** | TIFF and Apple | About 1% smaller than libtiff's over the test corpus |
| **RunLength** (PDF `RunLengthDecode`) | Stops at end-of-data | Byte-identical to Ghostscript |
| **Brotli** (RFC 7932) | Streaming; the non-standard large-window extension is refused | Qualities 0–11, windows 10–24 bits, streaming with `flush` |
| **Zstandard** (RFC 8878) | Every block and literals type, multiple and skippable frames, checksums, raw and formatted dictionaries | Levels 1–22, one-shot or streaming with `flush`, optional checksum; raw and trained dictionaries |
| **Snappy** | Raw; framed (`.sz`, CRC-32C checked, streaming); snappy-java's framing (Kafka) | Raw, byte-identical to libsnappy 1.2+ (portable build); framed, one-shot or streaming with `flush` |
| **LZ4** | Blocks; frames (`.lz4`): every block size, linked or independent, XXH32 checked, streaming; concatenated, skippable and legacy frames | Levels 1–12, level 1 byte-identical to liblz4; frames one-shot or streaming with `flush` |

Checksums are always built, and public for any use: `Crc32` and `Crc32c`
(3 GB/s), `Adler32`, `Xxh32`, `Xxh64` and `Xxh3` (XXH3-64, for cache keys
and sharding), each matching its reference implementation.

## The API

Every format module has the same shape:

| Item | What it does |
| --- | --- |
| `decompress(data, limit)` | Decode a whole input, refusing to produce more than `limit` bytes |
| `Decoder::new(limit)`, `push`, `finish` | Decode incrementally with bounded memory; `finish` reports truncation |
| `compress(data, …)` | Encode a whole input, at a level where the format has one; gzip, Brotli and Zstandard also have `compress_with` for more settings |
| `Encoder::new(…)`, `push`, `finish` | Encode incrementally with bounded memory, every format but LZW, PackBits and RunLength; deflate, zlib, gzip and Brotli also `flush` |

Errors are one type, `otf_compress::Error`, which names the format, says
what was wrong, and has a `kind()` to act on without reading the message:

```rust
use otf_compress::ErrorKind;

match zstd::decompress(&body, LIMIT) {
    Ok(data) => serve(data),
    Err(e) if e.kind() == ErrorKind::LimitExceeded => reject_as_too_large(),
    Err(e) if e.kind() == ErrorKind::Truncated => wait_for_more(),
    Err(e) => reject_as_invalid(e),
}
```

The kinds are `Malformed`, `Truncated`, `LimitExceeded`, `CheckMismatch`
(corruption caught by a checksum or declared length), `Unsupported`,
`Dictionary`, `InvalidArgument` and `Usage` (a call out of order). The names from `otf-pixels-compress` (`zlib_compress`,
`Inflater`, `LzwDecoder`, …) still work at the crate root.

## Checked against

| Format | Reference |
| --- | --- |
| Deflate, zlib | C zlib, both ways, every level |
| gzip | GNU `gzip` and `flate2`, both ways, every level and header flag, multi-member |
| LZW | libtiff byte for byte; Ghostscript (PDF) and `weezl`, both ways |
| PackBits | libtiff, both ways |
| RunLength | Ghostscript, byte for byte |
| Brotli | Google's test vectors; the `brotli` tool both ways at every quality and window |
| Zstandard | libzstd and the `zstd` tool, both ways, at every level; long mode and trained dictionaries, both ways; each flush, as libzstd's streaming decoder receives it; the zstd repository's golden files; RFC 8878 Appendix A |
| Snappy | libsnappy (C++), both ways, byte for byte against a portable 1.2+ build, and on corrupted streams; `snap`, raw and framed, both ways |
| LZ4 | liblz4, blocks and frames, both ways, level 1 byte for byte, and on corrupted blocks and frames; the `lz4` tool, both ways, every level and block size; `lz4_flex`, both ways |
| Checksums | XXH32, XXH64 and XXH3 against libxxhash, CRC-32 against zlib, at every length to 2,100 bytes and beyond, seeded and streamed; CRC-32C against its definition and RFC 3720 |

Where we differ from a specification, we follow the reference implementation
and say so in the source: Zstandard Huffman codes of 12 bits are accepted, as
libzstd accepts them, though RFC 8878 says 11.

## Used by

Compress collects compression that is spread across the Open Tech Foundation
projects today. Each switches over as the formats it needs are released:

| Project | Formats |
| --- | --- |
| [**Pixels**](https://github.com/Open-Tech-Foundation/Pixels) | zlib (PNG, TIFF), LZW (GIF, TIFF), PackBits (TIFF), Brotli (JPEG XL); its code moved here |
| **otf-fonts** | zlib (WOFF), Brotli (WOFF2) |
| **PDF** | Flate, LZW, RunLength |
| [**ES-Runtime**](https://esrun.opentechf.org) | gzip, deflate, Brotli and Zstandard for HTTP and `CompressionStream` |

## Documentation

| Doc | Purpose |
| --- | --- |
| [SECURITY.md](SECURITY.md) | The security model: what is bounded, what is left to the caller, how to report a vulnerability |
| [PLAN.md](docs/PLAN.md) | Scope, principles (including the dependency rule) and phases |
| [BENCHMARKS.md](docs/BENCHMARKS.md) | Size and speed against each reference |
| [CHANGELOG.md](CHANGELOG.md) | What changed, per release |

## Develop

```sh
tsr ci            # fmt, clippy, tests, docs, feature combinations
tsr conformance   # cross-check against zlib, libzstd, liblz4, weezl, snap, lz4_flex and Brotli's vectors
tsr nostd         # build for a target with no std at all
tsr fuzz          # a short run of every fuzz target (nightly + cargo-fuzz)
tsr bench         # size and speed against the references
```

The tests drive reference tools when they are installed: `gzip`, `zstd`,
`brotli`, `lz4`, Ghostscript, and Python, with Pillow for zlib and libtiff
and `ctypes` for libsnappy, liblz4 and libxxhash. CI requires all of them;
locally, a missing one skips its tests unless `OTF_REQUIRE_REFERENCE` is
set. Tasks are defined in `tasks.toml` and run with
[tsr](https://tsr.opentechf.org).

## License

Apache-2.0 — see [LICENSE](LICENSE) and [NOTICE](NOTICE).
