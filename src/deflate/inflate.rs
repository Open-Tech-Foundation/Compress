//! DEFLATE decompression (RFC 1951) and the zlib wrapper (RFC 1950).
//!
//! Written from scratch per ADR-0010. Every path returns an error rather than
//! panicking: this code parses attacker-controlled bytes, and
//! `unsafe_code = "forbid"` plus explicit bounds checks mean the classic
//! decompressor failure — an out-of-bounds write through a back-reference —
//! is unrepresentable rather than merely avoided.
//!
//! # Shape
//!
//! A DEFLATE stream is a sequence of blocks, each either stored (raw),
//! fixed-Huffman (a table the spec hardcodes) or dynamic-Huffman (a table the
//! block carries). Literal/length and distance codes decode into either a
//! literal byte or a back-reference into the last 32 KiB of output.
//!
//! # Incremental by construction
//!
//! [`Inflater`] is the real decompressor: bytes are fed in as they arrive and
//! output is drained as it is produced, so a caller never needs the whole
//! stream in memory. That is what lets PNG decode row by row rather than
//! image by image (SPEC §Guarantees 1).
//!
//! Resuming mid-symbol is handled by *checkpointing* rather than by a symbol
//! -level state machine: before each step the bit reader's position is saved,
//! and if the input runs out the step is rewound and retried when more
//! arrives. The decode logic is therefore written once, in its natural
//! straight-line form, and is identical whether the input arrives in one piece
//! or in a thousand.
//!
//! # Two paths
//!
//! Away from the ends of the input and the output, [`decode_fast`] decodes
//! several symbols per refill of a 64-bit bit buffer, through tables that
//! give one or two literals, or a length or distance with its extra bits,
//! per lookup, and copies matches sixteen bytes at a time. It stops while
//! enough input remains for any symbol and enough room for any match, and
//! [`decode_symbol`] takes over there, symbol by symbol, with every check.
//!
//! # Bounded output
//!
//! Every entry point takes a byte limit. A short input can expand enormously —
//! a decompression bomb — so the caller states how much output it is prepared
//! to accept, which for PNG is exactly the filtered raster size derived from
//! the header (SPEC §Safety).

use alloc::{boxed::Box, format, vec::Vec};

use crate::{Error, Result};

use crate::checksum::Adler32;

/// The largest back-reference distance DEFLATE permits, and therefore the
/// amount of already-emitted output that must stay reachable.
const WINDOW: usize = 32 * 1024;

/// The streaming decoders drain the inflater's output every this many bytes.
pub(crate) const DRAIN: usize = 64 * 1024;

/// How much consumed input [`BitReader::compact`] lets accumulate before
/// dropping it.
const COMPACT_AT: usize = 64 * 1024;

/// Why a decode step stopped early.
///
/// `NeedInput` is not an error: it means the step was rewound and should be
/// retried once more bytes arrive. Keeping it distinct from a real failure is
/// what makes "the stream is truncated" and "the stream is not finished yet"
/// different answers rather than the same one.
#[derive(Debug)]
enum Halt {
    /// The input ran out mid-item; the reader has been rewound.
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
type Step<T> = core::result::Result<T, Halt>;

/// Reads bits least-significant-first, as DEFLATE specifies.
///
/// Owns its input so that more can be appended mid-stream. Consumed bytes are
/// dropped by [`BitReader::compact`], which is what keeps a long stream from
/// accumulating in memory.
#[derive(Debug, Default)]
struct BitReader {
    data: Vec<u8>,
    /// Index of the next byte to load.
    position: usize,
    /// Bits not yet consumed, right-aligned.
    bits: u64,
    /// How many bits in `bits` are valid.
    count: u32,
    /// Whether the caller has promised there is no more input.
    ended: bool,
}

/// A saved reader position, so a step that runs out of input can be rewound.
#[derive(Debug, Clone, Copy)]
struct Checkpoint {
    position: usize,
    bits: u64,
    count: u32,
}

impl BitReader {
    /// Append more input.
    fn feed(&mut self, more: &[u8]) {
        self.data.extend_from_slice(more);
    }

    /// Declare that no further input will arrive.
    const fn end(&mut self) {
        self.ended = true;
    }

    fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            position: self.position,
            bits: self.bits,
            count: self.count,
        }
    }

    fn restore(&mut self, at: Checkpoint) {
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
    fn compact(&mut self) {
        if self.position >= COMPACT_AT && self.position * 2 >= self.data.len() {
            self.data.drain(..self.position);
            self.position = 0;
        }
    }

    /// Take back every unconsumed byte, including whole bytes that were
    /// pulled into the bit buffer but never used.
    ///
    /// Whole bytes in `bits` are real input; a partial byte is the padding
    /// that ends a DEFLATE stream. Forgetting the former is how a trailer
    /// comes to look one byte short.
    /// How many whole bytes [`BitReader::drain_unconsumed`] would return.
    #[cfg_attr(not(feature = "gzip"), allow(dead_code, reason = "used by gzip"))]
    fn unconsumed_len(&self) -> usize {
        self.data.len().saturating_sub(self.position) + (self.count / 8) as usize
    }

    fn drain_unconsumed(&mut self) -> Vec<u8> {
        // Realign first. Mid-byte, `bits` holds the tail of a partially read
        // byte in its low positions, so popping eight bits from the low end
        // would yield a byte straddling two real ones. That padding is exactly
        // what ends a DEFLATE stream, so discarding it is also correct.
        self.align();
        let mut out = Vec::new();
        while self.count >= 8 {
            out.push((self.bits & 0xFF) as u8);
            self.bits >>= 8;
            self.count -= 8;
        }
        if let Some(rest) = self.data.get(self.position..) {
            out.extend_from_slice(rest);
        }
        self.position = self.data.len();
        out
    }

    /// Ensure at least `want` bits are buffered, if the input has them.
    fn fill(&mut self, want: u32) {
        while self.count < want {
            let Some(&byte) = self.data.get(self.position) else {
                break;
            };
            self.bits |= u64::from(byte) << self.count;
            self.position += 1;
            self.count += 8;
        }
    }

    /// How many input bytes are not yet in the bit buffer.
    fn available(&self) -> usize {
        self.data.len().saturating_sub(self.position)
    }

    /// Report a shortage as either "wait" or "the stream is truncated".
    fn short(&self) -> Halt {
        if self.ended {
            Halt::Fatal(truncated())
        } else {
            Halt::NeedInput
        }
    }

    /// Consume `n` bits (`n <= 32`).
    fn take(&mut self, n: u32) -> Step<u32> {
        if n == 0 {
            return Ok(0);
        }
        self.fill(n);
        if self.count < n {
            return Err(self.short());
        }
        // `n <= 32`, so the mask fits and the cast cannot lose bits.
        let mask = (1_u64 << n) - 1;
        let value = (self.bits & mask) as u32;
        self.bits >>= n;
        self.count -= n;
        Ok(value)
    }

    /// Drop `n` buffered bits.
    fn skip(&mut self, n: u32) -> Step<()> {
        if self.count < n {
            return Err(self.short());
        }
        self.bits >>= n;
        self.count -= n;
        Ok(())
    }

    /// Discard buffered bits back to a byte boundary.
    fn align(&mut self) {
        let extra = self.count % 8;
        self.bits >>= extra;
        self.count -= extra;
    }

    /// Fill the front of `out` with whole bytes, as many as there are; the
    /// reader must be byte-aligned already. Returns how many it took, so a
    /// stored block can be copied across as many feeds as it takes.
    fn take_bytes(&mut self, out: &mut [u8]) -> usize {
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

/// The error for a stream that ended mid-symbol.
fn truncated() -> Error {
    Error::truncated("deflate", "stream ended in the middle of a symbol")
}

/// The maximum code length DEFLATE permits.
const MAX_BITS: usize = 15;

/// Literal/length codes up to this many bits decode with one table lookup;
/// longer ones take a second, in a subtable.
const LITERAL_BITS: u32 = 11;
/// The same for distance codes.
const DISTANCE_BITS: u32 = 9;
/// The code-length code's lengths are at most seven bits.
const LENGTHS_BITS: u32 = 7;

/// Cells in a table, its subtables included: a power of two, so a masked
/// index needs no bounds check. A subtable is no larger than the codes in it
/// call for, so 288 codes need at most 2,342 cells with an 11-bit root, and
/// 32 codes at most 594 with a 9-bit one; [`build`] refuses to pass the end.
const LITERAL_CELLS: usize = 4096;
const DISTANCE_CELLS: usize = 1024;

// What a table cell holds. Every cell has in its low byte the bits it
// consumes, extra bits included. Then:
//
// - One or two literals: `LITERAL`, their count at bit 24, the bytes at bits
//   8 and 16, and for two, the length of the first one's code at bit 26.
// - A length or distance: the length of its code alone at bit 8, so what is
//   above it in the consumed bits is the extra bits, and its base at bit 16.
// - `SPECIAL`: the end of the block, a code no symbol has, or a link to a
//   subtable: its index at bit 16 and its index bits at bit 8.
const LITERAL: u32 = 1 << 31;
const SPECIAL: u32 = 1 << 15;
const END: u32 = SPECIAL | 1 << 14;
const LINK: u32 = SPECIAL | 1 << 13;
/// The cell of a code that no symbol has.
const UNUSED: u32 = SPECIAL;

/// The bits a cell consumes.
#[inline(always)]
const fn used(cell: u32) -> u32 {
    cell & 0xFF
}

/// The base of a length or distance cell plus its extra bits, which `bits`
/// has just above the code.
#[inline(always)]
const fn value(cell: u32, bits: u64) -> usize {
    let extra = (bits & ((1 << used(cell)) - 1)) >> (cell >> 8 & 0xF);
    (cell >> 16) as usize + extra as usize
}

/// Fill `cells` with the decoding table of the canonical code `lengths`
/// (RFC 1951 §3.2.2; zero meaning "unused"): `1 << root` cells indexed by
/// the next `root` bits, then the subtables of longer codes. `cell` is a
/// symbol's cell for a code of the given length.
fn build(
    lengths: &[u8],
    root: u32,
    cells: &mut [u32],
    cell: impl Fn(usize, u32) -> u32,
) -> Result<()> {
    let mut counts = [0_u16; MAX_BITS + 1];
    for &length in lengths {
        let Some(slot) = counts.get_mut(usize::from(length)) else {
            return Err(Error::malformed(
                "deflate",
                format!("code length {length} exceeds the {MAX_BITS}-bit maximum"),
            ));
        };
        *slot += 1;
    }
    // Length zero means "no code", so it never participates.
    counts[0] = 0;

    // Reject an over-subscribed table: more codes than the tree can hold.
    // Within that, each length's codes start where the last one's ended.
    let mut left = 1_i32;
    let mut next = [0_u16; MAX_BITS + 2];
    for (length, &count) in counts.iter().enumerate().skip(1) {
        left = (left << 1) - i32::from(count);
        if left < 0 {
            return Err(Error::malformed(
                "deflate",
                "Huffman table is over-subscribed",
            ));
        }
        let start = next.get(length).copied().unwrap_or(0);
        if let Some(slot) = next.get_mut(length + 1) {
            *slot = start + count;
        }
    }
    // The symbols in code order: by length, then by value.
    let mut sorted = [0_u16; 288];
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

    let too_large = || Error::malformed("deflate", "internal: a Huffman table outgrew its cells");
    let size = 1_usize << root;
    let Some(main) = cells.get_mut(..size) else {
        return Err(too_large());
    };
    main.fill(UNUSED);
    let longest = counts.iter().rposition(|&c| c > 0).unwrap_or(0) as u32;
    // The next free cell, and the subtable being filled: the root cell that
    // links to it, where it starts and its index bits.
    let mut free = size;
    let mut subtable = (usize::MAX, 0_usize, 0_u32);
    let mut symbols = sorted.iter();
    let mut code = 0_u32;
    for length in 1..=longest {
        let count = u32::from(counts.get(length as usize).copied().unwrap_or(0));
        for (done, &symbol) in symbols.by_ref().take(count as usize).enumerate() {
            // Codes are sent most-significant bit first, but the reader
            // peeks least-significant first, so a table is indexed by the
            // code reversed. Every index whose low `length` bits are that
            // code decodes to this symbol, whatever the bits above them.
            let reversed = (code.reverse_bits() >> (32 - length)) as usize;
            code += 1;
            if length <= root {
                let filled = cell(usize::from(symbol), length);
                for slot in cells
                    .get_mut(reversed..size)
                    .unwrap_or(&mut [])
                    .iter_mut()
                    .step_by(1 << length)
                {
                    *slot = filled;
                }
                continue;
            }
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
                subtable = (prefix, free, bits);
                free += 1 << bits;
                if let Some(slot) = cells.get_mut(prefix) {
                    *slot = LINK | root | bits << 8 | (subtable.1 as u32) << 16;
                }
                cells
                    .get_mut(subtable.1..free)
                    .ok_or_else(too_large)?
                    .fill(UNUSED);
            }
            let (_, start, bits) = subtable;
            let filled = cell(usize::from(symbol), length - root);
            for slot in cells
                .get_mut(start + (reversed >> root)..start + (1 << bits))
                .unwrap_or(&mut [])
                .iter_mut()
                .step_by(1 << (length - root))
            {
                *slot = filled;
            }
        }
        code <<= 1;
    }
    Ok(())
}

/// A coded block's two decoding tables.
#[derive(Clone)]
struct Tables {
    literals: [u32; LITERAL_CELLS],
    distances: [u32; DISTANCE_CELLS],
}

impl core::fmt::Debug for Tables {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Tables").finish_non_exhaustive()
    }
}

impl Tables {
    /// Tables with every code unused.
    fn new() -> Box<Self> {
        Box::new(Self {
            literals: [UNUSED; LITERAL_CELLS],
            distances: [UNUSED; DISTANCE_CELLS],
        })
    }

    /// Fill the tables from per-symbol code lengths. `paired` also puts two
    /// literals in a cell where both codes fit, which takes about as long as
    /// decoding a thousand symbols and so suits only a long block.
    fn fill(&mut self, literals: &[u8], distances: &[u8], paired: bool) -> Result<()> {
        build(
            literals,
            LITERAL_BITS,
            &mut self.literals,
            |symbol, length| match symbol {
                0..=255 => LITERAL | 1 << 24 | (symbol as u32) << 8 | length,
                256 => END | length,
                _ => coded_value(&LENGTH_BASE, &LENGTH_EXTRA, symbol - 257, length),
            },
        )?;
        build(
            distances,
            DISTANCE_BITS,
            &mut self.distances,
            |symbol, length| coded_value(&DISTANCE_BASE, &DISTANCE_EXTRA, symbol, length),
        )?;
        if paired {
            // From the top, so the cell for the bits after the first code,
            // which comes earlier in the table, still holds one literal.
            for index in (0..1_usize << LITERAL_BITS).rev() {
                let first = self.literals.get(index).copied().unwrap_or(UNUSED);
                if first & LITERAL == 0 {
                    continue;
                }
                let second = self
                    .literals
                    .get(index >> used(first))
                    .copied()
                    .unwrap_or(UNUSED);
                let both = used(first) + used(second);
                if second & LITERAL != 0 && both <= LITERAL_BITS {
                    if let Some(slot) = self.literals.get_mut(index) {
                        *slot = LITERAL
                            | used(first) << 26
                            | 2 << 24
                            | (second >> 8 & 0xFF) << 16
                            | (first & 0xFF00)
                            | both;
                    }
                }
            }
        }
        Ok(())
    }

    /// The fixed code's tables (RFC 1951 §3.2.6).
    fn fixed() -> Result<Box<Self>> {
        let mut lengths = [8_u8; 288];
        for (symbol, slot) in lengths.iter_mut().enumerate() {
            match symbol {
                144..=255 => *slot = 9,
                256..=279 => *slot = 7,
                _ => {}
            }
        }
        let mut tables = Self::new();
        tables.fill(&lengths, &[5_u8; 30], true)?;
        Ok(tables)
    }

    /// The literal/length cell for the next bits, subtable followed: its
    /// `used` counts from the start of the code.
    #[inline]
    fn literal(&self, bits: u64) -> u32 {
        follow(&self.literals, LITERAL_BITS, bits)
    }

    /// The same for a distance.
    #[inline]
    fn distance(&self, bits: u64) -> u32 {
        follow(&self.distances, DISTANCE_BITS, bits)
    }
}

/// The cell of a length or distance symbol, or `UNUSED` for the symbols that
/// take part in the fixed code but never occur (286, 287).
fn coded_value(bases: &[u16], extras: &[u8], index: usize, length: u32) -> u32 {
    match (bases.get(index), extras.get(index)) {
        (Some(&base), Some(&extra)) => {
            u32::from(base) << 16 | length << 8 | (length + u32::from(extra))
        }
        _ => UNUSED,
    }
}

/// Look `bits` up in a table with `root` index bits, and in the subtable the
/// cell links to if it does. A subtable's cells count bits from the end of
/// the root's, so those are added to both of its lengths.
#[inline]
fn follow<const N: usize>(cells: &[u32; N], root: u32, bits: u64) -> u32 {
    let at = |index: usize| cells.get(index & (N - 1)).copied().unwrap_or(UNUSED);
    let cell = at((bits & ((1 << root) - 1)) as usize);
    if cell & (LITERAL | LINK) != LINK {
        return cell;
    }
    let index = (bits >> root) & ((1 << (cell >> 8 & 0xF)) - 1);
    let inner = at((cell >> 16) as usize + index as usize);
    if inner & (LITERAL | SPECIAL) != 0 {
        inner + root
    } else {
        inner + (root | root << 8)
    }
}

/// Base lengths for length codes 257..=285.
const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
/// Extra bits for length codes 257..=285.
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
/// Base distances for distance codes 0..=29.
const DISTANCE_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
/// Extra bits for distance codes 0..=29.
const DISTANCE_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
/// The order code-length codes appear in a dynamic block header.
const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Where the decoder is in the block structure.
#[derive(Debug)]
enum State {
    /// Between blocks, about to read a three-bit block header.
    BlockHeader,
    /// Inside a stored block with `remaining` bytes still to copy.
    Stored { remaining: usize, last: bool },
    /// Inside a Huffman-coded block, with the `fixed` code or the dynamic
    /// one its header gave.
    Coded { fixed: bool, last: bool },
    /// The final block has ended.
    Done,
}

/// An incremental DEFLATE decompressor.
///
/// Feed bytes with [`Inflater::feed`], drain output with
/// [`Inflater::take_output`], and call [`Inflater::end_of_input`] when the
/// stream is over. Output beyond the configured limit is a malformed-input
/// error, never an allocation.
#[derive(Debug)]
pub struct Inflater {
    reader: BitReader,
    state: State,
    /// The fixed-code tables, once a fixed block has needed them.
    fixed: Option<Box<Tables>>,
    /// The current dynamic block's tables, whose memory every one reuses.
    dynamic: Option<Box<Tables>>,
    /// Pending output at which decoding pauses (see `decode_bounded`).
    yield_at: usize,
    /// Retained history plus not-yet-drained output, up to `filled`; what is
    /// beyond is zeroed room for more, so that decoding writes to a slice.
    window: Vec<u8>,
    filled: usize,
    /// Index into `window` of the first byte not yet handed to the caller.
    pending: usize,
    /// Total bytes ever produced, which is what `limit` bounds.
    produced: usize,
    limit: usize,
}

impl Inflater {
    /// A decompressor that will produce at most `limit` bytes.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            reader: BitReader::default(),
            state: State::BlockHeader,
            fixed: None,
            dynamic: None,
            yield_at: usize::MAX,
            window: Vec::new(),
            filled: 0,
            pending: 0,
            produced: 0,
            limit,
        }
    }

    /// Supply more compressed bytes.
    pub fn feed(&mut self, data: &[u8]) {
        self.reader.feed(data);
    }

    /// Declare that no further compressed bytes will arrive.
    pub const fn end_of_input(&mut self) {
        self.reader.end();
    }

    /// Whether the final block has been decoded.
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        matches!(self.state, State::Done)
    }

    /// How many bytes have been produced in total.
    #[must_use]
    pub const fn produced(&self) -> usize {
        self.produced
    }

    /// How many output bytes are currently held — history plus undrained.
    ///
    /// Exposed so callers can assert the streaming guarantee rather than
    /// trust it: a drained inflater retains the 32 KiB window and no more.
    #[must_use]
    pub const fn retained(&self) -> usize {
        self.filled
    }

    /// Take back compressed bytes that were fed in but are not part of the
    /// DEFLATE stream — for zlib, that is the Adler-32 trailer.
    /// How many fed bytes have not been consumed yet: once the stream ends,
    /// exactly what [`Inflater::drain_unconsumed_input`] returns.
    pub(crate) fn unconsumed_input(&self) -> usize {
        self.reader.unconsumed_len()
    }

    pub(crate) fn drain_unconsumed_input(&mut self) -> Vec<u8> {
        self.reader.drain_unconsumed()
    }

    /// Take everything decoded since the last call.
    ///
    /// Draining is what bounds memory: the decompressor keeps only the 32 KiB
    /// of history that back-references can still reach, so a caller that
    /// drains regularly holds a fixed amount regardless of stream length.
    pub fn take_output(&mut self) -> Vec<u8> {
        // Copied, not moved: delivered bytes are still back-reference history
        // until they fall out of the window. Moving them out is how a
        // long-range reference comes to point at nothing.
        let out = self.waiting().to_vec();
        self.taken();
        out
    }

    /// The output decoded since it was last taken.
    fn waiting(&self) -> &[u8] {
        self.window.get(self.pending..self.filled).unwrap_or(&[])
    }

    /// Mark all output taken, keeping only the history still in reach.
    fn taken(&mut self) {
        if self.filled > WINDOW {
            self.window
                .copy_within(self.filled - WINDOW..self.filled, 0);
            self.filled = WINDOW;
        }
        self.pending = self.filled;
    }

    /// Decode as far as the buffered input allows.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] for an invalid stream, for output
    /// exceeding the limit, or for a stream that ended mid-symbol after
    /// [`Inflater::end_of_input`].
    pub fn decode(&mut self) -> Result<()> {
        self.decode_bounded(usize::MAX).map(|_| ())
    }

    /// Decode everything the buffered input allows into `out`, draining every
    /// [`DRAIN`] bytes, so the inflater holds no more than its window and one
    /// drain's worth however far the input expands.
    pub(crate) fn decode_into(&mut self, out: &mut Vec<u8>) -> Result<()> {
        loop {
            let paused = self.decode_bounded(DRAIN)?;
            out.extend_from_slice(self.waiting());
            self.taken();
            if !paused {
                return Ok(());
            }
        }
    }

    /// Decode everything into one buffer and return it, handing each piece
    /// to `seen` while it is still in the cache. For a whole stream at once:
    /// the output is decoded in place rather than copied out of a window.
    fn decode_whole(&mut self, mut seen: impl FnMut(&[u8])) -> Result<Vec<u8>> {
        while self.decode_bounded(DRAIN)? {
            seen(self.waiting());
            self.pending = self.filled;
        }
        seen(self.waiting());
        let mut out = core::mem::take(&mut self.window);
        out.truncate(self.filled);
        self.filled = 0;
        self.pending = 0;
        Ok(out)
    }

    /// Decode until the input runs out or at least `max_pending` bytes of
    /// output wait to be taken; returns whether it paused for the latter.
    ///
    /// The streaming decoders drain between calls, which bounds what the
    /// inflater holds however far one push expands (deflate allows about
    /// 1000:1).
    pub(crate) fn decode_bounded(&mut self, max_pending: usize) -> Result<bool> {
        self.yield_at = max_pending;
        loop {
            if matches!(self.state, State::Done) {
                return Ok(false);
            }
            if self.filled - self.pending >= max_pending {
                return Ok(true);
            }
            let at = self.reader.checkpoint();
            match self.step() {
                Ok(()) => {
                    // Only past a completed step is consumed input unreachable.
                    self.reader.compact();
                }
                Err(Halt::NeedInput) => {
                    self.reader.restore(at);
                    return Ok(false);
                }
                Err(Halt::Fatal(error)) => return Err(error),
            }
        }
    }

    /// Perform one unit of work: a block header, a stored run, or a symbol.
    fn step(&mut self) -> Step<()> {
        match &self.state {
            State::Done => Ok(()),
            State::BlockHeader => {
                let last = self.reader.take(1)? == 1;
                let kind = self.reader.take(2)?;
                self.state = match kind {
                    0 => {
                        self.reader.align();
                        let length = self.reader.take(16)? as usize;
                        let complement = self.reader.take(16)? as usize;
                        if length ^ 0xFFFF != complement {
                            return Err(Halt::Fatal(Error::malformed(
                                "deflate",
                                "stored block length does not match its complement",
                            )));
                        }
                        self.check_limit(length)?;
                        State::Stored {
                            remaining: length,
                            last,
                        }
                    }
                    1 => {
                        // Built on the first fixed block only: input made
                        // of many tiny fixed blocks would otherwise cost a
                        // table build per ten bits.
                        if self.fixed.is_none() {
                            self.fixed = Some(Tables::fixed()?);
                        }
                        State::Coded { fixed: true, last }
                    }
                    2 => {
                        let tables = self.dynamic.get_or_insert_with(Tables::new);
                        read_dynamic_tables(&mut self.reader, tables)?;
                        State::Coded { fixed: false, last }
                    }
                    _ => {
                        return Err(Halt::Fatal(Error::malformed(
                            "deflate",
                            "reserved block type 3",
                        )));
                    }
                };
                Ok(())
            }
            State::Stored { remaining, last } => {
                let (remaining, last) = (*remaining, *last);
                if remaining == 0 {
                    self.state = if last {
                        State::Done
                    } else {
                        State::BlockHeader
                    };
                    return Ok(());
                }
                let available = remaining.min(self.reader.unconsumed_len());
                make_room(&mut self.window, self.filled, available, available);
                let room = self
                    .window
                    .get_mut(self.filled..self.filled + available)
                    .unwrap_or(&mut []);
                let taken = self.reader.take_bytes(room);
                self.filled += taken;
                self.produced += taken;
                if taken == 0 {
                    return Err(self.reader.short());
                }
                self.state = State::Stored {
                    remaining: remaining - taken,
                    last,
                };
                Ok(())
            }
            State::Coded { .. } => self.step_coded(),
        }
    }

    /// Decode literals and back-references from the current coded block until
    /// it ends or the input runs out.
    ///
    /// Each symbol is its own checkpoint, so a pause rewinds only the symbol
    /// in flight: if any symbol completed this is progress and returns `Ok`,
    /// and the next step pauses at once. Decoding a run per step, rather than
    /// one symbol, keeps the per-step bookkeeping off the hot path.
    fn step_coded(&mut self) -> Step<()> {
        let State::Coded { fixed, last } = self.state else {
            return Ok(());
        };
        let tables = if fixed { &self.fixed } else { &self.dynamic };
        let Some(tables) = tables.as_deref() else {
            return Ok(());
        };
        let reader = &mut self.reader;
        let mut progressed = false;
        loop {
            // Pause mid-block once enough output waits, so a caller that
            // drains between calls bounds what is held.
            let waiting = self.filled - self.pending;
            if progressed && waiting >= self.yield_at {
                return Ok(());
            }
            // Room is made for as much as may be held at the pause, one match
            // past `yield_at`. The fast path, whose copies need more than
            // they fill, stops short of that and the careful one gets there.
            let wanted = (self.yield_at - waiting.min(self.yield_at))
                .saturating_add(MAX_MATCH)
                .min(self.limit - self.produced);
            if wanted >= FAST_ROOM && reader.available() >= FAST_INPUT {
                make_room(&mut self.window, self.filled, FAST_ROOM, wanted);
                let end = self.window.len().min(self.filled.saturating_add(wanted));
                let before = self.filled;
                let room = self.window.get_mut(..end).unwrap_or(&mut []);
                let ended = decode_fast(reader, tables, room, &mut self.filled)?;
                self.produced += self.filled - before;
                progressed |= self.filled > before;
                if ended {
                    break;
                }
            }
            // Near an edge, or at whatever stopped the fast path.
            let at = reader.checkpoint();
            make_room(&mut self.window, self.filled, MAX_MATCH, MAX_MATCH);
            let before = self.filled;
            let symbol = decode_symbol(
                reader,
                tables,
                &mut self.window,
                &mut self.filled,
                self.produced,
                self.limit,
            );
            match symbol {
                Ok(true) => {
                    self.produced += self.filled - before;
                    progressed = true;
                }
                Ok(false) => break,
                Err(Halt::NeedInput) => {
                    reader.restore(at);
                    return if progressed {
                        Ok(())
                    } else {
                        Err(Halt::NeedInput)
                    };
                }
                Err(fatal) => return Err(fatal),
            }
        }
        self.state = if last {
            State::Done
        } else {
            State::BlockHeader
        };
        Ok(())
    }

    /// Reject output that would exceed the limit.
    fn check_limit(&self, adding: usize) -> Step<()> {
        check_limit(self.produced, adding, self.limit)
    }
}

/// Reject output that would take `produced` past `limit`.
fn check_limit(produced: usize, adding: usize, limit: usize) -> Step<()> {
    if produced.saturating_add(adding) > limit {
        return Err(Halt::Fatal(Error::limit(
            "deflate",
            format!("stream expands beyond the {limit} byte limit"),
        )));
    }
    Ok(())
}

/// The most a match covers.
const MAX_MATCH: usize = 258;
/// The most bits a symbol takes: a length code, its extra bits, a distance
/// code and its extra bits.
const SYMBOL_BITS: u32 = 15 + 5 + 15 + 13;
/// The input [`decode_fast`] needs before each round: two eight-byte loads,
/// the second up to seven bytes on from the first.
const FAST_INPUT: usize = 16;
/// The room it needs before each round: three pairs of literals, a match,
/// and what a wide copy writes past it.
const FAST_ROOM: usize = 6 + MAX_MATCH + 2 * WIDE;
/// How much room to add to the output at a time.
const GROWTH: usize = DRAIN + MAX_MATCH;
/// The width of the fast path's copies.
const WIDE: usize = 16;

/// Extend `window` to hold at least `need` bytes past `filled`; if it does
/// not yet, then `want`, up to [`GROWTH`].
#[inline]
fn make_room(window: &mut Vec<u8>, filled: usize, need: usize, want: usize) {
    if window.len() - filled < need {
        window.resize(filled + want.clamp(need, GROWTH.max(need)), 0);
    }
}

#[cold]
fn bad_literal() -> Error {
    Error::malformed("deflate", "invalid literal/length code")
}

#[cold]
fn bad_distance() -> Error {
    Error::malformed("deflate", "invalid distance code")
}

#[cold]
fn too_far(distance: usize) -> Error {
    Error::malformed(
        "deflate",
        format!("a back-reference of distance {distance} points before the start of the output"),
    )
}

/// Decode a coded block's symbols from `reader` onto `out` at `filled`,
/// which also is how far back a match may reach, until the input or the room
/// gets short. Returns whether the block ended.
///
/// Each round refills the bit buffer to at least 56 bits, then takes either
/// up to three literal cells (33 bits), or a length and distance (48 bits),
/// after a second refill if literals came first.
#[inline(never)]
fn decode_fast(
    reader: &mut BitReader,
    tables: &Tables,
    out: &mut [u8],
    filled: &mut usize,
) -> Result<bool> {
    let Some(last) = out.len().checked_sub(FAST_ROOM) else {
        return Ok(false);
    };
    let input = reader.data.as_slice();
    let Some(last_input) = input.len().checked_sub(FAST_INPUT) else {
        return Ok(false);
    };
    let (mut next, mut bits, mut count) = (reader.position, reader.bits, reader.count);
    let mut at = *filled;

    // Bits above `count` are always the stream's own, so or-ing the same
    // bytes over them again changes nothing.
    macro_rules! refill {
        () => {
            if let Some(word) = input.get(next..).and_then(|rest| rest.first_chunk::<8>()) {
                bits |= u64::from_le_bytes(*word) << (count & 63);
                next += ((63 - count) >> 3) as usize;
                count |= 56;
            }
        };
    }
    macro_rules! consume {
        ($cell:expr) => {
            bits = bits.wrapping_shr($cell);
            count = count.wrapping_sub(used($cell));
        };
    }
    let literal_at = |bits: u64| {
        tables
            .literals
            .get(bits as usize & ((1 << LITERAL_BITS) - 1))
            .copied()
            .unwrap_or(UNUSED)
    };

    let ended = 'block: loop {
        if at > last || next > last_input {
            break false;
        }
        refill!();
        let mut cell = literal_at(bits);
        if cell & LITERAL != 0 {
            for _ in 0..2 {
                consume!(cell);
                at += put_literals(out, at, cell);
                cell = literal_at(bits);
                if cell & LITERAL == 0 {
                    break;
                }
            }
            if cell & LITERAL != 0 {
                consume!(cell);
                at += put_literals(out, at, cell);
                continue;
            }
            refill!();
        }
        if cell & SPECIAL != 0 {
            cell = tables.literal(bits);
            if cell & LITERAL != 0 {
                consume!(cell);
                at += put_literals(out, at, cell);
                continue;
            }
            if cell & END == END {
                consume!(cell);
                break 'block true;
            }
            if cell & SPECIAL != 0 {
                return Err(bad_literal());
            }
        }
        let length = value(cell, bits);
        consume!(cell);
        let mut cell = tables
            .distances
            .get(bits as usize & ((1 << DISTANCE_BITS) - 1))
            .copied()
            .unwrap_or(UNUSED);
        if cell & SPECIAL != 0 {
            cell = tables.distance(bits);
            if cell & SPECIAL != 0 {
                return Err(bad_distance());
            }
        }
        let distance = value(cell, bits);
        consume!(cell);
        // The reference must land inside what has already been emitted. This
        // is the check whose absence is the classic decompressor
        // out-of-bounds read. Comparing against the retained window rather
        // than total output keeps it correct once old output is dropped.
        let Some(from) = at.checked_sub(distance) else {
            return Err(too_far(distance));
        };
        copy_wide(out, from, at, length);
        at += length;
    };

    reader.position = next;
    reader.count = count;
    // Past `count` there must be zeros again, for the careful path.
    reader.bits = bits & ((1_u64 << count) - 1);
    *filled = at;
    Ok(ended)
}

/// Write a cell's literals at `at`, and return how many it has. It always
/// writes two bytes, the second to be overwritten if there is one.
#[inline(always)]
fn put_literals(out: &mut [u8], at: usize, cell: u32) -> usize {
    if let Some(slot) = out.get_mut(at..).and_then(|o| o.first_chunk_mut::<2>()) {
        *slot = ((cell >> 8) as u16).to_le_bytes();
    }
    (cell >> 24 & 3) as usize
}

/// Copy sixteen bytes within `out`.
#[inline(always)]
fn copy_sixteen(out: &mut [u8], from: usize, to: usize) {
    if let Some(&bytes) = out.get(from..).and_then(|o| o.first_chunk::<WIDE>()) {
        put_sixteen(out, to, bytes);
    }
}

#[inline(always)]
fn put_sixteen(out: &mut [u8], to: usize, bytes: [u8; WIDE]) {
    if let Some(slot) = out.get_mut(to..).and_then(|o| o.first_chunk_mut::<WIDE>()) {
        *slot = bytes;
    }
}

/// Copy `length` bytes from `from` to `at`, which is past it, sixteen at a
/// time, writing up to fifteen bytes beyond the match.
///
/// Overlapping references are legal and are how DEFLATE encodes runs: output
/// byte `i` is byte `i - distance`, which may itself have been written by
/// this copy.
#[inline(always)]
fn copy_wide(out: &mut [u8], from: usize, at: usize, length: usize) {
    let distance = at - from;
    if distance < WIDE {
        repeat_wide(out, from, at, length);
        return;
    }
    copy_sixteen(out, from, at);
    if length <= WIDE {
        return;
    }
    if length > 4 * WIDE && distance >= length {
        // Long enough to pay for a call to `memmove`.
        if at + length <= out.len() {
            out.copy_within(from..from + length, at);
        }
        return;
    }
    let mut done = WIDE;
    while done < length {
        copy_sixteen(out, from + done, at + done);
        done += WIDE;
    }
}

/// [`copy_wide`] for a distance under sixteen: the bytes between `from` and
/// `at` over and over.
#[inline]
fn repeat_wide(out: &mut [u8], from: usize, at: usize, length: usize) {
    let distance = at - from;
    let Some(&bytes) = out.get(from..).and_then(|o| o.first_chunk::<WIDE>()) else {
        return;
    };
    // Sixteen bytes of the repeating pattern, then whole periods of it.
    let [a, b, c, d, e, f, g, h, ..] = bytes;
    let word = u64::from_le_bytes([a, b, c, d, e, f, g, h]);
    let whole = match distance {
        1 => Some(u64::from(a) * 0x0101_0101_0101_0101),
        2 => Some((word & 0xFFFF) * 0x0001_0001_0001_0001),
        4 => Some((word & 0xFFFF_FFFF) * 0x0000_0001_0000_0001),
        8 => Some(word),
        _ => None,
    };
    let mut pattern = [0_u8; WIDE];
    if let Some(word) = whole {
        for half in pattern.chunks_exact_mut(8) {
            half.copy_from_slice(&word.to_le_bytes());
        }
    } else {
        let mut source = 0;
        for slot in &mut pattern {
            *slot = bytes.get(source).copied().unwrap_or(0);
            source += 1;
            if source == distance {
                source = 0;
            }
        }
    }
    if whole.is_some() {
        // One bounds check for the whole run.
        let end = at + length.next_multiple_of(WIDE);
        for piece in out
            .get_mut(at..end)
            .unwrap_or(&mut [])
            .chunks_exact_mut(WIDE)
        {
            piece.copy_from_slice(&pattern);
        }
        return;
    }
    let period = WIDE - WIDE % distance.max(1);
    let mut done = 0;
    while done < length {
        put_sixteen(out, at + done, pattern);
        done += period;
    }
}

/// Decode one literal or back-reference into `window` at `filled`, which
/// must have room for the longest match.
///
/// Returns `false` at the end of the block. Nothing is taken or written until
/// every bit of the symbol is there, so a pause leaves both untouched.
fn decode_symbol(
    reader: &mut BitReader,
    tables: &Tables,
    window: &mut [u8],
    filled: &mut usize,
    produced: usize,
    limit: usize,
) -> Step<bool> {
    // What the input does not have stays zero. A cell found with the help
    // of such bits is right only if it uses none of them.
    reader.fill(SYMBOL_BITS);
    let (bits, count) = (reader.bits, reader.count);
    let cell = tables.literal(bits);
    if cell & LITERAL != 0 {
        // One literal of a pair at a time: it may be all the input holds.
        let length = match cell >> 24 & 3 {
            2 => cell >> 26 & 0xF,
            _ => used(cell),
        };
        if length > count {
            return Err(reader.short());
        }
        check_limit(produced, 1, limit)?;
        if let Some(slot) = window.get_mut(*filled) {
            *slot = (cell >> 8) as u8;
        }
        *filled += 1;
        reader.skip(length)?;
        return Ok(true);
    }
    if used(cell) > count || (cell & END == UNUSED && count < MAX_BITS as u32) {
        return Err(reader.short());
    }
    if cell & END == END {
        reader.skip(used(cell))?;
        return Ok(false);
    }
    if cell & SPECIAL != 0 {
        return Err(Halt::Fatal(bad_literal()));
    }
    let length = value(cell, bits);
    let (bits, count) = (bits >> used(cell), count - used(cell));
    let far = tables.distance(bits);
    if used(far) > count || (far & SPECIAL != 0 && count < MAX_BITS as u32) {
        return Err(reader.short());
    }
    if far & SPECIAL != 0 {
        return Err(Halt::Fatal(bad_distance()));
    }
    let distance = value(far, bits);
    let Some(start) = filled.checked_sub(distance) else {
        return Err(Halt::Fatal(too_far(distance)));
    };
    check_limit(produced, length, limit)?;
    // Everything from `start` on is periodic with period `distance`, so
    // copying it from `start` again continues the run correctly, and each
    // piece doubles: a long run takes a handful of copies.
    let end = *filled + length;
    while *filled < end {
        let piece = (end - *filled).min(*filled - start);
        if *filled + piece > window.len() {
            break;
        }
        window.copy_within(start..start + piece, *filled);
        *filled += piece;
    }
    reader.skip(used(cell) + used(far))?;
    Ok(true)
}

/// Read a dynamic block's code lengths (§3.2.7) and fill `tables`.
fn read_dynamic_tables(reader: &mut BitReader, tables: &mut Tables) -> Step<()> {
    let literal_count = reader.take(5)? as usize + 257;
    let distance_count = reader.take(5)? as usize + 1;
    let code_length_count = reader.take(4)? as usize + 4;
    if literal_count > 288 || distance_count > 30 {
        return Err(Halt::Fatal(Error::malformed(
            "deflate",
            "dynamic block declares too many codes",
        )));
    }

    let mut code_lengths = [0_u8; 19];
    for &position in CODE_LENGTH_ORDER.iter().take(code_length_count) {
        let bits = reader.take(3)? as u8;
        if let Some(slot) = code_lengths.get_mut(position) {
            *slot = bits;
        }
    }
    let mut cells = [UNUSED; 1 << LENGTHS_BITS];
    build(&code_lengths, LENGTHS_BITS, &mut cells, |symbol, length| {
        (symbol as u32) << 16 | length
    })?;

    // The two tables are coded as one run, so repeats may straddle the seam.
    let total = literal_count + distance_count;
    let mut lengths = [0_u8; 288 + 30];
    let mut index = 0;
    while index < total {
        // A code of up to 7 bits, then up to 7 bits of repeat count.
        reader.fill(2 * LENGTHS_BITS);
        let at = reader.bits as usize & ((1 << LENGTHS_BITS) - 1);
        let cell = cells.get(at).copied().unwrap_or(UNUSED);
        if used(cell) > reader.count || (cell & SPECIAL != 0 && reader.count < LENGTHS_BITS) {
            return Err(reader.short());
        }
        if cell & SPECIAL != 0 {
            return Err(Halt::Fatal(Error::malformed(
                "deflate",
                "invalid code length code",
            )));
        }
        reader.skip(used(cell))?;
        let (value, repeat) = match cell >> 16 {
            16 => {
                // Repeat the previous length 3..=6 times.
                let previous = index
                    .checked_sub(1)
                    .and_then(|i: usize| lengths.get(i).copied())
                    .ok_or_else(|| {
                        Halt::Fatal(Error::malformed(
                            "deflate",
                            "repeat code with no previous length",
                        ))
                    })?;
                (previous, reader.take(2)? as usize + 3)
            }
            17 => (0, reader.take(3)? as usize + 3),
            18 => (0, reader.take(7)? as usize + 11),
            length => (length as u8, 1),
        };
        let run = lengths
            .get_mut(..total)
            .and_then(|l| l.get_mut(index..index + repeat));
        let Some(run) = run else {
            return Err(Halt::Fatal(Error::malformed(
                "deflate",
                "code length repeat runs past the end of the table",
            )));
        };
        run.fill(value);
        index += repeat;
    }

    let (literals, rest) = lengths.split_at(literal_count);
    let distances = rest.get(..distance_count).unwrap_or(&[]);
    let paired = reader.available() >= PAIRED_INPUT;
    tables.fill(literals, distances, paired)?;
    Ok(())
}

/// With less input than this, a block is too short for pairing literals in
/// its table to pay.
const PAIRED_INPUT: usize = 2048;

/// Decompress a raw DEFLATE stream, refusing to exceed `limit` output bytes.
///
/// This is [`Inflater`] used all at once, which is what a caller that already
/// holds the whole stream wants.
///
/// # Errors
///
/// Returns [`Error`] for any invalid or truncated stream, and
/// for output exceeding `limit` — a decompression bomb is malformed input, not
/// a resource the caller must survive.
pub fn inflate_to(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut inflater = Inflater::new(limit);
    inflater.feed(data);
    inflater.end_of_input();
    let out = inflater.decode_whole(|_| {})?;
    if !inflater.is_finished() {
        return Err(truncated());
    }
    Ok(out)
}

/// An incremental zlib (RFC 1950) decompressor.
///
/// Wraps [`Inflater`] with the two-byte header, the running Adler-32 and the
/// four-byte trailer. The checksum is computed as output is produced, so
/// verifying it costs nothing extra and does not require retaining the output.
#[derive(Debug)]
pub struct ZlibStream {
    life: crate::lifecycle::Lifecycle,
    header: Vec<u8>,
    inflater: Inflater,
    adler: Adler32,
    /// The trailer, accumulated once the deflate stream is finished.
    trailer: Vec<u8>,
    ended: bool,
    exact: bool,
}

impl ZlibStream {
    /// A decompressor that will produce at most `limit` bytes.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            header: Vec::with_capacity(2),
            life: crate::lifecycle::Lifecycle::default(),
            inflater: Inflater::new(limit),
            adler: Adler32::new(),
            trailer: Vec::with_capacity(4),
            ended: false,
            exact: false,
        }
    }

    /// Hold the input to exactly one stream: a byte after the Adler-32 is an
    /// error, where by default it is ignored.
    ///
    /// The default suits containers that pad what follows a stream (PDF);
    /// this suits a transport whose input *is* the stream, such as HTTP's
    /// `Content-Encoding` or the web's `DecompressionStream`.
    #[must_use]
    pub const fn exact(mut self) -> Self {
        self.exact = true;
        self
    }

    /// Supply more compressed bytes and return whatever they decoded to.
    ///
    /// An empty `data` returns nothing. After an error, every call returns
    /// that error again; after [`Self::finish`], more input is an error.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] for malformed input, output beyond the
    /// limit, input after `finish`, or an earlier error.
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        if let Some(answer) = self.life.before_push(data, "zlib") {
            return answer;
        }
        let result = self.push_inner(data);
        self.life.record(result, false)
    }

    /// Declare the input over and return the last of the output. Calling it
    /// again returns nothing.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if the input ended early or was invalid, or
    /// for an earlier error.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        if let Some(answer) = self.life.before_finish() {
            return answer;
        }
        let result = self.finish_inner();
        self.life.record(result, true)
    }

    /// Supply more compressed bytes and return whatever they decoded to.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] for a bad header, an unsupported
    /// compression method, or any DEFLATE error.
    fn push_inner(&mut self, mut data: &[u8]) -> Result<Vec<u8>> {
        // The two-byte header must be complete before anything else happens,
        // and it may itself be split across feeds.
        while self.header.len() < 2 {
            let Some((&byte, rest)) = data.split_first() else {
                return Ok(Vec::new());
            };
            self.header.push(byte);
            data = rest;
            if self.header.len() == 2 {
                validate_zlib_header(&self.header)?;
            }
        }

        if self.inflater.is_finished() {
            self.collect_trailer(data)?;
            return Ok(Vec::new());
        }

        self.inflater.feed(data);
        let mut out = Vec::new();
        self.inflater.decode_into(&mut out)?;
        self.adler.update(&out);

        // Anything the deflate stream did not consume is the trailer. Taking
        // it from the reader rather than slicing `data` keeps this correct
        // when the trailer straddles two feeds.
        if self.inflater.is_finished() {
            let leftover = self.inflater.drain_unconsumed_input();
            self.collect_trailer(&leftover)?;
        }
        Ok(out)
    }

    /// Keep up to four trailing bytes, which carry the Adler-32; past them,
    /// input is ignored, or an error when [`Self::exact`].
    fn collect_trailer(&mut self, data: &[u8]) -> Result<()> {
        for &byte in data {
            if self.trailer.len() < 4 {
                self.trailer.push(byte);
            } else if self.exact {
                return Err(Error::malformed(
                    "zlib",
                    "input continues after the end of the stream",
                ));
            } else {
                break;
            }
        }
        Ok(())
    }

    /// Declare the input over and verify the checksum.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the stream ended mid-symbol, if
    /// the trailer is missing, or if the Adler-32 does not match.
    fn finish_inner(&mut self) -> Result<Vec<u8>> {
        if self.ended {
            return Ok(Vec::new());
        }
        self.ended = true;
        if self.header.len() < 2 {
            return Err(short_header());
        }
        self.inflater.end_of_input();
        let mut out = Vec::new();
        self.inflater.decode_into(&mut out)?;
        self.adler.update(&out);
        if !self.inflater.is_finished() {
            return Err(truncated());
        }
        let leftover = self.inflater.drain_unconsumed_input();
        self.collect_trailer(&leftover)?;

        check_adler(&self.trailer, self.adler)?;
        Ok(out)
    }
}

/// Validate the two-byte zlib header (RFC 1950 §2.2).
fn validate_zlib_header(header: &[u8]) -> Result<()> {
    let (&cmf, &flg) = match (header.first(), header.get(1)) {
        (Some(cmf), Some(flg)) => (cmf, flg),
        _ => {
            return Err(short_header());
        }
    };
    if cmf & 0x0F != 8 {
        return Err(Error::unsupported(
            "zlib",
            format!("compression method {} is not deflate", cmf & 0x0F),
        ));
    }
    if (u16::from(cmf) << 8 | u16::from(flg)) % 31 != 0 {
        return Err(Error::malformed("zlib", "header check bits are wrong"));
    }
    if flg & 0x20 != 0 {
        // A preset dictionary would change what the back-references mean, and
        // PNG forbids it (PNG spec §10.3).
        return Err(Error::unsupported(
            "zlib",
            "preset dictionaries are not supported",
        ));
    }
    Ok(())
}

/// Decompress a zlib stream (RFC 1950), verifying its Adler-32.
///
/// # Errors
///
/// Returns [`Error`] for a bad header, an unsupported
/// compression method, a checksum mismatch, or any DEFLATE error.
pub fn zlib_decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let Some((header, body)) = data.split_at_checked(2) else {
        return Err(short_header());
    };
    validate_zlib_header(header)?;
    let mut inflater = Inflater::new(limit);
    inflater.feed(body);
    inflater.end_of_input();
    let mut adler = Adler32::new();
    let out = inflater.decode_whole(|piece| adler.update(piece))?;
    if !inflater.is_finished() {
        return Err(truncated());
    }
    let end = body.len() - inflater.unconsumed_input();
    check_adler(body.get(end..).unwrap_or(&[]), adler)?;
    Ok(out)
}

fn short_header() -> Error {
    Error::truncated("zlib", "stream is shorter than its 2-byte header")
}

/// Compare the Adler-32 in the first four bytes of `trailer` with the data's.
fn check_adler(trailer: &[u8], adler: Adler32) -> Result<()> {
    let Some(&declared) = trailer.first_chunk::<4>() else {
        return Err(Error::truncated(
            "zlib",
            "stream is missing its Adler-32 trailer",
        ));
    };
    let (expected, actual) = (u32::from_be_bytes(declared), adler.finish());
    if actual != expected {
        return Err(Error::check(
            "zlib",
            format!("Adler-32 mismatch: stream declares {expected:#010x}, data is {actual:#010x}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "tests operate on known-good values and assert shapes directly"
)]
mod tests {
    use alloc::{string::ToString, vec};

    use super::*;

    /// A stored-block DEFLATE stream wrapping `payload`.
    fn stored_stream(payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0x01];
        let length = payload.len() as u16;
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(&(!length).to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn stored_blocks_round_trip() {
        let payload = b"the quick brown fox";
        let out = inflate_to(&stored_stream(payload), 1024).unwrap();
        assert_eq!(out, payload);
    }

    #[test]
    fn an_empty_stored_block_yields_nothing() {
        assert_eq!(
            inflate_to(&stored_stream(b""), 16).unwrap(),
            Vec::<u8>::new()
        );
    }

    #[test]
    fn a_stored_block_with_a_bad_complement_is_rejected() {
        let mut stream = stored_stream(b"abc");
        stream[3] ^= 0xFF;
        let err = inflate_to(&stream, 1024).unwrap_err();
        assert!(err.to_string().contains("complement"), "{err}");
    }

    #[test]
    fn fixed_huffman_decodes_a_known_stream() {
        // zlib's output for "hello" at the default level, minus the wrapper:
        // a single fixed-Huffman block.
        let stream = [0xCB, 0x48, 0xCD, 0xC9, 0xC9, 0x07, 0x00];
        assert_eq!(inflate_to(&stream, 64).unwrap(), b"hello");
    }

    #[test]
    fn zlib_wrapped_streams_verify_their_checksum() {
        // zlib -9 output for "hello world".
        let stream = [
            0x78, 0xDA, 0xCB, 0x48, 0xCD, 0xC9, 0xC9, 0x57, 0x28, 0xCF, 0x2F, 0xCA, 0x49, 0x01,
            0x00, 0x1A, 0x0B, 0x04, 0x5D,
        ];
        assert_eq!(zlib_decompress(&stream, 64).unwrap(), b"hello world");
    }

    #[test]
    fn a_corrupted_adler_is_reported() {
        let mut stream = vec![
            0x78, 0xDA, 0xCB, 0x48, 0xCD, 0xC9, 0xC9, 0x57, 0x28, 0xCF, 0x2F, 0xCA, 0x49, 0x01,
            0x00, 0x1A, 0x0B, 0x04, 0x5D,
        ];
        let last = stream.len() - 1;
        stream[last] ^= 0xFF;
        let err = zlib_decompress(&stream, 64).unwrap_err();
        assert!(err.to_string().contains("Adler-32"), "{err}");
    }

    #[test]
    fn zlib_headers_are_validated() {
        assert!(zlib_decompress(&[], 16).is_err(), "empty");
        assert!(zlib_decompress(&[0x78], 16).is_err(), "one byte");
        // Compression method 7 is not deflate.
        assert!(zlib_decompress(&[0x77, 0x00, 0x00], 16).is_err());
        // Header check bits that do not divide by 31.
        assert!(zlib_decompress(&[0x78, 0x00, 0x00], 16).is_err());
        // Preset dictionary flag set (0x78, 0x3F is divisible by 31).
        let err = zlib_decompress(&[0x78, 0x3F, 0x00], 16).unwrap_err();
        assert!(err.to_string().contains("dictionar"), "{err}");
    }

    #[test]
    fn reserved_block_type_three_is_rejected() {
        // BFINAL=1, BTYPE=3 packs to 0b111 in the first byte.
        let err = inflate_to(&[0x07], 16).unwrap_err();
        assert!(err.to_string().contains("reserved"), "{err}");
    }

    #[test]
    fn a_back_reference_before_the_start_is_rejected() {
        // A fixed-Huffman block whose very first symbol is a length code:
        // nothing has been emitted, so the distance points before the start of
        // the output. This is the classic decompressor out-of-bounds read, and
        // the bytes are hand-assembled because no real encoder emits it.
        //
        // BFINAL=1, BTYPE=01, symbol 257 (7-bit code 0000001), distance code 0.
        let err = inflate_to(&[0x03, 0x02], 1024).unwrap_err();
        assert_eq!(err.format(), "deflate", "{err}");
        assert!(err.to_string().contains("back-reference"), "{err}");
    }

    #[test]
    fn output_beyond_the_limit_is_malformed_not_an_allocation() {
        // A decompression bomb: 65535 zero bytes from a tiny stored block.
        let bomb = stored_stream(&vec![0_u8; 65535]);
        let err = inflate_to(&bomb, 1024).unwrap_err();
        assert_eq!(err.format(), "deflate", "{err}");
        assert!(err.to_string().contains("limit"), "{err}");
        // The same stream within a generous limit is fine.
        assert_eq!(inflate_to(&bomb, 65535).unwrap().len(), 65535);
    }

    #[test]
    fn every_truncation_of_a_valid_stream_is_an_error_not_a_panic() {
        let full = [
            0x78, 0xDA, 0xCB, 0x48, 0xCD, 0xC9, 0xC9, 0x57, 0x28, 0xCF, 0x2F, 0xCA, 0x49, 0x01,
            0x00, 0x1A, 0x0B, 0x04, 0x5D,
        ];
        for len in 0..full.len() {
            // Must not panic. Some prefixes decode a valid shorter stream, so
            // success is acceptable; a crash is not.
            let _ = zlib_decompress(&full[..len], 4096);
        }
        assert!(
            zlib_decompress(&full, 4096).is_ok(),
            "the untruncated stream still works"
        );
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        // A cheap deterministic sweep; the real corpus fuzzing is in the
        // crate's fuzz tests. This is here so the module is never committed in
        // a state that crashes on trivial garbage.
        let mut state = 0x1234_5678_u32;
        for _ in 0..2000 {
            let mut bytes = Vec::new();
            for _ in 0..32 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                bytes.push((state >> 24) as u8);
            }
            let _ = inflate_to(&bytes, 4096);
            let _ = zlib_decompress(&bytes, 4096);
        }
    }

    #[test]
    fn over_subscribed_huffman_tables_are_rejected() {
        let mut cells = [UNUSED; DISTANCE_CELLS];
        let mut try_build = |lengths: &[u8]| build(lengths, 9, &mut cells, |_, length| length);
        // Three one-bit codes cannot form a prefix code.
        assert!(try_build(&[1, 1, 1]).is_err());
        // Two one-bit codes can.
        assert!(try_build(&[1, 1]).is_ok());
        // A length beyond 15 bits is out of spec.
        assert!(try_build(&[16]).is_err());
    }

    #[test]
    fn overlapping_back_references_encode_runs() {
        // A run is encoded as a copy from distance 1, so the source overlaps
        // the destination and includes bytes the copy loop is itself writing.
        // Produced by zlib, not by hand.
        let stream = [0x4B, 0x4C, 0x84, 0x00, 0x00];
        assert_eq!(inflate_to(&stream, 64).unwrap(), b"aaaaaaaa");
    }

    /// A zlib stream of `data` at the given level, via our own compressor.
    fn compress(data: &[u8], level: u8) -> Vec<u8> {
        crate::deflate::zlib_compress(data, crate::deflate::Level::new(level).unwrap()).unwrap()
    }

    /// The raw DEFLATE body of that stream, for tests that drive `Inflater`
    /// directly rather than through the zlib wrapper.
    fn deflate_body(data: &[u8], level: u8) -> Vec<u8> {
        compress(data, level).split_off(2)
    }

    /// Write `symbols` with the canonical code `lengths` defines, most
    /// significant code bit first, into DEFLATE's LSB-first bit order.
    fn encode_canonical(lengths: &[u8], symbols: &[usize]) -> Vec<u8> {
        let mut codes = vec![0_u32; lengths.len()];
        let mut code = 0_u32;
        for length in 1..=MAX_BITS as u8 {
            for (symbol, &l) in lengths.iter().enumerate() {
                if l == length {
                    codes[symbol] = code;
                    code += 1;
                }
            }
            code <<= 1;
        }
        let (mut out, mut bits, mut count) = (Vec::new(), 0_u64, 0_u32);
        for &symbol in symbols {
            let length = u32::from(lengths[symbol]);
            let reversed = codes[symbol].reverse_bits() >> (32 - length);
            bits |= u64::from(reversed) << count;
            count += length;
            while count >= 8 {
                out.push(bits as u8);
                bits >>= 8;
                count -= 8;
            }
        }
        if count > 0 {
            out.push(bits as u8);
        }
        out
    }

    /// Every symbol of the code `lengths`, encoded and looked up in a table
    /// with `root` index bits, gives itself back and its code's length.
    fn assert_every_symbol_decodes<const N: usize>(lengths: &[u8], root: u32) {
        let mut cells = [UNUSED; N];
        build(lengths, root, &mut cells, |symbol, length| {
            (symbol as u32) << 16 | length
        })
        .unwrap();
        for (symbol, &length) in lengths.iter().enumerate().filter(|&(_, &l)| l > 0) {
            let mut code = encode_canonical(lengths, &[symbol]);
            code.resize(8, 0);
            // Whatever follows the code must not matter.
            let bits = u64::from_le_bytes(code.try_into().unwrap());
            for after in [0, u64::MAX] {
                let cell = follow(&cells, root, bits | after << length);
                assert_eq!(cell >> 16, symbol as u32, "{lengths:?}");
                assert_eq!(used(cell), u32::from(length), "{lengths:?}");
            }
        }
    }

    #[test]
    fn codes_of_every_length_decode_through_table_and_subtable() {
        // Lengths 1..=15 plus a second 15: a complete code whose short codes
        // sit in the root table and whose long ones need subtables.
        let mut lengths: Vec<u8> = (1..=15).collect();
        lengths.push(15);
        assert_every_symbol_decodes::<LITERAL_CELLS>(&lengths, LITERAL_BITS);
        assert_every_symbol_decodes::<DISTANCE_CELLS>(&lengths, DISTANCE_BITS);
    }

    #[test]
    fn every_shape_of_code_fits_its_table() {
        // Random codes, complete and not, of both alphabets' full sizes:
        // split a random code in two until there are enough, so long codes
        // spread over as many subtables as they can.
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut random = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 33) as usize % below
        };
        for round in 0..400 {
            for symbols in [30, 288] {
                let mut lengths = vec![1_u8, 1];
                // Sometimes start from many codes just past the root.
                let floor = [0, 9, 10, 11, 12][round % 5];
                while lengths.len() < symbols {
                    let at = random(lengths.len());
                    let short = lengths.iter().position(|&l| l < floor);
                    let at = if floor > 0 && random(8) > 0 {
                        short.unwrap_or(at)
                    } else {
                        at
                    };
                    if lengths[at] < 15 {
                        lengths[at] += 1;
                        let split = lengths[at];
                        lengths.push(split);
                    }
                }
                if round % 3 == 0 {
                    // Incomplete: some codes are nobody's.
                    for _ in 0..symbols / 4 {
                        let at = random(symbols);
                        lengths[at] = 0;
                    }
                }
                if symbols == 30 {
                    assert_every_symbol_decodes::<DISTANCE_CELLS>(&lengths, DISTANCE_BITS);
                } else {
                    assert_every_symbol_decodes::<LITERAL_CELLS>(&lengths, LITERAL_BITS);
                }
            }
        }
    }

    #[test]
    fn wide_copies_match_a_byte_loop_at_every_length() {
        let start = 300;
        let original: Vec<u8> = (0..1000_u32).map(|i| (i * 7 + i / 256) as u8).collect();
        for distance in (1..=40).chain([64, 255, 257, 258, 259, 300]) {
            for length in 3..=MAX_MATCH {
                let mut wide = original.clone();
                copy_wide(&mut wide, start - distance, start, length);
                let mut plain = original.clone();
                for i in start..start + length {
                    plain[i] = plain[i - distance];
                }
                let end = start + length;
                assert!(wide[..end] == plain[..end], "{length} from {distance}");
                // Scratch past the match stays within the room set aside.
                let reach = end + 2 * WIDE;
                assert!(wide[reach..] == original[reach..], "{length}, {distance}");
            }
        }
    }

    /// The fast path and the careful one are two implementations of the
    /// same thing: one byte of input at a time only the careful one runs.
    #[test]
    fn the_fast_path_and_the_careful_one_agree_on_damaged_streams() {
        let mut data: Vec<u8> = b"pack my box with five dozen liquor jugs. ".repeat(60);
        data.extend((0..3000_u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8));
        data.extend(vec![9; 2000]);
        for level in [1, 6] {
            let packed = deflate_body(&data, level);
            for at in 0..packed.len().min(1500) {
                let mut damaged = packed.clone();
                damaged[at] ^= 1 << (at % 8);
                let whole = inflate_to(&damaged, 1 << 16);
                let mut inflater = Inflater::new(1 << 16);
                let mut run = || {
                    let mut out = Vec::new();
                    for byte in &damaged {
                        inflater.feed(&[*byte]);
                        inflater.decode_into(&mut out)?;
                    }
                    inflater.end_of_input();
                    inflater.decode_into(&mut out)?;
                    Ok::<_, Error>(out)
                };
                match (whole, run()) {
                    (Ok(a), Ok(b)) => assert!(a == b, "level {level}, byte {at}"),
                    (Err(a), Err(b)) => assert_eq!(a.kind(), b.kind(), "level {level}, byte {at}"),
                    (a, b) => panic!("level {level}, byte {at}: {a:?} but {b:?}"),
                }
            }
        }
    }

    #[test]
    fn overlapping_references_of_every_short_distance_decode() {
        // A run is a back-reference shorter than its length; the copy must
        // read bytes it is itself writing. Periods 1..=9 and a long one.
        let mut original = Vec::new();
        for period in (1..=9).chain([31, 258]) {
            let pattern: Vec<u8> = (0..period).map(|i| (i * 37 + period) as u8).collect();
            for _ in 0..600 / period + 3 {
                original.extend_from_slice(&pattern);
            }
        }
        for level in [1_u8, 6, 9] {
            assert_eq!(
                zlib_decompress(&compress(&original, level), 1 << 20).unwrap(),
                original
            );
        }
    }

    #[test]
    fn a_stream_past_the_compaction_threshold_decodes_whole_and_in_pieces() {
        // Incompressible-ish data keeps the compressed stream well past
        // `COMPACT_AT`, so consumed input is dropped mid-stream.
        let mut state = 0x2545_f491_u32;
        let original: Vec<u8> = (0..400_000)
            .map(|i| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                if i % 5 == 0 { b'a' } else { state as u8 }
            })
            .collect();
        let stream = compress(&original, 6);
        assert!(stream.len() > 2 * COMPACT_AT);
        assert_eq!(zlib_decompress(&stream, 1 << 20).unwrap(), original);

        let mut zlib = ZlibStream::new(1 << 20);
        let mut out = Vec::new();
        for piece in stream.chunks(997) {
            out.extend_from_slice(&zlib.push(piece).unwrap());
        }
        out.extend_from_slice(&zlib.finish().unwrap());
        assert_eq!(out, original);
    }

    #[test]
    fn feeding_one_byte_at_a_time_decodes_identically() {
        // The property that makes streaming real: how the input is chunked
        // must not change the output. One byte at a time is the worst case,
        // because every symbol is interrupted.
        for level in [0_u8, 1, 6, 9] {
            let original = b"the quick brown fox jumps over the lazy dog. ".repeat(120);
            let stream = compress(&original, level);

            let mut zlib = ZlibStream::new(1 << 20);
            let mut out = Vec::new();
            for byte in &stream {
                out.extend_from_slice(&zlib.push(std::slice::from_ref(byte)).unwrap());
            }
            out.extend_from_slice(&zlib.finish().unwrap());
            assert_eq!(
                out, original,
                "level {level} differed when fed byte by byte"
            );
        }
    }

    #[test]
    fn every_chunk_size_decodes_identically() {
        let original: Vec<u8> = (0..40_000).map(|i| ((i * 7) % 251) as u8).collect();
        let stream = compress(&original, 6);
        for chunk in [1, 2, 3, 7, 64, 1024, 65_536] {
            let mut zlib = ZlibStream::new(1 << 20);
            let mut out = Vec::new();
            for piece in stream.chunks(chunk) {
                out.extend_from_slice(&zlib.push(piece).unwrap());
            }
            out.extend_from_slice(&zlib.finish().unwrap());
            assert_eq!(out, original, "chunk size {chunk} differed");
        }
    }

    #[test]
    fn a_drained_inflater_retains_only_its_window() {
        // The whole point of the restructure: decoding a stream far larger
        // than the window must not accumulate it. A caller that drains holds
        // the window and nothing more.
        let original = vec![0_u8; 8 * 1024 * 1024];
        let stream = deflate_body(&original, 9);

        let mut inflater = Inflater::new(16 * 1024 * 1024);
        let mut total = 0_usize;
        for piece in stream.chunks(4096) {
            inflater.feed(piece);
            inflater.decode().unwrap();
            total += inflater.take_output().len();
            assert!(
                inflater.retained() <= WINDOW + 4096,
                "retained {} bytes after {total} of output",
                inflater.retained()
            );
        }
        inflater.end_of_input();
        inflater.decode().unwrap();
        total += inflater.take_output().len();
        assert_eq!(total, original.len());
        assert_eq!(inflater.produced(), original.len());
    }

    #[test]
    fn a_back_reference_reaching_across_a_drain_still_resolves() {
        // Draining discards delivered output, so a back-reference pointing
        // into it must still find its bytes in the retained window. A run
        // longer than the window is where that breaks if it is going to.
        let original = b"abcdefgh".repeat(200_000);
        let stream = deflate_body(&original, 9);

        let mut inflater = Inflater::new(4 * 1024 * 1024);
        let mut out = Vec::new();
        for piece in stream.chunks(777) {
            inflater.feed(piece);
            inflater.decode().unwrap();
            out.extend_from_slice(&inflater.take_output());
        }
        inflater.end_of_input();
        inflater.decode().unwrap();
        out.extend_from_slice(&inflater.take_output());
        assert_eq!(out, original);
    }

    #[test]
    fn an_unfinished_stream_is_not_reported_as_complete() {
        // Half a stream must read as "not done", never as a short success —
        // that distinction is what stops a truncated PNG decoding to a
        // partial image.
        let stream = deflate_body(&vec![7_u8; 100_000], 6);
        let mut inflater = Inflater::new(1 << 20);
        inflater.feed(&stream[..stream.len() / 2]);
        inflater.decode().unwrap();
        assert!(!inflater.is_finished());

        inflater.end_of_input();
        assert!(inflater.decode().is_err() || !inflater.is_finished());
    }

    #[test]
    fn the_limit_is_enforced_incrementally_not_at_the_end() {
        // A bomb must be refused while decoding, not after the allocation it
        // was trying to provoke.
        let stream = deflate_body(&vec![0_u8; 4 * 1024 * 1024], 9);
        let mut inflater = Inflater::new(1024);
        inflater.feed(&stream);
        let error = inflater.decode().unwrap_err();
        assert_eq!(error.format(), "deflate", "{error}");
        assert!(
            inflater.produced() <= 1024,
            "produced {} bytes",
            inflater.produced()
        );
    }

    /// Streaming memory: after each push and drain, the inflater holds its
    /// 32 KiB window and at most the push plus `2 × COMPACT_AT` of input,
    /// however long the stream.
    #[test]
    fn streaming_memory_is_bounded() {
        let data: Vec<u8> = (0..3_000_000_u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 26) as u8 ^ (i >> 9) as u8)
            .collect();
        let packed = crate::deflate::zlib_compress(&data, crate::deflate::Level::FAST).unwrap();
        let raw = &packed[2..packed.len() - 4];
        for chunk in [1_000, 100_000] {
            let mut inflater = Inflater::new(data.len());
            let mut total = 0;
            for piece in raw.chunks(chunk) {
                inflater.feed(piece);
                inflater.decode().unwrap();
                total += inflater.take_output().len();
                assert!(
                    inflater.retained() <= WINDOW,
                    "window {} bytes",
                    inflater.retained()
                );
                let input = inflater.reader.data.len();
                assert!(
                    input <= chunk + 2 * COMPACT_AT,
                    "input {input} bytes with {chunk}-byte pushes"
                );
            }
            inflater.end_of_input();
            inflater.decode().unwrap();
            total += inflater.take_output().len();
            assert_eq!(total, data.len());
        }
    }

    /// The worst case for holding output: a small input that expands a
    /// hundredfold or more, pushed whole. Draining at every pause keeps the inflater to
    /// its window, one drain's worth and one symbol, however far it expands.
    #[test]
    fn bounded_decoding_holds_one_drain() {
        let data = vec![0_u8; 10 << 20];
        let packed = crate::deflate::encode::deflate(&data, crate::deflate::Level::BEST).unwrap();
        // Our fixed-Huffman encoder reaches about 160:1 here.
        assert!(
            packed.len() < data.len() / 100,
            "{} bytes compressed",
            packed.len()
        );
        let mut inflater = Inflater::new(data.len());
        inflater.feed(&packed);
        inflater.end_of_input();
        let mut total = 0;
        let mut pauses = 0;
        loop {
            let paused = inflater.decode_bounded(DRAIN).unwrap();
            assert!(
                inflater.window.len() <= WINDOW + DRAIN + 258,
                "holding {}",
                inflater.window.len()
            );
            total += inflater.take_output().len();
            pauses += usize::from(paused);
            if !paused {
                break;
            }
        }
        assert_eq!(total, data.len());
        assert!(pauses >= data.len() / DRAIN - 1, "{pauses} pauses");
        assert!(inflater.is_finished());
    }
}
