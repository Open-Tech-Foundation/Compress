//! Optimal prefix-code lengths with a length limit, by package-merge, for
//! the encoders that build their own codes (deflate, Zstandard literals).

use alloc::{vec, vec::Vec};

/// Optimal code lengths no longer than `limit`, by package-merge.
/// `counts` must have at least two non-zero entries.
///
/// Items are nodes in an arena: a leaf, or a package of two items. Only the
/// selected items are expanded, so the work is proportional to the lengths
/// produced, not to the alphabet times the limit.
pub(crate) fn lengths(counts: &[u32], limit: u32) -> Vec<u8> {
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
}
