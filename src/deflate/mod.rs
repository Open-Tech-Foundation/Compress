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
mod stream;

use alloc::vec::Vec;

pub use encode::Level;
pub(crate) use encode::zlib_compress;
pub use inflate::Inflater;
pub use stream::{Encoder, Flush};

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
    life: crate::lifecycle::Lifecycle,
}

impl Decoder {
    /// A decompressor that will produce at most `limit` bytes in total.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            inflater: Inflater::new(limit),
            life: crate::lifecycle::Lifecycle::default(),
        }
    }

    /// Supply more compressed bytes and return whatever they decoded to.
    ///
    /// An empty `data` returns nothing. After an error, every call returns
    /// that error again; after [`Self::finish`], more input is an error.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] for malformed input, output beyond the
    /// limit, input after `finish`, or an earlier error.
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        if let Some(answer) = self.life.before_push(data, "deflate") {
            return answer;
        }
        let result = self.push_inner(data);
        self.life.record(result, false)
    }

    /// Declare the input over and return the last of the output. Calling it
    /// again returns nothing.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if the input ended early or was invalid, or
    /// for an earlier error.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        if let Some(answer) = self.life.before_finish() {
            return answer;
        }
        let result = self.finish_inner();
        self.life.record(result, true)
    }

    /// Supply more compressed bytes and return whatever they decoded to.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] for a malformed stream or exceeding the limit.
    fn push_inner(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        self.inflater.feed(data);
        let mut out = Vec::new();
        self.inflater.decode_into(&mut out)?;
        Ok(out)
    }

    /// Declare the input over and return the last of the output.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if the stream is truncated.
    fn finish_inner(&mut self) -> Result<Vec<u8>> {
        self.inflater.end_of_input();
        let mut out = Vec::new();
        self.inflater.decode_into(&mut out)?;
        if !self.inflater.is_finished() {
            return Err(crate::Error::truncated("deflate", "stream is truncated"));
        }
        Ok(out)
    }
}
