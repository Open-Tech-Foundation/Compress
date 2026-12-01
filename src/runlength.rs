//! PDF's `RunLengthDecode` filter (ISO 32000-1 §7.4.5).
//!
//! The same run coding as PackBits, except that header byte 128 marks the end
//! of the data. Decoding stops there, and whatever follows is not part of the
//! stream. Input that ends on a run boundary without the marker is accepted,
//! as PDF readers do; input that ends inside a run is an error.
//!
//! ```
//! use otf_compress::runlength;
//!
//! let packed = runlength::compress(b"aaaaaaabcd");
//! assert_eq!(packed.last(), Some(&128));
//! assert_eq!(runlength::decompress(&packed, 64)?, b"aaaaaaabcd");
//! # Ok::<(), otf_compress::Error>(())
//! ```

use alloc::vec::Vec;

use crate::Result;
use crate::rle::{self, Dialect};

/// The end-of-data marker.
const EOD: u8 = 128;

/// Compress `data`, ending with the end-of-data marker.
#[must_use]
pub fn compress(data: &[u8]) -> Vec<u8> {
    let mut out = rle::encode(data);
    out.push(EOD);
    out
}

/// Decompress `data` up to its end-of-data marker, producing at most `limit`
/// bytes.
///
/// # Errors
///
/// Returns [`crate::Error`] for a run cut short by the end of the input, or
/// output beyond `limit`.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    decompress_prefix(data, limit).map(|(out, _)| out)
}

/// As [`decompress`], also returning how many input bytes the stream used:
/// up to and including the end-of-data marker.
///
/// # Errors
///
/// As [`decompress`].
pub fn decompress_prefix(data: &[u8], limit: usize) -> Result<(Vec<u8>, usize)> {
    rle::decode(data, limit, Dialect::RunLength)
}
