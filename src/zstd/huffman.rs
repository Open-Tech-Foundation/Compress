//! Huffman-coded literals (RFC 8878 §4.2): the tree description, the
//! decoding table, and one- and four-stream decoding.

use alloc::{format, vec, vec::Vec};

use super::bits::BackwardReader;
use super::fse::{State, Table as FseTable};
use crate::{Error, Result};

/// The longest code accepted.
///
/// RFC 8878 §4.2.1 "limits the maximum code length to 11 bits", but libzstd,
/// the reference, decodes tables up to 12 bits (`HUF_TABLELOG_MAX`), and real
/// streams use them: the zstd repository's golden dictionary
/// `http-dict-missing-symbols` has 255 weights summing to 2048, which makes
/// the implied last code 12 bits long. Accepting what the reference accepts
/// costs a 4096-cell table at most.
const MAX_BITS: u32 = 12;
/// At most 255 weights are described; the last symbol's is implied.
const MAX_WEIGHTS: usize = 255;

/// A decoding table indexed by the next `max_bits` bits of a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Table {
    max_bits: u32,
    /// `(symbol, code length)` per index.
    cells: Vec<(u8, u8)>,
    /// Every symbol's weight, the derived last one included: what an encoder
    /// needs to code with this table (a dictionary's, reused).
    pub(crate) weights: Vec<u8>,
}

impl Table {
    /// Read a tree description (§4.2.1) from the start of `data`; returns the
    /// table and the bytes the description used.
    pub(crate) fn read(data: &[u8]) -> Result<(Self, usize)> {
        let Some((&header, rest)) = data.split_first() else {
            return Err(Error::malformed(
                "zstd",
                "a Huffman tree description is missing",
            ));
        };
        let (weights, used) = if header < 128 {
            let size = usize::from(header);
            let Some(compressed) = rest.get(..size) else {
                return Err(Error::malformed(
                    "zstd",
                    "a Huffman tree description is truncated",
                ));
            };
            (fse_weights(compressed)?, 1 + size)
        } else {
            let count = usize::from(header) - 127;
            let size = count.div_ceil(2);
            let Some(packed) = rest.get(..size) else {
                return Err(Error::malformed(
                    "zstd",
                    "a Huffman tree description is truncated",
                ));
            };
            let weights = (0..count)
                .map(|i| {
                    let byte = packed.get(i / 2).copied().unwrap_or(0);
                    if i % 2 == 0 { byte >> 4 } else { byte & 0x0F }
                })
                .collect();
            (weights, 1 + size)
        };
        Ok((Self::from_weights(weights)?, used))
    }

    /// Build the table from the described weights, deriving the last one.
    fn from_weights(mut weights: Vec<u8>) -> Result<Self> {
        let mut total: u32 = 0;
        for &weight in &weights {
            if u32::from(weight) > MAX_BITS {
                return Err(Error::malformed(
                    "zstd",
                    format!("Huffman weight {weight} is too large"),
                ));
            }
            if weight > 0 {
                total += 1 << (weight - 1);
            }
        }
        if total == 0 {
            return Err(Error::malformed(
                "zstd",
                "a Huffman tree has no weighted symbols",
            ));
        }
        let max_bits = 32 - total.leading_zeros();
        if max_bits > MAX_BITS {
            return Err(Error::malformed(
                "zstd",
                "a Huffman tree's codes would exceed 12 bits",
            ));
        }
        let rest = (1 << max_bits) - total;
        if !rest.is_power_of_two() {
            return Err(Error::malformed(
                "zstd",
                "a Huffman tree's weights do not complete a code",
            ));
        }
        weights.push(rest.trailing_zeros() as u8 + 1);

        // Codes go out by increasing weight, then by symbol: each weight-`w`
        // symbol fills 2^(w−1) consecutive cells.
        let mut start = [0_usize; MAX_BITS as usize + 2];
        let mut position = 0;
        for weight in 1..=MAX_BITS as usize + 1 {
            if let Some(slot) = start.get_mut(weight) {
                *slot = position;
            }
            let count = weights
                .iter()
                .filter(|&&w| usize::from(w) == weight)
                .count();
            position += count << (weight - 1);
        }
        let mut cells = vec![(0_u8, 0_u8); 1 << max_bits];
        for (symbol, &weight) in weights.iter().enumerate() {
            if weight == 0 {
                continue;
            }
            let Some(at) = start.get_mut(usize::from(weight)) else {
                continue;
            };
            let span = 1 << (weight - 1);
            let length = (max_bits + 1 - u32::from(weight)) as u8;
            if let Some(run) = cells.get_mut(*at..*at + span) {
                run.fill((symbol as u8, length));
            }
            *at += span;
        }
        Ok(Self {
            max_bits,
            cells,
            weights,
        })
    }

    /// Decode exactly `count` symbols from one stream, which must end exactly.
    fn decode_stream(&self, stream: &[u8], count: usize, out: &mut Vec<u8>) -> Result<()> {
        let mut reader = BackwardReader::new(stream)?;
        for _ in 0..count {
            let index = reader.peek(self.max_bits) as usize;
            let (symbol, length) = self.cells.get(index).copied().unwrap_or((0, 0));
            reader.skip(u32::from(length));
            out.push(symbol);
        }
        if !reader.exhausted() {
            return Err(Error::malformed(
                "zstd",
                "a Huffman stream does not end where its literals do",
            ));
        }
        Ok(())
    }

    /// Decode `count` literals from one stream or four (§3.1.1.3.1.6).
    pub(crate) fn decode(
        &self,
        data: &[u8],
        four: bool,
        count: usize,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        out.reserve(count);
        if !four {
            return self.decode_stream(data, count, out);
        }
        let Some((jump, streams)) = data.split_at_checked(6) else {
            return Err(Error::malformed(
                "zstd",
                "a four-stream literals section lacks its jump table",
            ));
        };
        let &[a0, a1, b0, b1, c0, c1] = jump else {
            return Err(Error::malformed(
                "zstd",
                "a four-stream literals section lacks its jump table",
            ));
        };
        let size = |lo: u8, hi: u8| usize::from(u16::from_le_bytes([lo, hi]));
        let sizes = [size(a0, a1), size(b0, b1), size(c0, c1)];
        let first_three: usize = sizes.iter().sum();
        let Some(last) = streams.len().checked_sub(first_three) else {
            return Err(Error::malformed(
                "zstd",
                "a jump table claims more than the literals hold",
            ));
        };
        let segment = count.div_ceil(4);
        let Some(last_count) = count.checked_sub(3 * segment) else {
            return Err(Error::malformed(
                "zstd",
                "too few literals for four streams",
            ));
        };
        let mut at = 0;
        for (n, (size, symbols)) in sizes
            .into_iter()
            .chain([last])
            .zip([segment, segment, segment, last_count])
            .enumerate()
        {
            let Some(stream) = streams.get(at..at + size) else {
                return Err(Error::malformed(
                    "zstd",
                    format!("Huffman stream {} is truncated", n + 1),
                ));
            };
            self.decode_stream(stream, symbols, out)?;
            at += size;
        }
        Ok(())
    }
}

/// Decode FSE-compressed weights (§4.2.1.2): two interleaved states over one
/// table, until the stream runs out.
pub(crate) fn fse_weights(data: &[u8]) -> Result<Vec<u8>> {
    let (table, used) = FseTable::read(data, 15, 6)?;
    let Some(stream) = data.get(used..) else {
        return Err(Error::malformed("zstd", "Huffman weights are truncated"));
    };
    let mut reader = BackwardReader::new(stream)?;
    // The two states take turns; `current` decodes next.
    let mut current = State::new(&mut reader, &table);
    let mut other = State::new(&mut reader, &table);
    let mut weights = Vec::new();
    // "If updating state after decoding a symbol would require more bits than
    // remain in the stream, it is assumed that extra bits are zero. Then,
    // symbols for each of the final states are decoded and the process is
    // complete."
    loop {
        if weights.len() >= MAX_WEIGHTS {
            return Err(Error::malformed("zstd", "too many Huffman weights"));
        }
        weights.push(current.symbol(&table));
        current.update(&mut reader, &table);
        if reader.overflowed() {
            weights.push(other.symbol(&table));
            break;
        }
        core::mem::swap(&mut current, &mut other);
    }
    if weights.len() > MAX_WEIGHTS {
        return Err(Error::malformed("zstd", "too many Huffman weights"));
    }
    Ok(weights)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values"
)]
mod tests {
    use super::*;

    /// RFC 8878 §4.2.1.1's example: weights 4, 3, 2, 0, 1 and an implied 1.
    #[test]
    fn the_rfc_example_tree() {
        let table = Table::from_weights(vec![4, 3, 2, 0, 1]).unwrap();
        assert_eq!(table.max_bits, 4);
        // Literal 0: "1", 1: "01", 2: "001", 4: "0000", 5: "0001".
        let code = |symbol: u8| {
            let first = table.cells.iter().position(|&(s, _)| s == symbol).unwrap();
            let (_, length) = table.cells[first];
            (first >> (4 - length), length)
        };
        assert_eq!(code(0), (0b1, 1));
        assert_eq!(code(1), (0b01, 2));
        assert_eq!(code(2), (0b001, 3));
        assert_eq!(code(4), (0b0000, 4));
        assert_eq!(code(5), (0b0001, 4));
        assert!(
            table.cells.iter().all(|&(s, _)| s != 3),
            "weight 0 has no code"
        );
    }

    #[test]
    fn direct_weights_decode_a_stream() {
        // Four symbols, direct representation: header 127 + 3, weights
        // 1, 1, 2 packed in nibbles; the implied last weight is 3.
        let (table, used) = Table::read(&[130, 0x11, 0x20]).unwrap();
        assert_eq!(used, 3);
        // Codes: 0 → 000, 1 → 001, 2 → 01, 3 → 1. The stream holds "1",
        // "01", "000" from its top, under the end marker at bit 6.
        let byte = 0b0110_1000;
        let mut out = Vec::new();
        table.decode(&[byte], false, 3, &mut out).unwrap();
        assert_eq!(out, [3, 2, 0]);
    }

    /// As libzstd accepts: weights summing to 2048 imply a 12-bit code.
    #[test]
    fn twelve_bit_tables_are_accepted() {
        // 1024 + 512 + … + 1 + 1 = 2048, so the implied weight is 12.
        let weights = vec![11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 1];
        let table = Table::from_weights(weights).unwrap();
        assert_eq!(table.max_bits, 12);
        assert_eq!(table.cells.len(), 4096);
    }

    #[test]
    fn bad_trees_are_errors() {
        assert!(Table::read(&[]).is_err());
        assert!(Table::read(&[130, 0x11]).is_err(), "truncated");
        assert!(Table::from_weights(vec![0, 0]).is_err(), "no weights");
        assert!(
            Table::from_weights(vec![13, 1]).is_err(),
            "weight too large"
        );
        // 2048 = 2^11 already: the implied weight would need 13 bits.
        assert!(
            Table::from_weights(vec![12, 12]).is_err(),
            "codes past 12 bits"
        );
        assert!(
            Table::from_weights(vec![2, 1, 1, 1]).is_err(),
            "no power-of-two completion"
        );
    }
}
