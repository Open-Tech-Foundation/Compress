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
/// The bits that index a table whose longest code is no longer than this, as
/// none libzstd writes is. Shorter tables are filled out to it, so that the
/// index comes from a shift by a constant.
const INDEX_BITS: u32 = 11;
/// At most 255 weights are described; the last symbol's is implied.
const MAX_WEIGHTS: usize = 255;

/// One cell of a table, for a code and any bits after it.
///
/// From the bottom: the symbol; two to the code's length, from bit 8; and the
/// length, from bit 24. Multiplying by the power takes the code off a window,
/// for less than a shift by an amount not known until run time costs; and the
/// lengths of five cells of codes up to [`INDEX_BITS`] long can be added up
/// without taking them apart, as what is below them stays below.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Cell(u32);

impl Cell {
    const fn new(symbol: u8, length: u32) -> Self {
        Self(length << 24 | 1 << (length + 8) | symbol as u32)
    }

    #[inline(always)]
    const fn symbol(self) -> u8 {
        self.0 as u8
    }

    const fn length(self) -> u32 {
        self.0 >> 24
    }

    /// What `window` holds after this cell's code.
    #[inline(always)]
    const fn advance(self, window: u64) -> u64 {
        window.wrapping_mul((self.0 >> 8 & 0xFFFF) as u64)
    }
}

/// A decoding table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Table {
    max_bits: u32,
    /// Indexed by the next [`INDEX_BITS`] bits of a stream, or by twelve if
    /// a code is that long.
    cells: Vec<Cell>,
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
        // With none of weight 1, no code has the length that the weights are
        // said to imply. libzstd refuses these too.
        if !weights.contains(&1) {
            return Err(Error::malformed(
                "zstd",
                "a Huffman tree has no code of its greatest length",
            ));
        }

        // Codes go out by increasing weight, then by symbol: each weight-`w`
        // symbol fills 2^(w−1) consecutive cells of a table of `max_bits`
        // bits, and each of those as many of this one as share its bits.
        let index_bits = max_bits.max(INDEX_BITS);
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
            position += count << (weight as u32 - 1 + index_bits - max_bits);
        }
        let mut cells = vec![Cell::default(); 1 << index_bits];
        for (symbol, &weight) in weights.iter().enumerate() {
            if weight == 0 {
                continue;
            }
            let Some(at) = start.get_mut(usize::from(weight)) else {
                continue;
            };
            // Every index that begins with the code.
            let span = 1 << (u32::from(weight) - 1 + index_bits - max_bits);
            let length = max_bits + 1 - u32::from(weight);
            if let Some(run) = cells.get_mut(*at..*at + span) {
                run.fill(Cell::new(symbol as u8, length));
            }
            *at += span;
        }
        Ok(Self {
            max_bits,
            cells,
            weights,
        })
    }

    /// Decode a stream's last symbols, to fill `out`; it must end exactly.
    fn decode_rest(&self, reader: &mut BackwardReader<'_>, out: &mut [u8]) -> Result<()> {
        let shift = 64 - self.max_bits.max(INDEX_BITS);
        for slot in out {
            let index = (reader.window() >> shift) as usize;
            let cell = self.cells.get(index).copied().unwrap_or_default();
            reader.skip(cell.length());
            *slot = cell.symbol();
        }
        if !reader.exhausted() {
            return Err(Error::malformed(
                "zstd",
                "a Huffman stream does not end where its literals do",
            ));
        }
        Ok(())
    }

    /// Decode five symbols at a time from `N` streams side by side, so the
    /// processor works on all of them at once. Returns how many symbols it
    /// decoded from each, stopping before any output or stream runs short.
    #[inline(never)]
    fn decode_rounds<const N: usize>(
        &self,
        readers: &mut [BackwardReader<'_>; N],
        outs: &mut [&mut [u8]; N],
    ) -> usize {
        let Ok(cells) = <&[Cell; 1 << INDEX_BITS]>::try_from(self.cells.as_slice()) else {
            // Twelve-bit codes, which only hand-made streams have.
            return 0;
        };
        let shortest = outs.iter().map(|out| out.len()).min().unwrap_or(0);
        let mut done = 0;
        let mut tails = readers.each_ref().map(BackwardReader::tail);
        while done + 5 <= shortest && tails.iter().all(|tail| tail.bytes.len() >= 8) {
            for (tail, out) in tails.iter_mut().zip(outs.iter_mut()) {
                // Five codes take 55 bits at most, of the 57 there are.
                let window = tail.window();
                let a = lookup(cells, window);
                let window = a.advance(window);
                let b = lookup(cells, window);
                let window = b.advance(window);
                let c = lookup(cells, window);
                let window = c.advance(window);
                let d = lookup(cells, window);
                let window = d.advance(window);
                let e = lookup(cells, window);
                tail.skip(Cell(a.0 + b.0 + c.0 + d.0 + e.0).length());
                if let Some([p, q, r, s, t]) =
                    out.get_mut(done..).and_then(|o| o.first_chunk_mut::<5>())
                {
                    *p = a.symbol();
                    *q = b.symbol();
                    *r = c.symbol();
                    *s = d.symbol();
                    *t = e.symbol();
                }
            }
            done += 5;
        }
        for (reader, tail) in readers.iter_mut().zip(tails) {
            reader.resume(&tail);
        }
        done
    }

    /// Decode `N` streams, each filling its part of the output.
    fn decode_streams<const N: usize>(
        &self,
        streams: [&[u8]; N],
        mut outs: [&mut [u8]; N],
    ) -> Result<()> {
        let mut readers = [const { BackwardReader::EMPTY }; N];
        for (reader, stream) in readers.iter_mut().zip(streams) {
            *reader = BackwardReader::new(stream)?;
        }
        let done = self.decode_rounds(&mut readers, &mut outs);
        for (reader, out) in readers.iter_mut().zip(outs) {
            self.decode_rest(reader, out.get_mut(done..).unwrap_or(&mut []))?;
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
        let start = out.len();
        out.resize(start + count, 0);
        let out = out.get_mut(start..).unwrap_or(&mut []);
        if !four {
            return self.decode_streams([data], [out]);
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
        if count < 3 * segment {
            return Err(Error::malformed(
                "zstd",
                "too few literals for four streams",
            ));
        }
        let mut rest = streams;
        let mut parts = [&[][..]; 4];
        for (part, size) in parts.iter_mut().zip(sizes.into_iter().chain([last])) {
            // The sizes add up to what there is.
            (*part, rest) = rest.split_at_checked(size).unwrap_or((rest, &[]));
        }
        let mut segments = out.chunks_mut(segment.max(1));
        let outs = [(); 4].map(|()| segments.next().unwrap_or(&mut []));
        self.decode_streams(parts, outs)
    }
}

/// The cell for the top bits of `window`.
#[inline(always)]
#[allow(
    clippy::indexing_slicing,
    reason = "the shift leaves less than the array's length"
)]
const fn lookup(cells: &[Cell; 1 << INDEX_BITS], window: u64) -> Cell {
    cells[(window >> (64 - INDEX_BITS)) as usize]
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
            let first = table.cells.iter().position(|c| c.symbol() == symbol);
            let first = first.unwrap();
            let length = table.cells[first].length();
            (first >> (INDEX_BITS - length), length)
        };
        assert_eq!(code(0), (0b1, 1));
        assert_eq!(code(1), (0b01, 2));
        assert_eq!(code(2), (0b001, 3));
        assert_eq!(code(4), (0b0000, 4));
        assert_eq!(code(5), (0b0001, 4));
        assert!(
            table.cells.iter().all(|c| c.symbol() != 3),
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
            Table::from_weights(vec![3]).is_err(),
            "3 and 3, not 1 and 1"
        );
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
