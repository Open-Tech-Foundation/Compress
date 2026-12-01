//! Raw deflate (RFC 1951), both directions.
//!
//! ```
//! use otf_compress::deflate::{self, Level};
//!
//! let packed = deflate::compress(b"abcabcabcabc", Level::DEFAULT)?;
//! assert_eq!(deflate::decompress(&packed, 1024)?, b"abcabcabcabc");
//! # Ok::<(), otf_compress::Error>(())
//! ```

pub(crate) mod encode;
pub(crate) mod inflate;

use alloc::vec::Vec;

pub use encode::Level;
pub(crate) use encode::zlib_compress;
pub use inflate::Inflater;

use crate::Result;

/// Compress `data` into a raw deflate stream at `level`.
///
/// # Errors
///
/// Returns [`crate::Error`] only if `data` is too large to describe.
pub fn compress(data: &[u8], level: Level) -> Result<Vec<u8>> {
    encode::deflate(data, level)
}

/// Decompress a whole raw deflate stream, producing at most `limit` bytes.
///
/// # Errors
///
/// Returns [`crate::Error`] for a malformed or truncated stream, or one that
/// would produce more than `limit` bytes.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    inflate::inflate_to(data, limit)
}

/// An incremental raw deflate decompressor with bounded memory: it retains
/// the 32 KiB window and the input not yet decoded, never the whole output.
#[derive(Debug)]
pub struct Decoder {
    inflater: Inflater,
}

impl Decoder {
    /// A decompressor that will produce at most `limit` bytes in total.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            inflater: Inflater::new(limit),
        }
    }

    /// Supply more compressed bytes and return whatever they decoded to.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] for a malformed stream or exceeding the limit.
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        self.inflater.feed(data);
        self.inflater.decode()?;
        Ok(self.inflater.take_output())
    }

    /// Declare the input over and return the last of the output.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if the stream is truncated.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        self.inflater.end_of_input();
        self.inflater.decode()?;
        if !self.inflater.is_finished() {
            return Err(crate::Error::malformed("deflate", "stream is truncated"));
        }
        Ok(self.inflater.take_output())
    }
}
