//! Snappy's framing format (Google's `framing_format.txt`): a stream
//! identifier, then chunks of at most 64 KiB of data each, compressed or
//! not, each with a masked CRC-32C of its data. Files (`.sz`) and streams
//! use it; it is what `snzip` writes and `snap`'s `FrameEncoder` produces.
//!
//! ```
//! use otf_compress::snappy::frame;
//!
//! let packed = frame::compress(b"framed, and checked, and framed")?;
//! assert_eq!(frame::decompress(&packed, 1024)?, b"framed, and checked, and framed");
//! # Ok::<(), otf_compress::Error>(())
//! ```

use alloc::{format, vec::Vec};

use super::{compress_into, decompress_into};
use crate::checksum::Crc32c;
use crate::lifecycle::{self, Lifecycle, Stage, Stream};
use crate::{Error, Progress, Result};

const FORMAT: &str = "snappy";

/// The stream identifier chunk: type 0xFF, length 6, `sNaPpY`.
const IDENTIFIER: [u8; 10] = [0xFF, 6, 0, 0, b's', b'N', b'a', b'P', b'p', b'Y'];
const COMPRESSED: u8 = 0x00;
const UNCOMPRESSED: u8 = 0x01;
const PADDING: u8 = 0xFE;
const STREAM_IDENTIFIER: u8 = 0xFF;

/// The most data one chunk may hold, uncompressed.
pub const MAX_CHUNK: usize = 1 << 16;
/// The longest a compressed chunk can be and still be valid: its CRC, then
/// at most 65,536 bytes of output, each element of which produces at least
/// one byte from at most six (a one-byte literal with a four-byte length).
/// Anything longer is refused before it is buffered.
const MAX_COMPRESSED_CHUNK: usize = 4 + 5 + 6 * MAX_CHUNK;

/// The checksum as the format stores it: rotated and offset, so that a CRC
/// of data that itself contains CRCs is not degenerate.
fn masked(data: &[u8]) -> u32 {
    let crc = Crc32c::of(data);
    crc.rotate_right(15).wrapping_add(0xA282_EAD8)
}

/// Compress `data` into a framed stream.
///
/// # Errors
///
/// Never in practice; the signature matches the other formats'.
pub fn compress(data: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = Encoder::new();
    let mut out = encoder.push(data)?;
    out.extend(encoder.finish()?);
    Ok(out)
}

/// Decompress a whole framed stream, producing at most `limit` bytes.
///
/// # Errors
///
/// Returns [`Error`] for a missing stream identifier, a reserved chunk type
/// that may not be skipped, a CRC mismatch, a malformed or truncated chunk,
/// or more than `limit` bytes of output.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut decoder = Decoder::new(limit);
    let mut out = decoder.push(data)?;
    out.extend(decoder.finish()?);
    Ok(out)
}

/// An incremental framed-stream decompressor. It holds at most one chunk
/// (under 400 KiB) between calls, and the 64 KiB the last one decoded to:
/// skippable chunks are skipped as they arrive, not buffered.
#[derive(Debug)]
pub struct Decoder {
    limit: usize,
    produced: usize,
    /// Bytes of the chunk in progress, header included.
    pending: Vec<u8>,
    /// Bytes still to skip of a padding or skippable chunk.
    skipping: usize,
    seen_identifier: bool,
    /// What the last chunk decoded to, and how much has been handed out.
    data: Vec<u8>,
    emitted: usize,
    life: Lifecycle,
}

impl Decoder {
    /// A decoder that refuses to produce more than `limit` bytes.
    #[must_use]
    pub const fn new(limit: usize) -> Self {
        Self {
            limit,
            produced: 0,
            pending: Vec::new(),
            skipping: 0,
            seen_identifier: false,
            data: Vec::new(),
            emitted: 0,
            life: Lifecycle::Open,
        }
    }

    /// Decode `data`, returning the output of every chunk it completes.
    ///
    /// # Errors
    ///
    /// As [`decompress`]; and after an error, the same error again.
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

    /// End the stream: an error if it stops inside a chunk.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the stream ends mid-chunk, or after an error.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        lifecycle::finish(self)
    }
}

impl Stream for Decoder {
    const FORMAT: &'static str = FORMAT;

    fn life(&mut self) -> &mut Lifecycle {
        &mut self.life
    }

    fn held(&self) -> &[u8] {
        self.data.get(self.emitted..).unwrap_or(&[])
    }

    fn release(&mut self, count: usize) {
        self.emitted += count;
    }

    /// Decode up to and including one chunk that holds data: 64 KiB at most.
    fn advance(&mut self, input: &[u8], _want: usize) -> Result<(usize, Stage)> {
        let mut data = input;
        while !data.is_empty() {
            if self.skipping > 0 {
                let n = self.skipping.min(data.len());
                self.skipping -= n;
                data = data.get(n..).unwrap_or(&[]);
                continue;
            }
            // Gather the four-byte header, then the chunk.
            if self.pending.len() < 4 {
                let n = (4 - self.pending.len()).min(data.len());
                self.pending.extend_from_slice(data.get(..n).unwrap_or(&[]));
                data = data.get(n..).unwrap_or(&[]);
                if self.pending.len() < 4 {
                    break;
                }
            }
            let Some(&[kind, a, b, c]) = self.pending.get(..4) else {
                break;
            };
            let length = usize::from(a) | (usize::from(b) << 8) | (usize::from(c) << 16);
            if !self.seen_identifier && kind != STREAM_IDENTIFIER {
                return Err(Error::malformed(
                    FORMAT,
                    "the stream does not begin with the stream identifier",
                ));
            }
            match kind {
                PADDING | 0x80..=0xFD => {
                    self.pending.clear();
                    self.skipping = length;
                    continue;
                }
                0x02..=0x7F => {
                    return Err(Error::unsupported(
                        FORMAT,
                        format!("chunk type {kind:#04x} is reserved and may not be skipped"),
                    ));
                }
                _ => {}
            }
            let most = match kind {
                STREAM_IDENTIFIER => 6,
                COMPRESSED => MAX_COMPRESSED_CHUNK,
                _ => 4 + MAX_CHUNK,
            };
            if length > most {
                return Err(Error::malformed(
                    FORMAT,
                    format!("a chunk of type {kind:#04x} is {length} bytes long"),
                ));
            }
            let want = 4 + length - self.pending.len();
            let n = want.min(data.len());
            self.pending.extend_from_slice(data.get(..n).unwrap_or(&[]));
            data = data.get(n..).unwrap_or(&[]);
            if n < want {
                break;
            }
            // Out of `self` for the call, then back, keeping its allocation.
            let mut chunk = core::mem::take(&mut self.pending);
            let result = self.chunk(kind, chunk.get(4..).unwrap_or(&[]));
            chunk.clear();
            self.pending = chunk;
            if result.is_err() {
                // What a bad chunk decoded to is not output.
                self.data.clear();
            }
            result?;
            if !self.held().is_empty() {
                return Ok((input.len() - data.len(), Stage::Working));
            }
        }
        Ok((input.len(), Stage::Hungry))
    }

    fn end(&mut self) -> Result<()> {
        if self.pending.is_empty() && self.skipping == 0 {
            Ok(())
        } else {
            Err(Error::truncated(FORMAT, "the stream ends inside a chunk"))
        }
    }
}

impl Decoder {
    /// Decode one whole chunk's body into `data`.
    fn chunk(&mut self, kind: u8, body: &[u8]) -> Result<()> {
        self.data.clear();
        self.emitted = 0;
        if kind == STREAM_IDENTIFIER {
            if body != IDENTIFIER.get(4..).unwrap_or(&[]) {
                return Err(Error::malformed(FORMAT, "the stream identifier is wrong"));
            }
            self.seen_identifier = true;
            return Ok(());
        }
        let Some((&[a, b, c, d], payload)) = body.split_first_chunk::<4>() else {
            return Err(Error::malformed(
                FORMAT,
                "a data chunk is shorter than its CRC",
            ));
        };
        let expected = u32::from_le_bytes([a, b, c, d]);
        let room = self.limit - self.produced;
        if kind == COMPRESSED {
            let stated = super::decompressed_len(payload)?;
            if stated > MAX_CHUNK {
                return Err(Error::malformed(
                    FORMAT,
                    format!("a chunk holds {stated} bytes, over the 65,536 allowed"),
                ));
            }
            decompress_into(payload, room, &mut self.data).map_err(|e| {
                if e.kind() == crate::ErrorKind::LimitExceeded {
                    self.limit_error()
                } else {
                    e
                }
            })?;
        } else {
            if payload.len() > room {
                return Err(self.limit_error());
            }
            self.data.extend_from_slice(payload);
        }
        if masked(&self.data) != expected {
            return Err(Error::check(FORMAT, "a chunk's CRC-32C does not match"));
        }
        self.produced += self.data.len();
        Ok(())
    }

    fn limit_error(&self) -> Error {
        Error::limit(
            FORMAT,
            format!("the stream expands beyond the {} byte limit", self.limit),
        )
    }
}

/// An incremental framed-stream compressor: input is gathered into chunks
/// of 64 KiB, each stored uncompressed if compressing saves less than an
/// eighth, as `snap` and `snzip` decide.
#[derive(Debug, Default)]
pub struct Encoder {
    pending: Vec<u8>,
    started: bool,
    finished: bool,
}

impl Encoder {
    /// A new encoder.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: Vec::new(),
            started: false,
            finished: false,
        }
    }

    /// Compress `data`, returning every whole chunk it completes.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after [`Encoder::finish`].
    pub fn push(&mut self, mut data: &[u8]) -> Result<Vec<u8>> {
        let mut out = self.start()?;
        while !data.is_empty() {
            let n = (MAX_CHUNK - self.pending.len()).min(data.len());
            self.pending.extend_from_slice(data.get(..n).unwrap_or(&[]));
            data = data.get(n..).unwrap_or(&[]);
            if self.pending.len() == MAX_CHUNK {
                self.chunk(&mut out)?;
            }
        }
        Ok(out)
    }

    /// Write what has been pushed as a chunk, so a reader can decode it now.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after [`Encoder::finish`].
    pub fn flush(&mut self) -> Result<Vec<u8>> {
        let mut out = self.start()?;
        self.chunk(&mut out)?;
        Ok(out)
    }

    /// End the stream and return the rest of the output.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the stream has already been finished.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        let out = self.flush()?;
        self.finished = true;
        Ok(out)
    }

    /// The stream identifier, the first time any output is asked for.
    fn start(&mut self) -> Result<Vec<u8>> {
        if self.finished {
            return Err(Error::usage(FORMAT, "the stream has already been finished"));
        }
        if self.started {
            return Ok(Vec::new());
        }
        self.started = true;
        Ok(IDENTIFIER.to_vec())
    }

    /// Write the pending data, if any, as one chunk.
    fn chunk(&mut self, out: &mut Vec<u8>) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let data = core::mem::take(&mut self.pending);
        let crc = masked(&data);
        let mut packed = Vec::with_capacity(super::max_compressed_len(data.len()));
        compress_into(&data, &mut packed)?;
        let (kind, body) = if packed.len() < data.len() - data.len() / 8 {
            (COMPRESSED, packed.as_slice())
        } else {
            (UNCOMPRESSED, data.as_slice())
        };
        let length = (4 + body.len()) as u32;
        out.push(kind);
        out.extend_from_slice(length.to_le_bytes().get(..3).unwrap_or(&[]));
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(body);
        self.pending = data;
        self.pending.clear();
        Ok(())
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
    use crate::ErrorKind;
    use alloc::vec;

    fn corpus() -> Vec<Vec<u8>> {
        crate::snappy::tests::corpus()
    }

    #[test]
    fn everything_round_trips_in_any_chunking() {
        for data in corpus() {
            let packed = compress(&data).unwrap();
            assert!(packed.starts_with(&IDENTIFIER));
            assert!(decompress(&packed, data.len()).unwrap() == data);
            for size in [1, 3, 4, 5, 1000, 70_000] {
                let mut decoder = Decoder::new(data.len());
                let mut out = Vec::new();
                for piece in packed.chunks(size) {
                    out.extend(decoder.push(piece).unwrap());
                }
                out.extend(decoder.finish().unwrap());
                assert!(out == data, "pieces of {size}");
            }
        }
    }

    #[test]
    fn the_encoder_streams_and_flushes() {
        let data = &corpus()[8];
        let mut encoder = Encoder::new();
        let mut decoder = Decoder::new(data.len());
        let mut decoded = Vec::new();
        for (i, piece) in data.chunks(10_007).enumerate() {
            let mut out = encoder.push(piece).unwrap();
            if i % 2 == 0 {
                out.extend(encoder.flush().unwrap());
                decoded.extend(decoder.push(&out).unwrap());
                assert_eq!(
                    decoded.len(),
                    ((i + 1) * 10_007).min(data.len()),
                    "behind after a flush"
                );
            } else {
                decoded.extend(decoder.push(&out).unwrap());
            }
        }
        decoded.extend(decoder.push(&encoder.finish().unwrap()).unwrap());
        assert!(decoded == *data);
        assert!(encoder.push(b"x").is_err());
        assert!(encoder.finish().is_err());
        // Without flushes, streaming equals one shot.
        let mut encoder = Encoder::new();
        let mut out = Vec::new();
        for piece in data.chunks(999) {
            out.extend(encoder.push(piece).unwrap());
        }
        out.extend(encoder.finish().unwrap());
        assert_eq!(out, compress(data).unwrap());
    }

    #[test]
    fn incompressible_chunks_are_stored() {
        let noise = &corpus()[6];
        let packed = compress(noise).unwrap();
        assert_eq!(packed[IDENTIFIER.len()], UNCOMPRESSED);
        let text = &corpus()[5];
        assert_eq!(compress(text).unwrap()[IDENTIFIER.len()], COMPRESSED);
    }

    /// Chunks built by hand: padding and skippable chunks are skipped, and
    /// a second stream identifier (concatenated streams) is accepted.
    #[test]
    fn skippable_chunks_and_concatenation() {
        let mut stream = IDENTIFIER.to_vec();
        stream.extend_from_slice(&[PADDING, 3, 0, 0, 0, 0, 0]);
        stream.extend_from_slice(&[0x80, 2, 0, 0, 9, 9]);
        let mut data_chunk = vec![UNCOMPRESSED, 7, 0, 0];
        data_chunk.extend_from_slice(&masked(b"abc").to_le_bytes());
        data_chunk.extend_from_slice(b"abc");
        stream.extend_from_slice(&data_chunk);
        stream.extend_from_slice(&IDENTIFIER);
        stream.extend_from_slice(&data_chunk);
        assert_eq!(decompress(&stream, 100).unwrap(), b"abcabc");
        assert_eq!(decompress(&[], 100).unwrap(), b"");
        assert_eq!(decompress(&IDENTIFIER, 100).unwrap(), b"");
    }

    #[test]
    fn bad_streams_are_errors_of_the_right_kind() {
        let kind = |data: &[u8]| decompress(data, 1 << 20).unwrap_err().kind();
        let good = compress(b"some data, some data, some data").unwrap();
        // No identifier; a wrong one; a reserved unskippable chunk.
        assert_eq!(kind(&good[IDENTIFIER.len()..]), ErrorKind::Malformed);
        let mut wrong = good.clone();
        wrong[4] = b'S';
        assert_eq!(kind(&wrong), ErrorKind::Malformed);
        let mut reserved = IDENTIFIER.to_vec();
        reserved.extend_from_slice(&[0x02, 0, 0, 0]);
        assert_eq!(kind(&reserved), ErrorKind::Unsupported);
        // A flipped data bit fails the CRC; a flipped CRC bit too.
        let mut flipped = good.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 1;
        assert!(decompress(&flipped, 1 << 20).is_err());
        let mut crc = good.clone();
        crc[IDENTIFIER.len() + 4] ^= 1;
        assert_eq!(kind(&crc), ErrorKind::CheckMismatch);
        // Truncation anywhere is an error at finish.
        for cut in 1..good.len() {
            if cut == IDENTIFIER.len() {
                continue;
            }
            assert!(decompress(&good[..cut], 1 << 20).is_err(), "cut at {cut}");
        }
        // An uncompressed chunk over 64 KiB; an absurdly long compressed one.
        let mut big = IDENTIFIER.to_vec();
        big.extend_from_slice(&[UNCOMPRESSED, 5, 0, 1]);
        assert_eq!(kind(&big), ErrorKind::Malformed);
        let mut long = IDENTIFIER.to_vec();
        long.extend_from_slice(&[COMPRESSED, 0xFF, 0xFF, 0xFF]);
        assert_eq!(kind(&long), ErrorKind::Malformed);
    }

    #[test]
    fn the_limit_holds_at_its_boundary() {
        let data = vec![5_u8; 200_000];
        let packed = compress(&data).unwrap();
        assert_eq!(decompress(&packed, 200_000).unwrap(), data);
        assert_eq!(
            decompress(&packed, 199_999).unwrap_err().kind(),
            ErrorKind::LimitExceeded
        );
        let noise = &corpus()[6];
        let packed = compress(noise).unwrap();
        assert_eq!(
            decompress(&packed, noise.len() - 1).unwrap_err().kind(),
            ErrorKind::LimitExceeded
        );
    }

    #[test]
    fn the_streaming_contract() {
        let packed = compress(&corpus()[5]).unwrap();
        let mut decoder = Decoder::new(10);
        assert!(decoder.push(&[]).unwrap().is_empty());
        let error = decoder.push(&packed).unwrap_err();
        assert_eq!(decoder.push(&packed).unwrap_err(), error);
        assert_eq!(decoder.finish().unwrap_err(), error);
        let mut decoder = Decoder::new(1 << 20);
        decoder.push(&packed).unwrap();
        decoder.finish().unwrap();
        assert_eq!(decoder.push(b"x").unwrap_err().kind(), ErrorKind::Usage);
    }
}
