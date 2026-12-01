//! zlib (RFC 1950): deflate with a two-byte header and an Adler-32 trailer.
//!
//! ```
//! use otf_compress::{deflate::Level, zlib};
//!
//! let packed = zlib::compress(b"abcabcabcabc", Level::DEFAULT)?;
//! assert_eq!(zlib::decompress(&packed, 1024)?, b"abcabcabcabc");
//! # Ok::<(), otf_compress::Error>(())
//! ```

use alloc::vec::Vec;

pub use crate::deflate::inflate::ZlibStream as Decoder;
use crate::{Result, deflate::Level};

/// Compress `data` into a zlib stream at `level`.
///
/// # Errors
///
/// Returns [`crate::Error`] only if `data` is too large to describe.
pub fn compress(data: &[u8], level: Level) -> Result<Vec<u8>> {
    crate::deflate::zlib_compress(data, level)
}

/// Decompress a whole zlib stream, verifying its Adler-32, producing at most
/// `limit` bytes.
///
/// # Errors
///
/// Returns [`crate::Error`] for a bad header, a checksum mismatch, a malformed
/// or truncated stream, or one that would produce more than `limit` bytes.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    crate::deflate::inflate::zlib_decompress(data, limit)
}
