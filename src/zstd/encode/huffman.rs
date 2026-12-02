//! Huffman-coded literals (RFC 8878 §4.2): optimal code lengths limited to
//! 11 bits, the tree description, and one- or four-stream encoding.

use alloc::{vec, vec::Vec};

use super::bits::BitWriter;
use super::fse::{self, State, Table};

/// RFC 8878 §4.2.1 limits codes to 11 bits; we never write more, though the
/// decoder accepts libzstd's 12.
const MAX_BITS: u32 = 11;

/// Optimal code lengths no longer than `limit`, by package-merge.
/// `counts` must have at least two non-zero entries.
///
/// Items are nodes in an arena: a leaf, or a package of two items. Only the
/// selected items are expanded, so the work is proportional to the lengths
/// produced, not to the alphabet times the limit.
fn lengths(counts: &[u32], limit: u32) -> Vec<u8> {
    enum Node {
        Leaf(usize),
        Package(usize, usize),
    }
    let mut leaves: Vec<(u64, usize)> = counts
        .iter()
        .enumerate()
        .filter(|&(_, &c)| c > 0)
        .map(|(s, &c)| (u64::from(c), s))
        .collect();
    leaves.sort_unstable();
    let n = leaves.len();
    let mut arena: Vec<Node> = leaves.iter().map(|&(_, s)| Node::Leaf(s)).collect();
    // Each list entry: (weight, arena index).
    let leaf_list: Vec<(u64, usize)> = leaves
        .iter()
        .enumerate()
        .map(|(i, &(w, _))| (w, i))
        .collect();
    let mut list = leaf_list.clone();
    for _ in 1..limit {
        let mut packages = Vec::with_capacity(list.len() / 2);
        for pair in list.chunks_exact(2) {
            if let [(wa, a), (wb, b)] = *pair {
                arena.push(Node::Package(a, b));
                packages.push((wa + wb, arena.len() - 1));
            }
        }
        let mut merged = Vec::with_capacity(n + packages.len());
        let (mut i, mut j) = (0, 0);
        while i < leaf_list.len() || j < packages.len() {
            let take_leaf = match (leaf_list.get(i), packages.get(j)) {
                (Some(l), Some(p)) => l.0 <= p.0,
                (Some(_), None) => true,
                _ => false,
            };
            if take_leaf {
                merged.extend(leaf_list.get(i).copied());
                i += 1;
            } else {
                merged.extend(packages.get(j).copied());
                j += 1;
            }
        }
        list = merged;
    }
    let mut out = vec![0_u8; counts.len()];
    let mut stack: Vec<usize> = list.iter().take(2 * n - 2).map(|&(_, node)| node).collect();
    while let Some(node) = stack.pop() {
        match arena.get(node) {
            Some(&Node::Leaf(symbol)) => {
                if let Some(len) = out.get_mut(symbol) {
                    *len += 1;
                }
            }
            Some(&Node::Package(a, b)) => {
                stack.push(a);
                stack.push(b);
            }
            None => {}
        }
    }
    out
}

/// A Huffman code for one block's literals.
#[derive(Debug)]
pub(crate) struct Code {
    /// `(code, length)` per symbol.
    codes: Vec<(u32, u8)>,
    /// The serialized tree description.
    description: Vec<u8>,
}

impl Code {
    /// Build a code for `literals`, or `None` when the format cannot describe
    /// one (one distinct symbol, or weights too costly to describe).
    pub(crate) fn new(literals: &[u8]) -> Option<Self> {
        let mut counts = vec![0_u32; 256];
        for &b in literals {
            if let Some(c) = counts.get_mut(usize::from(b)) {
                *c += 1;
            }
        }
        if counts.iter().filter(|&&c| c > 0).count() < 2 {
            return None;
        }
        let last = counts.iter().rposition(|&c| c > 0)?;
        let counts = counts.get(..=last)?;
        let lens = lengths(counts, MAX_BITS);
        let max_bits = u32::from(*lens.iter().max()?);
        let weights: Vec<u8> = lens
            .iter()
            .map(|&l| {
                if l == 0 {
                    0
                } else {
                    (max_bits + 1 - u32::from(l)) as u8
                }
            })
            .collect();

        // Codes in the decoder's order: by weight, then by symbol.
        let mut start = [0_u32; MAX_BITS as usize + 2];
        let mut position = 0;
        for weight in 1..=max_bits as usize {
            if let Some(slot) = start.get_mut(weight) {
                *slot = position;
            }
            let count = weights
                .iter()
                .filter(|&&w| usize::from(w) == weight)
                .count() as u32;
            position += count << (weight - 1);
        }
        let mut codes = vec![(0_u32, 0_u8); weights.len()];
        for (symbol, &weight) in weights.iter().enumerate() {
            if weight == 0 {
                continue;
            }
            let length = lens.get(symbol).copied().unwrap_or(0);
            if let (Some(at), Some(code)) =
                (start.get_mut(usize::from(weight)), codes.get_mut(symbol))
            {
                *code = (*at >> (max_bits - u32::from(length)), length);
                *at += 1 << (weight - 1);
            }
        }
        let description = describe(weights.get(..last)?)?;
        Some(Self { codes, description })
    }

    pub(crate) fn description(&self) -> &[u8] {
        &self.description
    }

    /// One backward stream holding `literals`, first symbol on top.
    pub(crate) fn stream(&self, literals: &[u8]) -> Vec<u8> {
        let mut writer = BitWriter::new();
        for &b in literals.iter().rev() {
            let (code, length) = self.codes.get(usize::from(b)).copied().unwrap_or((0, 0));
            writer.add(u64::from(code), u32::from(length));
        }
        writer.finish_backward()
    }

    /// The four-stream form: a jump table, then the streams (§3.1.1.3.1.6).
    /// `None` if a stream is too large for its 16-bit size.
    pub(crate) fn four_streams(&self, literals: &[u8]) -> Option<Vec<u8>> {
        let segment = literals.len().div_ceil(4);
        let streams: Vec<Vec<u8>> = literals
            .chunks(segment.max(1))
            .map(|c| self.stream(c))
            .collect();
        if streams.len() != 4 {
            return None;
        }
        let mut out = Vec::new();
        for stream in streams.iter().take(3) {
            out.extend_from_slice(&u16::try_from(stream.len()).ok()?.to_le_bytes());
        }
        for stream in &streams {
            out.extend_from_slice(stream);
        }
        Some(out)
    }
}

/// The tree description for `weights` (all but the last symbol's).
fn describe(weights: &[u8]) -> Option<Vec<u8>> {
    if weights.len() <= 128 {
        // Direct: 4 bits each, after a header of 127 + count.
        let mut out = vec![127 + weights.len() as u8];
        for pair in weights.chunks(2) {
            let high = pair.first().copied().unwrap_or(0);
            let low = pair.get(1).copied().unwrap_or(0);
            out.push(high << 4 | low);
        }
        return Some(out);
    }
    // FSE-compressed: two interleaved states over one table (§4.2.1.2).
    let mut counts = vec![0_u32; MAX_BITS as usize + 1];
    for &w in weights {
        if let Some(c) = counts.get_mut(usize::from(w)) {
            *c += 1;
        }
    }
    let used = counts.iter().rposition(|&c| c > 0)?;
    let counts = counts.get(..=used)?;
    // One weight value throughout leaves the stream with nothing to mark
    // its end; libzstd gives up on Huffman here too.
    if counts.iter().filter(|&&c| c > 0).count() < 2 {
        return None;
    }
    let log = fse::table_log(weights.len() as u32, used, 6);
    let norm = fse::normalize(counts, log);
    let table = Table::new(&norm, log);
    let mut header = BitWriter::new();
    fse::write_counts(&mut header, &norm, log);
    let mut out = header.finish_forward();

    // As libzstd's `FSE_compress_usingCTable`, so the decoder's alternation
    // ends on the right state.
    let mut writer = BitWriter::new();
    let mut rest = weights;
    let (mut first, mut second);
    if rest.len() % 2 == 1 {
        let (&a, r) = rest.split_last()?;
        let (&b, r) = r.split_last()?;
        let (&c, r) = r.split_last()?;
        first = State::new(&table, a);
        second = State::new(&table, b);
        first.encode(&mut writer, &table, c);
        rest = r;
    } else {
        let (&a, r) = rest.split_last()?;
        let (&b, r) = r.split_last()?;
        second = State::new(&table, a);
        first = State::new(&table, b);
        rest = r;
    }
    while let Some((&a, r)) = rest.split_last() {
        let (&b, r) = r.split_last()?;
        second.encode(&mut writer, &table, a);
        first.encode(&mut writer, &table, b);
        rest = r;
    }
    second.flush(&mut writer, &table);
    first.flush(&mut writer, &table);
    out.extend(writer.finish_backward());
    // The header byte holds the compressed size, below 128.
    let size = u8::try_from(out.len()).ok().filter(|&s| s < 128)?;
    // The decoder finds the end of the weights by running out of bits, which
    // a high-probability weight can defeat. Use the description only if the
    // decoder reads back exactly these weights.
    if crate::zstd::huffman::fse_weights(&out).ok()? != weights {
        return None;
    }
    out.insert(0, size);
    Some(out)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values"
)]
mod tests {
    use super::*;
    use crate::zstd::huffman::Table as DecodeTable;

    #[test]
    fn package_merge_respects_the_limit_and_kraft() {
        // Fibonacci counts force a deep unlimited tree.
        let mut counts = vec![1_u32, 1];
        while counts.len() < 30 {
            let n = counts.len();
            counts.push(counts[n - 1] + counts[n - 2]);
        }
        for limit in [5, 8, 11] {
            let lens = lengths(&counts, limit);
            assert!(lens.iter().all(|&l| l >= 1 && u32::from(l) <= limit));
            let kraft: u64 = lens.iter().map(|&l| 1_u64 << (limit - u32::from(l))).sum();
            assert_eq!(kraft, 1 << limit, "a complete code at limit {limit}");
        }
        assert_eq!(lengths(&[3, 0, 5], 11), [1, 0, 1]);
    }

    fn round_trip(literals: &[u8]) {
        let code = Code::new(literals).unwrap();
        let (table, used) = DecodeTable::read(code.description()).unwrap();
        assert_eq!(used, code.description().len());
        let mut out = Vec::new();
        table
            .decode(&code.stream(literals), false, literals.len(), &mut out)
            .unwrap();
        assert_eq!(out, literals);
        if literals.len() >= 8 {
            let mut out = Vec::new();
            table
                .decode(
                    &code.four_streams(literals).unwrap(),
                    true,
                    literals.len(),
                    &mut out,
                )
                .unwrap();
            assert_eq!(out, literals);
        }
    }

    #[test]
    fn codes_decode_with_the_decoders_table() {
        round_trip(b"ab");
        round_trip(b"abracadabra, abracadabra");
        // Direct weights (≤ 128 described) and FSE-compressed weights (more).
        round_trip(
            &(0..5000_u32)
                .map(|i| (i * i % 97) as u8)
                .collect::<Vec<_>>(),
        );
        // 200 symbols with near-equal counts: varied lengths, FSE weights.
        round_trip(
            &(0..20_000_u32)
                .map(|i| ((i.wrapping_mul(2_654_435_761) >> 24) % 200) as u8)
                .collect::<Vec<_>>(),
        );
        let skewed: Vec<u8> = (0..30_000_u32)
            .map(|i| if i % 3 == 0 { (i % 251) as u8 } else { b'e' })
            .collect();
        round_trip(&skewed);
    }

    #[test]
    fn indescribable_codes_are_refused() {
        assert!(Code::new(b"aaaa").is_none());
        assert!(Code::new(b"").is_none());
        // All 256 values equally often: every weight is the same, which FSE
        // cannot describe and 4-bit nibbles cannot hold.
        let flat: Vec<u8> = (0..25_600_u32).map(|i| i as u8).collect();
        assert!(Code::new(&flat).is_none());
    }
}
