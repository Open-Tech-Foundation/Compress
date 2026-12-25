//! Brotli (RFC 7932).
//!
//! Decoding is our own, written from the RFC, whose dictionary and tables it
//! carries (`scripts/gen-brotli-tables.py` reads them out of its text).
//! Encoding, with the `brotli-encode` feature, is Dropbox's pure-Rust port of
//! Google's encoder, with no `unsafe`, under our API (P1).
//!
//! Only RFC 7932 streams are accepted. The non-standard "large window"
//! extension, which lets a stream demand a window of up to 1 GiB, is
//! refused, so a decoder never holds more than the RFC's 16 MiB window plus
//! its tables, whatever the input claims.
//!
//! ```
//! # fn main() -> Result<(), otf_compress::Error> {
//! use otf_compress::brotli;
//!
//! // `10x10y.compressed` from Google's Brotli test vectors.
//! let packed = [0x1b, 0x13, 0x00, 0x00, 0xa4, 0xb0, 0xb2, 0xea, 0x81, 0x47, 0x02, 0x8a];
//! assert_eq!(brotli::decompress(&packed, 1024)?, b"XXXXXXXXXXYYYYYYYYYY");
//! # Ok(())
//! # }
//! ```

mod codes;
mod decode;
#[cfg(feature = "brotli-encode")]
mod encode;
#[cfg(feature = "brotli-encode")]
mod heap;
mod tables;
mod words;

#[cfg(feature = "brotli-encode")]
pub use encode::{Encoder, Options, Quality, compress, compress_with};

use alloc::{boxed::Box, vec::Vec};
use core::fmt;

use crate::lifecycle::{self, Lifecycle, Stage, Stream};
use crate::{Error, Progress, Result};
use decode::Core;

fn malformed(detail: &str) -> Error {
    Error::malformed("brotli", detail)
}

fn truncated() -> Error {
    Error::truncated("brotli", "stream is truncated")
}

/// Decompress a whole Brotli stream, producing at most `limit` bytes.
///
/// # Errors
///
/// Returns [`Error`] for a malformed or truncated stream, bytes after its
/// end, or output beyond `limit`.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    Core::whole(data, limit)
}

/// An incremental Brotli decompressor.
///
/// Memory is bounded by the stream's window (at most 16 MiB under RFC 7932),
/// 65 KiB more for output not yet handed over, and the decoder's tables, not
/// by the length of the output. The window is allocated as output comes, so a
/// short stream costs little whatever window it asks for.
pub struct Decoder {
    life: Lifecycle,
    core: Box<Core>,
}

impl fmt::Debug for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder")
            .field("produced", &self.core.produced())
            .field("limit", &self.core.limit())
            .field("finished", &self.core.is_finished())
            .finish_non_exhaustive()
    }
}

impl Decoder {
    /// A decompressor that will produce at most `limit` bytes in total.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            life: Lifecycle::default(),
            core: Core::new(limit),
        }
    }

    /// Whether the end of the stream has been decoded.
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        self.core.is_finished()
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
    const FORMAT: &'static str = "brotli";

    fn life(&mut self) -> &mut Lifecycle {
        &mut self.life
    }

    fn held(&self) -> &[u8] {
        self.core.waiting()
    }

    fn release(&mut self, count: usize) {
        self.core.take(count);
    }

    fn advance(&mut self, input: &[u8], want: usize) -> Result<(usize, Stage)> {
        self.core.advance(input, want)
    }

    fn end(&mut self) -> Result<()> {
        if self.is_finished() {
            Ok(())
        } else {
            Err(truncated())
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values and assert shapes directly"
)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    /// `10x10y.compressed` from Google's test vectors.
    const TEN_TEN: [u8; 12] = [
        0x1b, 0x13, 0x00, 0x00, 0xa4, 0xb0, 0xb2, 0xea, 0x81, 0x47, 0x02, 0x8a,
    ];
    const TEN_TEN_PLAIN: &[u8] = b"XXXXXXXXXXYYYYYYYYYY";

    #[test]
    fn google_vectors_decode() {
        assert_eq!(decompress(&TEN_TEN, 20).unwrap(), TEN_TEN_PLAIN);
        assert_eq!(
            decompress(&[0x0b, 0x00, 0x80, 0x58, 0x03], 1).unwrap(),
            b"X"
        );
        assert_eq!(decompress(&[0x06], 0).unwrap(), b"");
    }

    #[test]
    fn any_chunking_agrees() {
        for chunk in 1..=TEN_TEN.len() {
            let mut decoder = Decoder::new(20);
            let mut out = Vec::new();
            for piece in TEN_TEN.chunks(chunk) {
                out.extend(decoder.push(piece).unwrap());
            }
            out.extend(decoder.finish().unwrap());
            assert_eq!(out, TEN_TEN_PLAIN, "chunk {chunk}");
            assert!(decoder.is_finished());
        }
    }

    #[test]
    fn the_limit_holds_exactly() {
        assert!(
            decompress(&TEN_TEN, 19)
                .unwrap_err()
                .detail()
                .contains("limit")
        );
        assert!(decompress(&TEN_TEN, 0).is_err());
        assert_eq!(decompress(&TEN_TEN, 20).unwrap().len(), 20);
    }

    #[test]
    fn truncation_and_trailing_bytes_are_errors() {
        for len in 0..TEN_TEN.len() {
            assert!(
                decompress(&TEN_TEN[..len], 100).is_err(),
                "truncated to {len}"
            );
        }
        let mut long = TEN_TEN.to_vec();
        long.push(0);
        assert!(
            decompress(&long, 100)
                .unwrap_err()
                .detail()
                .contains("follow the end")
        );
        let mut decoder = Decoder::new(100);
        decoder.push(&TEN_TEN).unwrap();
        assert!(decoder.push(&[1]).is_err());
    }

    #[test]
    fn corruption_is_an_error_with_a_reason() {
        // WBITS 0b0010001 is the large-window escape, which RFC 7932 does
        // not define and the decoder refuses.
        let error = decompress(&[0x11, 0x3e], 100).unwrap_err();
        assert_eq!(error.format(), "brotli");
        assert!(error.to_string().contains("window bits"), "{error}");
        // Reserved meta-block bits set.
        assert!(decompress(&[0x1b, 0x13, 0x00, 0x00, 0xff, 0xff], 100).is_err());
    }
}
