//! The bit reader of the formats that pack bits least-significant first and
//! are decoded as input arrives: deflate and Brotli.
//!
//! Resuming in the middle of an item is by *checkpoint*: a decoder saves the
//! reader's position before each step, and if the input runs out, restores
//! it and tries the step again when more arrives. The decoding is therefore
//! written once, in straight lines, and is the same whether the input comes
//! in one piece or a thousand.

use alloc::vec::Vec;

use crate::Error;

/// How much consumed input [`BitReader::compact`] lets accumulate before
/// dropping it.
pub(crate) const COMPACT_AT: usize = 64 * 1024;

/// The first piece of a stream to feed a reader, and the most at a time.
const FIRST_PIECE: usize = 64;
const MAX_PIECE: usize = 64 * 1024;

/// Why a decode step stopped early.
///
/// `NeedInput` is not an error: it means the step was rewound and should be
/// retried once more bytes arrive. Keeping it distinct from a real failure is
/// what makes "the stream is truncated" and "the stream is not finished yet"
/// different answers rather than the same one.
#[derive(Debug)]
pub(crate) enum Halt {
    /// The input ran out mid-item; the reader is to be rewound.
    NeedInput,
    /// The stream is invalid and no amount of further input will help.
    Fatal(Error),
}

impl From<Error> for Halt {
    fn from(error: Error) -> Self {
        Self::Fatal(error)
    }
}

/// The result of a step that may pause for more input.
pub(crate) type Step<T> = core::result::Result<T, Halt>;

/// Reads bits least-significant-first.
///
/// Owns its input so that more can be appended mid-stream. Consumed bytes are
/// dropped by [`BitReader::compact`], which is what keeps a long stream from
/// accumulating in memory. The fields are open to the decoders' fast loops,
/// which keep them in registers.
#[derive(Debug, Default)]
pub(crate) struct BitReader {
    pub(crate) data: Vec<u8>,
    /// Index of the next byte to load.
    pub(crate) position: usize,
    /// Bits not yet consumed, right-aligned; zero above `count`.
    pub(crate) bits: u64,
    /// How many bits in `bits` are valid.
    pub(crate) count: u32,
}

/// A saved reader position, so a step that runs out of input can be rewound.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Checkpoint {
    position: usize,
    bits: u64,
    count: u32,
}

impl BitReader {
    /// Append more input.
    pub(crate) fn feed(&mut self, more: &[u8]) {
        if self.position == self.data.len() {
            self.data.clear();
            self.position = 0;
        }
        self.data.extend_from_slice(more);
    }

    #[inline]
    pub(crate) fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            position: self.position,
            bits: self.bits,
            count: self.count,
        }
    }

    #[inline]
    pub(crate) fn restore(&mut self, at: Checkpoint) {
        self.position = at.position;
        self.bits = at.bits;
        self.count = at.count;
    }

    /// Drop input that has been consumed and can never be rewound to.
    ///
    /// Safe only at a checkpoint boundary, which is where the caller calls it.
    /// Dropping shifts every unread byte down, so it waits until the consumed
    /// prefix is both large and at least half the buffer: done after every
    /// symbol, that shift made decoding quadratic in the input size.
    #[inline]
    pub(crate) fn compact(&mut self) {
        if self.position >= COMPACT_AT && self.position * 2 >= self.data.len() {
            self.data.drain(..self.position);
            self.position = 0;
        }
    }

    /// How many whole bytes have not been consumed, those already in the bit
    /// buffer included.
    pub(crate) fn unconsumed_len(&self) -> usize {
        self.available() + (self.count / 8) as usize
    }

    /// Forget up to `most` whole bytes not yet consumed, from the end, and
    /// return how many: the caller still has them, and feeds them again.
    ///
    /// Bytes in the bit buffer count, as they are real input; what is left of
    /// a byte partly consumed does not, and at the end of a stream it is
    /// padding.
    pub(crate) fn give_back(&mut self, most: usize) -> usize {
        let back = most.min(self.unconsumed_len());
        let unread = back.min(self.available());
        self.data.truncate(self.data.len() - unread);
        // At most seven bytes, from the top of the bit buffer.
        self.count -= 8 * (back - unread) as u32;
        self.bits &= (1 << self.count) - 1;
        back
    }

    /// Load one byte at a time until at least `want` bits are buffered, if
    /// the input has them.
    #[inline]
    pub(crate) fn fill(&mut self, want: u32) {
        while self.count < want {
            let Some(&byte) = self.data.get(self.position) else {
                break;
            };
            self.bits |= u64::from(byte) << self.count;
            self.position += 1;
            self.count += 8;
        }
    }

    /// Buffer at least 56 bits, or all that the input has.
    #[cfg_attr(not(feature = "brotli"), allow(dead_code, reason = "used by brotli"))]
    #[inline]
    pub(crate) fn refill(&mut self) {
        let Some(&word) = self
            .data
            .get(self.position..)
            .and_then(|rest| rest.first_chunk::<8>())
        else {
            self.fill(56);
            return;
        };
        self.bits |= u64::from_le_bytes(word) << self.count;
        let bytes = (63 - self.count) >> 3;
        self.position += bytes as usize;
        self.count += 8 * bytes;
        self.bits &= (1 << self.count) - 1;
    }

    /// How many input bytes are not yet in the bit buffer.
    #[inline]
    pub(crate) fn available(&self) -> usize {
        self.data.len().saturating_sub(self.position)
    }

    /// Consume `n` bits (`n <= 32`).
    #[inline]
    pub(crate) fn take(&mut self, n: u32) -> Step<u32> {
        if n == 0 {
            return Ok(0);
        }
        self.fill(n);
        if self.count < n {
            return Err(Halt::NeedInput);
        }
        // `n <= 32`, so the mask fits and the cast cannot lose bits.
        let mask = (1_u64 << n) - 1;
        let value = (self.bits & mask) as u32;
        self.bits >>= n;
        self.count -= n;
        Ok(value)
    }

    /// Drop `n` buffered bits.
    #[inline]
    pub(crate) fn skip(&mut self, n: u32) -> Step<()> {
        if self.count < n {
            return Err(Halt::NeedInput);
        }
        self.bits >>= n;
        self.count -= n;
        Ok(())
    }

    /// Discard buffered bits back to a byte boundary, and return them.
    pub(crate) fn align(&mut self) -> u64 {
        let extra = self.count % 8;
        let dropped = self.bits & ((1 << extra) - 1);
        self.bits >>= extra;
        self.count -= extra;
        dropped
    }

    /// Fill the front of `out` with whole bytes, as many as there are; the
    /// reader must be byte-aligned already. Returns how many it took, so a
    /// stored block can be copied across as many feeds as it takes.
    pub(crate) fn take_bytes(&mut self, out: &mut [u8]) -> usize {
        // Buffered bits are consumed first, then raw input in one run.
        let mut taken = 0;
        for slot in out.iter_mut() {
            if self.count < 8 {
                break;
            }
            *slot = (self.bits & 0xFF) as u8;
            self.bits >>= 8;
            self.count -= 8;
            taken += 1;
        }
        let rest = self.data.get(self.position..).unwrap_or(&[]);
        let room = out.get_mut(taken..).unwrap_or(&mut []);
        let run = room.len().min(rest.len());
        if let (Some(to), Some(from)) = (room.get_mut(..run), rest.get(..run)) {
            to.copy_from_slice(from);
        }
        self.position += run;
        taken + run
    }
}

/// How much input to hand a [`BitReader`] at a time, for a decoder that
/// gives back what it did not need.
///
/// It starts small and doubles while the decoder asks for more, so that a
/// stream, or a call that stops soon, costs work in proportion to what it
/// used, however much input there is.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pieces(usize);

impl Pieces {
    pub(crate) const fn new() -> Self {
        Self(FIRST_PIECE)
    }

    /// Feed `reader` the next piece of `input` past `used`; returns whether
    /// there was one.
    pub(crate) fn feed(&mut self, reader: &mut BitReader, input: &[u8], used: &mut usize) -> bool {
        let rest = input.get(*used..).unwrap_or(&[]);
        let piece = rest.get(..self.0).unwrap_or(rest);
        reader.feed(piece);
        *used += piece.len();
        self.0 = (2 * self.0).min(MAX_PIECE);
        !piece.is_empty()
    }

    /// Take back from `reader` what it has not consumed of the `used` bytes
    /// fed to it, and return how many it did consume.
    pub(crate) fn settle(&mut self, reader: &mut BitReader, used: usize) -> usize {
        let back = reader.give_back(used);
        if back > self.0 / 2 {
            self.0 = (self.0 / 2).max(FIRST_PIECE);
        }
        used - back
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

    #[test]
    fn bytes_given_back_and_fed_again_read_the_same() {
        let data: Vec<u8> = (0..40_u8).map(|i| i.wrapping_mul(151) ^ 0x5A).collect();
        for skip in 0..=70 {
            for word in [false, true] {
                let mut reader = BitReader::default();
                reader.feed(&data);
                let mut left = skip;
                while left > 0 {
                    if word {
                        reader.refill();
                    }
                    let n = left.min(13);
                    reader.take(n).unwrap();
                    left -= n;
                }
                if word {
                    reader.refill();
                }
                // Everything but the byte that was partly read.
                let used = skip.div_ceil(8) as usize;
                assert_eq!(reader.unconsumed_len(), data.len() - used, "{skip}");
                assert_eq!(reader.give_back(5), 5);
                assert_eq!(reader.give_back(usize::MAX), data.len() - used - 5);
                assert_eq!(reader.unconsumed_len(), 0);
                reader.feed(&data[used..]);
                let expected = u32::from_le_bytes(data[used..used + 4].try_into().unwrap());
                reader.align();
                assert_eq!(reader.take(32).unwrap(), expected, "{skip}");
            }
        }
    }

    #[test]
    fn a_reader_short_of_bits_says_so_and_rewinds() {
        let mut reader = BitReader::default();
        reader.feed(&[0xFF, 0x01]);
        let at = reader.checkpoint();
        assert_eq!(reader.take(9).unwrap(), 0x1FF);
        assert!(matches!(reader.take(8), Err(Halt::NeedInput)));
        reader.restore(at);
        reader.feed(&[0x80]);
        assert_eq!(reader.take(24).unwrap(), 0x0080_01FF);
    }
}
