//! Optimal prefix-code lengths with a length limit, for
//! the encoders that build their own codes (deflate, Zstandard literals).

use alloc::{vec, vec::Vec};

/// Optimal code lengths no longer than `limit`. `counts` must have at least
/// two non-zero entries.
///
/// Huffman's own algorithm gives them unless its longest code passes the
/// limit, which is rare; only then is package-merge, which costs far more,
/// worth running.
pub(crate) fn lengths(counts: &[u32], limit: u32) -> Vec<u8> {
    // One word each, count above symbol, sorts faster than a pair.
    let mut leaves: Vec<u64> = counts
        .iter()
        .enumerate()
        .filter(|&(_, &c)| c > 0)
        .map(|(s, &c)| u64::from(c) << 16 | s as u64)
        .collect();
    leaves.sort_unstable();
    huffman(counts.len(), &leaves, limit).unwrap_or_else(|| package_merge(counts, limit))
}

/// Huffman's algorithm over `leaves`, each a count above a 16-bit symbol, in
/// increasing order, or `None` if a code is longer than `limit`.
///
/// Merged nodes are made in increasing weight, so the two lightest nodes are
/// always at the front of the leaves or of the merged ones. Of equals the
/// leaf goes first, which keeps the longest code as short as it can be.
fn huffman(symbols: usize, leaves: &[u64], limit: u32) -> Option<Vec<u8>> {
    let merges = leaves.len().checked_sub(1)?;
    let mut weights: Vec<u64> = Vec::with_capacity(merges);
    // Which merge took each leaf, and each earlier merge.
    let mut leaf_parents = vec![0_u16; leaves.len()];
    let mut parents = vec![0_u16; merges];
    let (mut leaf, mut merged) = (0, 0);
    for parent in 0..merges {
        let mut weight = 0;
        for _ in 0..2 {
            let light = leaves.get(leaf).map(|&packed| packed >> 16);
            let made = weights.get(merged).copied();
            let slot = match (light, made) {
                (Some(a), b) if b.is_none_or(|b| a <= b) => {
                    weight += a;
                    leaf += 1;
                    leaf_parents.get_mut(leaf - 1)
                }
                (_, b) => {
                    weight += b?;
                    merged += 1;
                    parents.get_mut(merged - 1)
                }
            };
            *slot? = parent as u16;
        }
        weights.push(weight);
    }
    // Depths from the root, the last merge, down: a parent comes later.
    let mut depths = vec![0_u8; merges];
    for i in (0..merges.saturating_sub(1)).rev() {
        let depth = depths.get(usize::from(*parents.get(i)?)).copied()?;
        *depths.get_mut(i)? = depth.saturating_add(1);
    }
    let mut out = vec![0_u8; symbols];
    for (&packed, &parent) in leaves.iter().zip(&leaf_parents) {
        let depth = depths.get(usize::from(parent)).copied()?.saturating_add(1);
        if u32::from(depth) > limit {
            return None;
        }
        *out.get_mut((packed & 0xFFFF) as usize)? = depth;
    }
    Some(out)
}

/// Optimal code lengths no longer than `limit`, by package-merge.
///
/// Items are nodes in an arena: a leaf, or a package of two items. Only the
/// selected items are expanded, so the work is proportional to the lengths
/// produced, not to the alphabet times the limit.
fn package_merge(counts: &[u32], limit: u32) -> Vec<u8> {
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

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values"
)]
mod tests {
    use super::*;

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

    /// Where Huffman's algorithm meets the limit, its code costs exactly
    /// what package-merge's does.
    #[test]
    fn both_algorithms_cost_the_same() {
        let mut state = 0x2545_F491_u32;
        let mut huffmans = 0;
        for round in 0..2_000_u32 {
            let symbols = 2 + round as usize % 285;
            let counts: Vec<u32> = (0..symbols)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    // From even to very skewed, with ties and gaps.
                    (state >> 16) >> (state % (1 + round % 17))
                })
                .collect();
            let used = counts.iter().filter(|&&c| c > 0).count();
            if used < 2 {
                continue;
            }
            for limit in [9, 11, 15] {
                if used > 1 << limit {
                    continue;
                }
                let cost = |lens: &[u8]| -> u64 {
                    let pairs = counts.iter().zip(lens);
                    pairs.map(|(&c, &l)| u64::from(c) * u64::from(l)).sum()
                };
                let best = package_merge(&counts, limit);
                let ours = lengths(&counts, limit);
                assert_eq!(cost(&ours), cost(&best), "{counts:?} at {limit}");
                let kraft: u64 = ours
                    .iter()
                    .filter(|&&l| l > 0)
                    .map(|&l| 1 << (limit - u32::from(l)))
                    .sum();
                assert_eq!(kraft, 1 << limit);
                let mut leaves: Vec<u64> = Vec::new();
                for (s, &c) in counts.iter().enumerate().filter(|&(_, &c)| c > 0) {
                    leaves.push(u64::from(c) << 16 | s as u64);
                }
                leaves.sort_unstable();
                huffmans += u32::from(huffman(symbols, &leaves, limit).is_some());
            }
        }
        assert!(huffmans > 1_000, "only {huffmans} went Huffman's way");
    }
}
