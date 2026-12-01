<div align="center">

# Compress

***Compression in pure Rust: deflate, gzip, LZW, Brotli, Zstandard and more. Built for untrusted input.***

</div>

<div align="right">

*An [Open Tech Foundation](https://opentechf.org/) project*

</div>

> **Status: C0.** The crate is `otf-compress`. Version 0.1.0 holds the
> deflate, zlib, LZW and checksum code moved out of
> [`otf-pixels-compress`](https://crates.io/crates/otf-pixels-compress), where it
> is used in production today. See the [plan](docs/PLAN.md).

## Use it

```rust
use otf_compress::{Crc32, Level, zlib_compress, zlib_decompress};

let data = b"hello hello hello hello";
let packed = zlib_compress(data, Level::new(6)?)?;
let unpacked = zlib_decompress(&packed, 1 << 20)?; // refuses more than 1 MiB
assert_eq!(unpacked, data);
let checksum = Crc32::of(data);
```

Each format is a Cargo feature, all on by default: `deflate` (deflate and
zlib), `lzw`. The checksums are always built. `std` is optional and adds no
format.

| Item | What it does |
| --- | --- |
| `zlib_compress`, `deflate`, `Level` | Compress, zlib-wrapped or raw, levels 0–9 |
| `zlib_decompress`, `inflate_to` | Decompress a whole buffer, up to a byte limit |
| `ZlibStream`, `Inflater` | Decompress incrementally, as input arrives |
| `LzwEncoder`, `LzwDecoder`, `BitOrder` | LZW in GIF (LSB-first) or TIFF/PDF (MSB-first) order |
| `Crc32`, `Adler32` | The checksums PNG, gzip and zlib use |

## Goals

- **Pure Rust, `no_std`**: the caller does the I/O. `#![forbid(unsafe_code)]`.
- **No dependencies**, except Dropbox's pure-Rust Brotli crates behind the
  `brotli` feature (see P1 in the [plan](docs/PLAN.md)). Everything else is written here.
- **Safe on hostile input**: every decoder takes an output limit, so a
  decompression bomb is an error, and malformed data is an error, never a panic.
- **One crate, a feature per format**: take only what you use.
- **Checked against the reference tools** (zlib, gzip, brotli, zstd) and fuzzed.

## Formats

| Format | Decode | Encode | Status |
|---|---|---|---|
| Deflate, zlib | ✅ | ✅ | 0.1.0 (C0) |
| gzip | planned | planned | C1 |
| LZW (GIF, TIFF, PDF variants) | ✅ | ✅ | 0.1.0 (C0) |
| PackBits / RunLength | planned | planned | C1 |
| Brotli | planned | planned | C2, C4 (Dropbox's crates) |
| Zstandard | planned | later | C3, C5 |
| LZMA / xz, bzip2 | when needed | — | Later |

## Development

Every check CI runs is a [`tsr`](https://tsr.opentechf.org/) task in
`tasks.toml`: `tsr ci` is what a pull request must pass. The tests compare
against reference zlib (through `python3`) and libtiff (through Pillow);
`tsr fuzz` needs nightly and `cargo-fuzz`.

## License

[Apache-2.0](LICENSE)
