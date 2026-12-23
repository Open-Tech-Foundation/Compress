//! The LZ77 parse behind the encoder: hash chains over the 32 KiB window,
//! and the strategies that choose among the matches they find.

use alloc::{boxed::Box, vec, vec::Vec};
use core::ops::Range;

use super::encode::Level;

/// The largest back-reference DEFLATE can express.
pub(super) const MAX_MATCH: usize = 258;
/// The shortest back-reference DEFLATE can express.
pub(super) const MIN_MATCH: usize = 3;
/// The sliding window size.
pub(super) const WINDOW: usize = 32768;

const HASH4_BITS: u32 = 15;
const BUCKET_BITS: u32 = 15;
const HASH3_BITS: u32 = 14;

/// One symbol of the LZ77 parse, a literal byte or a match, in four bytes:
/// the distance above the length, or 0 above the literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Token(u32);

impl Token {
    #[inline(always)]
    pub(super) const fn literal(byte: u8) -> Self {
        Self(byte as u32)
    }

    #[inline(always)]
    pub(super) const fn matched(length: usize, distance: usize) -> Self {
        Self((distance as u32) << 16 | length as u32)
    }

    /// How far back a match reaches; 0 for a literal.
    #[inline(always)]
    pub(super) const fn distance(self) -> usize {
        (self.0 >> 16) as usize
    }

    /// A match's length, or a literal's byte.
    #[inline(always)]
    pub(super) const fn value(self) -> usize {
        (self.0 & 0xFFFF) as usize
    }
}

/// How a level from 3 up searches.
#[derive(Debug, Clone, Copy)]
struct Effort {
    /// Chain positions inspected per search.
    depth: u32,
    /// A match this long is taken without waiting for a better one.
    enough: usize,
    /// Whether a match also waits on the position after next.
    farther: bool,
}

impl Effort {
    const fn of(level: Level) -> Self {
        let (depth, enough, farther) = match level.get() {
            0..=3 => (7, 32, false),
            4 => (12, 32, false),
            5 => (24, 64, false),
            6 => (64, 128, false),
            7 => (100, MAX_MATCH, true),
            8 => (200, MAX_MATCH, true),
            _ => (400, MAX_MATCH, true),
        };
        Self {
            depth,
            enough,
            farther,
        }
    }
}

#[inline(always)]
fn load32(data: &[u8], at: usize) -> u32 {
    match data.get(at..).and_then(|d| d.first_chunk::<4>()) {
        Some(bytes) => u32::from_le_bytes(*bytes),
        None => 0,
    }
}

#[inline(always)]
fn load64(data: &[u8], at: usize) -> Option<u64> {
    data.get(at..)?
        .first_chunk::<8>()
        .map(|b| u64::from_le_bytes(*b))
}

/// How many bytes match at `a` and `b` (`b > a`), of which the first four are
/// known to, up to `limit`, which is inside `data` at `b`.
#[inline(always)]
fn match_length(data: &[u8], a: usize, b: usize, limit: usize) -> usize {
    let mut n = 4;
    if let (Some(x), Some(y)) = (load64(data, a + n), load64(data, b + n)) {
        let diff = x ^ y;
        if diff != 0 {
            return (n + (diff.trailing_zeros() / 8) as usize).min(limit);
        }
        n += 8;
    }
    long_match(data, a, b, n, limit)
}

/// [`match_length`] past the first `n` bytes. Out of line, so the loops that
/// call it keep their values in registers.
#[inline(never)]
fn long_match(data: &[u8], a: usize, b: usize, mut n: usize, limit: usize) -> usize {
    let x = data.get(a..a + limit).unwrap_or(&[]);
    let y = data.get(b..b + limit).unwrap_or(&[]);
    let differ = |at: usize| match (chunk::<16>(x, at), chunk::<16>(y, at)) {
        (Some(p), Some(q)) => u128::from_le_bytes(*p) ^ u128::from_le_bytes(*q),
        _ => 0,
    };
    while n + 16 <= limit {
        let diff = differ(n);
        if diff != 0 {
            return n + (diff.trailing_zeros() / 8) as usize;
        }
        n += 16;
    }
    if limit >= 16 {
        // The last sixteen bytes, some of them known to match already.
        let diff = differ(limit - 16);
        return limit - 16 + (diff.trailing_zeros() / 8) as usize;
    }
    while n < limit && x.get(n) == y.get(n) {
        n += 1;
    }
    n.min(limit)
}

#[inline(always)]
fn chunk<const N: usize>(data: &[u8], at: usize) -> Option<&[u8; N]> {
    data.get(at..)?.first_chunk::<N>()
}

/// Hash chains over the window. Matches of four bytes and more are found
/// through chains of the positions whose next four bytes hash alike, and
/// matches of three through the latest position alone, since one farther
/// back seldom costs less than its three literals. Memory is fixed whatever
/// the input's length.
///
/// Positions are kept modulo 2^32 and used as distances back from the
/// current one, so an entry never set, or from before the window, is simply
/// too far away. Whatever a distance leads to is compared byte by byte with
/// the data, so a wrong one could not produce a wrong match.
struct Chains {
    head4: Box<[u32; 1 << HASH4_BITS]>,
    head3: Box<[u32; 1 << HASH3_BITS]>,
    /// Per position, modulo the window, how far back the previous one with
    /// the same hash is; 0 for none within the window.
    chain: Box<[u16; WINDOW]>,
    /// The first position not yet inserted.
    next: usize,
    /// The farthest a match may reach back: under [`WINDOW`].
    reach: usize,
}

/// An entry for no position: 2^31 from the first ones.
const NOWHERE: u32 = 1 << 31;

fn table<T: Clone, const N: usize>(value: T) -> Box<[T; N]> {
    match vec![value.clone(); N].into_boxed_slice().try_into() {
        Ok(table) => table,
        // The length is right by construction.
        Err(_) => Box::new(core::array::from_fn(|_| value.clone())),
    }
}

impl Chains {
    fn new(window: usize) -> Self {
        Self {
            head4: table(NOWHERE),
            head3: table(NOWHERE),
            chain: table(0),
            next: 0,
            reach: window - 1,
        }
    }

    /// Forget the first `by` positions, a multiple of [`WINDOW`], as the
    /// data they index is dropped from the front: every position moves down
    /// by `by`, which leaves distances between them as they were.
    fn rebase(&mut self, by: usize) {
        for entry in self.head4.iter_mut().chain(self.head3.iter_mut()) {
            *entry = entry.wrapping_sub(by as u32);
        }
        self.next = self.next.saturating_sub(by);
    }

    /// Insert `at`, whose next four bytes are `word`; return how far back
    /// the latest positions with the same four and three bytes' hashes are.
    #[inline(always)]
    fn insert(&mut self, at: usize, word: u32) -> (usize, usize) {
        let hash4 = (word.wrapping_mul(0x9E37_79B1) >> (32 - HASH4_BITS)) as usize;
        let hash3 = ((word << 8).wrapping_mul(0x9E37_79B1) >> (32 - HASH3_BITS)) as usize;
        let (mut far4, mut far3) = (0, 0);
        if let Some(slot) = self.head4.get_mut(hash4) {
            far4 = (at as u32).wrapping_sub(*slot) as usize;
            *slot = at as u32;
        }
        if let Some(slot) = self.head3.get_mut(hash3) {
            far3 = (at as u32).wrapping_sub(*slot) as usize;
            *slot = at as u32;
        }
        if let Some(link) = self.chain.get_mut(at % WINDOW) {
            *link = if far4 < WINDOW { far4 as u16 } else { 0 };
        }
        (far4, far3)
    }

    /// Insert every position before `end` not yet inserted.
    #[inline(always)]
    fn insert_to(&mut self, data: &[u8], end: usize) {
        let last = end.min((data.len() + 1).saturating_sub(4));
        for at in self.next..last {
            self.insert(at, load32(data, at));
        }
        self.next = self.next.max(end);
    }

    /// The longest match at `at` longer than `than`, as (length, distance);
    /// length 0 for none. `at` must be the next position to insert, or past
    /// it, and is inserted.
    #[inline(always)]
    fn find(&mut self, data: &[u8], at: usize, than: usize, depth: u32) -> (usize, usize) {
        self.insert_to(data, at);
        let limit = data.len().saturating_sub(at).min(MAX_MATCH);
        if limit < 4 {
            return (0, 0);
        }
        self.next = at + 1;
        let word = load32(data, at);
        let (mut far, far3) = self.insert(at, word);
        let reach = self.reach.min(at);
        let (mut best, mut distance) = (than, 0);
        if best < MIN_MATCH
            && far3.wrapping_sub(1) < reach.min(FAR_THREE)
            && (load32(data, at - far3) ^ word) << 8 == 0
        {
            best = MIN_MATCH;
            distance = far3;
        }
        // Only a candidate that matches the four bytes ending one past the
        // best match so far can beat it.
        let mut end = best.max(MIN_MATCH) - 3;
        let mut tail = load32(data, at + end);
        let mut tries = depth;
        while far.wrapping_sub(1) < reach {
            let from = at - far;
            if load32(data, from + end) == tail && load32(data, from) == word {
                let length = match_length(data, from, at, limit);
                if length > best {
                    best = length;
                    distance = far;
                    if best >= limit {
                        break;
                    }
                    end = best - 3;
                    tail = load32(data, at + end);
                }
            }
            tries -= 1;
            if tries == 0 {
                break;
            }
            let link = self.chain.get(from % WINDOW).copied().unwrap_or(0);
            if link == 0 {
                break;
            }
            far += usize::from(link);
        }
        if distance == 0 {
            (0, 0)
        } else {
            (best, distance)
        }
    }
}

/// Past this distance a match of three seldom saves anything over its
/// literals.
const FAR_THREE: usize = 256;

/// The matcher of levels 1 and 2: the last two positions of each hash of four
/// bytes, side by side, and no chains to follow.
///
/// Positions are kept modulo 2^16, which halves the table and keeps it in a
/// core's own cache. An entry never set, or older than 2^16, gives some
/// distance or other, and what is there matches or it does not.
struct Buckets {
    /// The latest position in the low half.
    recent: Box<[u32; 1 << BUCKET_BITS]>,
    /// The farthest a match may reach back: under [`WINDOW`].
    reach: usize,
    /// Level 2: insert every position, and let a match wait for a better one
    /// at the next.
    thorough: bool,
}

/// How far back from `at` the position `entry` was kept for is.
#[inline(always)]
fn far(at: usize, entry: u16) -> usize {
    usize::from((at as u16).wrapping_sub(entry))
}

impl Buckets {
    /// Insert `at`, whose next four bytes are `word`; return the last two
    /// positions with the same hash, latest first.
    #[inline(always)]
    fn insert(&mut self, at: usize, word: u32) -> u32 {
        let hash = (word.wrapping_mul(0x9E37_79B1) >> (32 - BUCKET_BITS)) as usize;
        match self.recent.get_mut(hash) {
            Some(bucket) => {
                let was = *bucket;
                *bucket = was << 16 | (at & 0xFFFF) as u32;
                was
            }
            None => 0,
        }
    }

    /// The longer match at `at`, as (length, distance); length 0 for none.
    /// `at` is inserted. Eight bytes from `at` must be inside `data`.
    #[inline(always)]
    fn find(&mut self, data: &[u8], at: usize) -> (usize, usize) {
        let next = load64(data, at).unwrap_or(0);
        let bucket = self.insert(at, next as u32);
        let near = far(at, bucket as u16);
        let before = far(at, (bucket >> 16) as u16);
        // How many of the next eight bytes match. Which candidate does, and
        // for how long, is hard to predict, so nothing here branches on it.
        let same = |far: usize| {
            let there = load64(data, at.wrapping_sub(far)).unwrap_or(!next);
            let bytes = (there ^ next).trailing_zeros() / 8;
            if far.wrapping_sub(1) < self.reach {
                bytes
            } else {
                0
            }
        };
        // The longer, or of equals the nearer.
        let rank = |far: usize| same(far) << 16 | (0xFFFF - far as u32);
        let (a, b) = (rank(near), rank(before));
        let best = a.max(b);
        let length = (best >> 16) as usize;
        if length < 4 {
            return (0, 0);
        }
        if length < 8 {
            return (length, 0xFFFF - (best & 0xFFFF) as usize);
        }
        let limit = (data.len() - at).min(MAX_MATCH);
        let mut length = 0;
        let mut distance = near;
        if a >> 16 == 8 {
            length = long_match(data, at - near, at, 8, limit);
        }
        if b >> 16 == 8
            && length < 32.min(limit)
            && data.get(at - before + length) == data.get(at + length)
        {
            let other = long_match(data, at - before, at, 8, limit);
            if other > length {
                length = other;
                distance = before;
            }
        }
        (length, distance)
    }

    /// Insert the positions inside a match, `from..end`, but for the ones
    /// [`inside_from`] passes over.
    #[inline(always)]
    fn insert_match(&mut self, data: &[u8], from: usize, end: usize, distance: usize) {
        let from = inside_from(from, end, distance);
        // Few of a long match's positions are ever used: a repeat of it is
        // found from its start or, having begun before it, from its end.
        let mut tail = from;
        if !self.thorough && end.saturating_sub(from) > 16 {
            tail = end - 4;
            for i in (from..tail).step_by(8) {
                self.insert(i, load32(data, i));
            }
        }
        let words = data.get(tail..end + 3).unwrap_or(&[]).windows(4);
        for (i, word) in words.enumerate() {
            if let Some(&word) = word.first_chunk::<4>() {
                self.insert(tail + i, u32::from_le_bytes(word));
            }
        }
    }
}

/// The first of the positions `from..end` inside a match worth inserting.
///
/// In a run, a match overlapping its own source, positions a whole distance
/// apart look alike, so the last of each is all a later search needs, and
/// any more would crowd out what came before the run. Flat stretches of an
/// image are runs from end to end.
#[inline(always)]
fn inside_from(from: usize, end: usize, distance: usize) -> usize {
    if distance <= SHORT_PERIOD {
        end.saturating_sub(distance + 3).max(from)
    } else {
        from
    }
}

/// The longest period of a run whose inside is passed over: two RGBA pixels
/// of sixteen bits a channel.
const SHORT_PERIOD: usize = 16;

/// How far past a parse step's first position the step can read. Waiting
/// for a better match moves a step on only while each match is worth more
/// than the last by the measure of [`gain`], which has room for under 400
/// moves of a byte or two; the match it then looks for runs `MAX_MATCH`
/// past that. Parsing only positions this far from the end of what is
/// buffered makes a stream's parse the same as the one-shot parse of the
/// same input.
pub(super) const LOOKAHEAD: usize = 1024 + MAX_MATCH;

/// How much better a match of `next` is than one of `now`, each (length,
/// distance), roughly in quarters of a literal: four per byte covered, less
/// one per extra bit of distance.
#[inline(always)]
fn gain(next: (usize, usize), now: (usize, usize)) -> i32 {
    4 * (next.0 as i32 - now.0 as i32) + (next.1.leading_zeros() as i32)
        - (now.1.leading_zeros() as i32)
}

/// The LZ77 parse, resumable: compression runs it a block at a time, a
/// stream over what it has buffered so far.
pub(super) struct Parser {
    matcher: Matcher,
    /// The next position to parse.
    pub(super) at: usize,
}

/// What finds a parse's matches.
enum Matcher {
    Buckets(Buckets),
    Chains(Chains, Effort),
}

impl Parser {
    /// A parse at `level` whose matches reach back less than `window` bytes.
    pub(super) fn new(level: Level, window: usize) -> Self {
        let matcher = if level.get() <= 2 {
            Matcher::Buckets(Buckets {
                recent: table(0),
                reach: window - 1,
                thorough: level.get() == 2,
            })
        } else {
            Matcher::Chains(Chains::new(window), Effort::of(level))
        };
        Self { matcher, at: 0 }
    }

    /// Parse steps starting before `end`, appending to `tokens` until it
    /// holds at least `max_tokens`.
    pub(super) fn run(
        &mut self,
        data: &[u8],
        end: usize,
        tokens: &mut Vec<Token>,
        max_tokens: usize,
    ) {
        self.at = match &mut self.matcher {
            Matcher::Buckets(buckets) => greedy(buckets, data, self.at..end, tokens, max_tokens),
            Matcher::Chains(chains, effort) => {
                lazy(chains, *effort, data, self.at..end, tokens, max_tokens)
            }
        };
    }

    /// Drop the first `by` positions (a multiple of [`WINDOW`]) as the
    /// caller drops that much data from the front of its buffer.
    pub(super) fn rebase(&mut self, by: usize) {
        match &mut self.matcher {
            Matcher::Buckets(buckets) => {
                for bucket in buckets.recent.iter_mut() {
                    let latest = (*bucket as u16).wrapping_sub(by as u16);
                    let before = ((*bucket >> 16) as u16).wrapping_sub(by as u16);
                    *bucket = u32::from(before) << 16 | u32::from(latest);
                }
            }
            Matcher::Chains(chains, _) => chains.rebase(by),
        }
        self.at -= by;
    }
}

#[inline(always)]
fn literal(data: &[u8], at: usize) -> Token {
    Token::literal(data.get(at).copied().unwrap_or(0))
}

/// Take the longer match at each position in `span`, or at level 2 the one
/// after's if better; return the position after the last token.
#[inline(never)]
fn greedy(
    buckets: &mut Buckets,
    data: &[u8],
    span: Range<usize>,
    tokens: &mut Vec<Token>,
    max_tokens: usize,
) -> usize {
    let mut at = span.start;
    let start = tokens.len();
    // Room for them all beforehand, as growing the vector inside the loop
    // slows it: a step adds two at most, and covers a byte for each.
    let most = max_tokens.saturating_sub(start).min(span.len());
    tokens.resize(start + most + 1, Token::literal(0));
    let room = tokens.get_mut(start..).unwrap_or(&mut []);
    let mut count = 0;
    let mut push = |count: &mut usize, token| {
        if let Some(slot) = room.get_mut(*count) {
            *slot = token;
        }
        *count += 1;
    };
    // Where eight-byte loads still fit.
    let last = (data.len() + 1).saturating_sub(8);
    let end = span.end.min(last);
    while at < end && count < most {
        let mut now = buckets.find(data, at);
        if now.0 == 0 {
            push(&mut count, literal(data, at));
            at += 1;
            continue;
        }
        let mut inserted = at + 1;
        if buckets.thorough && now.0 < 32 && inserted < last {
            let next = buckets.find(data, inserted);
            if next.0 > 0 && gain(next, now) > 2 {
                push(&mut count, literal(data, at));
                at += 1;
                now = next;
            }
            inserted += 1;
        }
        push(&mut count, Token::matched(now.0, now.1));
        buckets.insert_match(data, inserted, (at + now.0).min(last), now.1);
        at += now.0;
    }
    while at < span.end && at >= last && count < most {
        push(&mut count, literal(data, at));
        at += 1;
    }
    tokens.truncate(start + count);
    at
}

/// Take the longest match at each position in `span`, unless the next
/// position, or at some levels the one after, starts a better one; return
/// the position after the last token.
fn lazy(
    chains: &mut Chains,
    Effort {
        depth,
        enough,
        farther,
    }: Effort,
    data: &[u8],
    span: Range<usize>,
    tokens: &mut Vec<Token>,
    max_tokens: usize,
) -> usize {
    let mut at = span.start;
    while at < span.end && tokens.len() < max_tokens {
        let mut now = chains.find(data, at, 0, depth);
        if now.0 == 0 {
            tokens.push(literal(data, at));
            at += 1;
            continue;
        }
        while now.0 < enough {
            let next = chains.find(data, at + 1, now.0 - 1, depth / 2);
            if next.0 > 0 && gain(next, now) > 2 {
                tokens.push(literal(data, at));
                at += 1;
                now = next;
                continue;
            }
            if !farther {
                break;
            }
            let next = chains.find(data, at + 2, now.0 - 1, depth / 4);
            if next.0 > 0 && gain(next, now) > 6 {
                tokens.push(literal(data, at));
                tokens.push(literal(data, at + 1));
                at += 2;
                now = next;
                continue;
            }
            break;
        }
        tokens.push(Token::matched(now.0, now.1));
        at += now.0;
    }
    at
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values and assert shapes directly"
)]
mod tests {
    use super::*;

    fn noise(len: usize, seed: u32) -> Vec<u8> {
        let mut state = seed | 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state >> 16) as u8
            })
            .collect()
    }

    /// What `tokens` stand for, checking that each is one deflate has.
    fn expand(tokens: &[Token], window: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for token in tokens {
            let distance = token.distance();
            if distance == 0 {
                out.push(u8::try_from(token.value()).unwrap());
                continue;
            }
            assert!((MIN_MATCH..=MAX_MATCH).contains(&token.value()));
            assert!(distance < window && distance <= out.len(), "{distance}");
            for _ in 0..token.value() {
                out.push(out[out.len() - distance]);
            }
        }
        out
    }

    fn inputs() -> Vec<Vec<u8>> {
        let mut all: Vec<Vec<u8>> = (0..20).map(|n| vec![7; n]).collect();
        all.extend((1..20).map(|n| b"abcab".repeat(n)));
        // Rows of an image: flat, then with detail, repeating every row.
        let mut rows = Vec::new();
        for y in 0..120_usize {
            rows.push(2);
            rows.extend(vec![0; 900 + y % 7]);
            rows.extend_from_slice(&noise(60, 9));
            rows.extend([1, 2, 3, 4].repeat(100));
        }
        all.push(rows);
        // Repeats just inside and beyond the window and the 2^16 that level
        // 1's positions wrap at.
        for gap in [32_700, 32_767, 32_768, 65_500, 65_536, 65_600] {
            let mut far = noise(300, 5);
            far.extend(noise(gap - 300, 77));
            far.extend(noise(300, 5));
            far.extend(noise(300, 5));
            all.push(far);
        }
        all
    }

    #[test]
    fn every_level_parses_to_tokens_of_the_input() {
        for (i, data) in inputs().iter().enumerate() {
            for level in 1..=9 {
                let mut parser = Parser::new(Level::new(level).unwrap(), WINDOW);
                let mut tokens = Vec::new();
                parser.run(data, data.len(), &mut tokens, usize::MAX);
                assert_eq!(parser.at, data.len());
                assert!(expand(&tokens, WINDOW) == *data, "{i} at level {level}");
            }
        }
    }

    /// A parse that stops for tokens or for input goes on as if it had not.
    #[test]
    fn a_parse_resumes_where_it_stopped() {
        for data in inputs().iter().skip(30) {
            for level in 1..=9 {
                let level = Level::new(level).unwrap();
                let mut whole = Vec::new();
                Parser::new(level, WINDOW).run(data, data.len(), &mut whole, usize::MAX);
                let mut parts = Vec::new();
                let mut parser = Parser::new(level, WINDOW);
                let mut end = 0;
                while parser.at < data.len() {
                    end = (end + 1000).min(data.len());
                    let most = parts.len() + 100;
                    parser.run(data, end, &mut parts, most);
                }
                assert!(whole == parts, "level {level:?}");
            }
        }
    }

    #[test]
    fn matches_are_as_long_as_they_are() {
        for limit in 4..=MAX_MATCH {
            for same in (4..=limit).step_by(1 + limit / 40) {
                // `b` repeats `a` for `same` bytes; the data ends at `limit`.
                let mut data = noise(limit, 3);
                let mut again = data.clone();
                if same < limit {
                    again[same] ^= 0x40;
                }
                data.extend_from_slice(&again);
                assert_eq!(match_length(&data, 0, limit, limit), same);
                assert_eq!(long_match(&data, 0, limit, 4, limit), same);
            }
        }
    }
}
