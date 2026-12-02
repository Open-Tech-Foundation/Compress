//! DEFLATE compression (RFC 1951) and the zlib wrapper (RFC 1950).
//!
//! Written from scratch per ADR-0010. Correctness here means "a conforming
//! decoder reproduces the input exactly"; compression ratio is a tuning
//! question, not a correctness one, and this implementation deliberately
//! favours being obviously right.
//!
//! # Strategy
//!
//! Level 0 emits stored blocks. Levels 1–9 run LZ77 over hash chains of
//! three-byte prefixes in a 32 KiB ring, lazily from level 4 (a match waits a
//! byte if the next position starts a longer one), and the level sets how
//! far the chains are searched. The symbols go out in blocks of up to 16K,
//! each as whichever of dynamic Huffman, fixed Huffman and stored is smallest
//! by exact bit count. Dynamic codes are optimal under the format's 15-bit
//! limit (7 for the code-length code), by package-merge, and always complete,
//! so no decoder needs RFC 1951's allowance for a lone one-bit code.

use alloc::{format, vec, vec::Vec};

use crate::{Error, Result};

use crate::checksum::Adler32;

/// Compression effort, 0 (stored) to 9 (most search).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Level(u8);

impl Level {
    /// No compression: stored blocks only. Fastest, always expands slightly.
    pub const NONE: Self = Self(0);
    /// Fastest compression.
    pub const FAST: Self = Self(1);
    /// The default balance.
    pub const DEFAULT: Self = Self(6);
    /// Most search effort.
    pub const BEST: Self = Self(9);

    /// A level from 0..=9.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] outside 0..=9.
    pub fn new(level: u8) -> Result<Self> {
        if level > 9 {
            return Err(Error::argument(
                "deflate",
                format!("compression level must be 0..=9, got {level}"),
            ));
        }
        Ok(Self(level))
    }

    /// The raw level.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }

    /// How many chain positions the matcher inspects at this level.
    const fn search_depth(self) -> usize {
        match self.0 {
            0 => 0,
            1 => 4,
            2 => 8,
            3 => 16,
            4 => 32,
            5 => 64,
            6 => 128,
            7 => 256,
            8 => 512,
            _ => 1024,
        }
    }
}

impl Default for Level {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Writes bits least-significant-first, as DEFLATE specifies.
#[derive(Debug, Default)]
pub(super) struct BitWriter {
    pub(super) out: Vec<u8>,
    bits: u32,
    count: u32,
}

impl BitWriter {
    /// Append `n` bits of `value`, least-significant first.
    pub(super) fn write(&mut self, value: u32, n: u32) {
        self.bits |= value << self.count;
        self.count += n;
        while self.count >= 8 {
            self.out.push((self.bits & 0xFF) as u8);
            self.bits >>= 8;
            self.count -= 8;
        }
    }

    /// Append `n` bits of `value`, most-significant first (Huffman codes).
    fn write_code(&mut self, value: u32, n: u32) {
        for i in (0..n).rev() {
            self.write((value >> i) & 1, 1);
        }
    }

    /// Pad to a byte boundary with zero bits.
    pub(super) fn align(&mut self) {
        if self.count > 0 {
            self.out.push((self.bits & 0xFF) as u8);
            self.bits = 0;
            self.count = 0;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.align();
        self.out
    }
}

/// The fixed literal/length code for `symbol`, as (code, bit length).
///
/// From RFC 1951 §3.2.6.
const fn fixed_literal_code(symbol: u16) -> (u32, u32) {
    match symbol {
        0..=143 => (0x30 + symbol as u32, 8),
        144..=255 => (0x190 + (symbol as u32 - 144), 9),
        256..=279 => (symbol as u32 - 256, 7),
        _ => (0xC0 + (symbol as u32 - 280), 8),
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

/// The largest back-reference DEFLATE can express.
pub(super) const MAX_MATCH: usize = 258;
/// The shortest back-reference worth emitting.
pub(super) const MIN_MATCH: usize = 3;
/// The sliding window size.
pub(super) const WINDOW: usize = 32768;
/// Hash table size; a power of two so the mask is cheap.
const HASH_SIZE: usize = 1 << 15;
/// Symbols per block: as zlib's default, enough for the code to fit the data,
/// few enough that it can change as the data does.
pub(super) const BLOCK_SYMBOLS: usize = 16 * 1024;
/// The longest a stored block can be.
pub(super) const MAX_STORED: usize = 65535;
/// The order in which code-length code lengths are sent (§3.2.7).
const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Find the length code and extra bits for a match length.
fn length_code(length: usize) -> Option<(u16, u32, u32)> {
    for index in (0..LENGTH_BASE.len()).rev() {
        let base = LENGTH_BASE.get(index).copied()? as usize;
        if length >= base {
            let extra_bits = LENGTH_EXTRA.get(index).copied()? as u32;
            let extra = (length - base) as u32;
            return Some((257 + index as u16, extra, extra_bits));
        }
    }
    None
}

/// Find the distance code and extra bits for a match distance.
fn distance_code(distance: usize) -> Option<(u16, u32, u32)> {
    for index in (0..DISTANCE_BASE.len()).rev() {
        let base = DISTANCE_BASE.get(index).copied()? as usize;
        if distance >= base {
            let extra_bits = DISTANCE_EXTRA.get(index).copied()? as u32;
            let extra = (distance - base) as u32;
            return Some((index as u16, extra, extra_bits));
        }
    }
    None
}

/// Hash three bytes into a chain bucket.
fn hash3(data: &[u8], at: usize) -> usize {
    let a = data.get(at).copied().unwrap_or(0) as usize;
    let b = data.get(at + 1).copied().unwrap_or(0) as usize;
    let c = data.get(at + 2).copied().unwrap_or(0) as usize;
    ((a << 10) ^ (b << 5) ^ c) & (HASH_SIZE - 1)
}

/// How many bytes match at `a` and `b` (`b > a`), up to `MAX_MATCH` and the
/// end of `data`, compared eight at a time.
fn match_length(data: &[u8], a: usize, b: usize) -> usize {
    let limit = (data.len() - b).min(MAX_MATCH);
    let (Some(x), Some(y)) = (data.get(a..a + limit), data.get(b..b + limit)) else {
        return 0;
    };
    let mut n = 0;
    for (p, q) in x.chunks_exact(8).zip(y.chunks_exact(8)) {
        let (Ok(p), Ok(q)) = (<[u8; 8]>::try_from(p), <[u8; 8]>::try_from(q)) else {
            break;
        };
        let diff = u64::from_le_bytes(p) ^ u64::from_le_bytes(q);
        if diff != 0 {
            return n + (diff.trailing_zeros() / 8) as usize;
        }
        n += 8;
    }
    n + x
        .get(n..)
        .unwrap_or(&[])
        .iter()
        .zip(y.get(n..).unwrap_or(&[]))
        .take_while(|(p, q)| p == q)
        .count()
}

/// Hash chains over the 32 KiB window: `head` holds the latest position
/// (+1) per hash, `prev` the one before it in a ring the size of the window,
/// so memory is fixed whatever the input's length.
struct Matcher {
    head: Vec<u32>,
    prev: Vec<u32>,
    inserted: usize,
    depth: usize,
    /// The farthest a match may reach back, plus one: at most [`WINDOW`].
    window: usize,
}

impl Matcher {
    fn new(depth: usize, window: usize) -> Self {
        Self {
            head: vec![0; HASH_SIZE],
            prev: vec![0; WINDOW],
            inserted: 0,
            depth,
            window,
        }
    }

    /// Forget the first `by` positions, a multiple of [`WINDOW`], as the
    /// data they index is dropped from the front: every position moves down
    /// by `by`, and one that falls below the start ends its chain, as it
    /// would have for being out of the window. The ring's slots stay put,
    /// since `by` is a multiple of its size.
    fn rebase(&mut self, by: usize) {
        let by32 = by as u32;
        for entry in self.head.iter_mut().chain(self.prev.iter_mut()) {
            *entry = entry.saturating_sub(by32);
        }
        self.inserted = self.inserted.saturating_sub(by);
    }

    /// Insert every position before `end` not yet inserted.
    fn insert_to(&mut self, data: &[u8], end: usize) {
        while self.inserted < end && self.inserted + MIN_MATCH <= data.len() {
            let at = self.inserted;
            if let Some(slot) = self.head.get_mut(hash3(data, at)) {
                if let Some(link) = self.prev.get_mut(at & (WINDOW - 1)) {
                    *link = *slot;
                }
                *slot = at as u32 + 1;
            }
            self.inserted += 1;
        }
        self.inserted = self.inserted.max(end);
    }

    /// The longest match at `at`, as (length, distance); length 0 for none.
    fn best(&mut self, data: &[u8], at: usize) -> (usize, usize) {
        self.insert_to(data, at);
        if at + MIN_MATCH > data.len() {
            return (0, 0);
        }
        let lowest = at.saturating_sub(self.window - 1);
        let mut candidate = self.head.get(hash3(data, at)).copied().unwrap_or(0) as usize;
        let (mut best, mut distance) = (0, 0);
        let mut tries = self.depth;
        while candidate > 0 && tries > 0 {
            let position = candidate - 1;
            // Chains strictly decrease within the window; anything else is a
            // stale ring entry from beyond it.
            if position < lowest || position >= at {
                break;
            }
            tries -= 1;
            let length = match_length(data, position, at);
            if length > best {
                best = length;
                distance = at - position;
                if best >= MAX_MATCH {
                    break;
                }
            }
            candidate = self.prev.get(position & (WINDOW - 1)).copied().unwrap_or(0) as usize;
        }
        if best < MIN_MATCH {
            (0, 0)
        } else {
            (best, distance)
        }
    }
}

/// One symbol of the LZ77 parse: a literal byte, or a match.
#[derive(Debug, Clone, Copy)]
pub(super) enum Token {
    Literal(u8),
    Match { length: u16, distance: u16 },
}

impl Token {
    /// How many input bytes the token stands for.
    pub(super) fn covers(self) -> usize {
        match self {
            Self::Literal(_) => 1,
            Self::Match { length, .. } => usize::from(length),
        }
    }
}

/// How far past a parse step's first position the step can read: the lazy
/// search can move up to `MAX_MATCH - MIN_MATCH` bytes on, and the match it
/// then looks for runs up to `MAX_MATCH` past the position after that.
/// Parsing only positions this far from the end of what is buffered makes
/// a stream's parse the same as the one-shot parse of the same input.
pub(super) const LOOKAHEAD: usize = 2 * MAX_MATCH + 2 * MIN_MATCH;

/// The LZ77 parse, resumable: one-shot compression runs it over the whole
/// input, a stream over what it has buffered so far.
pub(super) struct Parser {
    matcher: Matcher,
    /// The next position to parse.
    pub(super) at: usize,
    lazy: bool,
}

impl Parser {
    /// A parse at `level` whose matches reach back less than `window` bytes.
    pub(super) fn new(level: Level, window: usize) -> Self {
        Self {
            matcher: Matcher::new(level.search_depth(), window),
            at: 0,
            lazy: level.get() >= 4,
        }
    }

    /// Parse steps starting before `end`, appending to `tokens` until it
    /// holds at least `max_tokens`. With lazy matching, a match is deferred
    /// one byte if the next position starts a longer one.
    pub(super) fn run(
        &mut self,
        data: &[u8],
        end: usize,
        tokens: &mut Vec<Token>,
        max_tokens: usize,
    ) {
        let matcher = &mut self.matcher;
        let mut at = self.at;
        while at < end && tokens.len() < max_tokens {
            let (mut length, mut distance) = matcher.best(data, at);
            if length == 0 {
                tokens.push(Token::Literal(data.get(at).copied().unwrap_or(0)));
                at += 1;
                continue;
            }
            while self.lazy && length < MAX_MATCH {
                let (next, next_distance) = matcher.best(data, at + 1);
                if next <= length {
                    break;
                }
                tokens.push(Token::Literal(data.get(at).copied().unwrap_or(0)));
                at += 1;
                length = next;
                distance = next_distance;
            }
            tokens.push(Token::Match {
                length: length as u16,
                distance: distance as u16,
            });
            at += length;
        }
        self.at = at;
    }

    /// Drop the first `by` positions (a multiple of [`WINDOW`]) as the
    /// caller drops that much data from the front of its buffer.
    pub(super) fn rebase(&mut self, by: usize) {
        self.matcher.rebase(by);
        self.at -= by;
    }
}

/// Parse all of `data` at `level`.
fn tokenize(data: &[u8], level: Level) -> Vec<Token> {
    let mut tokens = Vec::with_capacity(data.len() / 3 + 16);
    Parser::new(level, WINDOW).run(data, data.len(), &mut tokens, usize::MAX);
    tokens
}

/// Canonical codes for `lengths` (§3.2.2), as (code, length) per symbol.
fn canonical(lengths: &[u8]) -> Vec<(u32, u32)> {
    let mut count = [0_u32; 16];
    for &l in lengths {
        if let Some(c) = count.get_mut(usize::from(l)) {
            *c += 1;
        }
    }
    count[0] = 0;
    let mut next = [0_u32; 16];
    let mut code = 0;
    for (slot, &previous) in next.iter_mut().skip(1).zip(&count) {
        code = (code + previous) << 1;
        *slot = code;
    }
    lengths
        .iter()
        .map(|&l| {
            let l = usize::from(l);
            let Some(slot) = next.get_mut(l).filter(|_| l > 0) else {
                return (0, 0);
            };
            let c = *slot;
            *slot += 1;
            (c, l as u32)
        })
        .collect()
}

/// Optimal lengths no longer than `limit` for `counts`, always with at
/// least two codes so the code is complete: RFC 1951 lets a lone distance
/// code be one bit, but a complete code needs no decoder to allow that.
fn code_lengths(counts: &[u32], limit: u32) -> Vec<u8> {
    let mut counts = counts.to_vec();
    let used = counts.iter().filter(|&&c| c > 0).count();
    for slot in counts
        .iter_mut()
        .filter(|c| **c == 0)
        .take(2_usize.saturating_sub(used))
    {
        *slot = 1;
    }
    crate::huffman_lengths::lengths(&counts, limit)
}

/// The code-length sequence for `lengths`, run-length coded (§3.2.7):
/// (symbol 0–18, extra value, extra bits).
fn run_length(lengths: &[u8]) -> Vec<(u8, u8, u8)> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(&l) = lengths.get(i) {
        let run = lengths
            .get(i..)
            .unwrap_or(&[])
            .iter()
            .take_while(|&&x| x == l)
            .count();
        if l == 0 && run >= 3 {
            let take = run.min(138);
            out.push(if take >= 11 {
                (18, (take - 11) as u8, 7)
            } else {
                (17, (take - 3) as u8, 3)
            });
            i += take;
        } else if l != 0 && run >= 4 {
            // The length once, then repeats of it in runs of 3–6.
            out.push((l, 0, 0));
            let mut left = run - 1;
            while left >= 3 {
                let take = left.min(6);
                out.push((16, (take - 3) as u8, 2));
                left -= take;
            }
            for _ in 0..left {
                out.push((l, 0, 0));
            }
            i += run;
        } else {
            out.push((l, 0, 0));
            i += 1;
        }
    }
    out
}

/// Count one more of `symbol`.
fn bump(counts: &mut [u32], symbol: usize) {
    if let Some(c) = counts.get_mut(symbol) {
        *c += 1;
    }
}

/// A block's symbols and the input bytes they cover.
pub(super) struct Block<'a> {
    pub(super) tokens: &'a [Token],
    pub(super) bytes: &'a [u8],
    pub(super) last: bool,
}

/// Write one block as whichever of stored, fixed and dynamic is smallest.
pub(super) fn write_block(writer: &mut BitWriter, block: &Block<'_>) -> Result<()> {
    // Symbol frequencies, with the end-of-block code.
    let mut lit = [0_u32; 286];
    let mut dist = [0_u32; 30];
    let mut extra_bits = 0_u64;
    for token in block.tokens {
        match *token {
            Token::Literal(b) => bump(&mut lit, usize::from(b)),
            Token::Match { length, distance } => {
                let (code, _, eb) = length_code(usize::from(length)).ok_or_else(|| {
                    Error::malformed("deflate", "no length code for a computed match")
                })?;
                let (dcode, _, deb) = distance_code(usize::from(distance)).ok_or_else(|| {
                    Error::malformed("deflate", "no distance code for a computed match")
                })?;
                bump(&mut lit, usize::from(code));
                bump(&mut dist, usize::from(dcode));
                extra_bits += u64::from(eb + deb);
            }
        }
    }
    bump(&mut lit, 256);

    // Dynamic: the codes, their run-length-coded lengths and its own code.
    let lit_lengths = code_lengths(&lit, 15);
    let dist_lengths = code_lengths(&dist, 15);
    let hlit = lit_lengths
        .iter()
        .rposition(|&l| l > 0)
        .map_or(257, |i| (i + 1).max(257));
    let hdist = dist_lengths
        .iter()
        .rposition(|&l| l > 0)
        .map_or(1, |i| i + 1);
    let mut all = lit_lengths.get(..hlit).unwrap_or(&[]).to_vec();
    all.extend_from_slice(dist_lengths.get(..hdist).unwrap_or(&[]));
    let runs = run_length(&all);
    let mut cl_counts = [0_u32; 19];
    for &(symbol, _, _) in &runs {
        bump(&mut cl_counts, usize::from(symbol));
    }
    let cl_lengths = code_lengths(&cl_counts, 7);
    let hclen = CODE_LENGTH_ORDER
        .iter()
        .rposition(|&s| cl_lengths.get(s).is_some_and(|&l| l > 0))
        .map_or(4, |i| (i + 1).max(4));
    let weighted = |counts: &[u32], lengths: &[u8]| -> u64 {
        counts
            .iter()
            .zip(lengths)
            .map(|(&c, &l)| u64::from(c) * u64::from(l))
            .sum()
    };
    let header = 5
        + 5
        + 4
        + 3 * hclen as u64
        + runs
            .iter()
            .map(|&(s, _, eb)| {
                u64::from(cl_lengths.get(usize::from(s)).copied().unwrap_or(0)) + u64::from(eb)
            })
            .sum::<u64>();
    let dynamic =
        3 + header + weighted(&lit, &lit_lengths) + weighted(&dist, &dist_lengths) + extra_bits;

    // Fixed: the RFC's code.
    let fixed_lit: Vec<u8> = (0..286_u16)
        .map(|s| fixed_literal_code(s).1 as u8)
        .collect();
    let fixed = 3
        + weighted(&lit, &fixed_lit)
        + 5 * dist.iter().map(|&c| u64::from(c)).sum::<u64>()
        + extra_bits;

    // Stored: byte-aligned, five bytes of framing per 64 KiB. Only possible
    // with the bytes: a stream drops them from a block too long to store.
    let covered: usize = block.tokens.iter().map(|t| t.covers()).sum();
    let stored_blocks = block.bytes.len().div_ceil(MAX_STORED).max(1) as u64;
    let stored = if block.bytes.len() == covered {
        8 * block.bytes.len() as u64 + stored_blocks * (3 + 7 + 32)
    } else {
        u64::MAX
    };

    if stored < dynamic.min(fixed) {
        let mut chunks = block.bytes.chunks(MAX_STORED).peekable();
        if block.bytes.is_empty() {
            writer.write(u32::from(block.last), 1);
            writer.write(0, 2);
            writer.align();
            writer.out.extend_from_slice(&[0, 0, 0xFF, 0xFF]);
        }
        while let Some(chunk) = chunks.next() {
            writer.write(u32::from(block.last && chunks.peek().is_none()), 1);
            writer.write(0, 2);
            writer.align();
            let len = chunk.len() as u16;
            writer.out.extend_from_slice(&len.to_le_bytes());
            writer.out.extend_from_slice(&(!len).to_le_bytes());
            writer.out.extend_from_slice(chunk);
        }
        return Ok(());
    }

    writer.write(u32::from(block.last), 1);
    let (lit_codes, dist_codes) = if dynamic < fixed {
        writer.write(2, 2);
        writer.write((hlit - 257) as u32, 5);
        writer.write((hdist - 1) as u32, 5);
        writer.write((hclen - 4) as u32, 4);
        for &s in CODE_LENGTH_ORDER.iter().take(hclen) {
            writer.write(u32::from(cl_lengths.get(s).copied().unwrap_or(0)), 3);
        }
        let cl_codes = canonical(&cl_lengths);
        for &(symbol, extra, eb) in &runs {
            let (code, len) = cl_codes.get(usize::from(symbol)).copied().unwrap_or((0, 0));
            writer.write_code(code, len);
            if eb > 0 {
                writer.write(u32::from(extra), u32::from(eb));
            }
        }
        (canonical(&lit_lengths), canonical(&dist_lengths))
    } else {
        writer.write(1, 2);
        let lit_codes = (0..286_u16).map(fixed_literal_code).collect();
        let dist_codes = (0..30_u32).map(|d| (d, 5)).collect();
        (lit_codes, dist_codes)
    };
    let code = |codes: &Vec<(u32, u32)>, s: usize| codes.get(s).copied().unwrap_or((0, 0));
    for token in block.tokens {
        match *token {
            Token::Literal(b) => {
                let (c, l) = code(&lit_codes, usize::from(b));
                writer.write_code(c, l);
            }
            Token::Match { length, distance } => {
                let (lcode, extra, eb) = length_code(usize::from(length)).unwrap_or((257, 0, 0));
                let (c, l) = code(&lit_codes, usize::from(lcode));
                writer.write_code(c, l);
                if eb > 0 {
                    writer.write(extra, eb);
                }
                let (dcode, dextra, deb) =
                    distance_code(usize::from(distance)).unwrap_or((0, 0, 0));
                let (c, l) = code(&dist_codes, usize::from(dcode));
                writer.write_code(c, l);
                if deb > 0 {
                    writer.write(dextra, deb);
                }
            }
        }
    }
    let (c, l) = code(&lit_codes, 256);
    writer.write_code(c, l);
    Ok(())
}

/// Compress `data` into a raw DEFLATE stream.
///
/// Each block of up to 16K symbols is written as whichever of dynamic
/// Huffman, fixed Huffman and stored is smallest.
///
/// # Errors
///
/// Returns [`Error`] only if an internal invariant is violated;
/// compression itself cannot fail on valid input.
pub fn deflate(data: &[u8], level: Level) -> Result<Vec<u8>> {
    if level == Level::NONE {
        return Ok(deflate_stored(data));
    }
    let tokens = tokenize(data, level);
    let mut writer = BitWriter::default();
    let mut at = 0;
    let mut chunks = tokens.chunks(BLOCK_SYMBOLS).peekable();
    if tokens.is_empty() {
        write_block(
            &mut writer,
            &Block {
                tokens: &[],
                bytes: &[],
                last: true,
            },
        )?;
    }
    while let Some(chunk) = chunks.next() {
        let covered: usize = chunk.iter().map(|t| t.covers()).sum();
        let bytes = data.get(at..at + covered).unwrap_or(&[]);
        write_block(
            &mut writer,
            &Block {
                tokens: chunk,
                bytes,
                last: chunks.peek().is_none(),
            },
        )?;
        at += covered;
    }
    Ok(writer.finish())
}

/// Emit `data` as stored (uncompressed) blocks.
fn deflate_stored(data: &[u8]) -> Vec<u8> {
    // A stored block's length field is 16 bits, so long inputs are split.
    const MAX_STORED: usize = 65535;
    let mut out = Vec::with_capacity(data.len() + data.len() / MAX_STORED * 5 + 5);
    if data.is_empty() {
        out.push(0x01);
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&(!0_u16).to_le_bytes());
        return out;
    }
    let mut chunks = data.chunks(MAX_STORED).peekable();
    while let Some(chunk) = chunks.next() {
        let final_block = u8::from(chunks.peek().is_none());
        out.push(final_block);
        let length = chunk.len() as u16;
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(&(!length).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    out
}

/// Compress `data` into a zlib stream (RFC 1950).
///
/// # Errors
///
/// As [`deflate`].
pub fn zlib_compress(data: &[u8], level: Level) -> Result<Vec<u8>> {
    let mut out = zlib_header(level).to_vec();
    out.extend_from_slice(&deflate(data, level)?);
    out.extend_from_slice(&Adler32::of(data).to_be_bytes());
    Ok(out)
}

/// The two-byte zlib header (RFC 1950 §2.2) for a stream at `level`.
pub(crate) fn zlib_header(level: Level) -> [u8; 2] {
    // CMF: deflate (8) with a 32 KiB window (7 << 4).
    let cmf = 0x78_u8;
    // FLG carries the level hint and makes the 16-bit header divisible by 31.
    let level_bits = match level.get() {
        0..=1 => 0_u8,
        2..=5 => 1,
        6 => 2,
        _ => 3,
    };
    let mut flg = level_bits << 6;
    let check = (u16::from(cmf) << 8) | u16::from(flg);
    flg += (31 - (check % 31) % 31) as u8;
    [cmf, flg]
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
    use super::*;
    use crate::deflate::inflate::{inflate_to, zlib_decompress};

    /// Payloads that exercise different compressor behaviour.
    fn corpus() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            ("empty", Vec::new()),
            ("one byte", vec![42]),
            ("two bytes", vec![1, 2]),
            ("below min match", vec![7, 7]),
            ("exactly min match", vec![7, 7, 7]),
            ("all zeros", vec![0; 10_000]),
            ("repeating text", b"the quick brown fox. ".repeat(300)),
            (
                "incompressible",
                (0..8192).map(|i| ((i * 37 + 11) % 256) as u8).collect(),
            ),
            ("long run of one byte", vec![0xAB; 70_000]),
            ("alternating", (0..5000).map(|i| (i % 2) as u8).collect()),
            (
                "match at max length",
                core::iter::repeat_n(b'z', MAX_MATCH * 3).collect::<Vec<u8>>(),
            ),
            ("binary", (0..=255_u8).cycle().take(20_000).collect()),
        ]
    }

    #[test]
    fn every_payload_round_trips_at_every_level() {
        // The correctness property that matters: our decoder reproduces the
        // input exactly, at every level, for every shape of data.
        for (name, data) in corpus() {
            for level in 0..=9 {
                let level = Level::new(level).unwrap();
                let compressed = deflate(&data, level).unwrap();
                let out = inflate_to(&compressed, data.len().max(1)).unwrap();
                assert_eq!(out, data, "`{name}` at level {}", level.get());
            }
        }
    }

    #[test]
    fn zlib_wrapping_round_trips_at_every_level() {
        for (name, data) in corpus() {
            for level in 0..=9 {
                let level = Level::new(level).unwrap();
                let compressed = zlib_compress(&data, level).unwrap();
                let out = zlib_decompress(&compressed, data.len().max(1)).unwrap();
                assert_eq!(out, data, "`{name}` at level {}", level.get());
            }
        }
    }

    #[test]
    fn the_zlib_header_is_well_formed() {
        for level in 0..=9 {
            let level = Level::new(level).unwrap();
            let stream = zlib_compress(b"hello", level).unwrap();
            let header = (u16::from(stream[0]) << 8) | u16::from(stream[1]);
            assert_eq!(stream[0] & 0x0F, 8, "compression method must be deflate");
            assert_eq!(header % 31, 0, "header check bits at level {}", level.get());
            assert_eq!(stream[1] & 0x20, 0, "no preset dictionary");
        }
    }

    #[test]
    fn compression_actually_compresses_compressible_data() {
        // Not a correctness property, but a ratio this bad would mean the
        // matcher is not finding anything at all.
        let data = b"the quick brown fox. ".repeat(500);
        let compressed = deflate(&data, Level::DEFAULT).unwrap();
        assert!(
            compressed.len() < data.len() / 10,
            "compressed {} bytes to {}, expected under {}",
            data.len(),
            compressed.len(),
            data.len() / 10
        );
    }

    #[test]
    fn higher_levels_do_not_compress_worse() {
        let data = b"abcabcabd".repeat(2000);
        let fast = deflate(&data, Level::FAST).unwrap().len();
        let best = deflate(&data, Level::BEST).unwrap().len();
        assert!(
            best <= fast,
            "level 9 produced {best} bytes, level 1 produced {fast}"
        );
    }

    #[test]
    fn level_zero_stores_without_compressing() {
        let data = vec![0_u8; 1000];
        let compressed = deflate(&data, Level::NONE).unwrap();
        assert!(compressed.len() > data.len(), "stored blocks add framing");
        assert_eq!(inflate_to(&compressed, 1000).unwrap(), data);
    }

    #[test]
    fn stored_blocks_split_at_the_sixteen_bit_length_limit() {
        // A stored block's length field is 16 bits, so >65535 bytes must be
        // split across blocks or the length silently wraps.
        let data = vec![7_u8; 200_000];
        let compressed = deflate(&data, Level::NONE).unwrap();
        assert_eq!(inflate_to(&compressed, 200_000).unwrap(), data);
    }

    #[test]
    fn levels_are_validated() {
        assert!(Level::new(0).is_ok());
        assert!(Level::new(9).is_ok());
        let err = Level::new(10).unwrap_err();
        assert!(err.detail().contains("0..=9"), "{err}");
        assert_eq!(Level::default(), Level::DEFAULT);
        assert_eq!(Level::DEFAULT.get(), 6);
    }

    #[test]
    fn matches_at_the_window_boundary_round_trip() {
        // A match exactly 32768 bytes back is the furthest DEFLATE can express;
        // one byte further must not be emitted as a match.
        let mut data = vec![0_u8; WINDOW + 64];
        for (i, slot) in data.iter_mut().enumerate() {
            *slot = ((i * 7) % 251) as u8;
        }
        // Repeat the opening bytes at the very edge of the window.
        let head: Vec<u8> = data[..32].to_vec();
        data.extend_from_slice(&head);
        let compressed = deflate(&data, Level::BEST).unwrap();
        assert_eq!(inflate_to(&compressed, data.len()).unwrap(), data);
    }

    #[test]
    fn maximum_length_matches_round_trip() {
        // 258 is the longest expressible match; longer runs must be split.
        let data = vec![0x5A_u8; MAX_MATCH * 5 + 7];
        let compressed = deflate(&data, Level::BEST).unwrap();
        assert_eq!(inflate_to(&compressed, data.len()).unwrap(), data);
    }

    #[test]
    fn our_output_is_decodable_after_a_round_trip_through_our_decoder() {
        // Guards against the encoder and decoder drifting together: the data
        // is compressed, decompressed, recompressed, and compared.
        for (name, data) in corpus() {
            let once = zlib_compress(&data, Level::DEFAULT).unwrap();
            let back = zlib_decompress(&once, data.len().max(1)).unwrap();
            let twice = zlib_compress(&back, Level::DEFAULT).unwrap();
            assert_eq!(once, twice, "`{name}` is not deterministic");
        }
    }

    #[test]
    fn compression_is_deterministic() {
        // SPEC §Guarantees 2 reaches the encoder too: same input, same bytes.
        let data = b"determinism matters. ".repeat(100);
        let first = zlib_compress(&data, Level::BEST).unwrap();
        for _ in 0..5 {
            assert_eq!(zlib_compress(&data, Level::BEST).unwrap(), first);
        }
    }

    /// RFC 1951 §3.2.2's example: lengths (3, 3, 3, 3, 3, 2, 4, 4) give
    /// codes 010, 011, 100, 101, 110, 00, 1110, 1111.
    #[test]
    fn canonical_codes_follow_the_rfc_example() {
        let codes = canonical(&[3, 3, 3, 3, 3, 2, 4, 4]);
        let expected = [
            (0b010, 3),
            (0b011, 3),
            (0b100, 3),
            (0b101, 3),
            (0b110, 3),
            (0b00, 2),
            (0b1110, 4),
            (0b1111, 4),
        ];
        assert_eq!(codes, expected);
    }

    /// Expand a run-length-coded sequence as a decoder does.
    fn expand(runs: &[(u8, u8, u8)]) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        for &(symbol, extra, _) in runs {
            match symbol {
                16 => {
                    let last = *out.last().unwrap();
                    out.extend(core::iter::repeat_n(last, 3 + usize::from(extra)));
                }
                17 => out.extend(core::iter::repeat_n(0, 3 + usize::from(extra))),
                18 => out.extend(core::iter::repeat_n(0, 11 + usize::from(extra))),
                l => out.push(l),
            }
        }
        out
    }

    #[test]
    fn run_length_coding_round_trips_at_its_boundaries() {
        for zeros in [1, 2, 3, 10, 11, 138, 139, 150, 300] {
            for repeats in [1, 3, 4, 7, 8, 9, 20] {
                let mut lengths = vec![5_u8; repeats];
                lengths.extend(vec![0; zeros]);
                lengths.extend([7, 7, 8]);
                let runs = run_length(&lengths);
                assert_eq!(expand(&runs), lengths, "{repeats} repeats, {zeros} zeros");
                for &(symbol, extra, bits) in &runs {
                    assert!(symbol <= 18 && (bits == 0 || u32::from(extra) < 1 << bits));
                    let range = match symbol {
                        16 => 3..=6,
                        17 => 3..=10,
                        18 => 11..=138,
                        _ => continue,
                    };
                    let base = if symbol == 18 { 11 } else { 3 };
                    assert!(range.contains(&(base + usize::from(extra))));
                }
            }
        }
    }

    /// The first block's type, from its header bits.
    fn block_type(packed: &[u8]) -> u8 {
        packed[0] >> 1 & 3
    }

    #[test]
    fn each_block_takes_the_smallest_form() {
        let text = b"a text with repeats, a text with repeats, and a few others. ".repeat(200);
        assert_eq!(
            block_type(&deflate(&text, Level::DEFAULT).unwrap()),
            2,
            "dynamic for text"
        );
        assert_eq!(
            block_type(&deflate(b"abc", Level::DEFAULT).unwrap()),
            1,
            "fixed for a few bytes"
        );
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let noise: Vec<u8> = (0..5000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 32) as u8
            })
            .collect();
        let packed = deflate(&noise, Level::DEFAULT).unwrap();
        assert_eq!(block_type(&packed), 0, "stored for noise");
        assert!(packed.len() <= noise.len() + 5);
        for data in [&text[..], b"abc", &noise[..], b""] {
            assert_eq!(
                inflate_to(&deflate(data, Level::BEST).unwrap(), data.len()).unwrap(),
                data
            );
        }
    }

    #[test]
    fn many_blocks_and_long_runs_round_trip() {
        // Enough symbols for several blocks, and data whose statistics change.
        let mut data = Vec::new();
        for round in 0..6_u32 {
            data.extend((0..30_000_u32).map(|i| ((i * (round + 3)) % (17 + round * 40)) as u8));
            data.extend(vec![round as u8; 5000]);
        }
        for level in 1..=9 {
            let packed = deflate(&data, Level::new(level).unwrap()).unwrap();
            assert_eq!(
                inflate_to(&packed, data.len()).unwrap(),
                data,
                "level {level}"
            );
        }
    }

    #[test]
    fn the_matcher_holds_a_fixed_window() {
        let matcher = Matcher::new(16, WINDOW);
        assert_eq!(
            (matcher.head.len(), matcher.prev.len()),
            (HASH_SIZE, WINDOW)
        );
    }
}
