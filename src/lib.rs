//! Compression in pure Rust, with no dependencies, built for untrusted input.
//!
//! The crate is `no_std` + `alloc` and never does I/O: the caller reads and
//! writes, and hands over bytes or chunks. The optional `std` feature adds
//! conveniences only; no format needs it.
//!
//! # Formats
//!
//! Each format is a Cargo feature, all on by default:
//!
//! | Feature | Items |
//! | --- | --- |
//! | `deflate` | [`deflate`], [`zlib_compress`], [`Level`], [`inflate_to`], [`zlib_decompress`], [`Inflater`], [`ZlibStream`] |
//! | `lzw` | [`LzwEncoder`], [`LzwDecoder`], [`BitOrder`] |
//! | *(always)* | [`Crc32`], [`Adler32`] |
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

#![no_std]

extern crate alloc;
#[cfg(any(feature = "std", test))]
extern crate std;

mod checksum;
#[cfg(feature = "deflate")]
mod deflate;
#[cfg(feature = "deflate")]
mod inflate;
#[cfg(feature = "lzw")]
mod lzw;

pub use checksum::{Adler32, Crc32};
#[cfg(feature = "deflate")]
pub use deflate::{Level, deflate, zlib_compress};
#[cfg(feature = "deflate")]
pub use inflate::{Inflater, ZlibStream, inflate_to, zlib_decompress};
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
