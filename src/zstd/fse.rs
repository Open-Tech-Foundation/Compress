//! Finite State Entropy tables (RFC 8878 §4.1): their description, the
//! decoding table built from it, and the predefined distributions.

use alloc::{format, vec, vec::Vec};

use super::bits::{BackwardReader, ForwardReader};
use crate::{Error, Result};

/// One decoding-table cell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) symbol: u8,
    pub(crate) bits: u8,
    pub(crate) base: u16,
}

/// A decoding table: `1 << log` cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Table {
    pub(crate) log: u8,
    pub(crate) cells: Vec<Entry>,
}

impl Table {
    /// The table of RLE mode: one symbol, read with no bits.
    pub(crate) fn rle(symbol: u8) -> Self {
        Self {
            log: 0,
            cells: vec![Entry {
                symbol,
                bits: 0,
                base: 0,
            }],
        }
    }

    /// Build the table for a normalized distribution (§4.1.1).
    ///
    /// `counts[s]` is symbol `s`'s probability in units of `1 << log`, with
    /// -1 meaning "less than 1". They must sum (counting -1 as 1) to
    /// `1 << log`.
    pub(crate) fn build(counts: &[i16], log: u8) -> Result<Self> {
        let size = 1_usize << log;
        let total: usize = counts.iter().map(|&c| c.unsigned_abs() as usize).sum();
        if total != size {
            return Err(Error::malformed(
                "zstd",
                format!("FSE probabilities sum to {total}, not {size}"),
            ));
        }
        let mut cells = vec![Entry::default(); size];
        let mut next = vec![0_u32; counts.len()];
        // "Less than 1" symbols take the top cells, one each.
        let mut high = size;
        for (symbol, &count) in counts.iter().enumerate() {
            if count == -1 {
                high -= 1;
                if let Some(cell) = cells.get_mut(high) {
                    cell.symbol = symbol as u8;
                }
                if let Some(n) = next.get_mut(symbol) {
                    *n = 1;
                }
            } else if count > 0 {
                if let Some(n) = next.get_mut(symbol) {
                    *n = count as u32;
                }
            }
        }
        // The rest are spread with a fixed step, skipping the top cells.
        let step = (size >> 1) + (size >> 3) + 3;
        let mask = size - 1;
        let mut position = 0;
        for (symbol, &count) in counts.iter().enumerate() {
            for _ in 0..count.max(0) {
                if let Some(cell) = cells.get_mut(position) {
                    cell.symbol = symbol as u8;
                }
                position = (position + step) & mask;
                while position >= high {
                    position = (position + step) & mask;
                }
            }
        }
        if position != 0 {
            return Err(Error::malformed(
                "zstd",
                "an FSE distribution does not fill its table",
            ));
        }
        for cell in &mut cells {
            let Some(state) = next.get_mut(usize::from(cell.symbol)) else {
                continue;
            };
            let n = *state;
            *state += 1;
            // `n` is in 1..=size, so this is at most `log`.
            let bits = u32::from(log) - (31 - n.leading_zeros());
            cell.bits = bits as u8;
            cell.base = ((n << bits) - size as u32) as u16;
        }
        Ok(Self { log, cells })
    }

    /// Read a table description from the start of `data` and build its
    /// table. Returns the table and the bytes the description used.
    pub(crate) fn read(data: &[u8], max_symbol: usize, max_log: u8) -> Result<(Self, usize)> {
        let (counts, log, used) = read_counts(data, max_symbol, max_log)?;
        Ok((Self::build(&counts, log)?, used))
    }

    fn cell(&self, state: usize) -> Entry {
        self.cells.get(state).copied().unwrap_or_default()
    }
}

/// A decoder's position in a [`Table`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct State(usize);

impl State {
    pub(crate) fn new(reader: &mut BackwardReader<'_>, table: &Table) -> Self {
        Self(reader.read(u32::from(table.log)) as usize)
    }

    pub(crate) fn symbol(self, table: &Table) -> u8 {
        table.cell(self.0).symbol
    }

    pub(crate) fn update(&mut self, reader: &mut BackwardReader<'_>, table: &Table) {
        let cell = table.cell(self.0);
        self.0 = usize::from(cell.base) + reader.read(u32::from(cell.bits)) as usize;
    }
}

/// Parse a normalized distribution (§4.1.1): the counts, the accuracy log
/// and the bytes used.
pub(crate) fn read_counts(
    data: &[u8],
    max_symbol: usize,
    max_log: u8,
) -> Result<(Vec<i16>, u8, usize)> {
    let mut reader = ForwardReader::new(data);
    let log = reader.read(4) as u8 + 5;
    if log > max_log {
        return Err(Error::malformed(
            "zstd",
            format!("FSE accuracy log {log} exceeds the maximum {max_log}"),
        ));
    }
    let mut counts: Vec<i16> = Vec::new();
    let mut remaining = (1_i32 << log) + 1;
    let mut threshold = 1_i32 << log;
    let mut bits = u32::from(log) + 1;
    let mut previous_zero = false;
    while remaining > 1 {
        if previous_zero {
            // Runs of zero-probability symbols: 2-bit counts, 3 meaning
            // "three more, and another count follows".
            loop {
                let repeat = reader.read(2);
                counts.extend(core::iter::repeat_n(0, repeat as usize));
                if counts.len() > max_symbol + 1 {
                    return Err(too_many(max_symbol));
                }
                if repeat != 3 {
                    break;
                }
            }
        }
        if counts.len() > max_symbol {
            return Err(too_many(max_symbol));
        }
        let max = 2 * threshold - 1 - remaining;
        let low = reader.peek(bits - 1) as i32;
        let value = if low < max {
            reader.skip(bits - 1);
            low
        } else {
            let full = reader.read(bits) as i32;
            if full >= threshold { full - max } else { full }
        };
        let count = value - 1;
        remaining -= count.abs();
        counts.push(count as i16);
        previous_zero = count == 0;
        while remaining < threshold {
            bits -= 1;
            threshold >>= 1;
        }
    }
    if remaining != 1 {
        return Err(Error::malformed(
            "zstd",
            "an FSE distribution overshoots its table",
        ));
    }
    Ok((counts, log, reader.bytes_used()?))
}

fn too_many(max_symbol: usize) -> Error {
    Error::malformed(
        "zstd",
        format!("an FSE distribution has symbols beyond {max_symbol}"),
    )
}

/// RFC 8878 §3.1.1.3.2.2: the predefined literal-length distribution.
pub(crate) const LITERALS_DEFAULT: (&[i16], u8) = (
    &[
        4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1,
        1, 1, -1, -1, -1, -1,
    ],
    6,
);

/// The predefined match-length distribution.
pub(crate) const MATCHES_DEFAULT: (&[i16], u8) = (
    &[
        1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
        1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
    ],
    6,
);

/// The predefined offset-code distribution.
pub(crate) const OFFSETS_DEFAULT: (&[i16], u8) = (
    &[
        1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
    ],
    5,
);

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values"
)]
mod tests {
    use super::*;

    #[test]
    fn the_predefined_distributions_build() {
        for (counts, log) in [LITERALS_DEFAULT, MATCHES_DEFAULT, OFFSETS_DEFAULT] {
            let table = Table::build(counts, log).unwrap();
            assert_eq!(table.cells.len(), 1 << log);
        }
        assert_eq!(LITERALS_DEFAULT.0.len(), 36);
        assert_eq!(MATCHES_DEFAULT.0.len(), 53);
        assert_eq!(OFFSETS_DEFAULT.0.len(), 29);
    }

    // RFC 8878 Appendix A: the three predefined decoding tables, cell by
    // cell, as (symbol, bits, base), extracted from the RFC's text.
    const LITERALS_APPENDIX_A: [(u8, u8, u16); 64] = [
        (0, 4, 0),
        (0, 4, 16),
        (1, 5, 32),
        (3, 5, 0),
        (4, 5, 0),
        (6, 5, 0),
        (7, 5, 0),
        (9, 5, 0),
        (10, 5, 0),
        (12, 5, 0),
        (14, 6, 0),
        (16, 5, 0),
        (18, 5, 0),
        (19, 5, 0),
        (21, 5, 0),
        (22, 5, 0),
        (24, 5, 0),
        (25, 5, 32),
        (26, 5, 0),
        (27, 6, 0),
        (29, 6, 0),
        (31, 6, 0),
        (0, 4, 32),
        (1, 4, 0),
        (2, 5, 0),
        (4, 5, 32),
        (5, 5, 0),
        (7, 5, 32),
        (8, 5, 0),
        (10, 5, 32),
        (11, 5, 0),
        (13, 6, 0),
        (16, 5, 32),
        (17, 5, 0),
        (19, 5, 32),
        (20, 5, 0),
        (22, 5, 32),
        (23, 5, 0),
        (25, 4, 0),
        (25, 4, 16),
        (26, 5, 32),
        (28, 6, 0),
        (30, 6, 0),
        (0, 4, 48),
        (1, 4, 16),
        (2, 5, 32),
        (3, 5, 32),
        (5, 5, 32),
        (6, 5, 32),
        (8, 5, 32),
        (9, 5, 32),
        (11, 5, 32),
        (12, 5, 32),
        (15, 6, 0),
        (17, 5, 32),
        (18, 5, 32),
        (20, 5, 32),
        (21, 5, 32),
        (23, 5, 32),
        (24, 5, 32),
        (35, 6, 0),
        (34, 6, 0),
        (33, 6, 0),
        (32, 6, 0),
    ];

    const MATCHES_APPENDIX_A: [(u8, u8, u16); 64] = [
        (0, 6, 0),
        (1, 4, 0),
        (2, 5, 32),
        (3, 5, 0),
        (5, 5, 0),
        (6, 5, 0),
        (8, 5, 0),
        (10, 6, 0),
        (13, 6, 0),
        (16, 6, 0),
        (19, 6, 0),
        (22, 6, 0),
        (25, 6, 0),
        (28, 6, 0),
        (31, 6, 0),
        (33, 6, 0),
        (35, 6, 0),
        (37, 6, 0),
        (39, 6, 0),
        (41, 6, 0),
        (43, 6, 0),
        (45, 6, 0),
        (1, 4, 16),
        (2, 4, 0),
        (3, 5, 32),
        (4, 5, 0),
        (6, 5, 32),
        (7, 5, 0),
        (9, 6, 0),
        (12, 6, 0),
        (15, 6, 0),
        (18, 6, 0),
        (21, 6, 0),
        (24, 6, 0),
        (27, 6, 0),
        (30, 6, 0),
        (32, 6, 0),
        (34, 6, 0),
        (36, 6, 0),
        (38, 6, 0),
        (40, 6, 0),
        (42, 6, 0),
        (44, 6, 0),
        (1, 4, 32),
        (1, 4, 48),
        (2, 4, 16),
        (4, 5, 32),
        (5, 5, 32),
        (7, 5, 32),
        (8, 5, 32),
        (11, 6, 0),
        (14, 6, 0),
        (17, 6, 0),
        (20, 6, 0),
        (23, 6, 0),
        (26, 6, 0),
        (29, 6, 0),
        (52, 6, 0),
        (51, 6, 0),
        (50, 6, 0),
        (49, 6, 0),
        (48, 6, 0),
        (47, 6, 0),
        (46, 6, 0),
    ];

    const OFFSETS_APPENDIX_A: [(u8, u8, u16); 32] = [
        (0, 5, 0),
        (6, 4, 0),
        (9, 5, 0),
        (15, 5, 0),
        (21, 5, 0),
        (3, 5, 0),
        (7, 4, 0),
        (12, 5, 0),
        (18, 5, 0),
        (23, 5, 0),
        (5, 5, 0),
        (8, 4, 0),
        (14, 5, 0),
        (20, 5, 0),
        (2, 5, 0),
        (7, 4, 16),
        (11, 5, 0),
        (17, 5, 0),
        (22, 5, 0),
        (4, 5, 0),
        (8, 4, 16),
        (13, 5, 0),
        (19, 5, 0),
        (1, 5, 0),
        (6, 4, 16),
        (10, 5, 0),
        (16, 5, 0),
        (28, 5, 0),
        (27, 5, 0),
        (26, 5, 0),
        (25, 5, 0),
        (24, 5, 0),
    ];

    #[test]
    fn the_predefined_tables_match_appendix_a() {
        for ((counts, log), expected) in [
            (LITERALS_DEFAULT, &LITERALS_APPENDIX_A[..]),
            (MATCHES_DEFAULT, &MATCHES_APPENDIX_A[..]),
            (OFFSETS_DEFAULT, &OFFSETS_APPENDIX_A[..]),
        ] {
            let table = Table::build(counts, log).unwrap();
            assert_eq!(table.cells.len(), expected.len());
            for (state, (cell, &(symbol, bits, base))) in
                table.cells.iter().zip(expected).enumerate()
            {
                assert_eq!(
                    (cell.symbol, cell.bits, cell.base),
                    (symbol, bits, base),
                    "state {state}"
                );
            }
        }
    }

    #[test]
    fn a_description_round_trips_the_predefined_offsets() {
        // The offset distribution as an encoder would describe it: log 5
        // (stored as 0), then each count + 1 in the variable-width code. Built
        // by hand from §4.1.1, it must parse back to the same counts.
        let mut bits: Vec<bool> = Vec::new();
        let mut push = |value: u32, n: u32| (0..n).for_each(|i| bits.push(value >> i & 1 == 1));
        push(0, 4);
        let (mut remaining, mut threshold, mut nbits) = (33_i32, 32_i32, 6_u32);
        for &count in OFFSETS_DEFAULT.0 {
            let value = (count + 1) as i32;
            let max = 2 * threshold - 1 - remaining;
            if value < max {
                push(value as u32, nbits - 1);
            } else {
                push(
                    (if value >= threshold {
                        value + max
                    } else {
                        value
                    }) as u32,
                    nbits,
                );
            }
            remaining -= i32::from(count.abs());
            while remaining < threshold {
                nbits -= 1;
                threshold >>= 1;
            }
            if remaining <= 1 {
                break;
            }
        }
        let bytes: Vec<u8> = bits
            .chunks(8)
            .map(|c| {
                c.iter()
                    .enumerate()
                    .fold(0, |b, (i, &on)| b | (u8::from(on) << i))
            })
            .collect();
        let (counts, log, used) = read_counts(&bytes, 31, 8).unwrap();
        assert_eq!(
            (counts.as_slice(), log, used),
            (OFFSETS_DEFAULT.0, 5, bytes.len())
        );
    }

    #[test]
    fn bad_descriptions_are_errors() {
        assert!(read_counts(&[0x0F], 35, 9).is_err(), "accuracy log 20");
        assert!(read_counts(&[], 35, 9).is_err(), "no data");
        assert!(Table::build(&[1, 1], 2).is_err(), "sums short");
    }
}
