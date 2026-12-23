//! Raw deflate (RFC 1951), both directions.
//!
//! ```
//! use otf_compress::deflate::{self, Level};
//!
//! let packed = deflate::compress(b"abcabcabcabc", Level::DEFAULT)?;
//! assert_eq!(deflate::decompress(&packed, 1024)?, b"abcabcabcabc");
//! # Ok::<(), otf_compress::Error>(())
//! ```

mod blocks;
pub(crate) mod encode;
pub(crate) mod inflate;
mod lz77;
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
    exact: bool,
}

impl Decoder {
    /// A decompressor that will produce at most `limit` bytes in total.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            inflater: Inflater::new(limit),
            life: crate::lifecycle::Lifecycle::default(),
            exact: false,
        }
    }

    /// Hold the input to exactly one stream: a byte after the final block is
    /// an error, where by default it is ignored.
    ///
    /// The default suits containers that pad what follows a stream (PDF);
    /// this suits a transport whose input *is* the stream, such as HTTP's
    /// `Content-Encoding` or the web's `DecompressionStream`, where ignored
    /// bytes are bytes a reader on the other side may see differently.
    #[must_use]
    pub const fn exact(mut self) -> Self {
        self.exact = true;
        self
    }

    /// An error if the stream has ended and input follows it.
    fn check_end(&self) -> Result<()> {
        if self.exact && self.inflater.is_finished() && self.inflater.unconsumed_input() > 0 {
            return Err(crate::Error::malformed(
                "deflate",
                "input continues after the end of the stream",
            ));
        }
        Ok(())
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
        self.check_end()?;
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
        self.check_end()?;
        Ok(out)
    }
}
