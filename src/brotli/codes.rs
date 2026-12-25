//! Brotli's prefix codes (RFC 7932 section 3): reading them, and the tables
//! that decode them.

use alloc::vec::Vec;

use super::malformed;
use crate::bits::{BitReader, Halt, Step};

/// The largest alphabet, that of insert-and-copy lengths.
pub(super) const MAX_ALPHABET: usize = 704;
/// The longest code.
const MAX_BITS: usize = 15;

/// Set in a cell that links to a subtable for the codes longer than the
/// table's index: where it starts, counted from the table's first cell, is at
/// bit 4, and how many bits index it below that. Otherwise a cell has a
/// symbol at bit 4, and below it the length of its code: in a subtable, of
/// the part of the code that follows the table's index.
pub(super) const LINK: u16 = 1 << 15;

/// Append to `cells` the decoding table of the code with these `lengths`,
/// which must be complete: `1 << root` cells for the next `root` bits, then
/// subtables.
fn build(lengths: &[u8], root: u32, cells: &mut Vec<u16>) {
    let mut counts = [0_u16; MAX_BITS + 1];
    for &length in lengths {
        if let Some(count) = counts.get_mut(usize::from(length)) {
            *count += 1;
        }
    }
    counts[0] = 0;
    // The symbols in code order: by length, then by value.
    let mut next = [0_u16; MAX_BITS + 2];
    for (length, &count) in counts.iter().enumerate() {
        let start = next.get(length).copied().unwrap_or(0);
        if let Some(slot) = next.get_mut(length + 1) {
            *slot = start + count;
        }
    }
    let mut sorted = [0_u16; MAX_ALPHABET];
    for (symbol, &length) in lengths.iter().enumerate() {
        if length == 0 {
            continue;
        }
        if let Some(at) = next.get_mut(usize::from(length)) {
            if let Some(slot) = sorted.get_mut(usize::from(*at)) {
                *slot = symbol as u16;
            }
            *at += 1;
        }
    }

    let base = cells.len();
    let size = 1_usize << root;
    cells.resize(base + size, 0);
    let longest = counts.iter().rposition(|&c| c > 0).unwrap_or(0) as u32;
    let mut symbols = sorted.iter();
    let mut code = 0_u32;
    // The subtable being filled: the cell that links to it, where it starts
    // and its index bits.
    let mut subtable = (usize::MAX, 0_usize, 0_u32);
    for length in 1..=longest {
        let count = u32::from(counts.get(length as usize).copied().unwrap_or(0));
        for (done, &symbol) in symbols.by_ref().take(count as usize).enumerate() {
            // Codes are sent most-significant bit first, but the reader peeks
            // least-significant first, so a table is indexed by the code
            // reversed, whatever the bits above it.
            let reversed = (code.reverse_bits() >> (32 - length)) as usize;
            code += 1;
            let (from, to, used) = if length <= root {
                (base + reversed, base + size, length)
            } else {
                let prefix = reversed & (size - 1);
                if subtable.0 != prefix {
                    // Large enough for the codes that share this prefix: the
                    // ones of this length still to come, then longer ones.
                    let mut bits = length - root;
                    let mut room = (1_i32 << bits) - (count as i32 - done as i32);
                    while room > 0 && root + bits < longest {
                        bits += 1;
                        let more = counts.get((root + bits) as usize).copied().unwrap_or(0);
                        room = (room << 1) - i32::from(more);
                    }
                    subtable = (prefix, cells.len(), bits);
                    cells.resize(cells.len() + (1 << bits), 0);
                    // At most 1,504 cells in all, by zlib's `enough` program.
                    if let Some(slot) = cells.get_mut(base + prefix) {
                        *slot = LINK | ((subtable.1 - base) as u16) << 4 | bits as u16;
                    }
                }
                let (_, start, bits) = subtable;
                (
                    start + (reversed >> root),
                    start + (1 << bits),
                    length - root,
                )
            };
            for slot in cells
                .get_mut(from..to)
                .unwrap_or(&mut [])
                .iter_mut()
                .step_by(1 << used)
            {
                *slot = symbol << 4 | used as u16;
            }
        }
        code <<= 1;
    }
}

/// Decode a symbol with the table at `table` in `cells`. Nothing is taken
/// unless the whole code is there.
pub(super) fn symbol(
    reader: &mut BitReader,
    cells: &[u16],
    table: usize,
    root: u32,
) -> Step<usize> {
    // What the input does not have reads as zeros, which can only find a
    // code that needs more than there is.
    reader.fill(MAX_BITS as u32);
    let at = |index: usize| cells.get(index).copied().unwrap_or(0);
    let mut cell = at(table + (reader.bits as usize & ((1 << root) - 1)));
    let mut length = u32::from(cell & 15);
    if cell & LINK != 0 {
        let index = (reader.bits >> root) as usize & ((1 << length) - 1);
        cell = at(table + usize::from(cell >> 4 & 0x7FF) + index);
        length = root + u32::from(cell & 15);
    }
    reader.skip(length)?;
    Ok(usize::from(cell >> 4))
}

/// How far a [`CodeReader`] has come.
#[derive(Debug, Clone, Copy)]
enum Part {
    /// At the start of a code.
    Kind,
    /// Reading the code of the code lengths, of which `next` comes next.
    LengthCode { next: usize, left: i32, used: u32 },
    /// Reading the code lengths, that of `symbol` next.
    Lengths(Lengths),
}

#[derive(Debug, Clone, Copy)]
struct Lengths {
    symbol: usize,
    /// How much of the code space is left, in 32,768ths.
    left: i32,
    /// The last length that was not zero.
    previous: u8,
    /// What the last repeat code repeated, and how many times; 0 after a
    /// code that was not one.
    repeating: u8,
    repeats: usize,
}

/// Reads one prefix code after another, each as far as the input goes: a
/// code can take over a kilobyte, too much to begin again for every byte
/// that arrives.
#[derive(Debug)]
pub(super) struct CodeReader {
    part: Part,
    lengths: [u8; MAX_ALPHABET],
    /// The code of the code lengths: its lengths, then its table, indexed by
    /// five bits, of symbols at bit 3 and code lengths below.
    length_lengths: [u8; 18],
    length_cells: [u8; 32],
}

/// The order in which the code lengths' code lengths come.
const ORDER: [u8; 18] = [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];

impl CodeReader {
    pub(super) const fn new() -> Self {
        Self {
            part: Part::Kind,
            lengths: [0; MAX_ALPHABET],
            length_lengths: [0; 18],
            length_cells: [0; 32],
        }
    }

    /// Read more of a code over `alphabet` symbols. `true` once it is
    /// complete, and its table has been appended to `cells`; `false` if some
    /// of it was read, or `NeedInput` if none was.
    pub(super) fn read(
        &mut self,
        reader: &mut BitReader,
        alphabet: usize,
        root: u32,
        cells: &mut Vec<u16>,
    ) -> Step<bool> {
        match self.part {
            Part::Kind => {
                let skip = reader.take(2)? as usize;
                if skip == 1 {
                    self.simple(reader, alphabet, root, cells)?;
                    return Ok(true);
                }
                self.length_lengths = [0; 18];
                self.part = Part::LengthCode {
                    next: skip,
                    left: 32,
                    used: 0,
                };
            }
            Part::LengthCode { next, left, used } => {
                self.length_code(reader, next, left, used)?;
            }
            Part::Lengths(state) => {
                let state = self.code_lengths(reader, alphabet, state)?;
                if state.left > 0 && state.symbol < alphabet {
                    self.part = Part::Lengths(state);
                    return Ok(false);
                }
                if state.left != 0 {
                    return Err(malformed("a prefix code's lengths do not make a code").into());
                }
                build(self.lengths.get(..state.symbol).unwrap_or(&[]), root, cells);
                self.part = Part::Kind;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// A code of one to four symbols, given outright (section 3.4).
    fn simple(
        &mut self,
        reader: &mut BitReader,
        alphabet: usize,
        root: u32,
        cells: &mut Vec<u16>,
    ) -> Step<()> {
        let bits = usize::BITS - (alphabet - 1).leading_zeros();
        let count = reader.take(2)? as usize + 1;
        let mut symbols = [0_usize; 4];
        for i in 0..count {
            let symbol = reader.take(bits)? as usize;
            if symbol >= alphabet {
                return Err(malformed("a prefix code names a symbol out of its alphabet").into());
            }
            if symbols.iter().take(i).any(|&s| s == symbol) {
                return Err(malformed("a prefix code names a symbol twice").into());
            }
            if let Some(slot) = symbols.get_mut(i) {
                *slot = symbol;
            }
        }
        let lengths = match count {
            1 => {
                // Its code has no bits at all.
                cells.resize(cells.len() + (1 << root), (symbols[0] as u16) << 4);
                return Ok(());
            }
            2 => [1, 1, 0, 0],
            3 => [1, 2, 2, 0],
            _ if reader.take(1)? == 0 => [2, 2, 2, 2],
            _ => [1, 2, 3, 3],
        };
        let most = symbols.iter().max().map_or(0, |&s| s + 1);
        let all = self.lengths.get_mut(..most).unwrap_or(&mut []);
        all.fill(0);
        for (&symbol, length) in symbols.iter().zip(lengths).take(count) {
            if let Some(slot) = all.get_mut(symbol) {
                *slot = length;
            }
        }
        build(all, root, cells);
        Ok(())
    }

    /// One code length of the code of the code lengths (section 3.5), and
    /// its table after the last.
    fn length_code(
        &mut self,
        reader: &mut BitReader,
        next: usize,
        mut left: i32,
        mut used: u32,
    ) -> Step<()> {
        // By the next four bits: the length, and how many of them it took.
        const VALUES: [u8; 16] = [0, 4, 3, 2, 0, 4, 3, 1, 0, 4, 3, 2, 0, 4, 3, 5];
        const BITS: [u8; 16] = [2, 2, 2, 3, 2, 2, 2, 4, 2, 2, 2, 3, 2, 2, 2, 4];
        reader.fill(4);
        let peek = reader.bits as usize & 15;
        reader.skip(BITS.get(peek).copied().unwrap_or(4).into())?;
        let length = VALUES.get(peek).copied().unwrap_or(0);
        let symbol = ORDER.get(next).copied().unwrap_or(0);
        if let Some(slot) = self.length_lengths.get_mut(usize::from(symbol)) {
            *slot = length;
        }
        if length > 0 {
            left -= 32 >> length;
            used += 1;
        }
        let next = next + 1;
        if left > 0 && next < ORDER.len() {
            self.part = Part::LengthCode { next, left, used };
            return Ok(());
        }
        if used == 1 {
            // The one symbol's code has no bits.
            let only = self.length_lengths.iter().position(|&l| l > 0);
            self.length_cells = [(only.unwrap_or(0) as u8) << 3; 32];
        } else if left == 0 {
            let mut code = 0_u8;
            for length in 1..=5_u8 {
                for (symbol, _) in self
                    .length_lengths
                    .iter()
                    .enumerate()
                    .filter(|&(_, &l)| l == length)
                {
                    let reversed = usize::from(code.reverse_bits() >> (8 - length));
                    code += 1;
                    for slot in self
                        .length_cells
                        .iter_mut()
                        .skip(reversed)
                        .step_by(1 << length)
                    {
                        *slot = (symbol as u8) << 3 | length;
                    }
                }
                code <<= 1;
            }
        } else {
            return Err(malformed("a prefix code's code lengths do not make a code").into());
        }
        self.part = Part::Lengths(Lengths {
            symbol: 0,
            left: 1 << MAX_BITS,
            previous: 8,
            repeating: 0,
            repeats: 0,
        });
        Ok(())
    }

    /// Read code lengths until they are complete or the input runs short:
    /// that is `NeedInput` only if none was read.
    fn code_lengths(
        &mut self,
        reader: &mut BitReader,
        alphabet: usize,
        mut state: Lengths,
    ) -> Step<Lengths> {
        let lengths = self.lengths.get_mut(..alphabet).unwrap_or(&mut []);
        let mut progressed = false;
        while state.left > 0 && state.symbol < alphabet {
            // At most five bits of code and three of a repeat count.
            if reader.count < 8 {
                reader.refill();
            }
            let cell = self
                .length_cells
                .get(reader.bits as usize & 31)
                .copied()
                .unwrap_or(0);
            let (code, used) = (cell >> 3, u32::from(cell & 7));
            let extra = match code {
                16 => 2,
                17 => 3,
                _ => 0,
            };
            if used + extra > reader.count {
                if progressed {
                    break;
                }
                return Err(Halt::NeedInput);
            }
            progressed = true;
            let more = (reader.bits >> used) as usize & ((1 << extra) - 1);
            reader.skip(used + extra)?;
            if code < 16 {
                if let Some(slot) = lengths.get_mut(state.symbol) {
                    *slot = code;
                }
                state.symbol += 1;
                state.repeats = 0;
                if code > 0 {
                    state.previous = code;
                    state.left -= (1 << MAX_BITS) >> code;
                }
                continue;
            }
            let repeating = if code == 16 { state.previous } else { 0 };
            if state.repeating != repeating {
                state.repeats = 0;
                state.repeating = repeating;
            }
            // One right after another of the same kind extends its count.
            let before = state.repeats;
            if before > 0 {
                state.repeats = (before - 2) << extra;
            }
            state.repeats += more + 3;
            let run = state.repeats - before;
            let Some(slots) = lengths.get_mut(state.symbol..state.symbol + run) else {
                return Err(malformed("a prefix code has more lengths than symbols").into());
            };
            slots.fill(repeating);
            state.symbol += run;
            if repeating > 0 {
                // At most 704 times half of it, so far from overflowing.
                state.left -= (run as i32) << (MAX_BITS as u32 - u32::from(repeating));
            }
        }
        Ok(state)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests operate on known-good values")]
mod tests {
    use super::*;

    /// Check a table against the canonical code spelt out bit by bit.
    fn check(lengths: &[u8], root: u32) {
        let mut cells = alloc::vec![7; 3];
        build(lengths, root, &mut cells);
        let mut code = 0_u32;
        for length in 1..=15_u32 {
            for (expected, _) in lengths
                .iter()
                .enumerate()
                .filter(|&(_, &l)| u32::from(l) == length)
            {
                let mut reader = BitReader::default();
                let bits = code.reverse_bits() >> (32 - length);
                // Ones above, which must not matter.
                reader.feed(&(bits | u32::MAX << length).to_le_bytes());
                assert_eq!(
                    symbol(&mut reader, &cells, 3, root).unwrap(),
                    expected,
                    "length {length}, root {root}"
                );
                assert_eq!(reader.count, 16 - length, "bits taken");
                code += 1;
            }
            code <<= 1;
        }
    }

    #[test]
    fn tables_decode_every_code() {
        let mut deep: Vec<u8> = (1..=15).collect();
        deep.push(15);
        let mut wide = alloc::vec![9; 512];
        for (i, slot) in wide.iter_mut().enumerate().skip(448) {
            // 64 codes of 9 bits give way to 32 of 9, 32 of 10 and 64 of 11.
            *slot = if i % 2 == 0 { 9 } else { 10 };
        }
        let half: usize = wide.iter().filter(|&&l| l == 10).count();
        assert_eq!(half, 32);
        wide.extend([11; 64]);
        // The sum of what they take is all there is.
        for lengths in [&deep, &wide, &alloc::vec![1, 2, 2], &alloc::vec![8; 256]] {
            let sum: u32 = lengths.iter().map(|&l| 1 << (15 - l)).sum();
            assert_eq!(sum, 1 << 15);
            for root in [5, 8, 10] {
                check(lengths, root);
            }
        }
    }
}
