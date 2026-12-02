//! The two bit orders Zstandard uses.
//!
//! FSE table descriptions are read forwards, least-significant bit first.
//! Entropy-coded payloads (Huffman literals, FSE weights, sequences) are
//! written forwards and read *backwards*: the last byte's highest set bit
//! marks the end, and reading starts just below it (RFC 8878 §4.1).

use crate::{Error, Result};

/// Up to eight bytes of `data` from `at`, little-endian, zero past the end.
#[inline]
fn load(data: &[u8], at: usize) -> u64 {
    // Every read of every entropy-coded stream comes through here, so the
    // common case — eight bytes present — is one bounds check and one load.
    if let Some(Ok(bytes)) = data.get(at..at + 8).map(<[u8; 8]>::try_from) {
        return u64::from_le_bytes(bytes);
    }
    let mut bytes = [0_u8; 8];
    let available = data.get(at..).unwrap_or(&[]);
    let n = available.len().min(8);
    if let (Some(dst), Some(src)) = (bytes.get_mut(..n), available.get(..n)) {
        dst.copy_from_slice(src);
    }
    u64::from_le_bytes(bytes)
}

/// Reads a backward bitstream.
///
/// Reads past the start yield zero bits and set [`BackwardReader::overflowed`],
/// which is how the format marks some ends (§4.2.1.2) and a corruption in
/// others; callers decide which.
#[derive(Debug)]
pub(crate) struct BackwardReader<'a> {
    data: &'a [u8],
    /// Bits not yet read, counted from the start; negative once overflowed.
    remaining: i64,
}

impl<'a> BackwardReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Result<Self> {
        let Some(&last) = data.last() else {
            return Err(Error::malformed("zstd", "an entropy-coded stream is empty"));
        };
        if last == 0 {
            return Err(Error::malformed(
                "zstd",
                "an entropy-coded stream lacks its end marker",
            ));
        }
        let total = data.len() as i64 * 8 - i64::from(last.leading_zeros()) - 1;
        Ok(Self {
            data,
            remaining: total,
        })
    }

    /// The next `n` bits (at most 56) without consuming them.
    #[inline]
    pub(crate) fn peek(&self, n: u32) -> u64 {
        if n == 0 {
            return 0;
        }
        let mask = (1_u64 << n) - 1;
        let start = self.remaining - i64::from(n);
        if start >= 0 {
            (load(self.data, (start / 8) as usize) >> (start % 8)) & mask
        } else if self.remaining > 0 {
            // The low bits lie before the start: zeros.
            let have = self.remaining as u32;
            (load(self.data, 0) & ((1_u64 << have) - 1)) << (n - have)
        } else {
            0
        }
    }

    /// Consume `n` bits.
    #[inline]
    pub(crate) const fn skip(&mut self, n: u32) {
        self.remaining -= n as i64;
    }

    /// Read `n` bits (at most 56).
    #[inline]
    pub(crate) fn read(&mut self, n: u32) -> u64 {
        let value = self.peek(n);
        self.skip(n);
        value
    }

    /// Whether more bits were read than the stream holds.
    pub(crate) const fn overflowed(&self) -> bool {
        self.remaining < 0
    }

    /// Whether every bit has been read, and no more.
    pub(crate) const fn exhausted(&self) -> bool {
        self.remaining == 0
    }
}

/// Reads a forward, least-significant-bit-first bitstream.
#[derive(Debug)]
pub(crate) struct ForwardReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> ForwardReader<'a> {
    pub(crate) const fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    /// The next `n` bits (at most 32) without consuming them; zero past the end.
    pub(crate) fn peek(&self, n: u32) -> u32 {
        let word = load(self.data, self.position / 8) >> (self.position % 8);
        (word & ((1_u64 << n) - 1)) as u32
    }

    pub(crate) const fn skip(&mut self, n: u32) {
        self.position += n as usize;
    }

    pub(crate) fn read(&mut self, n: u32) -> u32 {
        let value = self.peek(n);
        self.skip(n);
        value
    }

    /// Bytes consumed, counting a partly read byte as consumed, or an error
    /// if reading ran past the end of the data.
    pub(crate) fn bytes_used(&self) -> Result<usize> {
        let used = self.position.div_ceil(8);
        if used > self.data.len() {
            return Err(Error::malformed(
                "zstd",
                "a table description runs past its data",
            ));
        }
        Ok(used)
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
    fn backward_reading_starts_below_the_marker() {
        // 0b0000_0101, 0b0001_0110: the marker is bit 4 of the last byte, so
        // the stream is the 12 bits 0110 0000_0101, read from the top.
        let data = [0b0000_0101, 0b0001_0110];
        let mut reader = BackwardReader::new(&data).unwrap();
        assert_eq!(reader.read(4), 0b0110);
        assert_eq!(reader.read(3), 0b000);
        assert_eq!(reader.read(5), 0b0_0101);
        assert!(reader.exhausted());
        assert_eq!(reader.read(3), 0, "reads past the start are zeros");
        assert!(reader.overflowed());
    }

    #[test]
    fn a_partial_read_at_the_start_is_zero_filled() {
        let mut reader = BackwardReader::new(&[0b1011, 0b1]).unwrap();
        assert_eq!(reader.read(6), 0b00_0010);
        assert_eq!(reader.read(4), 0b1100, "the two remaining bits, then zeros");
        assert!(reader.overflowed());
    }

    #[test]
    fn missing_markers_are_errors() {
        assert!(BackwardReader::new(&[]).is_err());
        assert!(BackwardReader::new(&[1, 0]).is_err());
        assert!(BackwardReader::new(&[0x80]).is_ok());
    }

    #[test]
    fn forward_reading_is_lsb_first() {
        let mut reader = ForwardReader::new(&[0b1010_0110, 0b0000_0011]);
        assert_eq!(reader.read(3), 0b110);
        assert_eq!(reader.read(7), 0b11_10100);
        assert_eq!(reader.bytes_used().unwrap(), 2);
        reader.skip(7);
        assert!(reader.bytes_used().is_err());
    }

    /// The windowed reader against a bit-by-bit model, over every width and
    /// many read patterns, including reads past the start.
    #[test]
    fn windowed_reads_match_a_bit_model() {
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for len in 1..40 {
            let mut data: alloc::vec::Vec<u8> = (0..len).map(|_| next() as u8).collect();
            if let Some(last) = data.last_mut() {
                *last |= 1 << (next() % 8);
                *last &= !(0xFF_u8.checked_shl(1 + (*last).ilog2()).unwrap_or(0));
            }
            let total = len as i64 * 8 - i64::from(data[len - 1].leading_zeros()) - 1;
            let bit = |i: i64| {
                if i < 0 {
                    0
                } else {
                    u64::from(data[(i / 8) as usize] >> (i % 8) & 1)
                }
            };
            let mut reader = BackwardReader::new(&data).unwrap();
            let mut remaining = total;
            while remaining > -20 {
                let n = (next() % 57) as u32;
                let expected =
                    (0..i64::from(n)).fold(0_u64, |v, k| v << 1 | bit(remaining - 1 - k));
                assert_eq!(
                    reader.read(n),
                    expected,
                    "len {len}, {n} bits at {remaining}"
                );
                remaining -= i64::from(n);
            }
        }
    }
}
