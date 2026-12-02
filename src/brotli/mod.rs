//! Brotli (RFC 7932).
//!
//! The codec is Dropbox's pure-Rust port of Google's reference implementation
//! (`brotli-decompressor`, and `brotli` for encoding with the `brotli-encode`
//! feature), with no `unsafe`, under our API (P1): the output limit,
//! streaming with bounded memory, and our [`Error`].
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

#[cfg(feature = "brotli-encode")]
mod encode;
mod heap;

#[cfg(feature = "brotli-encode")]
pub use encode::{Encoder, Options, Quality, compress, compress_with};

use alloc::boxed::Box;
use alloc::{format, string::String, vec::Vec};
use core::fmt;

use brotli_decompressor::{BrotliDecompressStream, BrotliResult, BrotliState};

use crate::{Error, Result};
use heap::Heap;

/// Output is produced in pieces of at most this many bytes.
const CHUNK: usize = 64 * 1024;

/// Decompress a whole Brotli stream, producing at most `limit` bytes.
///
/// # Errors
///
/// Returns [`Error`] for a malformed or truncated stream, bytes after its
/// end, or output beyond `limit`.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut decoder = Decoder::new(limit);
    let mut out = decoder.push(data)?;
    out.extend_from_slice(&decoder.finish()?);
    Ok(out)
}

/// An incremental Brotli decompressor.
///
/// Memory is bounded by the stream's window (at most 16 MiB under RFC 7932)
/// and the decoder's tables, not by the length of the output.
pub struct Decoder {
    life: crate::lifecycle::Lifecycle,
    state: Box<BrotliState<Heap, Heap, Heap>>,
    produced: usize,
    limit: usize,
    finished: bool,
    /// Output space, kept between calls: one allocation per decoder, not
    /// per `push`, so tiny pushes cost no more than their bytes.
    buffer: Vec<u8>,
}

impl fmt::Debug for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder")
            .field("produced", &self.produced)
            .field("limit", &self.limit)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl Decoder {
    /// A decompressor that will produce at most `limit` bytes in total.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            state: Box::new(BrotliState::new_strict(Heap, Heap, Heap)),
            life: crate::lifecycle::Lifecycle::default(),
            buffer: Vec::new(),
            produced: 0,
            limit,
            finished: false,
        }
    }

    /// Whether the end of the stream has been decoded.
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        self.finished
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
        if let Some(answer) = self.life.before_push(data, "brotli") {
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
    /// As [`decompress`], except that truncation is reported by
    /// [`Decoder::finish`].
    fn push_inner(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        if data.is_empty() {
            return Ok(out);
        }
        if self.finished {
            return Err(trailing());
        }
        let mut available_in = data.len();
        let mut input_offset = 0;
        loop {
            // Never ask for more than one byte past the limit, so exceeding
            // it is detected without producing the excess.
            let room = (self.limit - self.produced).saturating_add(1).min(CHUNK);
            if self.buffer.len() < room {
                self.buffer.resize(room, 0);
            }
            let buffer = self.buffer.get_mut(..room).unwrap_or(&mut []);
            let mut available_out = room;
            let mut output_offset = 0;
            let mut total_out = 0;
            let result = BrotliDecompressStream(
                &mut available_in,
                &mut input_offset,
                data,
                &mut available_out,
                &mut output_offset,
                buffer,
                &mut total_out,
                &mut self.state,
            );
            let produced = buffer.get(..output_offset).unwrap_or(&[]);
            if self.produced + produced.len() > self.limit {
                return Err(Error::malformed(
                    "brotli",
                    format!("stream expands beyond the {} byte limit", self.limit),
                ));
            }
            self.produced += produced.len();
            out.extend_from_slice(produced);
            match result {
                BrotliResult::NeedsMoreOutput => {}
                BrotliResult::NeedsMoreInput => return Ok(out),
                BrotliResult::ResultSuccess => {
                    self.finished = true;
                    if available_in > 0 {
                        return Err(trailing());
                    }
                    return Ok(out);
                }
                BrotliResult::ResultFailure => return Err(self.failure()),
            }
        }
    }

    /// Declare the input over.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the stream did not reach its end.
    fn finish_inner(&mut self) -> Result<Vec<u8>> {
        if self.finished {
            Ok(Vec::new())
        } else {
            Err(Error::malformed("brotli", "stream is truncated"))
        }
    }

    /// The decoder's reason for a failure, in words.
    fn failure(&self) -> Error {
        // `BROTLI_DECODER_ERROR_FORMAT_PADDING_1` becomes "format padding 1".
        let code = format!("{:?}", self.state.error_code);
        let words: String = code
            .trim_start_matches("BROTLI_DECODER_ERROR_")
            .trim_start_matches("BROTLI_DECODER_")
            .chars()
            .map(|c| {
                if c == '_' {
                    ' '
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect();
        Error::malformed("brotli", format!("invalid stream ({words})"))
    }
}

fn trailing() -> Error {
    Error::malformed("brotli", "bytes follow the end of the stream")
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
        assert!(error.to_string().contains("invalid stream"), "{error}");
        // Reserved meta-block bits set.
        assert!(decompress(&[0x1b, 0x13, 0x00, 0x00, 0xff, 0xff], 100).is_err());
    }
}
