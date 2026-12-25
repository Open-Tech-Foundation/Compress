//! The sequences section (RFC 8878 §3.1.1.3.2) and sequence execution
//! (§3.1.1.4–5).

use alloc::{format, vec::Vec};

use super::bits::{BackwardReader, take};
use super::fse;
use crate::copies::{SLACK, WIDE, copy_wide, put_sixteen};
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

/// The cells of every [`Table`]: the largest accuracy log is 9.
const CELLS: usize = 512;

/// One state of a field's FSE table, with the value its symbol stands for:
/// everything a sequence needs of it in one load.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Cell {
    /// The least value of the symbol's range.
    base: u32,
    /// The next state, before the bits read for it are added.
    next: u16,
    /// How many bits that is.
    bits: u8,
    /// How many bits are added to `base`.
    extra: u8,
}

impl Cell {
    const EMPTY: Self = Self {
        base: 0,
        next: 0,
        bits: 0,
        extra: 0,
    };
}

/// A field's decoding table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Table {
    log: u8,
    /// [`CELLS`] of them, those past `1 << log` unused, so that an index
    /// masked to nine bits needs no check.
    cells: Vec<Cell>,
}

impl Table {
    pub(crate) fn new(table: &fse::Table, field: Field) -> Self {
        let mut cells: Vec<Cell> = table
            .cells
            .iter()
            .map(|entry| {
                let (base, extra) = match field {
                    Field::Literals => literal_length(entry.symbol),
                    Field::Offsets => (1 << (entry.symbol & 31), entry.symbol & 31),
                    Field::Matches => match_length(entry.symbol),
                };
                Cell {
                    base,
                    next: entry.base,
                    bits: entry.bits,
                    extra,
                }
            })
            .collect();
        cells.resize(CELLS, Cell::default());
        Self {
            log: table.log,
            cells,
        }
    }
}

/// Which field a table belongs to, for its limits and predefined table.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Field {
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
            (fse::Table::build(counts, log)?, 0)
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
            (fse::Table::rle(symbol), 1)
        }
        2 => fse::Table::read(data, max_symbol, max_log)?,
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
    *slot = Some(Table::new(&table, field));
    Ok(used)
}

/// Read a sequences section's header and tables; returns how many sequences
/// there are and their bitstream.
pub(crate) fn header<'a>(data: &'a [u8], tables: &mut Tables) -> Result<(usize, &'a [u8])> {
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
            Ok((0, rest))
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
    Ok((count, rest))
}

/// Where a block's sequences write, and what they may refer back to.
pub(crate) struct Output<'a> {
    /// The output so far, room for the block, and [`SLACK`].
    pub(crate) out: &'a mut [u8],
    /// Where the block starts in `out`.
    pub(crate) at: usize,
    /// The most bytes the block may produce.
    pub(crate) room: usize,
    /// Where the frame starts in `out`; what is before is out of reach.
    pub(crate) start: usize,
    /// What lies directly before the frame, if anything reachable does.
    pub(crate) dictionary: &'a [u8],
}

/// Why a block cannot be decoded.
pub(crate) enum Failure {
    /// It would produce more than its room.
    Room,
    Other(Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Other(error)
    }
}

/// One decoded sequence.
#[derive(Debug, Clone, Copy, Default)]
struct Sequence {
    literals: u32,
    length: u32,
    offset: u32,
}

/// Sequences decoded before they are carried out. Two short loops, each
/// with all it uses in registers, take less time than one long one.
const BATCH: usize = 128;

/// Decode `count` sequences from `stream` and carry each out (§3.1.1.4),
/// then append the literals left over. `literals` ends with [`SLACK`] bytes
/// that are not literals. Returns where the output ends.
pub(crate) fn execute(
    count: usize,
    stream: &[u8],
    tables: &Tables,
    repeats: &mut [u32; 3],
    literals: &[u8],
    mut output: Output<'_>,
) -> core::result::Result<usize, Failure> {
    let mut run = Literals {
        bytes: literals,
        next: 0,
    };
    let end = output.at + output.room;
    if count > 0 {
        let mut states = States::new(stream, tables)?;
        let mut batch = [Sequence::default(); BATCH];
        let mut left = count;
        while left > 0 {
            let some = left.min(BATCH);
            left -= some;
            let batch = batch.get_mut(..some).unwrap_or(&mut []);
            states.decode(repeats, batch, left == 0)?;
            carry_out(batch, &mut run, &mut output, end)?;
        }
        if !states.reader.exhausted() {
            return Err(Error::malformed(
                "zstd",
                "a sequence bitstream does not end with its last sequence",
            )
            .into());
        }
    }
    let rest = run.held() - run.next;
    if rest > end - output.at {
        return Err(Failure::Room);
    }
    copy_literals(output.out, output.at, run.bytes, run.next, rest);
    Ok(output.at + rest)
}

/// A block's literals, how many have been used, and [`SLACK`] at the end.
struct Literals<'a> {
    bytes: &'a [u8],
    next: usize,
}

impl Literals<'_> {
    const fn held(&self) -> usize {
        self.bytes.len() - SLACK
    }
}

/// A sequence bitstream and the state of each field's decoder.
struct States<'a> {
    reader: BackwardReader<'a>,
    cells: [&'a [Cell; CELLS]; 3],
    /// Literal length, offset, match length.
    states: [usize; 3],
}

impl<'a> States<'a> {
    fn new(stream: &'a [u8], tables: &'a Tables) -> Result<Self> {
        let missing = || Error::malformed("zstd", "a sequences section is truncated");
        let mut reader = BackwardReader::new(stream)?;
        let fields = [&tables.literals, &tables.offsets, &tables.matches];
        let mut cells = [&[Cell::EMPTY; CELLS]; 3];
        let mut states = [0; 3];
        for ((field, cells), state) in fields.into_iter().zip(&mut cells).zip(&mut states) {
            let table = field.as_ref().ok_or_else(missing)?;
            *cells = table.cells.first_chunk().ok_or_else(missing)?;
            *state = reader.read(u32::from(table.log)) as usize;
        }
        Ok(Self {
            reader,
            cells,
            states,
        })
    }

    /// Decode the next sequences, to fill `batch`; `last` if none follow.
    #[inline(never)]
    fn decode(&mut self, repeats: &mut [u32; 3], batch: &mut [Sequence], last: bool) -> Result<()> {
        let [ll_cells, of_cells, ml_cells] = self.cells;
        let [mut ll_state, mut of_state, mut ml_state] = self.states;
        let mut reader = self.reader;
        let mut left_over = batch.len();
        for slot in batch {
            left_over -= 1;
            let ll = cell(ll_cells, ll_state);
            let of = cell(of_cells, of_state);
            let ml = cell(ml_cells, ml_state);
            // Offset bits first, then match length, then literal length: 63
            // at most. Then the next states', 26 at most, but for the last.
            let mut window = reader.window();
            let mut left = 64;
            let value = of.base + take(window, &mut left, u32::from(of.extra));
            let length = ml.base + take(window, &mut left, u32::from(ml.extra));
            let more =
                u32::from(ll.extra) + u32::from(ll.bits) + u32::from(ml.bits) + u32::from(of.bits);
            if left < 7 + more {
                reader.skip(64 - left);
                window = reader.window();
                left = 64;
            }
            let literals = ll.base + take(window, &mut left, u32::from(ll.extra));
            if left_over > 0 || !last {
                ll_state = usize::from(ll.next) + take(window, &mut left, ll.bits.into()) as usize;
                ml_state = usize::from(ml.next) + take(window, &mut left, ml.bits.into()) as usize;
                of_state = usize::from(of.next) + take(window, &mut left, of.bits.into()) as usize;
            }
            reader.skip(64 - left);
            *slot = Sequence {
                literals,
                length,
                offset: resolve_offset(value, literals, repeats)?,
            };
        }
        self.reader = reader;
        self.states = [ll_state, of_state, ml_state];
        if reader.overflowed() {
            return Err(Error::malformed("zstd", "a sequence bitstream runs out"));
        }
        Ok(())
    }
}

/// Append each sequence's literals and match, up to `end` at most.
#[inline(never)]
fn carry_out(
    batch: &[Sequence],
    literals: &mut Literals<'_>,
    output: &mut Output<'_>,
    end: usize,
) -> core::result::Result<(), Failure> {
    let held = literals.held();
    let bytes = literals.bytes;
    let mut next = literals.next;
    let out = &mut *output.out;
    let mut at = output.at;
    let start = output.start;
    for sequence in batch {
        let run = sequence.literals as usize;
        let length = sequence.length as usize;
        let offset = sequence.offset as usize;
        if run > held - next {
            return Err(
                Error::malformed("zstd", "sequences use more literals than the block has").into(),
            );
        }
        if run + length > end - at {
            return Err(Failure::Room);
        }
        copy_literals(out, at, bytes, next, run);
        next += run;
        at += run;
        if offset > at - start {
            before_the_frame(out, start, output.dictionary, at, offset, length)?;
        } else {
            // `resolve_offset` never gives 0.
            copy_wide(out, at - offset, at, length);
        }
        at += length;
    }
    literals.next = next;
    output.at = at;
    Ok(())
}

#[inline(always)]
#[allow(
    clippy::indexing_slicing,
    reason = "the mask is the array's length less one"
)]
const fn cell(cells: &[Cell; CELLS], state: usize) -> Cell {
    cells[state & (CELLS - 1)]
}

/// Copy `run` literals from `next` on to `at`, writing up to fifteen bytes
/// more.
#[inline(always)]
fn copy_literals(out: &mut [u8], at: usize, literals: &[u8], next: usize, run: usize) {
    if run <= WIDE {
        // Most runs are short.
        if let Some(&bytes) = literals.get(next..).and_then(|l| l.first_chunk::<WIDE>()) {
            put_sixteen(out, at, bytes);
        }
    } else if let (Some(to), Some(from)) =
        (out.get_mut(at..at + run), literals.get(next..next + run))
    {
        to.copy_from_slice(from);
    }
}

/// Carry out a match that starts before the frame, which starts at `start`,
/// in the dictionary.
#[cold]
fn before_the_frame(
    out: &mut [u8],
    start: usize,
    dictionary: &[u8],
    at: usize,
    offset: usize,
    length: usize,
) -> Result<()> {
    let back = offset - (at - start);
    let Some(from) = dictionary.len().checked_sub(back) else {
        return Err(Error::malformed(
            "zstd",
            format!("a match reaches {offset} bytes back, before the data"),
        ));
    };
    let run = length.min(back);
    if let (Some(to), Some(from)) = (out.get_mut(at..at + run), dictionary.get(from..from + run)) {
        to.copy_from_slice(from);
    }
    if length > run {
        // The rest continues into this frame's output, from its start.
        copy_wide(out, start, at + run, length - run);
    }
    Ok(())
}

/// Resolve an offset value against the repeat offsets (§3.1.1.5), updating
/// them, and return the match distance.
#[inline(always)]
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
        assert_eq!(header(&[0], &mut tables).unwrap().0, 0);
        assert!(header(&[], &mut tables).is_err());
        assert!(
            header(&[0, 1], &mut tables).is_err(),
            "bytes after zero sequences"
        );
        let (count, _) = header(&[0x80, 0], &mut tables).unwrap();
        assert_eq!(count, 0, "zero, in two bytes");
        assert!(
            header(&[1, 0b0000_0001], &mut tables).is_err(),
            "reserved bits"
        );
        assert!(
            header(&[1, 0b1100_0000, 0x80], &mut tables).is_err(),
            "repeat with no table"
        );
    }
}
