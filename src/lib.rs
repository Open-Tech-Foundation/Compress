//! Compression in pure Rust, with no dependencies, built for untrusted input.
//!
//! The crate is `no_std` + `alloc` and never does I/O: the caller reads and
//! writes, and hands over bytes or chunks. The optional `std` feature adds
//! conveniences only; no format needs it.
//!
//! # Formats
//!
//! Each format is a module and a Cargo feature, all on by default except
//! Brotli, the one with dependencies (see P1 in the plan), and each
//! module has the same shape: `decompress(data, limit)`, a streaming
//! `Decoder` where the format allows one, and `compress`.
//!
//! | Feature | Module | Format |
//! | --- | --- | --- |
//! | `brotli`, `brotli-encode` *(not default)* | [`brotli`] | Brotli (RFC 7932), via Dropbox's crates |
//! | `deflate` | [`deflate`](mod@deflate), [`zlib`] | Deflate (RFC 1951) and zlib (RFC 1950) |
//! | `gzip` | [`gzip`] | gzip (RFC 1952), multi-member |
//! | `lzw` | [`lzw`] | LZW in the GIF, TIFF and PDF dialects |
//! | `packbits` | [`packbits`] | PackBits (TIFF, Apple) |
//! | `runlength` | [`runlength`] | PDF `RunLengthDecode` |
//! | `zstd` | [`zstd`] | Zstandard (RFC 8878), with dictionaries |
//! | *(always)* | | [`Crc32`], [`Adler32`], [`Xxh64`] |
//!
//! The names the crate had when it was `otf-pixels-compress`
//! ([`zlib_compress`], [`Inflater`], [`LzwDecoder`], …) remain at the root.
//!
//! # Example
//!
//! ```
//! # #[cfg(feature = "deflate")]
//! # fn main() -> Result<(), otf_compress::Error> {
//! use otf_compress::{Level, zlib_compress, zlib_decompress};
//!
//! let data = b"hello hello hello hello";
//! let packed = zlib_compress(data, Level::new(6)?)?;
//! let unpacked = zlib_decompress(&packed, 1 << 20)?; // refuses more than 1 MiB
//! assert_eq!(unpacked, data);
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "deflate"))]
//! # fn main() {}
//! ```
//!
//! # Safety
//!
//! Every parser here reads attacker-controlled bytes and returns errors rather
//! than panicking. Every decoder takes an output limit, so a decompression
//! bomb is an error rather than unbounded memory. `unsafe_code = "forbid"`
//! means the classic decompressor failure — an out-of-bounds write through a
//! back-reference — is unrepresentable rather than merely avoided.
//!
//! What is and is not bounded (input size, CPU, each decoder's memory between
//! calls) is set out in the repository's `SECURITY.md`.

#![no_std]

extern crate alloc;
#[cfg(any(feature = "std", test))]
extern crate std;

#[cfg(feature = "brotli")]
pub mod brotli;
mod checksum;
#[cfg(feature = "deflate")]
pub mod deflate;
#[cfg(feature = "gzip")]
pub mod gzip;
#[cfg(any(feature = "deflate", feature = "brotli", feature = "zstd"))]
mod lifecycle;
#[cfg(feature = "lzw")]
pub mod lzw;
#[cfg(feature = "packbits")]
pub mod packbits;
#[cfg(any(feature = "packbits", feature = "runlength"))]
mod rle;
#[cfg(feature = "runlength")]
pub mod runlength;
#[cfg(feature = "deflate")]
pub mod zlib;
#[cfg(feature = "zstd")]
pub mod zstd;

pub use checksum::{Adler32, Crc32, Xxh64};
// The names `otf-pixels-compress` used, kept working (C0).
#[cfg(feature = "deflate")]
pub use deflate::Level;
#[cfg(feature = "deflate")]
pub use deflate::encode::{deflate, zlib_compress};
#[cfg(feature = "deflate")]
pub use deflate::inflate::{Inflater, ZlibStream, inflate_to, zlib_decompress};
#[cfg(feature = "lzw")]
pub use lzw::{BitOrder, LzwDecoder, LzwEncoder};

use alloc::string::String;
use core::fmt;

/// A compression or checksum failure.
///
/// Always caused by malformed input or by a caller-declared bound being
/// exceeded — never by an internal invariant, which is why there is no
/// "internal error" variant to handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// Which format the bytes claimed to be, for the caller's message.
    format: &'static str,
    detail: String,
}

impl Error {
    /// Report bytes that are invalid for `format`.
    #[must_use]
    pub fn malformed(format: &'static str, detail: impl Into<String>) -> Self {
        Self {
            format,
            detail: detail.into(),
        }
    }

    /// The format tag, suitable for a caller's own error type.
    #[must_use]
    pub const fn format(&self) -> &'static str {
        self.format
    }

    /// What went wrong.
    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "malformed {} data: {}", self.format, self.detail)
    }
}

impl core::error::Error for Error {}

/// The result of a compression operation.
pub type Result<T> = core::result::Result<T, Error>;
