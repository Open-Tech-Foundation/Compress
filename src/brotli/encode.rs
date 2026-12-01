//! Brotli compression, through Dropbox's `brotli` (a port of Google's
//! encoder), with `unsafe` absent and no `std` (P1).

use alloc::boxed::Box;
use alloc::{format, vec, vec::Vec};
use core::fmt;

use brotli::enc::BrotliAlloc;
use brotli::enc::encode::{
    BrotliEncoderOperation, BrotliEncoderParameter, BrotliEncoderStateStruct,
};

use super::heap::Heap;
use crate::{Error, Result};

impl BrotliAlloc for Heap {}

/// Output is produced in pieces of at most this many bytes.
const CHUNK: usize = 64 * 1024;

/// A compression quality, 0 (fastest) to 11 (smallest).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Quality(u8);

impl Quality {
    /// Quality 0: the fastest.
    pub const FASTEST: Self = Self(0);
    /// Quality 5: a common choice for compressing as data is served.
    pub const BALANCED: Self = Self(5);
    /// Quality 11: the smallest output, and the `brotli` tool's default.
    pub const BEST: Self = Self(11);

    /// A quality from 0 to 11.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] for a value above 11.
    pub fn new(quality: u8) -> Result<Self> {
        if quality > 11 {
            return Err(Error::malformed(
                "brotli",
                format!("quality {quality} is outside 0..=11"),
            ));
        }
        Ok(Self(quality))
    }

    /// The quality as a number.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl Default for Quality {
    fn default() -> Self {
        Self::BEST
    }
}

/// Encoder settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// The compression quality.
    pub quality: Quality,
    /// The window as a power of two, 10 to 24 (RFC 7932's range). Larger
    /// reaches further back; a decoder needs this much memory.
    pub window_bits: u8,
}

impl Default for Options {
    /// Quality 11 and a 4 MiB window (22 bits), as the `brotli` tool uses.
    fn default() -> Self {
        Self {
            quality: Quality::BEST,
            window_bits: 22,
        }
    }
}

/// Compress `data` at `quality` with the default window.
///
/// # Errors
///
/// Returns [`Error`] only if the encoder fails, which it does not for valid
/// settings.
pub fn compress(data: &[u8], quality: Quality) -> Result<Vec<u8>> {
    compress_with(
        data,
        &Options {
            quality,
            ..Options::default()
        },
    )
}

/// Compress `data` with `options`.
///
/// # Errors
///
/// Returns [`Error`] for a window outside 10..=24.
pub fn compress_with(data: &[u8], options: &Options) -> Result<Vec<u8>> {
    let mut encoder = Encoder::new(options)?;
    encoder.size_hint(data.len());
    let mut out = encoder.push(data)?;
    out.extend(encoder.finish()?);
    Ok(out)
}

/// An incremental Brotli compressor.
pub struct Encoder {
    state: Box<BrotliEncoderStateStruct<Heap>>,
    finished: bool,
}

impl fmt::Debug for Encoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encoder")
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl Encoder {
    /// An encoder with `options`.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] for a window outside 10..=24.
    pub fn new(options: &Options) -> Result<Self> {
        if !(10..=24).contains(&options.window_bits) {
            return Err(Error::malformed(
                "brotli",
                format!("window of {} bits is outside 10..=24", options.window_bits),
            ));
        }
        let mut state = Box::new(BrotliEncoderStateStruct::new(Heap));
        state.set_parameter(
            BrotliEncoderParameter::BROTLI_PARAM_QUALITY,
            u32::from(options.quality.0),
        );
        state.set_parameter(
            BrotliEncoderParameter::BROTLI_PARAM_LGWIN,
            u32::from(options.window_bits),
        );
        Ok(Self {
            state,
            finished: false,
        })
    }

    /// Tell the encoder how much input to expect, which lets it size its
    /// window and tables; optional.
    pub fn size_hint(&mut self, size: usize) {
        let hint = u32::try_from(size).unwrap_or(u32::MAX);
        self.state
            .set_parameter(BrotliEncoderParameter::BROTLI_PARAM_SIZE_HINT, hint);
    }

    /// Compress `data`, returning whatever output is ready.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after [`Encoder::finish`], or if the encoder fails.
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        self.run(BrotliEncoderOperation::BROTLI_OPERATION_PROCESS, data)
    }

    /// Return everything given so far in decodable form, so a reader can
    /// decode it before the stream ends; costs a few bytes each time.
    ///
    /// # Errors
    ///
    /// As [`Encoder::push`].
    pub fn flush(&mut self) -> Result<Vec<u8>> {
        self.run(BrotliEncoderOperation::BROTLI_OPERATION_FLUSH, &[])
    }

    /// End the stream and return the rest of the output.
    ///
    /// # Errors
    ///
    /// As [`Encoder::push`].
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        let out = self.run(BrotliEncoderOperation::BROTLI_OPERATION_FINISH, &[])?;
        self.finished = true;
        Ok(out)
    }

    fn run(&mut self, operation: BrotliEncoderOperation, data: &[u8]) -> Result<Vec<u8>> {
        if self.finished {
            return Err(Error::malformed(
                "brotli",
                "the stream has already been finished",
            ));
        }
        let mut out = Vec::new();
        let mut available_in = data.len();
        let mut input_offset = 0;
        let mut buffer = vec![0_u8; CHUNK];
        loop {
            let mut available_out = CHUNK;
            let mut output_offset = 0;
            let mut total_out = None;
            let ok = self.state.compress_stream(
                operation,
                &mut available_in,
                data,
                &mut input_offset,
                &mut available_out,
                &mut buffer,
                &mut output_offset,
                &mut total_out,
                &mut |_, _, _, _| (),
            );
            if !ok {
                return Err(Error::malformed("brotli", "the encoder failed"));
            }
            out.extend_from_slice(buffer.get(..output_offset).unwrap_or(&[]));
            let done = match operation {
                BrotliEncoderOperation::BROTLI_OPERATION_FINISH => self.state.is_finished(),
                BrotliEncoderOperation::BROTLI_OPERATION_FLUSH => !self.state.has_more_output(),
                _ => available_in == 0 && !self.state.has_more_output(),
            };
            if done && output_offset < CHUNK {
                return Ok(out);
            }
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values"
)]
mod tests {
    use super::*;
    use crate::brotli::{Decoder, decompress};

    fn sample() -> Vec<u8> {
        let mut data = b"Brotli compression for HTTP responses. ".repeat(400);
        data.extend((0..20_000_u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8));
        data
    }

    #[test]
    fn every_quality_and_window_round_trips() {
        let data = sample();
        for quality in 0..=11 {
            for window_bits in [10, 16, 22, 24] {
                let options = Options {
                    quality: Quality::new(quality).unwrap(),
                    window_bits,
                };
                let packed = compress_with(&data, &options).unwrap();
                assert_eq!(
                    decompress(&packed, data.len()).unwrap(),
                    data,
                    "q{quality} w{window_bits}"
                );
            }
        }
        assert_eq!(
            decompress(&compress(&[], Quality::BEST).unwrap(), 0).unwrap(),
            b""
        );
    }

    #[test]
    fn higher_quality_is_smaller() {
        let data = sample();
        let fast = compress(&data, Quality::FASTEST).unwrap().len();
        let best = compress(&data, Quality::BEST).unwrap().len();
        assert!(best < fast, "q11 {best} bytes, q0 {fast}");
    }

    #[test]
    fn streaming_with_flushes_is_decodable_as_it_goes() {
        let data = sample();
        let mut encoder = Encoder::new(&Options {
            quality: Quality::BALANCED,
            ..Options::default()
        })
        .unwrap();
        let mut decoder = Decoder::new(data.len());
        let mut decoded = Vec::new();
        let mut packed = Vec::new();
        let mut given = 0;
        for piece in data.chunks(7_000) {
            packed.extend(encoder.push(piece).unwrap());
            packed.extend(encoder.flush().unwrap());
            given += piece.len();
            decoded.extend(decoder.push(&packed).unwrap());
            packed.clear();
            // After a flush, everything given so far decodes.
            assert_eq!(decoded, data[..given]);
        }
        packed.extend(encoder.finish().unwrap());
        decoded.extend(decoder.push(&packed).unwrap());
        decoded.extend(decoder.finish().unwrap());
        assert_eq!(decoded, data);
        assert!(encoder.push(b"more").is_err(), "pushing after finish");
    }

    #[test]
    fn bad_settings_are_errors() {
        assert!(Quality::new(12).is_err());
        assert!(
            Encoder::new(&Options {
                window_bits: 9,
                ..Options::default()
            })
            .is_err()
        );
        assert!(
            Encoder::new(&Options {
                window_bits: 25,
                ..Options::default()
            })
            .is_err()
        );
    }
}
