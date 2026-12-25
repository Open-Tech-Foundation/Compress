//! Where the encoder ends each block, for the one-shot and the streaming
//! encoder alike.
//!
//! Input is parsed a unit at a time. A finished unit joins the block before
//! it, unless the two are estimated to be smaller each with codes of its
//! own.

use alloc::vec::Vec;

use super::encode::{BitWriter, Block, distance_code, length_code, write_block};
use super::lz77::{Parser, Token, WINDOW};
use crate::Result;

/// A unit ends at the first parse step to bring it to this many symbols…
const UNIT_SYMBOLS: usize = 4 * 1024;
/// …or to this much input.
const UNIT_BYTES: usize = 28 * 1024;
/// A block this long takes no more units.
const BLOCK_SYMBOLS: usize = 32 * 1024;
/// The most input a block may cover and still be stored; the input of a
/// longer one need not be kept. A block of one unit loses nothing by this:
/// with the fixed code no symbol costs more than 31 bits (an 8-bit length
/// code, 5 extra bits, a 5-bit distance code and 13 extra bits), so the
/// fixed form of a unit is under 20 KiB.
const STORABLE: usize = 64 * 1024;

/// How often each symbol occurs in some tokens.
#[derive(Clone)]
pub(super) struct Histogram {
    pub(super) literals: [u32; 256],
    pub(super) lengths: [u32; 32],
    pub(super) distances: [u32; 32],
}

impl Histogram {
    pub(super) const EMPTY: Self = Self {
        literals: [0; 256],
        lengths: [0; 32],
        distances: [0; 32],
    };

    pub(super) fn of(tokens: &[Token]) -> Self {
        let mut counts = Self::EMPTY;
        for token in tokens {
            let (distance, value) = (token.distance(), token.value());
            let slot = if distance == 0 {
                counts.literals.get_mut(value & 0xFF)
            } else {
                if let Some(slot) = counts.distances.get_mut(distance_code(distance) & 31) {
                    *slot += 1;
                }
                counts.lengths.get_mut(length_code(value) & 31)
            };
            if let Some(slot) = slot {
                *slot += 1;
            }
        }
        counts
    }

    fn plus(&self, other: &Self) -> Self {
        let mut sum = self.clone();
        let pairs = [
            (&mut sum.literals[..], &other.literals[..]),
            (&mut sum.lengths[..], &other.lengths[..]),
            (&mut sum.distances[..], &other.distances[..]),
        ];
        for (into, from) in pairs {
            for (a, b) in into.iter_mut().zip(from) {
                *a += b;
            }
        }
        sum
    }

    /// About how many 256ths of a bit a block with these counts takes,
    /// extra bits aside, which no choice of blocks changes.
    fn cost(&self) -> u64 {
        let mut literals = 0;
        let mut distances = 0;
        let mut own = 0;
        let mut symbols = 0;
        for &count in self.literals.iter().chain(&self.lengths) {
            literals += count;
            own += count_log(count);
            symbols += u64::from(count > 0);
        }
        for &count in &self.distances {
            distances += count;
            own += count_log(count);
            symbols += u64::from(count > 0);
        }
        // The header: each code length used takes some four bits.
        let header = 100 + 4 * symbols;
        (count_log(literals) + count_log(distances)).saturating_sub(own) + header * 256
    }
}

/// `n` × log2(`n`), in 256ths; 0 for 0.
#[inline(always)]
fn count_log(n: u32) -> u64 {
    // Without a branch for 0, whose product is 0 whatever its logarithm.
    let whole = 31 - (n | 1).leading_zeros();
    // The six bits after the first.
    let fraction = ((u64::from(n) << 6) >> whole) as usize & 63;
    let log = whole * 256 + u32::from(LOG2.get(fraction).copied().unwrap_or(0));
    u64::from(n) * u64::from(log)
}

/// log2(1 + (i + ½)/64), in 256ths.
static LOG2: [u8; 64] = log2_table();

#[allow(
    clippy::indexing_slicing,
    reason = "evaluated by the compiler, which rejects an index out of bounds"
)]
const fn log2_table() -> [u8; 64] {
    let mut table = [0; 64];
    let mut i = 0;
    while i < 64 {
        // Squaring a number in 1..2 doubles its logarithm: each square past
        // 2 is a one bit of it.
        let mut x = (129 + 2 * i as u64) << 23; // 1.0 is 2^30
        let mut bits = 0_u32;
        let mut bit = 0;
        while bit < 8 {
            x = (x * x) >> 30;
            bits <<= 1;
            if x >= 2 << 30 {
                x >>= 1;
                bits |= 1;
            }
            bit += 1;
        }
        table[i] = bits as u8;
        i += 1;
    }
    table
}

/// The parsed symbols not yet written: a block that may still grow, then the
/// unit being parsed.
pub(super) struct Blocks {
    tokens: Vec<Token>,
    /// The block's symbols, input bytes, counts and cost.
    symbols: usize,
    bytes: usize,
    counts: Histogram,
    cost: u64,
    /// Where in the input the unit starts.
    unit: usize,
}

impl Blocks {
    pub(super) const fn new() -> Self {
        Self {
            tokens: Vec::new(),
            symbols: 0,
            bytes: 0,
            counts: Histogram::EMPTY,
            cost: 0,
            unit: 0,
        }
    }

    /// Whether everything parsed has been written.
    pub(super) fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// Parse the steps that start before `end`, writing blocks as they
    /// close, none of them the last.
    pub(super) fn run(
        &mut self,
        parser: &mut Parser,
        data: &[u8],
        end: usize,
        writer: &mut BitWriter,
    ) -> Result<()> {
        loop {
            let full = self.symbols + UNIT_SYMBOLS;
            let far = self.unit + UNIT_BYTES;
            parser.run(data, end.min(far), &mut self.tokens, full);
            if self.tokens.len() < full && parser.at < far {
                return Ok(());
            }
            self.close_unit(parser.at, data, writer)?;
        }
    }

    /// Write everything parsed, which ends at `at`; the final block of the
    /// stream if `last`, and then even if empty.
    pub(super) fn finish(
        &mut self,
        at: usize,
        data: &[u8],
        writer: &mut BitWriter,
        last: bool,
    ) -> Result<()> {
        if self.tokens.len() > self.symbols {
            self.close_unit(at, data, writer)?;
        }
        if last || self.symbols > 0 {
            self.write(data, writer, last)?;
        }
        Ok(())
    }

    /// End the unit at `at`: join it to the block, or write the block and
    /// begin another with it.
    fn close_unit(&mut self, at: usize, data: &[u8], writer: &mut BitWriter) -> Result<()> {
        let mut counts = Histogram::of(self.tokens.get(self.symbols..).unwrap_or(&[]));
        let mut cost = counts.cost();
        if self.symbols > 0 {
            let both = self.counts.plus(&counts);
            let together = both.cost();
            if self.symbols < BLOCK_SYMBOLS && together <= self.cost + cost {
                counts = both;
                cost = together;
            } else {
                self.write(data, writer, false)?;
            }
        }
        self.symbols = self.tokens.len();
        self.bytes += at - self.unit;
        self.unit = at;
        self.counts = counts;
        self.cost = cost;
        Ok(())
    }

    fn write(&mut self, data: &[u8], writer: &mut BitWriter, last: bool) -> Result<()> {
        // Possibly gone from the buffer if too long to store.
        let bytes = if self.bytes <= STORABLE {
            data.get(self.unit - self.bytes..self.unit)
        } else {
            None
        };
        write_block(
            writer,
            &Block {
                tokens: self.tokens.get(..self.symbols).unwrap_or(&[]),
                counts: &self.counts,
                bytes,
                last,
            },
        )?;
        self.tokens.drain(..self.symbols);
        self.symbols = 0;
        self.bytes = 0;
        self.counts = Histogram::EMPTY;
        self.cost = 0;
        Ok(())
    }

    /// The first position whose data is still needed, by the blocks to come
    /// or by matches from `at`.
    pub(super) fn needs(&self, at: usize) -> usize {
        let kept = if self.bytes <= STORABLE {
            self.bytes
        } else {
            0
        };
        (self.unit - kept).min(at.saturating_sub(WINDOW))
    }

    /// Every position moves down by `by`, as that much data is dropped from
    /// the front of the buffer.
    pub(super) fn rebase(&mut self, by: usize) {
        self.unit -= by;
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::float_arithmetic,
    reason = "tests operate on known-good values and assert shapes directly"
)]
mod tests {
    use super::super::encode::Level;
    use super::*;

    #[test]
    fn logarithms_are_close() {
        for n in (1..3000).chain([65_535, 65_536, 1 << 20, 3_000_000]) {
            let exact = f64::from(n) * f64::from(n).log2() * 256.0;
            let ours = count_log(n) as f64;
            let error = (ours - exact).abs() / f64::from(n);
            assert!(error < 4.0, "{n}: {ours} for {exact}");
        }
        assert_eq!(count_log(0), 0);
    }

    /// How many symbols each block of `data` has.
    fn blocks(data: &[u8]) -> Vec<usize> {
        let mut parser = Parser::new(Level::DEFAULT, WINDOW);
        let mut writer = BitWriter::default();
        let mut blocks = Blocks::new();
        let mut sizes = Vec::new();
        // Input arrives in small steps, so at most one block is written each.
        for end in (0..=data.len()).step_by(512).chain([data.len()]) {
            let before = blocks.symbols;
            let written = writer.out.len();
            blocks.run(&mut parser, data, end, &mut writer).unwrap();
            if writer.out.len() > written {
                sizes.push(before);
            }
        }
        sizes.push(blocks.tokens.len());
        sizes
    }

    #[test]
    fn a_block_ends_where_the_data_changes() {
        // Two alphabets with nothing in common, neither with repeats.
        let mut state = 1_u32;
        let mut symbols = |base: u8, len: usize| -> Vec<u8> {
            let bytes = (0..len).map(|_| {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
                base + (state >> 16) as u8 % 64
            });
            bytes.collect()
        };
        let same = symbols(0, 60_000);
        let mut changing = symbols(0, 30_000);
        changing.extend(symbols(128, 30_000));
        // The same alphabet throughout: blocks end only for being full.
        assert!(blocks(&same).len() <= 3, "{:?}", blocks(&same));
        assert!(blocks(&changing).len() > 1);
        let first = blocks(&changing).first().copied().unwrap();
        assert!((20_000..=34_000).contains(&first), "{first}");
    }
}
