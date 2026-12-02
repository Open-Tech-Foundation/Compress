//! LZ77 match finding over hash chains, with repeat-offset checks and lazy
//! evaluation, producing Zstandard sequences.

use alloc::{vec, vec::Vec};

use crate::zstd::sequences::resolve_offset;

/// Matches shorter than this are not worth a sequence.
const MIN_MATCH: usize = 4;

/// Search settings for a level.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Params {
    pub(crate) window_log: u8,
    pub(crate) hash_log: u8,
    pub(crate) chain_log: u8,
    /// Candidates examined per position.
    pub(crate) depth: u32,
    /// Whether to look one position ahead for a better match.
    pub(crate) lazy: bool,
    /// Stop searching once a match is at least this long.
    pub(crate) good_enough: usize,
}

impl Params {
    /// Shrink the window and tables to what `size` bytes of input can use,
    /// as libzstd does when it knows the size: a small input should not
    /// allocate tables for a 128 MiB window.
    pub(crate) fn for_size(mut self, size: usize) -> Self {
        let needed = (usize::BITS - size.saturating_sub(1).leading_zeros()).max(10) as u8;
        self.window_log = self.window_log.min(needed);
        self.chain_log = self.chain_log.min(self.window_log);
        self.hash_log = self.hash_log.min(self.window_log + 1);
        self
    }
}

/// One sequence, with the offset already in its coded form (§3.1.1.5).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sequence {
    pub(crate) literals: u32,
    pub(crate) offset_value: u32,
    pub(crate) length: u32,
}

/// Hash chains over a buffer whose positions are offsets into it.
#[derive(Debug)]
pub(crate) struct Matcher {
    params: Params,
    /// Most recent position (+1) for each hash; 0 is empty.
    head: Vec<u32>,
    /// The previous position (+1) with the same hash, by position.
    chain: Vec<u32>,
    /// Positions below this have been inserted.
    inserted: usize,
}

fn read4(data: &[u8], at: usize) -> u32 {
    match data.get(at..at + 4) {
        Some(&[a, b, c, d]) => u32::from_le_bytes([a, b, c, d]),
        _ => 0,
    }
}

/// How many bytes match at `a` and `b`, up to `limit` (exclusive end of `a`),
/// compared eight at a time.
fn common(data: &[u8], a: usize, b: usize, limit: usize) -> usize {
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

impl Matcher {
    pub(crate) fn new(params: Params) -> Self {
        Self {
            params,
            head: vec![0; 1 << params.hash_log],
            chain: vec![0; 1 << params.chain_log],
            inserted: 0,
        }
    }

    fn hash(&self, data: &[u8], at: usize) -> usize {
        (read4(data, at).wrapping_mul(2_654_435_761) >> (32 - u32::from(self.params.hash_log)))
            as usize
    }

    /// Insert every position before `end` (that has four bytes) not yet in.
    fn insert_to(&mut self, data: &[u8], end: usize) {
        let mask = self.chain.len() - 1;
        while self.inserted < end && self.inserted + 4 <= data.len() {
            let at = self.inserted;
            let h = self.hash(data, at);
            if let (Some(head), Some(link)) = (self.head.get_mut(h), self.chain.get_mut(at & mask))
            {
                *link = *head;
                *head = at as u32 + 1;
            }
            self.inserted += 1;
        }
    }

    /// Make `data[..end]` (within the window) available for matching
    /// without tokenizing it: history the encoder already coded otherwise.
    pub(crate) fn index(&mut self, data: &[u8], end: usize) {
        let window = 1_usize << self.params.window_log;
        self.inserted = self.inserted.max(end.saturating_sub(window));
        self.insert_to(data, end.min(data.len().saturating_sub(3)));
    }

    /// The best match at `at`, not reaching past `limit`: (length, offset).
    fn best(
        &mut self,
        data: &[u8],
        at: usize,
        limit: usize,
        repeats: &[u32; 3],
    ) -> Option<(usize, usize)> {
        self.insert_to(data, at);
        let window = 1_usize << self.params.window_log;
        let mut best: Option<(usize, usize)> = None;
        // Repeat offsets first: cheap to code, and often right.
        for &rep in repeats {
            let rep = rep as usize;
            if rep == 0 || rep > at || rep > window {
                continue;
            }
            let len = common(data, at, at - rep, limit);
            if len >= MIN_MATCH && best.is_none_or(|(l, _)| len > l) {
                best = Some((len, rep));
            }
        }
        if best.is_some_and(|(l, _)| l >= self.params.good_enough) {
            return best;
        }
        let mask = self.chain.len() - 1;
        let lowest = at.saturating_sub(window.min(self.chain.len()));
        let mut candidate = self.head.get(self.hash(data, at)).copied().unwrap_or(0) as usize;
        let mut depth = self.params.depth;
        while candidate > 0 && depth > 0 {
            let position = candidate - 1;
            if position < lowest || position >= at {
                break;
            }
            let len = common(data, at, position, limit);
            if len >= MIN_MATCH
                && best.is_none_or(|(l, o)| len > l || (len == l && at - position < o))
            {
                best = Some((len, at - position));
                if len >= self.params.good_enough {
                    break;
                }
            }
            candidate = self.chain.get(position & mask).copied().unwrap_or(0) as usize;
            depth -= 1;
        }
        best
    }

    /// Tokenize `data[start..end]`, given that `data[..start]` is history,
    /// into `out`; returns where the trailing literals begin.
    pub(crate) fn sequences(
        &mut self,
        data: &[u8],
        start: usize,
        end: usize,
        repeats: &mut [u32; 3],
        out: &mut Vec<Sequence>,
    ) -> usize {
        out.clear();
        // Positions before the block that were never inserted (raw history
        // from before this matcher) are added as reachable history.
        if self.inserted < start.saturating_sub(1 << self.params.window_log) {
            self.inserted = start.saturating_sub(1 << self.params.window_log);
        }
        let mut anchor = start;
        let mut at = start;
        let mut misses = 0_usize;
        while at + MIN_MATCH <= end {
            let Some((mut len, mut offset)) = self.best(data, at, end, repeats) else {
                misses += 1;
                // Skip faster through data that does not compress.
                at += 1 + (misses >> 6);
                continue;
            };
            misses = 0;
            if self.params.lazy && at + 1 + MIN_MATCH <= end {
                if let Some((next_len, next_offset)) = self.best(data, at + 1, end, repeats) {
                    let gain = |l: usize, o: usize| {
                        4 * l as i64 - i64::from(usize::BITS - o.leading_zeros())
                    };
                    if gain(next_len, next_offset) > gain(len, offset) + 4 {
                        at += 1;
                        len = next_len;
                        offset = next_offset;
                    }
                }
            }
            // Extend backward over literals that also match.
            while at > anchor && offset < at && data.get(at - 1) == data.get(at - 1 - offset) {
                at -= 1;
                len += 1;
            }
            let literals = (at - anchor) as u32;
            let value = offset_value(offset as u32, literals, repeats);
            let _ = resolve_offset(value, literals, repeats);
            out.push(Sequence {
                literals,
                offset_value: value,
                length: len as u32,
            });
            at += len;
            anchor = at;
        }
        self.insert_to(data, end.min(data.len().saturating_sub(3)));
        anchor
    }
}

/// The coded offset for a match at `offset` after `literals` literals
/// (§3.1.1.5), preferring a repeat code.
fn offset_value(offset: u32, literals: u32, repeats: &[u32; 3]) -> u32 {
    if literals > 0 {
        if offset == repeats[0] {
            return 1;
        }
        if offset == repeats[1] {
            return 2;
        }
        if offset == repeats[2] {
            return 3;
        }
    } else {
        if offset == repeats[1] {
            return 1;
        }
        if offset == repeats[2] {
            return 2;
        }
        if offset + 1 == repeats[0] {
            return 3;
        }
    }
    offset + 3
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values"
)]
mod tests {
    use super::*;

    fn params() -> Params {
        Params {
            window_log: 17,
            hash_log: 12,
            chain_log: 12,
            depth: 16,
            lazy: true,
            good_enough: 64,
        }
    }

    /// Replay sequences as the decoder would.
    fn replay(
        data: &[u8],
        start: usize,
        sequences: &[Sequence],
        tail: usize,
        end: usize,
    ) -> Vec<u8> {
        let mut out = data[..start].to_vec();
        let mut repeats = [1, 4, 8];
        let mut at = start;
        for s in sequences {
            out.extend_from_slice(&data[at..at + s.literals as usize]);
            at += s.literals as usize;
            let offset = resolve_offset(s.offset_value, s.literals, &mut repeats).unwrap() as usize;
            for _ in 0..s.length {
                out.push(out[out.len() - offset]);
            }
            at += s.length as usize;
        }
        assert_eq!(at, tail);
        out.extend_from_slice(&data[tail..end]);
        out
    }

    #[test]
    fn sequences_reproduce_the_input() {
        let text = b"one two three, one two three; one two three! four five, four five.".repeat(30);
        let mut noise: Vec<u8> = (0..3000_u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        noise.extend_from_slice(&text);
        for data in [text, noise, vec![7; 5000], b"abc".to_vec()] {
            for split in [0, data.len() / 3] {
                let mut matcher = Matcher::new(params());
                let mut repeats = [1, 4, 8];
                let mut out = Vec::new();
                // History before `split` is matched against but not coded.
                let tail = matcher.sequences(&data, split, data.len(), &mut repeats, &mut out);
                let got = replay(&data, split, &out, tail, data.len());
                assert_eq!(got, data);
            }
        }
    }

    #[test]
    fn common_counts_matching_bytes() {
        let data = b"abcdefghijklmnopqrstuvwxyz--abcdefghijklmnopqrstuvwxyz++";
        assert_eq!(common(data, 28, 0, data.len()), 26);
        assert_eq!(common(data, 28, 0, 40), 12, "stops at the limit");
        assert_eq!(common(data, 1, 0, data.len()), 0);
        let run = [7_u8; 100];
        assert_eq!(common(&run, 1, 0, 100), 99, "overlapping");
    }

    #[test]
    fn repeats_are_coded_as_repeats() {
        let mut r = [10, 20, 30];
        assert_eq!(offset_value(10, 5, &r), 1);
        assert_eq!(offset_value(20, 5, &r), 2);
        assert_eq!(offset_value(30, 5, &r), 3);
        assert_eq!(offset_value(20, 0, &r), 1);
        assert_eq!(offset_value(30, 0, &r), 2);
        assert_eq!(offset_value(9, 0, &r), 3);
        assert_eq!(
            offset_value(10, 0, &r),
            13,
            "rep 1 has no code after no literals"
        );
        assert_eq!(offset_value(99, 1, &r), 102);
        r = [1, 4, 8];
        assert_eq!(
            resolve_offset(offset_value(4, 0, &r), 0, &mut r).unwrap(),
            4
        );
    }
}
