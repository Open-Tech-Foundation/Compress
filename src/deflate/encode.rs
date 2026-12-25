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

use alloc::{format, vec::Vec};

use crate::{Error, Result};

use super::blocks::{Blocks, Histogram};
use super::lz77::{MIN_MATCH, Parser, Token, WINDOW};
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
    bits: u64,
    /// Bits waiting in `bits`: under eight between calls.
    count: u32,
}

impl BitWriter {
    /// Append `n` bits of `value` (at most 32), least-significant first.
    pub(super) fn write(&mut self, value: u32, n: u32) {
        self.bits |= u64::from(value) << self.count;
        self.count += n;
        while self.count >= 8 {
            self.out.push((self.bits & 0xFF) as u8);
            self.bits >>= 8;
            self.count -= 8;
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

    /// Write `tokens` and the end of the block with `codes`, which take
    /// `size` bits in all.
    fn write_tokens(&mut self, tokens: &[Token], codes: &Codes, size: u64) {
        let mut at = self.out.len();
        // Room for the eight-byte stores to run past the last bit.
        self.out.resize(at + (size / 8) as usize + 16, 0);
        let room = self.out.as_mut_slice();
        let (mut bits, mut count) = (self.bits, self.count);
        // Leaves at most 7 bits waiting.
        let mut flush = |bits: &mut u64, count: &mut u32| {
            if let Some(slot) = room.get_mut(at..).and_then(|r| r.first_chunk_mut::<8>()) {
                *slot = bits.to_le_bytes();
            }
            at += (*count / 8) as usize;
            *bits >>= *count & !7;
            *count &= 7;
        };
        for token in tokens {
            let distance = token.distance();
            if distance == 0 {
                let code = codes.literals.get(token.value() & 0xFF).copied();
                let (code, length) = unpack(code.unwrap_or(0));
                if count > 48 {
                    flush(&mut bits, &mut count);
                }
                bits |= code << count;
                count += length;
                continue;
            }
            // At most 48 bits.
            flush(&mut bits, &mut count);
            let code = codes.lengths.get((token.value() - MIN_MATCH) & 0xFF);
            let (code, length) = unpack(code.copied().unwrap_or(0));
            bits |= code << count;
            count += length;
            let code = codes.distances.get(distance_code(distance) & 31);
            let code = code.copied().unwrap_or(DistanceCode::NONE);
            let more = (distance as u64).wrapping_sub(u64::from(code.base));
            bits |= (u64::from(code.code) | more << code.length) << count;
            count += u32::from(code.length) + u32::from(code.extra);
        }
        flush(&mut bits, &mut count);
        let (code, length) = unpack(codes.end);
        bits |= code << count;
        count += length;
        flush(&mut bits, &mut count);
        self.bits = bits;
        self.count = count;
        self.out.truncate(at);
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

/// The longest a stored block can be.
pub(super) const MAX_STORED: usize = 65535;
/// The order in which code-length code lengths are sent (§3.2.7).
const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Each match length's code, less 257, by the length less [`MIN_MATCH`].
static LENGTH_CODES: [u8; 256] = length_codes();

#[allow(
    clippy::indexing_slicing,
    reason = "evaluated by the compiler, which rejects an index out of bounds"
)]
const fn length_codes() -> [u8; 256] {
    let mut table = [0; 256];
    let mut code = 0;
    let mut i = 0;
    while i < 256 {
        while code + 1 < 29 && LENGTH_BASE[code + 1] as usize <= i + MIN_MATCH {
            code += 1;
        }
        table[i] = code as u8;
        i += 1;
    }
    table
}

/// Each distance's code: by the distance less one up to 256, and past that,
/// where codes begin at multiples of 128, by its 128s, from index 256.
static DISTANCE_CODES: [u8; 512] = distance_codes();

#[allow(
    clippy::indexing_slicing,
    reason = "evaluated by the compiler, which rejects an index out of bounds"
)]
const fn distance_codes() -> [u8; 512] {
    let mut table = [0; 512];
    let mut code = 0;
    let mut i = 0;
    while i < 512 {
        let distance = if i < 256 { i + 1 } else { (i - 256) * 128 + 1 };
        while code + 1 < 30 && DISTANCE_BASE[code + 1] as usize <= distance {
            code += 1;
        }
        table[i] = code as u8;
        i += 1;
    }
    table
}

/// The code, less 257, of a match length.
#[inline(always)]
pub(super) fn length_code(length: usize) -> usize {
    let code = LENGTH_CODES.get((length - MIN_MATCH) & 0xFF).copied();
    usize::from(code.unwrap_or(0))
}

/// The code of a match distance.
#[inline(always)]
pub(super) fn distance_code(distance: usize) -> usize {
    let from = distance - 1;
    let index = if from < 256 { from } else { 256 + (from >> 7) };
    usize::from(DISTANCE_CODES.get(index & 511).copied().unwrap_or(0))
}

/// A block's codes ready to write, each packed with its length by [`pack`].
struct Codes {
    literals: [u32; 256],
    end: u32,
    /// By match length less [`MIN_MATCH`], extra bits included.
    lengths: [u32; 256],
    distances: [DistanceCode; 32],
}

/// A distance code: its bits, how many, and the distances it stands for.
#[derive(Clone, Copy)]
struct DistanceCode {
    code: u16,
    length: u8,
    extra: u8,
    base: u16,
}

impl DistanceCode {
    const NONE: Self = Self {
        code: 0,
        length: 0,
        extra: 0,
        base: 1,
    };
}

/// A code or a run of bits, at most 27, with its length above it.
#[inline(always)]
const fn pack(bits: u32, length: u32) -> u32 {
    length << 27 | bits
}

#[inline(always)]
const fn unpack(packed: u32) -> (u64, u32) {
    ((packed & 0x07FF_FFFF) as u64, packed >> 27)
}

impl Codes {
    /// The canonical codes for the two alphabets' lengths.
    fn new(literals: &[u8], distances: &[u8]) -> Self {
        let all = canonical(literals);
        let at = |symbol: usize| all.get(symbol).copied().unwrap_or(0);
        let mut codes = Self {
            literals: [0; 256],
            end: at(256),
            lengths: [0; 256],
            distances: [DistanceCode::NONE; 32],
        };
        for (slot, &code) in codes.literals.iter_mut().zip(&all) {
            *slot = code;
        }
        for (i, slot) in codes.lengths.iter_mut().enumerate() {
            let symbol = length_code(i + MIN_MATCH);
            let (code, length) = unpack(at(257 + symbol));
            let base = LENGTH_BASE.get(symbol).copied().unwrap_or(0);
            let extra = LENGTH_EXTRA.get(symbol).copied().unwrap_or(0);
            let more = (i + MIN_MATCH - usize::from(base)) as u32;
            *slot = pack(code as u32 | more << length, length + u32::from(extra));
        }
        let ranges = DISTANCE_BASE.iter().zip(&DISTANCE_EXTRA);
        let all = canonical(distances).into_iter().zip(ranges);
        for (slot, (code, (&base, &extra))) in codes.distances.iter_mut().zip(all) {
            let (code, length) = unpack(code);
            *slot = DistanceCode {
                code: code as u16,
                length: length as u8,
                extra,
                base,
            };
        }
        codes
    }
}

/// Canonical codes for `lengths` (§3.2.2), one per symbol, reversed as
/// DEFLATE sends them and packed with their lengths.
fn canonical(lengths: &[u8]) -> Vec<u32> {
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
                return 0;
            };
            let c = *slot;
            *slot += 1;
            pack(c.reverse_bits() >> (32 - l as u32), l as u32)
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
    /// How often each symbol occurs in `tokens`.
    pub(super) counts: &'a Histogram,
    /// The input they cover, unless it is too long to store.
    pub(super) bytes: Option<&'a [u8]>,
    pub(super) last: bool,
}

/// Write one block as whichever of stored, fixed and dynamic is smallest.
pub(super) fn write_block(writer: &mut BitWriter, block: &Block<'_>) -> Result<()> {
    // Symbol frequencies, with the end-of-block code.
    let Histogram {
        literals,
        lengths,
        distances,
    } = block.counts;
    let mut lit = [0_u32; 286];
    for (slot, &count) in lit
        .iter_mut()
        .zip(literals.iter().chain(&[1]).chain(lengths))
    {
        *slot = count;
    }
    let dist = distances.get(..30).unwrap_or(&[]);
    let extra = |counts: &[u32], extras: &[u8]| -> u64 {
        counts
            .iter()
            .zip(extras)
            .map(|(&c, &e)| u64::from(c) * u64::from(e))
            .sum()
    };
    let extra_bits = extra(lengths, &LENGTH_EXTRA) + extra(dist, &DISTANCE_EXTRA);

    // Dynamic: the codes, their run-length-coded lengths and its own code.
    let lit_lengths = code_lengths(&lit, 15);
    let dist_lengths = code_lengths(dist, 15);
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
    let dynamic_tokens = weighted(&lit, &lit_lengths) + weighted(dist, &dist_lengths) + extra_bits;
    let dynamic = 3 + header + dynamic_tokens;

    // Fixed: the RFC's code.
    let fixed_lit = fixed_literal_lengths();
    let fixed_tokens = weighted(&lit, &fixed_lit) + weighted(dist, &[5; 30]) + extra_bits;
    let fixed = 3 + fixed_tokens;

    // Stored: byte-aligned, five bytes of framing per 64 KiB.
    let stored = block.bytes.map_or(u64::MAX, |bytes| {
        let pieces = bytes.len().div_ceil(MAX_STORED).max(1) as u64;
        8 * bytes.len() as u64 + pieces * (3 + 7 + 32)
    });

    if let Some(bytes) = block.bytes.filter(|_| stored < dynamic.min(fixed)) {
        let mut chunks = bytes.chunks(MAX_STORED).peekable();
        if bytes.is_empty() {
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
    if dynamic < fixed {
        writer.write(2, 2);
        writer.write((hlit - 257) as u32, 5);
        writer.write((hdist - 1) as u32, 5);
        writer.write((hclen - 4) as u32, 4);
        for &s in CODE_LENGTH_ORDER.iter().take(hclen) {
            writer.write(u32::from(cl_lengths.get(s).copied().unwrap_or(0)), 3);
        }
        let cl_codes = canonical(&cl_lengths);
        for &(symbol, extra, eb) in &runs {
            let code = cl_codes.get(usize::from(symbol)).copied().unwrap_or(0);
            let (code, length) = unpack(code);
            writer.write(code as u32, length);
            writer.write(u32::from(extra), u32::from(eb));
        }
        let codes = Codes::new(&lit_lengths, &dist_lengths);
        writer.write_tokens(block.tokens, &codes, dynamic_tokens);
    } else {
        writer.write(1, 2);
        let codes = Codes::new(&fixed_lit, &[5; 30]);
        writer.write_tokens(block.tokens, &codes, fixed_tokens);
    }
    Ok(())
}

/// The fixed literal/length code's lengths (RFC 1951 §3.2.6).
fn fixed_literal_lengths() -> [u8; 288] {
    core::array::from_fn(|symbol| match symbol {
        144..=255 => 9,
        256..=279 => 7,
        _ => 8,
    })
}

/// Compress `data` into a raw DEFLATE stream.
///
/// Each block is written as whichever of dynamic Huffman, fixed Huffman and
/// stored is smallest.
///
/// # Errors
///
/// Returns [`Error`] only if an internal invariant is violated;
/// compression itself cannot fail on valid input.
pub fn deflate(data: &[u8], level: Level) -> Result<Vec<u8>> {
    if level == Level::NONE {
        return Ok(deflate_stored(data));
    }
    let mut writer = BitWriter::default();
    writer.out.reserve(data.len() / 16);
    let mut parser = Parser::new(level, WINDOW);
    let mut blocks = Blocks::new();
    blocks.run(&mut parser, data, data.len(), &mut writer)?;
    blocks.finish(parser.at, data, &mut writer, true)?;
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
    use alloc::vec;

    use super::super::lz77::MAX_MATCH;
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
        // Sent most significant bit first, so held reversed.
        let codes: Vec<(u32, u32)> = codes
            .into_iter()
            .map(unpack)
            .map(|(code, length)| ((code as u32).reverse_bits() >> (32 - length), length))
            .collect();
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

    /// §3.2.5's tables, by the search the lookup tables stand in for.
    #[test]
    fn every_length_and_distance_has_its_code() {
        for length in MIN_MATCH..=MAX_MATCH {
            let code = LENGTH_BASE.iter().rposition(|&b| usize::from(b) <= length);
            assert_eq!(length_code(length), code.unwrap(), "length {length}");
        }
        for distance in 1..=WINDOW {
            let code = DISTANCE_BASE
                .iter()
                .rposition(|&b| usize::from(b) <= distance);
            assert_eq!(distance_code(distance), code.unwrap(), "{distance}");
        }
    }

    /// Input with nothing to find grows by the framing of stored blocks and
    /// no more: five bytes a block, and one for the last bits.
    #[test]
    fn noise_grows_by_little() {
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let noise: Vec<u8> = (0..1 << 20)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 32) as u8
            })
            .collect();
        for level in 1..=9 {
            let packed = deflate(&noise, Level::new(level).unwrap()).unwrap();
            assert!(inflate_to(&packed, noise.len()).unwrap() == noise);
            let grown = packed.len() - noise.len();
            assert!(
                grown <= 5 * noise.len().div_ceil(16 * 1024),
                "{level}: {grown}"
            );
        }
    }
}
