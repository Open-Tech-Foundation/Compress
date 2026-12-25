//! The Brotli decoder's core: bits in, a window of output out.
//!
//! # Two paths
//!
//! [`Core::step`] does one thing at a time — a header field, a command, a
//! run of literals, a distance, a copy — with every check, and each can be
//! rewound and tried again when more input arrives. Away from the ends of
//! the input and the window, [`Core::fast`] does the same for whole commands
//! with its state in registers and a 64-bit bit buffer refilled in one load.
//!
//! # The window
//!
//! Output is written to a ring somewhat longer than the stream's window, by
//! as much as may wait to be handed out ([`SPARE`]). It is allocated only as
//! far as output has come, so a stream of a kilobyte costs about that much
//! whatever window it asks for. When decoding all at once the ring never
//! closes: the window is the output.

use alloc::boxed::Box;
use alloc::{format, vec::Vec};

use super::codes::{CodeReader, LINK, symbol};
use super::malformed;
use super::tables::{LUT0, LUT1, LUT2};
use super::words::{WORD_ROOM, word};
use crate::bits::{BitReader, Halt, Pieces, Step};
use crate::copies::{SLACK, copy_apart, copy_wide, grown};
use crate::lifecycle::{CHUNK, Stage};
use crate::{Error, Result};

/// The three kinds of symbol, each with its own blocks and prefix codes.
const LITERALS: usize = 0;
const COMMANDS: usize = 1;
const DISTANCES: usize = 2;

/// How many bits index the tables of each kind.
const ROOTS: [u32; 3] = [8, 9, 8];
const LITERAL_ROOT: u32 = ROOTS[LITERALS];
const COMMAND_ROOT: u32 = ROOTS[COMMANDS];
const DISTANCE_ROOT: u32 = ROOTS[DISTANCES];
/// And those of the codes that only headers and block switches use.
const SMALL_ROOT: u32 = 8;

/// The ring's length beyond the stream's window: what can wait to be handed
/// out, what a step may add to that, and what fixed-size copies write past
/// their end.
const SPARE: usize = CHUNK + 1024;
/// How much output to make room for at a time.
const GROWTH: usize = CHUNK + ROOM;

/// The input [`Core::fast`] needs before each command, or run of literals,
/// so as not to look again before the distance after it: a refill loads
/// eight bytes and goes on by up to seven, a command has at most three, and
/// a literal takes at most 15 bits.
const FAST_INPUT: usize = 3 * 7 + 8 + 2 * FAST_RUN;
/// The most literals it decodes between looking whether there is more.
const FAST_RUN: usize = 64;
/// The longest prefix code.
const MAX_BITS: u32 = 15;
/// The room it needs: a run of literals, and a dictionary word's buffer.
const FAST_ROOM: usize = FAST_RUN + WORD_ROOM;
/// The room it is given past what is asked for, so that most matches begun
/// before that fit.
const ROOM: usize = 512;

/// The value an extra-bits code stands for: a base, and how many bits follow
/// to add to it.
#[allow(
    clippy::indexing_slicing,
    reason = "evaluated at compile time, where a bad index fails the build"
)]
const fn ranges<const N: usize>(first: u32, bits: [u8; N]) -> [(u32, u8); N] {
    let mut out = [(0, 0); N];
    let mut base = first;
    let mut i = 0;
    while i < N {
        out[i] = (base, bits[i]);
        base += 1 << bits[i];
        i += 1;
    }
    out
}

/// Block counts (section 6), and insert and copy lengths (section 5).
const COUNTS: [(u32, u8); 26] = ranges(
    1,
    [
        2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 7, 8, 9, 10, 11, 12, 13, 24,
    ],
);
const INSERTS: [(u32, u8); 24] = ranges(
    0,
    [
        0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 12, 14, 24,
    ],
);
const COPIES: [(u32, u8); 24] = ranges(
    2,
    [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 24,
    ],
);

/// An insert-and-copy symbol, taken apart.
#[derive(Clone, Copy)]
struct Command {
    insert: u16,
    copy: u16,
    insert_bits: u8,
    copy_bits: u8,
}

/// Every insert-and-copy symbol (section 5). Those under 128 also say that
/// the distance is the last one.
#[allow(
    clippy::indexing_slicing,
    reason = "evaluated at compile time, where a bad index fails the build"
)]
static COMMAND_TABLE: [Command; 704] = {
    // The insert and copy codes each 64 symbols begin at.
    const CELLS: [(usize, usize); 11] = [
        (0, 0),
        (0, 8),
        (0, 0),
        (0, 8),
        (8, 0),
        (8, 8),
        (0, 16),
        (16, 0),
        (8, 16),
        (16, 8),
        (16, 16),
    ];
    let mut out = [Command {
        insert: 0,
        copy: 0,
        insert_bits: 0,
        copy_bits: 0,
    }; 704];
    let mut symbol = 0;
    while symbol < 704 {
        let (insert, copy) = CELLS[symbol >> 6];
        let (insert, insert_bits) = INSERTS[insert + (symbol >> 3 & 7)];
        let (copy, copy_bits) = COPIES[copy + (symbol & 7)];
        out[symbol] = Command {
            insert: insert as u16,
            copy: copy as u16,
            insert_bits,
            copy_bits,
        };
        symbol += 1;
    }
    out
};

/// A table cell together with what its symbol stands for, so that the fast
/// path learns all it needs from one load:
///
/// - bits 0 to 5: how many bits it takes, the code and its extra bits;
/// - bits 6 to 9: the code's alone, or in a link, the subtable's index bits;
/// - bits 10 to 14: a command's insert bits;
/// - bit 15: this is a link, and the subtable's place is at bit 32;
/// - bits 16 to 18: a command's distance context, or if it is
///   [`FUSED_IMPLICIT`], that it takes none and reuses the last distance;
/// - bit 19: a distance that is relative to a past one;
/// - from bit 32: the insert length, and from bit 48 the copy length; or the
///   distance, or the symbol of a relative one.
type Fused = u64;
const FUSED_LINK: u64 = 1 << 15;
const FUSED_RECENT: u64 = 1 << 19;
const FUSED_IMPLICIT: usize = 7;

/// Fuse a decoding table's cells, given what goes with each symbol: how many
/// extra bits, and the rest of the cell.
fn fuse(cells: &[u16], fused: &mut Vec<Fused>, meaning: impl Fn(usize) -> (u32, u64)) {
    fused.clear();
    fused.extend(cells.iter().map(|&cell| {
        let (length, value) = (u64::from(cell & 15), usize::from(cell >> 4));
        if cell & LINK != 0 {
            return FUSED_LINK | length << 6 | ((value & 0x7FF) as u64) << 32;
        }
        let (extra, rest) = meaning(value);
        (length + u64::from(extra)) | length << 6 | rest
    }));
}

/// Symbols below this reuse the last distance.
const IMPLICIT: usize = 128;

/// The distance symbols that refer to a past distance (section 4): which,
/// counted from the last, and what to add to it.
const RECENT: [(u8, i8); 16] = [
    (0, 0),
    (1, 0),
    (2, 0),
    (3, 0),
    (0, -1),
    (0, 1),
    (0, -2),
    (0, 2),
    (0, -3),
    (0, 3),
    (1, -1),
    (1, 1),
    (1, -2),
    (1, 2),
    (1, -3),
    (1, 3),
];

/// By context mode (section 7.1): what the last byte gives a literal's
/// context, and what the one before it does, to be or-ed together.
#[allow(
    clippy::indexing_slicing,
    reason = "evaluated at compile time, where a bad index fails the build"
)]
static CONTEXTS: [[[u8; 256]; 2]; 4] = {
    let mut out = [[[0; 256]; 2]; 4];
    let mut byte = 0;
    while byte < 256 {
        out[0][0][byte] = byte as u8 & 0x3F;
        out[1][0][byte] = byte as u8 >> 2;
        out[2][0][byte] = LUT0[byte];
        out[2][1][byte] = LUT1[byte];
        out[3][0][byte] = LUT2[byte] << 3;
        out[3][1][byte] = LUT2[byte];
        byte += 1;
    }
    out
};

/// The two tables of a context mode.
fn contexts(mode: Option<&u8>) -> &'static [[u8; 256]; 2] {
    let [lsb, msb, utf8, signed] = &CONTEXTS;
    match mode {
        Some(1) => msb,
        Some(2) => utf8,
        Some(3) => signed,
        _ => lsb,
    }
}

/// The context of a literal after `last`, and `before` that.
#[inline(always)]
fn literal_context([by_last, by_before]: &[[u8; 256]; 2], last: u8, before: u8) -> usize {
    let of = |table: &[u8; 256], byte: u8| table.get(usize::from(byte)).copied().unwrap_or(0);
    usize::from((of(by_last, last) | of(by_before, before)) & 63)
}

/// The blocks of one kind of symbol: runs that switch between prefix codes.
#[derive(Debug, Default)]
struct Blocks {
    types: usize,
    current: usize,
    previous: usize,
    /// Symbols before the next switch.
    left: usize,
    /// The tables of the codes that switches are written in.
    type_cells: Vec<u16>,
    count_cells: Vec<u16>,
}

/// The parts of a meta-block's header, in order. A number is a kind of
/// symbol.
#[derive(Debug, Clone, Copy)]
enum Part {
    Types(usize),
    TypeCode(usize),
    CountCode(usize),
    FirstCount(usize),
    Distances,
    Modes,
    /// How many prefix codes there are, for literals or distances.
    Trees(usize),
    MapRuns(usize),
    MapCode(usize),
    Map(usize),
    MapEnd(usize),
    /// The prefix codes themselves.
    Codes(usize),
}

/// Where the decoder is in the stream.
#[derive(Debug, Clone, Copy)]
enum State {
    StreamHeader,
    BlockHeader,
    /// Skipping metadata.
    Metadata(usize),
    /// Copying an uncompressed meta-block.
    Uncompressed,
    Header(Part),
    /// Between commands.
    Command,
    /// Within a command, with `insert` literals to go.
    Literals,
    Distance,
    /// Copying `copy` bytes from this far back.
    Copy(usize),
    BlockEnd,
    Done,
}

/// The decoder, but for the public interface around it.
pub(super) struct Core {
    reader: BitReader,
    pieces: Pieces,
    state: State,

    /// The ring, as far as it has been needed.
    ring: Vec<u8>,
    /// How long it can get before it closes.
    ring_end: usize,
    /// Where the next byte goes: never at `ring_end`.
    at: usize,
    /// Where the output not yet handed out begins, and how much it is.
    taken: usize,
    waiting: usize,
    /// How much may wait before decoding pauses.
    yield_at: usize,
    produced: usize,
    limit: usize,
    /// The furthest back a copy may reach.
    window: usize,

    /// Of the current meta-block: whether it is the last, and how much
    /// output is to come.
    last: bool,
    remaining: usize,
    /// Of the current command: literals to go, and then bytes to copy, from
    /// the last distance if `implicit`.
    insert: usize,
    copy: usize,
    implicit: bool,
    /// The last four distances, latest first.
    distances: [u32; 4],

    blocks: [Blocks; 3],
    /// Every table of each kind, end to end, and where each begins.
    cells: [Vec<u16>; 3],
    trees: [Vec<u32>; 3],
    /// How many there are to be.
    tree_counts: [usize; 3],
    postfix_bits: u32,
    direct: usize,
    /// By distance symbol, what [`far`] says of it.
    far: Vec<(u32, u8)>,
    /// The tables of commands and distances, for the fast path.
    fused_commands: Vec<Fused>,
    fused_distances: Vec<Fused>,
    /// The context mode of each literal block type.
    modes: Vec<u8>,
    /// Which tree each context of each block type uses: 64 a type for
    /// literals, 4 for distances.
    maps: [Vec<u8>; 3],
    /// The same as where its table begins.
    tables: [Vec<u32>; 3],
    /// Whether the current literal block type uses one tree for them all.
    plain: bool,

    codes: CodeReader,
    /// For reading a context map: its code, how many of its symbols are for
    /// runs of zeros.
    map_cells: Vec<u16>,
    runs: usize,
}

impl Core {
    pub(super) fn new(limit: usize) -> Box<Self> {
        Box::new(Self {
            reader: BitReader::default(),
            pieces: Pieces::new(),
            state: State::StreamHeader,
            ring: Vec::new(),
            ring_end: usize::MAX,
            at: 0,
            taken: 0,
            waiting: 0,
            yield_at: usize::MAX,
            produced: 0,
            limit,
            window: 0,
            last: false,
            remaining: 0,
            insert: 0,
            copy: 0,
            implicit: false,
            distances: [4, 11, 15, 16],
            blocks: Default::default(),
            cells: Default::default(),
            trees: Default::default(),
            tree_counts: [0; 3],
            postfix_bits: 0,
            direct: 0,
            far: Vec::new(),
            fused_commands: Vec::new(),
            fused_distances: Vec::new(),
            modes: Vec::new(),
            maps: Default::default(),
            tables: Default::default(),
            plain: false,
            codes: CodeReader::new(),
            map_cells: Vec::new(),
            runs: 0,
        })
    }

    pub(super) const fn is_finished(&self) -> bool {
        matches!(self.state, State::Done)
    }

    pub(super) const fn produced(&self) -> usize {
        self.produced
    }

    pub(super) const fn limit(&self) -> usize {
        self.limit
    }

    /// The output not yet handed out, up to where the ring closes.
    pub(super) fn waiting(&self) -> &[u8] {
        let end = self.ring_end.min(self.taken.saturating_add(self.waiting));
        self.ring.get(self.taken..end).unwrap_or(&[])
    }

    /// The first `count` bytes of [`Core::waiting`] have been handed out.
    pub(super) fn take(&mut self, count: usize) {
        self.waiting -= count;
        self.taken += count;
        if self.taken == self.ring_end {
            self.taken = 0;
        }
    }

    /// Decode from `input` as [`crate::lifecycle::Stream::advance`] does.
    pub(super) fn advance(&mut self, input: &[u8], want: usize) -> Result<(usize, Stage)> {
        let mut used = 0;
        loop {
            let paused = self.run(want)?;
            if paused || self.is_finished() {
                used = self.pieces.settle(&mut self.reader, used);
                if paused {
                    return Ok((used, Stage::Working));
                }
                if used < input.len() {
                    return Err(trailing());
                }
                return Ok((used, Stage::Ended));
            }
            if !self.pieces.feed(&mut self.reader, input, &mut used) {
                return Ok((used, Stage::Hungry));
            }
        }
    }

    /// Decode all of `data` at once.
    pub(super) fn whole(data: &[u8], limit: usize) -> Result<Vec<u8>> {
        let mut core = Self::new(limit);
        // The ring is to be the output, so it must not close.
        core.reader.feed(data);
        core.step_stream_header(false)
            .and_then(|()| match core.run(usize::MAX) {
                Ok(_) => Ok(()),
                Err(error) => Err(Halt::Fatal(error)),
            })
            .map_err(|halt| match halt {
                Halt::NeedInput => super::truncated(),
                Halt::Fatal(error) => error,
            })?;
        if !core.is_finished() {
            return Err(super::truncated());
        }
        if core.reader.unconsumed_len() > 0 {
            return Err(trailing());
        }
        core.ring.truncate(core.at);
        Ok(core.ring)
    }

    /// Decode until `want` bytes wait to be handed out or the input runs
    /// out; returns whether it was the former.
    fn run(&mut self, want: usize) -> Result<bool> {
        self.yield_at = want;
        loop {
            if self.is_finished() {
                return Ok(false);
            }
            if self.waiting >= want {
                return Ok(true);
            }
            let at = self.reader.checkpoint();
            match self.step() {
                Ok(()) => self.reader.compact(),
                Err(Halt::NeedInput) => {
                    self.reader.restore(at);
                    return Ok(false);
                }
                Err(Halt::Fatal(error)) => return Err(error),
            }
        }
    }

    /// Do one thing. On `NeedInput` nothing has changed but the reader.
    fn step(&mut self) -> Step<()> {
        match self.state {
            State::StreamHeader => self.step_stream_header(true),
            State::BlockHeader => self.step_block_header(),
            State::Metadata(left) => {
                let mut scratch = [0; 256];
                let piece = scratch.get_mut(..left.min(256)).unwrap_or(&mut []);
                let taken = self.reader.take_bytes(piece);
                if left > 0 && taken == 0 {
                    return Err(Halt::NeedInput);
                }
                self.state = if taken == left {
                    State::BlockEnd
                } else {
                    State::Metadata(left - taken)
                };
                Ok(())
            }
            State::Uncompressed => self.step_uncompressed(),
            State::Header(part) => self.step_header(part),
            State::Command => {
                if self.fast()? {
                    return Ok(());
                }
                self.step_command()
            }
            State::Literals => {
                if self.fast()? {
                    return Ok(());
                }
                self.step_literal()
            }
            State::Distance => self.step_distance(),
            State::Copy(distance) => {
                self.step_copy(distance);
                Ok(())
            }
            State::BlockEnd => {
                if !self.last {
                    self.state = State::BlockHeader;
                    return Ok(());
                }
                if self.reader.align() != 0 {
                    return Err(padding());
                }
                self.state = State::Done;
                Ok(())
            }
            State::Done => Ok(()),
        }
    }

    /// The window's size (section 9.1), and with it the ring's if it is to
    /// be one.
    fn step_stream_header(&mut self, ring: bool) -> Step<()> {
        let bits = if self.reader.take(1)? == 0 {
            16
        } else {
            match self.reader.take(3)? {
                0 => match self.reader.take(3)? {
                    0 => 17,
                    // Also how the "large window" extension begins.
                    1 => return Err(malformed("the window bits are not ones RFC 7932 has").into()),
                    n => 8 + n,
                },
                n => 17 + n,
            }
        };
        self.window = (1 << bits) - 16;
        if ring {
            self.ring_end = (1 << bits) + SPARE;
        }
        self.state = State::BlockHeader;
        Ok(())
    }

    /// A meta-block's header as far as its length and kind (section 9.2).
    fn step_block_header(&mut self) -> Step<()> {
        let last = self.reader.take(1)? == 1;
        if last && self.reader.take(1)? == 1 {
            self.last = true;
            self.state = State::BlockEnd;
            return Ok(());
        }
        let nibbles = self.reader.take(2)? + 4;
        if nibbles == 7 {
            if self.reader.take(1)? != 0 {
                return Err(malformed("a reserved bit is set").into());
            }
            let bytes = self.reader.take(2)?;
            let length = self.reader.take(8 * bytes)?;
            if bytes > 1 && length >> (8 * (bytes - 1)) == 0 {
                return Err(malformed("a metadata length has a needless zero byte").into());
            }
            if self.reader.align() != 0 {
                return Err(padding());
            }
            let length = if bytes > 0 { length as usize + 1 } else { 0 };
            self.last = last;
            self.state = State::Metadata(length);
            return Ok(());
        }
        let length = self.reader.take(4 * nibbles)?;
        if nibbles > 4 && length >> (4 * (nibbles - 1)) == 0 {
            return Err(malformed("a meta-block length has a needless zero").into());
        }
        let length = length as usize + 1;
        let uncompressed = !last && self.reader.take(1)? == 1;
        if uncompressed && self.reader.align() != 0 {
            return Err(padding());
        }
        // It holds this much or is not valid, so this is the time to say.
        if length > self.limit - self.produced {
            return Err(Error::limit(
                "brotli",
                format!("stream expands beyond the {} byte limit", self.limit),
            )
            .into());
        }
        self.last = last;
        self.remaining = length;
        if self.ring_end == usize::MAX {
            // At once rather than by doubling, but no more than so much input
            // is likely to need: the header may not be telling the truth.
            let likely = self.reader.unconsumed_len().saturating_mul(64);
            self.ring.reserve(length.min(likely) + ROOM);
        }
        self.state = if uncompressed {
            State::Uncompressed
        } else {
            State::Header(Part::Types(LITERALS))
        };
        Ok(())
    }

    /// How much can be written at `at` now: what is asked for, as far as the
    /// ring goes before it closes.
    fn room(&self) -> usize {
        (self.yield_at - self.waiting)
            .clamp(1, GROWTH)
            .min(self.ring_end - self.at)
    }

    /// Have the ring hold at least `end` bytes, which it is to be no longer
    /// than when closed.
    fn grow(&mut self, end: usize) {
        if self.ring.len() < end {
            if self.ring.capacity() < end {
                // Output never passes the limit, so nor need the ring.
                let most = self.ring_end.min(self.limit.saturating_add(SPARE));
                let target = grown(self.ring.len(), end, most);
                self.ring.reserve_exact(target - self.ring.len());
            }
            self.ring.resize(end, 0);
        }
    }

    /// Account for `count` bytes written at `at`.
    fn wrote(&mut self, count: usize) {
        self.at += count;
        if self.at == self.ring_end {
            self.at = 0;
        }
        self.waiting += count;
        self.produced += count;
        self.remaining -= count;
    }

    fn step_uncompressed(&mut self) -> Step<()> {
        let count = self
            .room()
            .min(self.remaining)
            .min(self.reader.unconsumed_len());
        if count == 0 {
            return Err(Halt::NeedInput);
        }
        self.grow(self.at + count);
        let room = self.ring.get_mut(self.at..self.at + count);
        self.reader.take_bytes(room.unwrap_or(&mut []));
        self.wrote(count);
        if self.remaining == 0 {
            self.state = State::BlockEnd;
        }
        Ok(())
    }

    /// A count from 1 to 256, as the header writes them.
    fn small_count(reader: &mut BitReader) -> Step<usize> {
        if reader.take(1)? == 0 {
            return Ok(1);
        }
        let bits = reader.take(3)?;
        Ok((1 << bits) + reader.take(bits)? as usize + 1)
    }

    /// A block count.
    fn block_count(reader: &mut BitReader, cells: &[u16]) -> Step<usize> {
        let code = symbol(reader, cells, 0, SMALL_ROOT)?;
        let (base, bits) = COUNTS.get(code).copied().unwrap_or((1, 0));
        Ok((base + reader.take(bits.into())?) as usize)
    }

    /// One part of a compressed meta-block's header, or some of it.
    fn step_header(&mut self, part: Part) -> Step<()> {
        let reader = &mut self.reader;
        let next = match part {
            Part::Types(kind) => {
                let types = Self::small_count(reader)?;
                let Some(blocks) = self.blocks.get_mut(kind) else {
                    return Ok(());
                };
                blocks.types = types;
                blocks.current = 0;
                blocks.previous = 1;
                blocks.left = 1 << 24;
                blocks.type_cells.clear();
                blocks.count_cells.clear();
                if types > 1 {
                    Part::TypeCode(kind)
                } else if kind < DISTANCES {
                    Part::Types(kind + 1)
                } else {
                    Part::Distances
                }
            }
            Part::TypeCode(kind) | Part::CountCode(kind) => {
                let Some(blocks) = self.blocks.get_mut(kind) else {
                    return Ok(());
                };
                let (alphabet, cells, next) = match part {
                    Part::TypeCode(_) => (
                        blocks.types + 2,
                        &mut blocks.type_cells,
                        Part::CountCode(kind),
                    ),
                    _ => (
                        COUNTS.len(),
                        &mut blocks.count_cells,
                        Part::FirstCount(kind),
                    ),
                };
                if !self.codes.read(reader, alphabet, SMALL_ROOT, cells)? {
                    return Ok(());
                }
                next
            }
            Part::FirstCount(kind) => {
                if let Some(blocks) = self.blocks.get_mut(kind) {
                    blocks.left = Self::block_count(reader, &blocks.count_cells)?;
                }
                if kind < DISTANCES {
                    Part::Types(kind + 1)
                } else {
                    Part::Distances
                }
            }
            Part::Distances => {
                let both = reader.take(6)?;
                self.postfix_bits = both & 3;
                self.direct = ((both >> 2) << self.postfix_bits) as usize;
                let symbols = 16 + self.direct + (48 << self.postfix_bits);
                self.far.clear();
                self.far
                    .extend((0..symbols).map(|s| far(s, self.direct, self.postfix_bits)));
                self.modes.clear();
                Part::Modes
            }
            Part::Modes => {
                // One at a time: what a step has read when the input runs
                // short is read again.
                if self.modes.len() < self.blocks[LITERALS].types {
                    let mode = reader.take(2)? as u8;
                    self.modes.push(mode);
                    return Ok(());
                }
                Part::Trees(LITERALS)
            }
            Part::Trees(kind) => {
                let count = Self::small_count(reader)?;
                if let Some(slot) = self.tree_counts.get_mut(kind) {
                    *slot = count;
                }
                if let Some(map) = self.maps.get_mut(kind) {
                    map.clear();
                }
                if count > 1 {
                    Part::MapRuns(kind)
                } else {
                    // One tree for every context: `finish_header` knows.
                    after_map(kind)
                }
            }
            Part::MapRuns(kind) => {
                self.runs = match reader.take(1)? {
                    0 => 0,
                    _ => reader.take(4)? as usize + 1,
                };
                self.map_cells.clear();
                Part::MapCode(kind)
            }
            Part::MapCode(kind) => {
                let trees = self.tree_counts.get(kind).copied().unwrap_or(1);
                let alphabet = trees + self.runs;
                if !self
                    .codes
                    .read(reader, alphabet, SMALL_ROOT, &mut self.map_cells)?
                {
                    return Ok(());
                }
                Part::Map(kind)
            }
            Part::Map(kind) => {
                if !self.map_entries(kind)? {
                    return Ok(());
                }
                Part::MapEnd(kind)
            }
            Part::MapEnd(kind) => {
                if reader.take(1)? == 1 {
                    if let Some(map) = self.maps.get_mut(kind) {
                        move_to_front(map);
                    }
                }
                after_map(kind)
            }
            Part::Codes(kind) => {
                let alphabet = match kind {
                    LITERALS => 256,
                    COMMANDS => COMMAND_TABLE.len(),
                    _ => self.far.len(),
                };
                let root = ROOTS.get(kind).copied().unwrap_or(8);
                let (Some(cells), Some(trees)) =
                    (self.cells.get_mut(kind), self.trees.get_mut(kind))
                else {
                    return Ok(());
                };
                let start = cells.len() as u32;
                if !self.codes.read(reader, alphabet, root, cells)? {
                    return Ok(());
                }
                trees.push(start);
                if trees.len() < self.tree_counts.get(kind).copied().unwrap_or(1) {
                    Part::Codes(kind)
                } else if kind < DISTANCES {
                    Part::Codes(kind + 1)
                } else {
                    self.finish_header();
                    self.state = State::Command;
                    return Ok(());
                }
            }
        };
        if let Part::Codes(LITERALS) = next {
            if !matches!(part, Part::Codes(_)) {
                self.tree_counts[COMMANDS] = self.blocks[COMMANDS].types;
                self.cells.iter_mut().for_each(Vec::clear);
                self.trees.iter_mut().for_each(Vec::clear);
            }
        }
        self.state = State::Header(next);
        Ok(())
    }

    /// Read entries of a context map (section 7.3) until it is complete,
    /// which it returns, or the input runs short.
    fn map_entries(&mut self, kind: usize) -> Step<bool> {
        let contexts = if kind == LITERALS { 64 } else { 4 };
        let size = contexts * self.blocks.get(kind).map_or(1, |b| b.types);
        let Some(map) = self.maps.get_mut(kind) else {
            return Ok(true);
        };
        let mut progressed = false;
        while map.len() < size {
            let at = self.reader.checkpoint();
            let entry = symbol(&mut self.reader, &self.map_cells, 0, SMALL_ROOT).and_then(|code| {
                Ok(if code == 0 || code > self.runs {
                    (code.saturating_sub(self.runs), 1)
                } else {
                    (0, (1 << code) + self.reader.take(code as u32)? as usize)
                })
            });
            let (tree, run) = match entry {
                Err(Halt::NeedInput) if progressed => {
                    self.reader.restore(at);
                    return Ok(false);
                }
                other => other?,
            };
            if run > size - map.len() {
                return Err(malformed("a context map has more entries than contexts").into());
            }
            map.resize(map.len() + run, tree as u8);
            progressed = true;
        }
        Ok(true)
    }

    /// With every part of the header read, work out where the table of each
    /// context is.
    fn finish_header(&mut self) {
        for (kind, contexts) in [(LITERALS, 64), (DISTANCES, 4)] {
            let (Some(map), Some(trees), Some(tables)) = (
                self.maps.get(kind),
                self.trees.get(kind),
                self.tables.get_mut(kind),
            ) else {
                continue;
            };
            tables.clear();
            if map.is_empty() {
                // The only tree, for the contexts of any one block type.
                tables.resize(contexts, 0);
            } else {
                tables.extend(
                    map.iter()
                        .map(|&tree| trees.get(usize::from(tree)).copied().unwrap_or(0)),
                );
            }
        }
        self.plain = self.is_plain();
        fuse(&self.cells[COMMANDS], &mut self.fused_commands, |symbol| {
            let Some(c) = COMMAND_TABLE.get(symbol) else {
                return (0, 0);
            };
            let context = if symbol < IMPLICIT {
                FUSED_IMPLICIT
            } else {
                usize::from(c.copy).min(5) - 2
            };
            let rest = u64::from(c.insert_bits) << 10
                | (context as u64) << 16
                | u64::from(c.insert) << 32
                | u64::from(c.copy) << 48;
            (u32::from(c.insert_bits + c.copy_bits), rest)
        });
        fuse(
            &self.cells[DISTANCES],
            &mut self.fused_distances,
            |symbol| {
                if symbol < RECENT.len() {
                    return (0, FUSED_RECENT | (symbol as u64) << 32);
                }
                let (base, extra) = self.far.get(symbol).copied().unwrap_or((0, 0));
                (extra.into(), u64::from(base) << 32)
            },
        );
    }

    /// Where the tables for the current block type's contexts are.
    fn tables<const N: usize>(&self, kind: usize) -> &[u32; N] {
        const NONE: &[u32] = &[0; 64];
        let (Some(tables), Some(blocks)) = (self.tables.get(kind), self.blocks.get(kind)) else {
            return NONE.first_chunk().unwrap_or(&[0; N]);
        };
        let start = if tables.len() == N {
            0
        } else {
            N * blocks.current
        };
        tables
            .get(start..)
            .and_then(|t| t.first_chunk())
            .unwrap_or(&[0; N])
    }

    /// Whether literals of the current block type all use one tree.
    fn is_plain(&self) -> bool {
        let tables = self.tables::<64>(LITERALS);
        tables.iter().all(|&t| t == tables[0])
    }

    /// Switch to the next block of a kind of symbol (section 6).
    fn switch(&mut self, kind: usize) -> Step<()> {
        let Some(blocks) = self.blocks.get_mut(kind) else {
            return Ok(());
        };
        if blocks.types == 1 {
            // Nothing to switch to, nor anything that says so.
            blocks.left = 1 << 24;
            return Ok(());
        }
        let code = symbol(&mut self.reader, &blocks.type_cells, 0, SMALL_ROOT)?;
        let count = Self::block_count(&mut self.reader, &blocks.count_cells)?;
        let next = match code {
            0 => blocks.previous,
            1 => blocks.current + 1,
            n => n - 2,
        };
        blocks.previous = blocks.current;
        blocks.current = if next >= blocks.types {
            next - blocks.types
        } else {
            next
        };
        blocks.left = count;
        if kind == LITERALS {
            self.plain = self.is_plain();
        }
        Ok(())
    }

    /// The byte `back` before the next one, or 0 before the start.
    fn byte_before(&self, back: usize) -> u8 {
        if back > self.produced {
            return 0;
        }
        self.ring.get(self.back(back)).copied().unwrap_or(0)
    }

    /// Where in the ring the byte `distance` before the next one is.
    fn back(&self, distance: usize) -> usize {
        match self.at.checked_sub(distance) {
            Some(from) => from,
            None => self.at + (self.ring_end - distance),
        }
    }

    fn step_command(&mut self) -> Step<()> {
        if self.blocks[COMMANDS].left == 0 {
            return self.switch(COMMANDS);
        }
        let table = self.command_table();
        let code = symbol(&mut self.reader, &self.cells[COMMANDS], table, COMMAND_ROOT)?;
        let Some(command) = COMMAND_TABLE.get(code) else {
            return Ok(());
        };
        let insert = self.reader.take(command.insert_bits.into())? as usize;
        let copy = self.reader.take(command.copy_bits.into())? as usize;
        self.insert = usize::from(command.insert) + insert;
        self.copy = usize::from(command.copy) + copy;
        self.implicit = code < IMPLICIT;
        if self.insert > self.remaining {
            return Err(too_long());
        }
        self.blocks[COMMANDS].left -= 1;
        self.after_literals();
        Ok(())
    }

    /// Where the table for the current block type's commands is.
    fn command_table(&self) -> usize {
        let start = self.trees[COMMANDS].get(self.blocks[COMMANDS].current);
        start.copied().unwrap_or(0) as usize
    }

    /// Go on to what follows the literals decoded so far.
    fn after_literals(&mut self) {
        self.state = if self.insert > 0 {
            State::Literals
        } else if self.remaining == 0 {
            // What was to be copied does not matter then.
            State::BlockEnd
        } else {
            State::Distance
        };
    }

    fn step_literal(&mut self) -> Step<()> {
        if self.blocks[LITERALS].left == 0 {
            return self.switch(LITERALS);
        }
        let by = contexts(self.modes.get(self.blocks[LITERALS].current));
        let context = literal_context(by, self.byte_before(1), self.byte_before(2));
        let table = self
            .tables::<64>(LITERALS)
            .get(context)
            .copied()
            .unwrap_or(0) as usize;
        let byte = symbol(&mut self.reader, &self.cells[LITERALS], table, LITERAL_ROOT)? as u8;
        self.grow(self.at + 1);
        if let Some(slot) = self.ring.get_mut(self.at) {
            *slot = byte;
        }
        self.wrote(1);
        self.insert -= 1;
        self.blocks[LITERALS].left -= 1;
        self.after_literals();
        Ok(())
    }

    fn step_distance(&mut self) -> Step<()> {
        let mut distance = self.distances[0];
        let mut repeat = true;
        if !self.implicit {
            if self.blocks[DISTANCES].left == 0 {
                return self.switch(DISTANCES);
            }
            let context = self.copy.min(5) - 2;
            let table = self
                .tables::<4>(DISTANCES)
                .get(context)
                .copied()
                .unwrap_or(0) as usize;
            let code = symbol(
                &mut self.reader,
                &self.cells[DISTANCES],
                table,
                DISTANCE_ROOT,
            )?;
            distance = if let Some(&(which, add)) = RECENT.get(code) {
                recent(&self.distances, which, add)?
            } else {
                let (base, bits) = self.far.get(code).copied().unwrap_or((0, 0));
                base + (self.reader.take(bits.into())? << self.postfix_bits)
            };
            repeat = code == 0;
            self.blocks[DISTANCES].left -= 1;
        }
        let most = self.window.min(self.produced);
        if distance as usize > most {
            let (bytes, count) =
                word(self.copy, distance as usize - most - 1).ok_or_else(no_word)?;
            if count > self.remaining {
                return Err(too_long());
            }
            for &byte in bytes.iter().take(count) {
                self.grow(self.at + 1);
                if let Some(slot) = self.ring.get_mut(self.at) {
                    *slot = byte;
                }
                self.wrote(1);
            }
            self.after_copy();
            return Ok(());
        }
        if self.copy > self.remaining {
            return Err(too_long());
        }
        if !repeat {
            let [a, b, c, _] = self.distances;
            self.distances = [distance, a, b, c];
        }
        self.state = State::Copy(distance as usize);
        Ok(())
    }

    fn after_copy(&mut self) {
        self.state = if self.remaining == 0 {
            State::BlockEnd
        } else {
            State::Command
        };
    }

    /// Copy as much of a match as there is room for.
    fn step_copy(&mut self, distance: usize) {
        let mut count = self.room().min(self.copy);
        let from = self.back(distance);
        if from > self.at {
            // From before the ring closed: far enough ahead not to be
            // overtaken, as `room` is no more than `SPARE`.
            count = count.min(self.ring_end - from);
        }
        self.grow(self.at + count);
        let mut done = 0;
        while done < count {
            // Every byte from `from` on repeats with the distance, so each
            // piece can be as long as all there is already.
            let piece = if from > self.at {
                count
            } else {
                (count - done).min(self.at + done - from)
            };
            self.ring.copy_within(from..from + piece, self.at + done);
            done += piece;
        }
        self.wrote(count);
        self.copy -= count;
        if self.copy == 0 {
            self.after_copy();
        }
    }

    /// Decode commands, from wherever in one `state` says, until the input
    /// or the room gets short or something comes up that the careful steps
    /// are for. Returns whether it did anything.
    fn fast(&mut self) -> Result<bool> {
        match (self.plain, self.ring_end < usize::MAX) {
            (true, true) => self.fast_in::<true, true>(),
            (true, false) => self.fast_in::<true, false>(),
            (false, true) => self.fast_in::<false, true>(),
            (false, false) => self.fast_in::<false, false>(),
        }
    }

    /// [`Core::fast`], compiled apart for one literal tree or several, and
    /// for a ring or output that never closes: what the loop does not need
    /// then takes up no registers.
    #[inline(never)]
    fn fast_in<const PLAIN: bool, const RING: bool>(&mut self) -> Result<bool> {
        let Some(last_input) = self.reader.data.len().checked_sub(FAST_INPUT) else {
            return Ok(false);
        };
        let span = (self.yield_at - self.waiting)
            .min(self.remaining)
            .min(CHUNK)
            + ROOM;
        let end = self.at.saturating_add(span).min(self.ring_end);
        if self.at < 2 || end - self.at < FAST_ROOM || self.reader.position > last_input {
            return Ok(false);
        }
        self.grow(end);

        // Everything the loop needs, in locals.
        let by = contexts(self.modes.get(self.blocks[LITERALS].current));
        let literal_tables = *self.tables::<64>(LITERALS);
        // Eight, so that no context can be out of range.
        let mut distance_tables = [0; 8];
        for (slot, &table) in distance_tables.iter_mut().zip(self.tables::<4>(DISTANCES)) {
            *slot = table;
        }
        let command_table = self.command_table();
        let literal_cells = self.cells[LITERALS].as_slice();
        let command_cells = self.fused_commands.as_slice();
        let distance_cells = self.fused_distances.as_slice();
        let [mut literals_left, mut commands_left, mut distances_left] =
            [0, 1, 2].map(|kind: usize| self.blocks.get(kind).map_or(0, |b| b.left));
        let postfix_bits = self.postfix_bits;
        let (window, ring_end) = (self.window, self.ring_end);
        let input = self.reader.data.as_slice();
        let (mut next, mut bits, mut count) =
            (self.reader.position, self.reader.bits, self.reader.count);
        let out = self.ring.get_mut(..end).unwrap_or(&mut []);
        let last_out = end - FAST_ROOM;
        let start = self.at;
        let mut at = start;
        let mut distances = self.distances;
        let (mut insert, mut copy) = (self.insert, self.copy);
        let mut context = if self.implicit {
            FUSED_IMPLICIT
        } else {
            copy.clamp(2, 5) - 2
        };
        // What is left of the meta-block once the literals to go are done.
        let mut remaining = self.remaining
            - if let State::Literals = self.state {
                insert
            } else {
                0
            };
        let before = self.produced;
        let mut resumed = matches!(self.state, State::Literals);

        // As in `deflate::inflate::decode_fast`: bits above `count` are
        // always the stream's own, so or-ing the same bytes over them again
        // changes nothing. After it there are at least 56.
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
            ($n:expr) => {
                let n = u32::from($n);
                bits = bits.wrapping_shr(n);
                count = count.wrapping_sub(n);
            };
        }
        macro_rules! symbol {
            ($cells:expr, $table:expr, $root:expr) => {{
                let index = $table as usize + (bits as usize & ((1 << $root) - 1));
                let mut cell = $cells.get(index).copied().unwrap_or(0);
                if cell & LINK != 0 {
                    consume!($root);
                    let index = bits as usize & ((1 << (cell & 15)) - 1);
                    let index = $table as usize + usize::from(cell >> 4 & 0x7FF) + index;
                    cell = $cells.get(index).copied().unwrap_or(0);
                }
                consume!(cell & 15);
                usize::from(cell >> 4)
            }};
        }

        // Look up a code of which all the bits are there. What `$then` does
        // must leave them as they are.
        macro_rules! fused {
            ($cells:expr, $table:expr, $root:expr, $then:block) => {{
                let index = $table as usize + (bits as usize & ((1 << $root) - 1));
                $then;
                let mut cell = $cells.get(index).copied().unwrap_or(0);
                if cell & FUSED_LINK != 0 {
                    consume!($root);
                    let index = bits as usize & ((1 << (cell >> 6 & 15)) - 1);
                    let index = $table as usize + (cell >> 32) as usize + index;
                    cell = $cells.get(index).copied().unwrap_or(0);
                }
                cell
            }};
        }

        let (state, failure) = 'run: loop {
            if !resumed {
                if next > last_input || at > last_out || commands_left == 0 {
                    break (State::Command, None);
                }
                commands_left -= 1;
                // The code is nearly always there before a refill, and looking
                // it up at once saves waiting for that.
                if count < MAX_BITS {
                    refill!();
                }
                let cell = fused!(command_cells, command_table, COMMAND_ROOT, { refill!() });
                let (code_bits, insert_bits) = (cell as u32 >> 6 & 15, cell as u32 >> 10 & 31);
                let all = cell as u32 & 63;
                let copy_bits = all - code_bits - insert_bits;
                consume!(code_bits);
                if all > 56 - COMMAND_ROOT {
                    refill!();
                }
                insert =
                    (cell >> 32 & 0xFFFF) as usize + (bits & ((1 << insert_bits) - 1)) as usize;
                consume!(insert_bits);
                copy = (cell >> 48) as usize + (bits & ((1 << copy_bits) - 1)) as usize;
                consume!(copy_bits);
                context = (cell >> 16 & 7) as usize;
                if insert > remaining {
                    insert = 0;
                    break (State::Command, Some(too_long_error()));
                }
                remaining -= insert;
            }
            resumed = false;

            while insert > 0 {
                // As many as there is certain to be input and room for.
                let run = insert.min(literals_left).min(FAST_RUN);
                if next > last_input || at > last_out || run == 0 {
                    break 'run (State::Literals, None);
                }
                insert -= run;
                literals_left -= run;
                let stop = at + run;
                if PLAIN {
                    while at < stop {
                        if count < MAX_BITS {
                            refill!();
                        }
                        let byte = symbol!(literal_cells, literal_tables[0], LITERAL_ROOT) as u8;
                        if let Some(slot) = out.get_mut(at) {
                            *slot = byte;
                        }
                        at += 1;
                    }
                } else {
                    let [mut before, mut last] = out
                        .get(at - 2..)
                        .and_then(|o| o.first_chunk::<2>())
                        .copied()
                        .unwrap_or([0; 2]);
                    while at < stop {
                        if count < MAX_BITS {
                            refill!();
                        }
                        let table = literal_tables
                            .get(literal_context(by, last, before))
                            .copied()
                            .unwrap_or(0);
                        before = last;
                        last = symbol!(literal_cells, table, LITERAL_ROOT) as u8;
                        if let Some(slot) = out.get_mut(at) {
                            *slot = last;
                        }
                        at += 1;
                    }
                }
            }

            if remaining == 0 {
                break (State::BlockEnd, None);
            }
            let mut distance = distances[0];
            let mut repeat = true;
            if context != FUSED_IMPLICIT {
                if distances_left == 0 {
                    break (State::Distance, None);
                }
                distances_left -= 1;
                // A code and at most 24 extra bits. After a command with few
                // literals they are usually there, and not to refill saves
                // waiting for it.
                if count < MAX_BITS + 24 {
                    refill!();
                }
                let table = distance_tables.get(context & 7).copied().unwrap_or(0);
                let cell = fused!(distance_cells, table, DISTANCE_ROOT, {});
                let value = (cell >> 32) as u32;
                if cell & FUSED_RECENT == 0 {
                    let (all, code_bits) = (cell & 63, cell >> 6 & 15);
                    consume!(code_bits as u32);
                    let extra = (all - code_bits) as u32;
                    let more = bits & ((1 << extra) - 1);
                    consume!(extra);
                    distance = value + ((more as u32) << postfix_bits);
                    repeat = false;
                } else {
                    consume!(cell as u32 & 63);
                    let &(which, add) = RECENT.get(value as usize).unwrap_or(&(0, 0));
                    match recent(&distances, which, add) {
                        Ok(d) => distance = d,
                        Err(error) => break (State::Distance, Some(error)),
                    }
                    repeat = value == 0;
                }
            }
            let back = distance as usize;
            let most = window.min(before + (at - start));
            if back > most {
                let Some((bytes, length)) = word(copy, back - most - 1) else {
                    break (State::Distance, Some(no_word_error()));
                };
                if length > remaining {
                    break (State::Distance, Some(too_long_error()));
                }
                // `last_out` leaves room for the literals before it and this.
                if let Some(room) = out.get_mut(at..).and_then(|o| o.first_chunk_mut()) {
                    *room = bytes;
                } else if let Some(room) = out.get_mut(at..at + length) {
                    room.copy_from_slice(bytes.get(..length).unwrap_or(&[]));
                }
                at += length;
                remaining -= length;
            } else {
                if copy > remaining {
                    break (State::Distance, Some(too_long_error()));
                }
                if !repeat {
                    let [a, b, c, _] = distances;
                    distances = [distance, a, b, c];
                }
                if copy + SLACK > end - at {
                    break (State::Copy(back), None);
                }
                if !RING || back <= at {
                    copy_wide(out, at - back, at, copy);
                } else {
                    let from = at + (ring_end - back);
                    if from + copy + SLACK > out.len() {
                        break (State::Copy(back), None);
                    }
                    copy_apart(out, from, at, copy);
                }
                at += copy;
                remaining -= copy;
            }
            if remaining == 0 {
                break (State::BlockEnd, None);
            }
        };

        let progressed = at > start || next > self.reader.position || count != self.reader.count;
        self.reader.position = next;
        self.reader.count = count;
        // Past `count` there must be zeros again, for the careful path.
        self.reader.bits = bits & ((1 << count) - 1);
        self.at = at;
        if at == ring_end {
            self.at = 0;
        }
        self.waiting += at - start;
        self.produced += at - start;
        self.remaining = remaining
            + if let State::Literals = state {
                insert
            } else {
                0
            };
        (self.insert, self.copy) = (insert, copy);
        self.implicit = context == FUSED_IMPLICIT;
        self.distances = distances;
        self.blocks[LITERALS].left = literals_left;
        self.blocks[COMMANDS].left = commands_left;
        self.blocks[DISTANCES].left = distances_left;
        self.state = state;
        match failure {
            Some(error) => Err(error),
            None => Ok(progressed || !matches!(state, State::Command | State::Literals)),
        }
    }
}

/// What comes after a kind's context map.
const fn after_map(kind: usize) -> Part {
    if kind == LITERALS {
        Part::Trees(DISTANCES)
    } else {
        Part::Codes(LITERALS)
    }
}

/// A past distance and what to add to it, which must leave something.
#[inline(always)]
fn recent(distances: &[u32; 4], which: u8, add: i8) -> Result<u32> {
    let distance = distances.get(usize::from(which)).copied().unwrap_or(0);
    let distance = distance.wrapping_add_signed(add.into());
    // Down to -3 comes out as the largest numbers there are.
    if distance.wrapping_sub(1) >= u32::MAX - 4 {
        return Err(malformed("a distance is zero or less"));
    }
    Ok(distance)
}

/// The least distance a symbol past the recent ones stands for, and how many
/// extra bits it has, which count from bit `postfix_bits` up.
fn far(symbol: usize, direct: usize, postfix_bits: u32) -> (u32, u8) {
    let Some(code) = symbol.checked_sub(16 + direct) else {
        return ((symbol as u32).saturating_sub(15), 0);
    };
    let high = code as u32 >> postfix_bits;
    let low = code as u32 & ((1 << postfix_bits) - 1);
    let bits = 1 + (high >> 1);
    let offset = ((2 + (high & 1)) << bits) - 4;
    let base = (offset << postfix_bits) + low + direct as u32 + 1;
    (base, bits as u8)
}

/// Undo a move-to-front transform (section 7.3).
fn move_to_front(map: &mut [u8]) {
    let mut recent = [0_u8; 256];
    for (i, slot) in recent.iter_mut().enumerate() {
        *slot = i as u8;
    }
    for entry in map {
        let index = usize::from(*entry);
        *entry = recent.get(index).copied().unwrap_or(0);
        recent.copy_within(..index, 1);
        recent[0] = *entry;
    }
}

#[cold]
fn trailing() -> Error {
    malformed("bytes follow the end of the stream")
}

#[cold]
fn padding() -> Halt {
    malformed("the bits that fill up a byte are not zero").into()
}

#[cold]
fn too_long_error() -> Error {
    malformed("a command goes past the end of its meta-block")
}

#[cold]
fn too_long() -> Halt {
    too_long_error().into()
}

#[cold]
fn no_word_error() -> Error {
    malformed("a distance goes past the window and names no dictionary word")
}

#[cold]
fn no_word() -> Halt {
    no_word_error().into()
}
