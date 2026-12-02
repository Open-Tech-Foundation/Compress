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

use crate::checksum::Adler32;
pub use crate::deflate::Flush;
pub use crate::deflate::inflate::ZlibStream as Decoder;
use crate::{Error, Result, deflate::Level};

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

/// An incremental zlib compressor: the header, a streaming deflate body, and
/// the Adler-32 at the end.
///
/// With no flushes its output is byte for byte what [`compress`] produces
/// for all the input at once.
#[derive(Debug)]
pub struct Encoder {
    deflate: crate::deflate::Encoder,
    level: Level,
    adler: Adler32,
    started: bool,
    finished: bool,
}

impl Encoder {
    /// An encoder at `level`.
    #[must_use]
    pub fn new(level: Level) -> Self {
        Self {
            deflate: crate::deflate::Encoder::new(level),
            level,
            adler: Adler32::new(),
            started: false,
            finished: false,
        }
    }

    /// Compress `data`, returning whatever output is ready.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after [`Encoder::finish`].
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        let mut out = self.start()?;
        self.adler.update(data);
        out.extend(self.deflate.push(data)?);
        Ok(out)
    }

    /// Make everything pushed so far decodable; see [`Flush`].
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after [`Encoder::finish`].
    pub fn flush(&mut self, mode: Flush) -> Result<Vec<u8>> {
        let mut out = self.start()?;
        out.extend(self.deflate.flush(mode)?);
        Ok(out)
    }

    /// End the stream and return the rest of the output.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the stream has already been finished.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        let mut out = self.start()?;
        out.extend(self.deflate.finish()?);
        out.extend_from_slice(&self.adler.finish().to_be_bytes());
        self.finished = true;
        Ok(out)
    }

    /// The header, the first time any output is asked for.
    fn start(&mut self) -> Result<Vec<u8>> {
        if self.finished {
            return Err(Error::usage("zlib", "the stream has already been finished"));
        }
        if self.started {
            return Ok(Vec::new());
        }
        self.started = true;
        Ok(crate::deflate::encode::zlib_header(self.level).to_vec())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests operate on known-good values")]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn the_streaming_encoder_matches_one_shot() {
        let data = b"zlib streams, pushed in pieces. ".repeat(4000);
        for level in [Level::NONE, Level::FAST, Level::DEFAULT, Level::BEST] {
            for input in [&data[..], &[]] {
                let mut encoder = Encoder::new(level);
                let mut out = Vec::new();
                for piece in input.chunks(999) {
                    out.extend(encoder.push(piece).unwrap());
                }
                out.extend(encoder.finish().unwrap());
                assert_eq!(out, compress(input, level).unwrap(), "{level:?}");
            }
        }
    }

    #[test]
    fn a_flushed_stream_decodes_up_to_the_flush() {
        let mut encoder = Encoder::new(Level::DEFAULT);
        let mut out = encoder.push(b"first ").unwrap();
        out.extend(encoder.flush(Flush::Sync).unwrap());
        let mut decoder = Decoder::new(100);
        assert_eq!(decoder.push(&out).unwrap(), b"first ");
        let mut rest = encoder.push(b"second").unwrap();
        rest.extend(encoder.finish().unwrap());
        assert_eq!(decoder.push(&rest).unwrap(), b"second");
        assert_eq!(decoder.finish().unwrap(), vec![0_u8; 0]);
        assert!(encoder.push(b"x").is_err());
        assert!(encoder.finish().is_err());
    }
}
