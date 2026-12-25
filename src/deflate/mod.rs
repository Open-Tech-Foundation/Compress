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

use crate::lifecycle::{self, Lifecycle, Stage, Stream};
use crate::{Error, Progress, Result};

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
    life: Lifecycle,
    exact: bool,
}

impl Decoder {
    /// A decompressor that will produce at most `limit` bytes in total.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            inflater: Inflater::new(limit),
            life: Lifecycle::default(),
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
        lifecycle::push(self, data)
    }

    /// Decode from `input` into `output`, stopping when it is full: see
    /// [`Progress`].
    ///
    /// # Errors
    ///
    /// As [`Self::push`], once the output before the error has been handed
    /// over.
    pub fn decode_into(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress> {
        lifecycle::decode_into(self, input, output)
    }

    /// Declare the input over and return the last of the output. Calling it
    /// again returns nothing.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if the input ended early or was invalid, or
    /// for an earlier error.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        lifecycle::finish(self)
    }
}

impl Stream for Decoder {
    const FORMAT: &'static str = "deflate";

    fn life(&mut self) -> &mut Lifecycle {
        &mut self.life
    }

    fn held(&self) -> &[u8] {
        self.inflater.waiting()
    }

    fn release(&mut self, count: usize) {
        self.inflater.take(count);
    }

    fn advance(&mut self, input: &[u8], want: usize) -> Result<(usize, Stage)> {
        let (used, stage) = self.inflater.advance(input, want)?;
        if self.exact && stage == Stage::Ended && used < input.len() {
            return Err(Error::malformed(
                "deflate",
                "input continues after the end of the stream",
            ));
        }
        Ok((used, stage))
    }

    fn end(&mut self) -> Result<()> {
        if self.inflater.is_finished() {
            Ok(())
        } else {
            Err(Error::truncated("deflate", "stream is truncated"))
        }
    }
}
