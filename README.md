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

Each format is a module and a Cargo feature: `deflate` (and `zlib`), `gzip`,
`lzw`, `packbits`, `runlength`, `zstd` are on by default; `brotli` (decode) and
`brotli-encode` are opt-in because Brotli is the one format with dependencies. Every module has the
same shape: `decompress(data, limit)`, a streaming `Decoder` with `push` and
`finish` where the format allows, and `compress`. The checksums (`Crc32`, `Adler32`) are always built.
`std` is optional and adds no format. The names from `otf-pixels-compress`
(`zlib_compress`, `Inflater`, `LzwDecoder`, …) still work.

## Checked against

| Format | Reference |
|---|---|
| Deflate, zlib | C zlib (via Python and `flate2`), both ways, every level |
| gzip | GNU `gzip` and `flate2`, both ways, every level and header flag, multi-member |
| LZW | libtiff byte for byte; Ghostscript (PDF) and `weezl`, both ways |
| PackBits | libtiff, both ways |
| RunLength | Ghostscript, byte for byte |
| Brotli | Google's test vectors; the `brotli` tool both ways at every quality and window; Dropbox's encoder byte for byte |
| Zstandard | libzstd and the `zstd` tool, both ways, at every level; long mode and trained dictionaries; the zstd repository's golden files |

Performance against the references is in [docs/BENCHMARKS.md](docs/BENCHMARKS.md).

## Development

Every check CI runs is a [`tsr`](https://tsr.opentechf.org/) task in
`tasks.toml`: `tsr ci` is what a pull request must pass. The tests compare
against reference zlib (through `python3`) and libtiff (through Pillow);
`tsr fuzz` needs nightly and `cargo-fuzz`.

## License

[Apache-2.0](LICENSE)
