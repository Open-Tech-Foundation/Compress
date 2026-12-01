# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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
- `tsr` tasks and CI: fmt, clippy, tests, docs, every feature combination, a
  `no_std` target build, MSRV 1.85 and fuzzing.

### Changed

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
