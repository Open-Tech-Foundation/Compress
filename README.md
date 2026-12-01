<div align="center">

# Compress

***Compression in pure Rust: deflate, gzip, LZW, Brotli, Zstandard and more. No dependencies, built for untrusted input.***

</div>

<div align="right">

*An [Open Tech Foundation](https://opentechf.org/) project*

</div>

> **Status: planning.** The crate is `otf-compress`. Its first release moves the
> deflate, zlib, LZW and checksum code out of
> [`otf-pixels-compress`](https://crates.io/crates/otf-pixels-compress), where it
> is used in production today. See the [plan](docs/PLAN.md).

## Goals

- **Pure Rust, no dependencies, `no_std`**: the caller does the I/O. `#![forbid(unsafe_code)]`.
- **Safe on hostile input**: every decoder takes an output limit, so a
  decompression bomb is an error, and malformed data is an error, never a panic.
- **One crate, a feature per format**: take only what you use.
- **Checked against the reference tools** (zlib, gzip, brotli, zstd) and fuzzed.

## Formats

| Format | Decode | Encode | Status |
|---|---|---|---|
| Deflate, zlib | ✅ | ✅ | Moving from `otf-pixels-compress` |
| gzip | planned | planned | C1 |
| LZW (GIF, TIFF, PDF variants) | ✅ | ✅ | Moving from `otf-pixels-compress` |
| PackBits / RunLength | planned | planned | C1 |
| Brotli | planned | later | C2, C4 |
| Zstandard | planned | later | C3, C5 |
| LZMA / xz, bzip2 | when needed | — | Later |

## License

[Apache-2.0](LICENSE)
