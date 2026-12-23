//! LZ4: the block format, and the frame format ([`frame`]).
//!
//! A block (`lz4_Block_format.md`) is a series of sequences, each literals
//! then a back-reference, with no header: whoever stores it records its
//! size and an upper bound on what it decodes to. Kafka, Cassandra,
//! ClickHouse and Parquet carry blocks in their own framing. Files and
//! streams use the frame format, which adds a header, block sizes and
//! XXH32 checks.
//!
//! Level 1 (and 2) is LZ4's fast compressor, byte for byte what liblz4's
//! `LZ4_compress_default` produces. Levels 3–12 search hash chains, more
//! deeply at each level, as LZ4's HC compressor does, though its output is
//! not liblz4's byte for byte.
//!
//! ```
//! use otf_compress::lz4;
//!
//! let packed = lz4::compress(b"one two one two one two one two", lz4::Level::FAST)?;
//! assert_eq!(lz4::decompress(&packed, 1024)?, b"one two one two one two one two");
//! # Ok::<(), otf_compress::Error>(())
//! ```

pub mod frame;

use alloc::{format, vec, vec::Vec};

use crate::copies::{SLACK, copy_wide};
use crate::{Error, Result};

const FORMAT: &str = "lz4";

/// The shortest match the format can express.
const MIN_MATCH: usize = 4;
/// The most a block expands: a byte of a match's length stands for 255.
const MAX_EXPANSION: usize = 255;
/// The longest match a token states without length bytes.
const SHORT_MATCH: usize = 14 + MIN_MATCH;
/// The last five bytes of a block are always literals.
const LAST_LITERALS: usize = 5;
/// A match starts at least twelve bytes before the end of the block.
const MF_LIMIT: usize = 12;
/// The farthest back a match can reach.
const MAX_DISTANCE: usize = 65_535;

/// The largest input liblz4 compresses as one block.
const MAX_INPUT: usize = 0x7E00_0000;

/// Compression effort: 1 and 2 are LZ4's fast compressor, 3 to 12 its high
/// compression levels, searching more deeply at each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Level(u8);

impl Level {
    /// The fast compressor: liblz4's `LZ4_compress_default`, and `lz4 -1`.
    pub const FAST: Self = Self(1);
    /// High compression's default, as `lz4 -9`.
    pub const HIGH: Self = Self(9);
    /// The most search.
    pub const MAX: Self = Self(12);

    /// A level from 1..=12.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] outside 1..=12.
    pub fn new(level: u8) -> Result<Self> {
        if !(1..=12).contains(&level) {
            return Err(Error::argument(
                FORMAT,
                format!("compression level must be 1..=12, got {level}"),
            ));
        }
        Ok(Self(level))
    }

    /// The raw level.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }

    /// How many chain positions high compression inspects; `None` for the
    /// fast compressor.
    const fn depth(self) -> Option<usize> {
        match self.0 {
            0..=2 => None,
            3 => Some(4),
            4 => Some(8),
            5 => Some(16),
            6 => Some(32),
            7 => Some(64),
            8 => Some(128),
            9 => Some(256),
            10 => Some(1024),
            11 => Some(4096),
            _ => Some(16_384),
        }
    }
}

impl Default for Level {
    fn default() -> Self {
        Self::FAST
    }
}

/// The largest block [`compress`] can produce for `len` bytes, as liblz4's
/// `LZ4_compressBound`.
#[must_use]
pub const fn compress_bound(len: usize) -> usize {
    len + len / 255 + 16
}

/// Decompress one block, producing at most `limit` bytes.
///
/// A block does not record what it decodes to, so the limit is also the
/// size of the largest block you accept.
///
/// # Errors
///
/// Returns [`Error`] for a malformed or truncated block, or one that would
/// produce more than `limit` bytes.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    decode_block(data, &mut out, 0, limit, || {
        Error::limit(
            FORMAT,
            format!("the block expands beyond the {limit} byte limit"),
        )
    })?;
    Ok(out)
}

/// Decode `data` onto the end of `out`, whose bytes from `floor` on may be
/// referred back to, producing at most `max` bytes; `over` is the error for
/// producing more.
///
/// The end-of-block conditions (the last five bytes are literals, the last
/// match starts twelve before the end) are not enforced: the format allows
/// a decoder to, but nothing about safety needs it, and encoders that do
/// not follow them exactly still produce decodable blocks.
fn decode_block(
    data: &[u8],
    out: &mut Vec<u8>,
    floor: usize,
    max: usize,
    over: impl Fn() -> Error,
) -> Result<()> {
    let start = out.len();
    let most = max.min(data.len().saturating_mul(MAX_EXPANSION));
    // The output is written into bytes already there. All it can need at
    // once if that is no great deal more than the input, or else as it turns
    // out to be needed, so that a few bytes cannot claim the whole limit.
    let room = most.min(data.len().saturating_mul(4).saturating_add(1 << 12));
    grow(out, start.saturating_add(room));
    let mut to = start;
    let end = start.saturating_add(max);
    let result = decode_sequences(data, out, &mut to, floor, end, over);
    out.truncate(to);
    result
}

/// Make `out` hold `end` bytes and the slack the wide copies need.
fn grow(out: &mut Vec<u8>, end: usize) {
    let len = end.saturating_add(SLACK);
    if out.is_empty() {
        // Zeroed by the system, page by page as they are written to.
        *out = vec![0; len];
    } else if out.len() < len {
        out.resize(len, 0);
    }
}

/// [`decode_block`]'s loop: writes from `to`, and up to `end` at most, into
/// `out`, which grows as needed.
fn decode_sequences(
    data: &[u8],
    out: &mut Vec<u8>,
    to: &mut usize,
    floor: usize,
    end: usize,
    over: impl Fn() -> Error,
) -> Result<()> {
    let mut at = 0;
    loop {
        (at, *to) = decode_fast(data, out, at, *to, floor, end);
        let Some(&token) = data.get(at) else {
            return Err(Error::truncated(
                FORMAT,
                "the block ends where a sequence should begin",
            ));
        };
        at += 1;
        let literals = length(data, &mut at, usize::from(token >> 4))?;
        let Some(bytes) = data.get(at..at.saturating_add(literals)) else {
            return Err(Error::truncated(FORMAT, "literals are cut short"));
        };
        if literals > end - *to {
            return Err(over());
        }
        reserve(out, *to + literals, end);
        if let Some(slot) = out.get_mut(*to..*to + literals) {
            slot.copy_from_slice(bytes);
        }
        *to += literals;
        at += literals;
        if at == data.len() {
            // The last sequence: literals only.
            return Ok(());
        }
        let Some(&[low, high]) = data.get(at..at + 2) else {
            return Err(Error::truncated(FORMAT, "an offset is cut short"));
        };
        at += 2;
        let offset = usize::from(u16::from_le_bytes([low, high]));
        let reach = *to - floor;
        if offset == 0 || offset > reach {
            return Err(Error::malformed(
                FORMAT,
                format!("a match reaches back {offset} bytes, with {reach} available"),
            ));
        }
        let matched = length(data, &mut at, usize::from(token & 15))? + MIN_MATCH;
        if matched > end - *to {
            return Err(over());
        }
        reserve(out, *to + matched, end);
        copy_wide(out, *to - offset, *to, matched);
        *to += matched;
    }
}

/// Make `out` hold `need` bytes and the slack, at least doubling it if it
/// has to grow, but not past `end`.
fn reserve(out: &mut Vec<u8>, need: usize, end: usize) {
    if out.len() < need + SLACK {
        grow(out, need.max(out.len() * 2).min(end));
    }
}

/// Decode sequences while neither the input nor `out` is near its end and
/// nothing is wrong; the caller sees to the sequence that stops it. Takes and
/// returns the positions in the input and the output.
#[inline(never)]
fn decode_fast(
    data: &[u8],
    out: &mut [u8],
    mut at: usize,
    mut to: usize,
    floor: usize,
    end: usize,
) -> (usize, usize) {
    let end = end.min(out.len());
    let out = out.get_mut(..end).unwrap_or(&mut []);
    // A token, fourteen literals and an offset, within one load.
    while let Some(head) = data.get(at..).and_then(|d| d.first_chunk::<17>()) {
        let &[token, ref bytes @ ..] = head;
        let literals = usize::from(token >> 4);
        let matched = usize::from(token & 15) + MIN_MATCH;
        if literals < 15 && matched <= SHORT_MATCH {
            // All that such a sequence can produce: one check for its room
            // and for both its writes.
            let Some(window) = short_window(out, to) else {
                break;
            };
            if let Some(slot) = window.first_chunk_mut() {
                *slot = *bytes;
            }
            let from = to + literals;
            let (Some(&low), Some(&high)) = (bytes.get(literals), bytes.get(literals + 1)) else {
                break;
            };
            let offset = usize::from(u16::from_le_bytes([low, high]));
            if offset.wrapping_sub(1) >= from - floor {
                break;
            }
            // Always eighteen bytes, rather than a branch on how many, if
            // the two places are as far apart.
            if offset >= SHORT_MATCH {
                let source = out.get(from - offset..).and_then(|o| o.first_chunk());
                let Some(&source) = source else {
                    break;
                };
                let source: [u8; SHORT_MATCH] = source;
                let slot = short_window(out, to)
                    .and_then(|w| w.get_mut(literals..literals + SHORT_MATCH))
                    .and_then(|w| w.first_chunk_mut());
                if let Some(slot) = slot {
                    *slot = source;
                }
            } else {
                // Within the window but for the slack, which may be past
                // `out`.
                if to + SHORT_SEQUENCE + SLACK > out.len() {
                    break;
                }
                copy_wide(out, from - offset, from, matched);
            }
            at += 1 + literals + 2;
            to = from + matched;
        } else {
            let end = end.saturating_sub(SLACK);
            let Some(next) = decode_long(data, out, (at, to), floor, end) else {
                break;
            };
            (at, to) = next;
        }
    }
    (at, to)
}

/// The most a sequence without length bytes produces.
const SHORT_SEQUENCE: usize = 14 + SHORT_MATCH;

/// Where a sequence without length bytes writes.
#[inline(always)]
fn short_window(out: &mut [u8], to: usize) -> Option<&mut [u8; SHORT_SEQUENCE]> {
    out.get_mut(to..)?.first_chunk_mut()
}

/// [`decode_fast`]'s sequences with length bytes: decode the one at the
/// positions given, and return those after it, or `None` if it is not to be
/// decoded here.
#[inline(always)]
fn decode_long(
    data: &[u8],
    out: &mut [u8],
    (mut at, to): (usize, usize),
    floor: usize,
    end: usize,
) -> Option<(usize, usize)> {
    let token = *data.get(at)?;
    at += 1;
    let literals = length(data, &mut at, usize::from(token >> 4)).ok()?;
    if literals > end.checked_sub(to)? {
        return None;
    }
    if let (true, Some(run), Some(slot)) = (
        literals <= SLACK,
        data.get(at..).and_then(|d| d.first_chunk::<SLACK>()),
        out.get_mut(to..).and_then(|o| o.first_chunk_mut()),
    ) {
        *slot = *run;
    } else {
        let run = data.get(at..at.saturating_add(literals))?;
        out.get_mut(to..to + literals)?.copy_from_slice(run);
    }
    at += literals;
    let from = to + literals;
    let offset = usize::from(u16::from_le_bytes(*data.get(at..)?.first_chunk()?));
    at += 2;
    if offset.wrapping_sub(1) >= from - floor {
        return None;
    }
    let matched = length(data, &mut at, usize::from(token & 15)).ok()? + MIN_MATCH;
    if matched > end - from {
        return None;
    }
    if offset < matched {
        copy_wide(out, from - offset, from, matched);
    } else if matched <= SLACK {
        let source = out.get(from - offset..)?.first_chunk::<SLACK>().copied()?;
        *out.get_mut(from..)?.first_chunk_mut()? = source;
    } else {
        out.copy_within(from - offset..from - offset + matched, from);
    }
    Some((at, from + matched))
}

/// A length from its 4-bit `field`, adding the bytes that follow a 15.
#[inline]
fn length(data: &[u8], at: &mut usize, field: usize) -> Result<usize> {
    let mut length = field;
    if field == 15 {
        loop {
            let Some(&byte) = data.get(*at) else {
                return Err(Error::truncated(FORMAT, "a length is cut short"));
            };
            *at += 1;
            length += usize::from(byte);
            if byte != 255 {
                break;
            }
        }
    }
    Ok(length)
}

/// Compress `data` into one block at `level`.
///
/// # Errors
///
/// Returns [`Error`] if `data` is longer than liblz4's largest block,
/// 2,113,929,216 bytes.
pub fn compress(data: &[u8], level: Level) -> Result<Vec<u8>> {
    if data.len() > MAX_INPUT {
        return Err(Error::argument(
            FORMAT,
            format!("a block holds at most {MAX_INPUT} bytes"),
        ));
    }
    let mut out = Vec::with_capacity(compress_bound(data.len()));
    let mut state = State::new(level, false);
    state.compress(data, 0, &mut out);
    Ok(out)
}

/// A compressor's tables, kept between blocks when they are linked.
pub(crate) struct State {
    level: Level,
    /// Linked blocks: one table across blocks, positions in the caller's
    /// buffer, which holds history before each new block.
    linked: bool,
    fast: Vec<u32>,
    head: Vec<u32>,
    chain: Vec<u16>,
}

/// The fast compressor's table: 16-bit positions hashed from four bytes
/// for a block under 64 KiB + 11, 32-bit hashed from five otherwise, as
/// liblz4 chooses on a 64-bit machine.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Table {
    Small,
    Large,
}

/// Inputs below this use the small table (liblz4's `LZ4_64Klimit`).
const SMALL_LIMIT: usize = 65_536 + MF_LIMIT - 1;
/// The fast tables' sizes: 2^13 small entries, 2^12 large (in 16 KiB).
const SMALL_BITS: u32 = 13;
const LARGE_BITS: u32 = 12;
/// High compression's hash table and chain ring.
const HC_HASH_BITS: u32 = 15;
const HC_CHAIN: usize = 1 << 16;

fn read32(data: &[u8], at: usize) -> u32 {
    match data.get(at..at + 4) {
        Some(&[a, b, c, d]) => u32::from_le_bytes([a, b, c, d]),
        _ => 0,
    }
}

fn read64(data: &[u8], at: usize) -> u64 {
    match data.get(at..at + 8) {
        Some(bytes) => {
            let mut word = [0; 8];
            word.copy_from_slice(bytes);
            u64::from_le_bytes(word)
        }
        // Near the end, the bytes that are there; liblz4 never hashes
        // here, as its positions stop eleven short of the end.
        None => data
            .get(at..)
            .unwrap_or(&[])
            .iter()
            .rev()
            .fold(0, |w, &b| (w << 8) | u64::from(b)),
    }
}

impl State {
    pub(crate) fn new(level: Level, linked: bool) -> Self {
        Self {
            level,
            linked,
            fast: Vec::new(),
            head: Vec::new(),
            chain: Vec::new(),
        }
    }

    /// Compress `buf[start..]` as one block onto `out`. When linked,
    /// `buf[..start]` is history matches may refer to, and the tables keep
    /// positions in `buf` from the previous call (after [`State::rebase`]).
    pub(crate) fn compress(&mut self, buf: &[u8], start: usize, out: &mut Vec<u8>) {
        match self.level.depth() {
            None => self.fast(buf, start, out),
            Some(depth) => self.high(buf, start, depth, out),
        }
    }

    /// Positions in the caller's buffer move down by `by`, a multiple of
    /// the chain ring's size, as it drops that much from the front.
    pub(crate) fn rebase(&mut self, by: usize) {
        let by = by as u32;
        for entry in self.fast.iter_mut().chain(self.head.iter_mut()) {
            *entry = entry.saturating_sub(by);
        }
    }

    /// liblz4's `LZ4_compress_generic`, without a dictionary, at
    /// acceleration 1; when linked, as its streaming mode with the
    /// history before `start`.
    fn fast(&mut self, buf: &[u8], start: usize, out: &mut Vec<u8>) {
        let end = buf.len();
        let table = if !self.linked && end - start < SMALL_LIMIT {
            Table::Small
        } else {
            Table::Large
        };
        let size = 1
            << if table == Table::Small {
                SMALL_BITS
            } else {
                LARGE_BITS
            };
        if self.fast.len() != size || !self.linked {
            self.fast.clear();
            self.fast.resize(size, 0);
        }
        if end - start < MF_LIMIT + 1 {
            emit_last(buf.get(start..).unwrap_or(&[]), out);
            return;
        }
        let hash = |at: usize| -> usize {
            match table {
                Table::Small => {
                    (read32(buf, at).wrapping_mul(2_654_435_761) >> (32 - SMALL_BITS)) as usize
                }
                Table::Large => {
                    ((read64(buf, at) << 24).wrapping_mul(889_523_592_379) >> (64 - LARGE_BITS))
                        as usize
                }
            }
        };
        let fast = &mut self.fast;
        let get = |t: &[u32], h: usize| t.get(h).copied().unwrap_or(0) as usize;
        let put = |t: &mut [u32], h: usize, at: usize| {
            if let Some(slot) = t.get_mut(h) {
                *slot = at as u32;
            }
        };
        let near =
            |candidate: usize, at: usize| table == Table::Small || candidate + MAX_DISTANCE >= at;
        // Catch-up may run back into history only when linked.
        let low = if self.linked { 0 } else { start };
        let mf_limit_plus_one = end - MF_LIMIT + 1;
        let match_limit = end - LAST_LITERALS;

        let mut anchor = start;
        put(fast, hash(start), start);
        let mut at = start + 1;
        let mut forward_hash = hash(at);
        'search: loop {
            // Step 1: find a four-byte match, stepping further the longer
            // none is found.
            let mut forward = at;
            let mut step = 1;
            let mut searches = 1_usize << 6;
            let mut candidate;
            loop {
                let h = forward_hash;
                let current = forward;
                candidate = get(fast, h);
                at = forward;
                forward += step;
                step = searches >> 6;
                searches += 1;
                if forward > mf_limit_plus_one {
                    break 'search;
                }
                forward_hash = hash(forward);
                put(fast, h, current);
                if !near(candidate, current) {
                    continue;
                }
                if read32(buf, candidate) == read32(buf, at) {
                    break;
                }
            }
            // Step 2: extend the match backwards over equal bytes.
            while at > anchor && candidate > low && buf.get(at - 1) == buf.get(candidate - 1) {
                at -= 1;
                candidate -= 1;
            }
            let mut token = emit_literals(buf.get(anchor..at).unwrap_or(&[]), out);
            // Step 3: the match, then any match starting right after it.
            loop {
                let offset = at - candidate;
                let extra = count(buf, at + MIN_MATCH, candidate + MIN_MATCH, match_limit);
                at += MIN_MATCH + extra;
                emit_match(token, offset, extra, out);
                anchor = at;
                if at >= mf_limit_plus_one {
                    break 'search;
                }
                put(fast, hash(at - 2), at - 2);
                let h = hash(at);
                candidate = get(fast, h);
                put(fast, h, at);
                if near(candidate, at) && read32(buf, candidate) == read32(buf, at) {
                    token = out.len();
                    out.push(0);
                    continue;
                }
                break;
            }
            at += 1;
            forward_hash = hash(at);
        }
        emit_last(buf.get(anchor..).unwrap_or(&[]), out);
    }

    /// High compression: at each position the longest match within `depth`
    /// links of a hash chain, extended backwards, taken unless the next
    /// position starts a longer one.
    fn high(&mut self, buf: &[u8], start: usize, depth: usize, out: &mut Vec<u8>) {
        let end = buf.len();
        if self.head.is_empty() || !self.linked {
            self.head.clear();
            self.head.resize(1 << HC_HASH_BITS, 0);
            self.chain.clear();
            self.chain.resize(HC_CHAIN, 0);
        }
        if end - start < MF_LIMIT + 1 {
            emit_last(buf.get(start..).unwrap_or(&[]), out);
            return;
        }
        let low = if self.linked { 0 } else { start };
        let last_start = end - MF_LIMIT;
        let match_limit = end - LAST_LITERALS;
        let mut hc = Chains {
            buf,
            head: &mut self.head,
            chain: &mut self.chain,
            next: start,
            low,
            depth,
            match_limit,
        };

        let mut anchor = start;
        let mut at = start;
        while at <= last_start {
            let (mut length, mut from) = hc.best(at);
            if length < MIN_MATCH {
                at += 1;
                continue;
            }
            // Lazy: a longer match one byte on is worth a literal.
            while at < last_start {
                let (next, next_from) = hc.best(at + 1);
                if next <= length {
                    break;
                }
                at += 1;
                length = next;
                from = next_from;
            }
            while at > anchor && from > low && buf.get(at - 1) == buf.get(from - 1) {
                at -= 1;
                from -= 1;
                length += 1;
            }
            let token = emit_literals(buf.get(anchor..at).unwrap_or(&[]), out);
            emit_match(token, at - from, length - MIN_MATCH, out);
            at += length;
            anchor = at;
        }
        emit_last(buf.get(anchor..).unwrap_or(&[]), out);
    }
}

/// High compression's hash chains over one call's buffer.
struct Chains<'a> {
    buf: &'a [u8],
    /// The latest position (+1) per hash of four bytes.
    head: &'a mut [u32],
    /// Per position (modulo the ring), the distance to the previous one
    /// with the same hash; 0 ends the chain.
    chain: &'a mut [u16],
    /// The first position not yet inserted.
    next: usize,
    low: usize,
    depth: usize,
    match_limit: usize,
}

impl Chains<'_> {
    fn hash(&self, at: usize) -> usize {
        (read32(self.buf, at).wrapping_mul(2_654_435_761) >> (32 - HC_HASH_BITS)) as usize
    }

    /// Insert every position before `to`.
    fn insert_to(&mut self, to: usize) {
        while self.next < to {
            let at = self.next;
            let h = self.hash(at);
            let previous = self.head.get(h).copied().unwrap_or(0) as usize;
            let distance = if previous == 0 { 0 } else { at + 1 - previous };
            if let Some(link) = self.chain.get_mut(at % HC_CHAIN) {
                *link = u16::try_from(distance).unwrap_or(0);
            }
            if let Some(slot) = self.head.get_mut(h) {
                *slot = at as u32 + 1;
            }
            self.next += 1;
        }
    }

    /// The longest match at `at`, as (length, position); length 0 if none.
    fn best(&mut self, at: usize) -> (usize, usize) {
        self.insert_to(at);
        let lowest = at.saturating_sub(MAX_DISTANCE).max(self.low);
        let mut candidate = self.head.get(self.hash(at)).copied().unwrap_or(0) as usize;
        let (mut best, mut from) = (0, 0);
        let target = read32(self.buf, at);
        let longest = self.match_limit - at;
        for _ in 0..self.depth {
            if candidate == 0 {
                break;
            }
            let position = candidate - 1;
            if position < lowest || position >= at {
                break;
            }
            if read32(self.buf, position) == target {
                let length = MIN_MATCH
                    + count(
                        self.buf,
                        at + MIN_MATCH,
                        position + MIN_MATCH,
                        self.match_limit,
                    );
                if length > best {
                    best = length;
                    from = position;
                    if best >= longest {
                        break;
                    }
                }
            }
            let step = usize::from(self.chain.get(position % HC_CHAIN).copied().unwrap_or(0));
            // 0 ends the chain; a link past the buffer's start leads to
            // history already dropped (see `State::rebase`).
            match (position + 1).checked_sub(step) {
                Some(previous) if step > 0 => candidate = previous,
                _ => break,
            }
        }
        (best, from)
    }
}

/// How many bytes match at `a` and `b` (`b < a`), stopping at `limit`.
fn count(data: &[u8], a: usize, b: usize, limit: usize) -> usize {
    if a >= limit {
        return 0;
    }
    let (Some(x), Some(y)) = (data.get(a..limit), data.get(b..)) else {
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

/// Append a 255-run length extension for `n` past a 4-bit field of 15.
fn extend(mut n: usize, out: &mut Vec<u8>) {
    while n >= 255 {
        out.push(255);
        n -= 255;
    }
    out.push(n as u8);
}

/// Write a token with `literal`'s length and the literals; returns where
/// the token is, for the match length to be added.
fn emit_literals(literal: &[u8], out: &mut Vec<u8>) -> usize {
    let token = out.len();
    let n = literal.len();
    if n >= 15 {
        out.push(15 << 4);
        extend(n - 15, out);
    } else {
        out.push((n as u8) << 4);
    }
    out.extend_from_slice(literal);
    token
}

/// Write a match's offset and length (`extra` past the minimum).
fn emit_match(token: usize, offset: usize, extra: usize, out: &mut Vec<u8>) {
    out.extend_from_slice(&(offset as u16).to_le_bytes());
    let field = extra.min(15) as u8;
    if let Some(byte) = out.get_mut(token) {
        *byte |= field;
    }
    if extra >= 15 {
        extend(extra - 15, out);
    }
}

/// Write the last sequence: literals only.
fn emit_last(literal: &[u8], out: &mut Vec<u8>) {
    emit_literals(literal, out);
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values"
)]
pub(crate) mod tests {
    use super::*;
    use crate::ErrorKind;
    use alloc::vec;

    pub(crate) fn corpus() -> Vec<Vec<u8>> {
        let mut seed = 0x00DD_BA11_u32;
        let mut noise = |len: usize, alphabet: u32| -> Vec<u8> {
            (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    (seed % alphabet) as u8
                })
                .collect()
        };
        let text = b"LZ4 is lossless compression algorithm, very fast. ".repeat(3_000);
        let mut mixed = noise(70_000, 256);
        mixed.extend_from_slice(&text[..70_000]);
        mixed.extend(noise(70_000, 3));
        vec![
            Vec::new(),
            b"a".to_vec(),
            b"abcdefghijkl".to_vec(),
            b"abcdefghijklm".to_vec(),
            vec![0; 13],
            vec![0; 200_000],
            text,
            noise(100_000, 256),
            noise(100_000, 4),
            noise(65_546, 4),
            noise(65_547, 4),
            mixed,
        ]
    }

    /// Every output size at which the fast loop may stop, for sequences of
    /// each kind: where it hands over must not show.
    #[test]
    fn the_last_sequences_decode_wherever_the_output_ends() {
        for lead in 0..100_usize {
            for (literals, matched, offset) in [
                (0, 19, 1),
                (0, 70, 3),
                (3, 4, 2),
                (14, 18, 17),
                (15, 19, 40),
                (40, 300, 33),
            ] {
                let mut block = Vec::new();
                let mut plain = Vec::new();
                let mut sequence = |literals: usize, matched: usize, offset: usize| {
                    let start = plain.len() as u8;
                    let token = literals.min(15) << 4 | (matched - MIN_MATCH).min(15);
                    block.push(token as u8);
                    let extend = |block: &mut Vec<u8>, mut left: usize| {
                        while left >= 255 {
                            block.push(255);
                            left -= 255;
                        }
                        block.push(left as u8);
                    };
                    if literals >= 15 {
                        extend(&mut block, literals - 15);
                    }
                    for i in 0..literals {
                        block.push(start.wrapping_add((i * 7) as u8));
                        plain.push(start.wrapping_add((i * 7) as u8));
                    }
                    block.extend_from_slice(&(offset as u16).to_le_bytes());
                    if matched - MIN_MATCH >= 15 {
                        extend(&mut block, matched - MIN_MATCH - 15);
                    }
                    for _ in 0..matched {
                        plain.push(plain[plain.len() - offset]);
                    }
                };
                sequence(50 + lead, 4, 7);
                for _ in 0..3 {
                    sequence(literals, matched, offset);
                }
                // The last sequence: five literals.
                block.push(5 << 4);
                block.extend_from_slice(b"final");
                plain.extend_from_slice(b"final");
                for limit in [plain.len(), plain.len() + 1, plain.len() + 40, 1 << 20] {
                    assert_eq!(decompress(&block, limit).unwrap(), plain);
                }
                for limit in plain.len().saturating_sub(100)..plain.len() {
                    let error = decompress(&block, limit).unwrap_err();
                    assert_eq!(error.kind(), crate::ErrorKind::LimitExceeded, "at {limit}");
                }
            }
        }
    }

    #[test]
    fn every_level_round_trips() {
        for data in corpus() {
            for level in 1..=12 {
                let packed = compress(&data, Level::new(level).unwrap()).unwrap();
                assert!(packed.len() <= compress_bound(data.len()));
                assert!(
                    decompress(&packed, data.len()).unwrap() == data,
                    "{} bytes at level {level}",
                    data.len()
                );
            }
        }
    }

    #[test]
    fn higher_levels_compress_better() {
        let data = &corpus()[11];
        let fast = compress(data, Level::FAST).unwrap().len();
        let high = compress(data, Level::HIGH).unwrap().len();
        assert!(high < fast, "level 9 {high} against level 1 {fast}");
    }

    /// The end-of-block rules every block we write keeps: the last five
    /// bytes are literals and no match starts within twelve of the end.
    #[test]
    fn blocks_keep_the_end_conditions() {
        for data in corpus().into_iter().filter(|d| d.len() >= 13) {
            for level in [1, 3, 9, 12] {
                let packed = compress(&data, Level::new(level).unwrap()).unwrap();
                // Walk the sequences, tracking the output position.
                let (mut at, mut produced, mut last_match_start) = (0, 0, 0);
                loop {
                    let token = packed[at];
                    at += 1;
                    let literals = length(&packed, &mut at, usize::from(token >> 4)).unwrap();
                    at += literals;
                    produced += literals;
                    if at == packed.len() {
                        assert!(literals >= LAST_LITERALS, "level {level}");
                        break;
                    }
                    at += 2;
                    last_match_start = produced;
                    produced += length(&packed, &mut at, usize::from(token & 15)).unwrap() + 4;
                }
                assert!(last_match_start + MF_LIMIT <= data.len(), "level {level}");
            }
        }
    }

    #[test]
    fn hand_built_blocks_decode() {
        // Empty input: one zero token.
        assert_eq!(decompress(&[0], 0).unwrap(), b"");
        // "abcd" then a match of 8 at offset 4, then "xyzzy" as the last
        // literals.
        let block = [
            0x44, b'a', b'b', b'c', b'd', 4, 0, 0x50, b'x', b'y', b'z', b'z', b'y',
        ];
        assert_eq!(decompress(&block, 100).unwrap(), b"abcdabcdabcdxyzzy");
        // A literal length of 15 needs a zero extension byte; 270 needs 255.
        let mut block = vec![0xF0, 0];
        block.extend_from_slice(&[7; 15]);
        assert_eq!(decompress(&block, 15).unwrap(), [7; 15]);
        let mut block = vec![0xF0, 255, 0];
        block.extend_from_slice(&[7; 270]);
        assert_eq!(decompress(&block, 270).unwrap(), [7; 270]);
        // A run: one literal, then a match of 19 at offset 1.
        let block = [0x1F, b'q', 1, 0, 0, 0x00];
        assert_eq!(decompress(&block, 100).unwrap(), [b'q'; 20]);
    }

    #[test]
    fn bad_blocks_are_errors_of_the_right_kind() {
        let kind = |data: &[u8], limit| decompress(data, limit).unwrap_err().kind();
        assert_eq!(kind(&[], 10), ErrorKind::Truncated);
        assert_eq!(kind(&[0x30, b'a'], 10), ErrorKind::Truncated);
        assert_eq!(kind(&[0xF0], 100), ErrorKind::Truncated);
        assert_eq!(kind(&[0x10, b'a', 1], 10), ErrorKind::Truncated);
        // A match with no final literals sequence after it.
        assert_eq!(kind(&[0x10, b'a', 1, 0], 10), ErrorKind::Truncated);
        // Offset 0, and an offset before the start.
        assert_eq!(kind(&[0x10, b'a', 0, 0, 0x00], 10), ErrorKind::Malformed);
        assert_eq!(kind(&[0x10, b'a', 2, 0, 0x00], 10), ErrorKind::Malformed);
        // Over the limit by literals and by a match.
        assert_eq!(kind(&[0x30, 1, 2, 3], 2), ErrorKind::LimitExceeded);
        assert_eq!(kind(&[0x10, b'a', 1, 0, 0x00], 4), ErrorKind::LimitExceeded);
        // A block has no length or check of its own: cut where a sequence's
        // literals end, it is a valid shorter block, so a cut block either
        // fails or decodes to a prefix of the original.
        let data = &corpus()[11];
        let packed = compress(data, Level::FAST).unwrap();
        let mut failed = 0;
        for cut in (0..packed.len() - 1).step_by(101) {
            match decompress(&packed[..cut], usize::MAX) {
                Ok(prefix) => assert!(data.starts_with(&prefix), "cut at {cut}"),
                Err(_) => failed += 1,
            }
        }
        assert!(failed > packed.len() / 101 / 2);
    }

    #[test]
    fn the_limit_holds_at_its_boundary() {
        let data = vec![3_u8; 5000];
        let packed = compress(&data, Level::FAST).unwrap();
        assert_eq!(decompress(&packed, 5000).unwrap(), data);
        assert_eq!(
            decompress(&packed, 4999).unwrap_err().kind(),
            ErrorKind::LimitExceeded
        );
    }

    #[test]
    fn levels_are_validated() {
        assert!(Level::new(0).is_err());
        assert!(Level::new(13).is_err());
        assert_eq!(Level::new(9).unwrap(), Level::HIGH);
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        let mut seed = 99_u32;
        for len in 0..400 {
            let data: Vec<u8> = (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as u8
                })
                .collect();
            let _ = decompress(&data, 1 << 16);
        }
    }
}
