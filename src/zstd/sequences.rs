//! The sequences section (RFC 8878 §3.1.1.3.2) and sequence execution
//! (§3.1.1.4–5).

use alloc::{format, vec::Vec};

use super::bits::BackwardReader;
use super::fse::{self, State, Table};
use crate::{Error, Result};

/// Literal-length codes 16–35: (baseline, extra bits). Codes 0–15 are their
/// own value with no extra bits.
pub(crate) const LITERAL_CODES: [(u32, u8); 20] = [
    (16, 1),
    (18, 1),
    (20, 1),
    (22, 1),
    (24, 2),
    (28, 2),
    (32, 3),
    (40, 3),
    (48, 4),
    (64, 6),
    (128, 7),
    (256, 8),
    (512, 9),
    (1024, 10),
    (2048, 11),
    (4096, 12),
    (8192, 13),
    (16384, 14),
    (32768, 15),
    (65536, 16),
];

/// Match-length codes 32–52: (baseline, extra bits). Codes 0–31 are their
/// value plus 3 with no extra bits.
pub(crate) const MATCH_CODES: [(u32, u8); 21] = [
    (35, 1),
    (37, 1),
    (39, 1),
    (41, 1),
    (43, 2),
    (47, 2),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 5),
    (131, 7),
    (259, 8),
    (515, 9),
    (1027, 10),
    (2051, 11),
    (4099, 12),
    (8195, 13),
    (16387, 14),
    (32771, 15),
    (65539, 16),
];

/// The largest code each field may use.
const MAX_LITERAL_CODE: usize = 35;
const MAX_MATCH_CODE: usize = 52;
const MAX_OFFSET_CODE: usize = 31;

fn literal_length(code: u8) -> (u32, u8) {
    match code {
        0..=15 => (u32::from(code), 0),
        _ => LITERAL_CODES
            .get(usize::from(code) - 16)
            .copied()
            .unwrap_or((0, 0)),
    }
}

fn match_length(code: u8) -> (u32, u8) {
    match code {
        0..=31 => (u32::from(code) + 3, 0),
        _ => MATCH_CODES
            .get(usize::from(code) - 32)
            .copied()
            .unwrap_or((0, 0)),
    }
}

/// The three tables a block's sequences use, kept for `Repeat` mode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Tables {
    pub(crate) literals: Option<Table>,
    pub(crate) offsets: Option<Table>,
    pub(crate) matches: Option<Table>,
}

/// One decoded sequence.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sequence {
    pub(crate) literals: u32,
    pub(crate) offset: u32,
    pub(crate) length: u32,
}

/// Which field a table belongs to, for its limits and predefined table.
#[derive(Debug, Clone, Copy)]
enum Field {
    Literals,
    Offsets,
    Matches,
}

impl Field {
    const fn limits(self) -> (usize, u8) {
        match self {
            Self::Literals => (MAX_LITERAL_CODE, 9),
            Self::Offsets => (MAX_OFFSET_CODE, 8),
            Self::Matches => (MAX_MATCH_CODE, 9),
        }
    }

    const fn predefined(self) -> (&'static [i16], u8) {
        match self {
            Self::Literals => fse::LITERALS_DEFAULT,
            Self::Offsets => fse::OFFSETS_DEFAULT,
            Self::Matches => fse::MATCHES_DEFAULT,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Literals => "literal-length",
            Self::Offsets => "offset",
            Self::Matches => "match-length",
        }
    }
}

/// Resolve one field's table from its mode, reading a description or RLE
/// byte from `data` if the mode has one. Returns the bytes used.
fn table_for(mode: u8, field: Field, data: &[u8], slot: &mut Option<Table>) -> Result<usize> {
    let (max_symbol, max_log) = field.limits();
    let (table, used) = match mode {
        0 => {
            let (counts, log) = field.predefined();
            (Table::build(counts, log)?, 0)
        }
        1 => {
            let Some(&symbol) = data.first() else {
                return Err(Error::malformed(
                    "zstd",
                    format!("the {} RLE symbol is missing", field.name()),
                ));
            };
            if usize::from(symbol) > max_symbol {
                return Err(Error::malformed(
                    "zstd",
                    format!("{} code {symbol} is out of range", field.name()),
                ));
            }
            (Table::rle(symbol), 1)
        }
        2 => Table::read(data, max_symbol, max_log)?,
        _ => {
            if slot.is_none() {
                return Err(Error::malformed(
                    "zstd",
                    format!(
                        "the {} table repeats, but there is no previous table",
                        field.name()
                    ),
                ));
            }
            return Ok(0);
        }
    };
    *slot = Some(table);
    Ok(used)
}

/// Decode a sequences section into `out`.
pub(crate) fn decode(data: &[u8], tables: &mut Tables, out: &mut Vec<Sequence>) -> Result<()> {
    out.clear();
    let truncated = || Error::malformed("zstd", "a sequences section is truncated");
    let (&first, rest) = data.split_first().ok_or_else(truncated)?;
    let (count, rest) = match first {
        0..=127 => (usize::from(first), rest),
        128..=254 => {
            let (&second, rest) = rest.split_first().ok_or_else(truncated)?;
            (
                ((usize::from(first) - 128) << 8) + usize::from(second),
                rest,
            )
        }
        255 => {
            let [a, b, ref rest @ ..] = *rest else {
                return Err(truncated());
            };
            (usize::from(a) + (usize::from(b) << 8) + 0x7F00, rest)
        }
    };
    // Zero sequences, in whichever form it is written, ends the section; as
    // libzstd does, so do the longer forms of zero (the zstd repository's
    // golden file `zeroSeq_2B.zst`).
    if count == 0 {
        return if rest.is_empty() {
            Ok(())
        } else {
            Err(Error::malformed(
                "zstd",
                "bytes follow an empty sequences section",
            ))
        };
    }
    let (&modes, mut rest) = rest.split_first().ok_or_else(truncated)?;
    if modes & 3 != 0 {
        return Err(Error::malformed(
            "zstd",
            "reserved bits are set in the compression modes",
        ));
    }
    for (mode, field) in [
        (modes >> 6, Field::Literals),
        (modes >> 4 & 3, Field::Offsets),
        (modes >> 2 & 3, Field::Matches),
    ] {
        let slot = match field {
            Field::Literals => &mut tables.literals,
            Field::Offsets => &mut tables.offsets,
            Field::Matches => &mut tables.matches,
        };
        let used = table_for(mode, field, rest, slot)?;
        rest = rest.get(used..).ok_or_else(truncated)?;
    }
    let (Some(literals), Some(offsets), Some(matches)) =
        (&tables.literals, &tables.offsets, &tables.matches)
    else {
        return Err(truncated());
    };

    let mut reader = BackwardReader::new(rest)?;
    let mut ll = State::new(&mut reader, literals);
    let mut of = State::new(&mut reader, offsets);
    let mut ml = State::new(&mut reader, matches);
    out.reserve(count);
    for i in 0..count {
        let offset_code = of.symbol(offsets);
        let (match_base, match_bits) = match_length(ml.symbol(matches));
        let (literal_base, literal_bits) = literal_length(ll.symbol(literals));
        // Offset bits first, then match length, then literal length.
        let offset = (1_u32 << offset_code) + reader.read(u32::from(offset_code)) as u32;
        let length = match_base + reader.read(u32::from(match_bits)) as u32;
        let literal_count = literal_base + reader.read(u32::from(literal_bits)) as u32;
        out.push(Sequence {
            literals: literal_count,
            offset,
            length,
        });
        if i + 1 < count {
            ll.update(&mut reader, literals);
            ml.update(&mut reader, matches);
            of.update(&mut reader, offsets);
        }
        if reader.overflowed() {
            return Err(Error::malformed("zstd", "a sequence bitstream runs out"));
        }
    }
    if !reader.exhausted() {
        return Err(Error::malformed(
            "zstd",
            "a sequence bitstream does not end with its last sequence",
        ));
    }
    Ok(())
}

/// Resolve an offset value against the repeat offsets (§3.1.1.5), updating
/// them, and return the match distance.
pub(crate) fn resolve_offset(value: u32, literals: u32, repeats: &mut [u32; 3]) -> Result<u32> {
    if value > 3 {
        let offset = value - 3;
        *repeats = [offset, repeats[0], repeats[1]];
        return Ok(offset);
    }
    // With no literals the repeat codes shift by one.
    let index = if literals == 0 { value } else { value - 1 };
    let offset = match index {
        0 => repeats[0],
        1 => {
            let offset = repeats[1];
            *repeats = [offset, repeats[0], repeats[2]];
            offset
        }
        2 => {
            let offset = repeats[2];
            *repeats = [offset, repeats[0], repeats[1]];
            offset
        }
        _ => {
            let offset = repeats[0].wrapping_sub(1);
            if offset == 0 {
                return Err(Error::malformed("zstd", "a repeat offset resolves to zero"));
            }
            *repeats = [offset, repeats[0], repeats[1]];
            offset
        }
    };
    Ok(offset)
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
    fn code_tables_follow_the_rfc() {
        assert_eq!(literal_length(15), (15, 0));
        assert_eq!(literal_length(16), (16, 1));
        assert_eq!(literal_length(35), (65536, 16));
        assert_eq!(match_length(0), (3, 0));
        assert_eq!(match_length(31), (34, 0));
        assert_eq!(match_length(32), (35, 1));
        assert_eq!(match_length(52), (65539, 16));
        // Each extended code's range ends where the next begins.
        for pair in LITERAL_CODES.windows(2).chain(MATCH_CODES.windows(2)) {
            assert_eq!(pair[0].0 + (1 << pair[0].1), pair[1].0);
        }
    }

    #[test]
    fn repeat_offsets_follow_section_3_1_1_5() {
        let mut reps = [1, 4, 8];
        assert_eq!(resolve_offset(10, 5, &mut reps).unwrap(), 7);
        assert_eq!(reps, [7, 1, 4]);
        assert_eq!(
            resolve_offset(1, 5, &mut reps).unwrap(),
            7,
            "rep 1, unchanged"
        );
        assert_eq!(reps, [7, 1, 4]);
        assert_eq!(resolve_offset(2, 5, &mut reps).unwrap(), 1, "rep 2 swaps");
        assert_eq!(reps, [1, 7, 4]);
        assert_eq!(
            resolve_offset(3, 5, &mut reps).unwrap(),
            4,
            "rep 3 to the front"
        );
        assert_eq!(reps, [4, 1, 7]);
        // No literals: 1 → rep 2, 2 → rep 3, 3 → rep 1 − 1.
        assert_eq!(resolve_offset(1, 0, &mut reps).unwrap(), 1);
        assert_eq!(reps, [1, 4, 7]);
        assert_eq!(resolve_offset(2, 0, &mut reps).unwrap(), 7);
        assert_eq!(reps, [7, 1, 4]);
        assert_eq!(resolve_offset(3, 0, &mut reps).unwrap(), 6);
        assert_eq!(reps, [6, 7, 1]);
        let mut ones = [1, 2, 3];
        assert!(
            resolve_offset(3, 0, &mut ones).is_err(),
            "1 − 1 is no offset"
        );
    }

    #[test]
    fn section_headers_are_checked() {
        let mut tables = Tables::default();
        let mut out = Vec::new();
        decode(&[0], &mut tables, &mut out).unwrap();
        assert!(out.is_empty());
        assert!(decode(&[], &mut tables, &mut out).is_err());
        assert!(
            decode(&[0, 1], &mut tables, &mut out).is_err(),
            "bytes after zero sequences"
        );
        decode(&[0x80, 0], &mut tables, &mut out).unwrap();
        assert!(out.is_empty(), "zero, in two bytes");
        assert!(
            decode(&[1, 0b0000_0001], &mut tables, &mut out).is_err(),
            "reserved bits"
        );
        assert!(
            decode(&[1, 0b1100_0000, 0x80], &mut tables, &mut out).is_err(),
            "repeat with no table"
        );
    }
}
