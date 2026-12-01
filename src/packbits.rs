//! PackBits: the byte-oriented run-length coding of TIFF (compression 32773)
//! and Apple's `PackBits`.
//!
//! Header byte 128 is a no-operation. TIFF codes each row separately; that
//! is the caller's concern, since this module sees only bytes.
//!
//! ```
//! use otf_compress::packbits;
//!
//! let packed = packbits::compress(b"aaaaaaabcd");
//! assert_eq!(packbits::decompress(&packed, 64)?, b"aaaaaaabcd");
//! # Ok::<(), otf_compress::Error>(())
//! ```

use alloc::vec::Vec;

use crate::Result;
use crate::rle::{self, Dialect};

/// Compress `data`. The output is never more than one byte per 128 longer
/// than the input.
#[must_use]
pub fn compress(data: &[u8]) -> Vec<u8> {
    rle::encode(data)
}

/// Decompress all of `data`, producing at most `limit` bytes.
///
/// # Errors
///
/// Returns [`crate::Error`] for a run cut short by the end of the input, or
/// output beyond `limit`.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    rle::decode(data, limit, Dialect::PackBits).map(|(out, _)| out)
}
