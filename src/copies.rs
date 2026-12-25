//! Copies in fixed-size moves, for the decoders of the LZ77 family.
//!
//! Each compiles to a few loads and stores rather than a call to `memcpy`
//! for a length not known until run time. They write past the end of what
//! they are asked for, so callers keep [`SLACK`] bytes of scratch space after
//! where output may end, and any that would leave the buffer does nothing.

/// The bytes copied at once.
pub(crate) const WIDE: usize = 16;
/// How far past its end a copy may write.
pub(crate) const SLACK: usize = 2 * WIDE;

/// How large to make a window that has `length` bytes, needs `least`, and
/// will need at most about `most`.
///
/// Twice what it was, as `Vec` does, until a sixteenth of the most, and then
/// all of it: the old and the new are both held while one is copied to the
/// other, so doubling to the end would take half as much again.
#[cfg(any(feature = "brotli", feature = "zstd"))]
pub(crate) fn grown(length: usize, least: usize, most: usize) -> usize {
    let double = length.saturating_mul(2).max(least);
    if double > most / 16 {
        most.max(least)
    } else {
        double
    }
}

/// Copy sixteen bytes within `out`.
#[inline(always)]
pub(crate) fn copy_sixteen(out: &mut [u8], from: usize, to: usize) {
    if let Some(&bytes) = out.get(from..).and_then(|o| o.first_chunk::<WIDE>()) {
        put_sixteen(out, to, bytes);
    }
}

#[inline(always)]
pub(crate) fn put_sixteen(out: &mut [u8], to: usize, bytes: [u8; WIDE]) {
    if let Some(slot) = out.get_mut(to..).and_then(|o| o.first_chunk_mut::<WIDE>()) {
        *slot = bytes;
    }
}

/// Copy `length` bytes from `from` to `at`, which is past it, sixteen at a
/// time, writing up to fifteen bytes beyond the match.
///
/// Overlapping references are legal and are how these formats encode runs:
/// output byte `i` is byte `i - distance`, which may itself have been written by
/// this copy.
#[inline(always)]
pub(crate) fn copy_wide(out: &mut [u8], from: usize, at: usize, length: usize) {
    let distance = at - from;
    if distance < WIDE {
        repeat_wide(out, from, at, length);
        return;
    }
    // Split where the match goes, so that one check of each half is enough.
    if let Some((before, after)) = out.split_at_mut_checked(at) {
        let source = before.get(from..).and_then(|b| b.first_chunk::<WIDE>());
        if let (Some(&bytes), Some(slot)) = (source, after.first_chunk_mut::<WIDE>()) {
            *slot = bytes;
        }
    }
    if length <= WIDE {
        return;
    }
    if length > 4 * WIDE {
        // Long enough to pay for calls to `memmove`, each of all there is
        // to copy from so far.
        let mut done = 0;
        while done < length {
            let take = (length - done).min(distance + done);
            if at + done + take > out.len() {
                return;
            }
            out.copy_within(from..from + take, at + done);
            done += take;
        }
        return;
    }
    let mut done = WIDE;
    while done < length {
        copy_sixteen(out, from + done, at + done);
        done += WIDE;
    }
}

/// Copy `length` bytes from `from` to `at`, whichever comes first, writing up
/// to fifteen bytes beyond: the two must be further apart than that.
#[inline(always)]
pub(crate) fn copy_apart(out: &mut [u8], from: usize, at: usize, length: usize) {
    if length > 4 * WIDE {
        if from.max(at) + length <= out.len() {
            out.copy_within(from..from + length, at);
        }
        return;
    }
    let mut done = 0;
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

#[cfg(test)]
#[allow(
    clippy::indexing_slicing,
    reason = "tests operate on known-good values"
)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    #[cfg(any(feature = "brotli", feature = "zstd"))]
    #[test]
    fn windows_grow_by_doubling_and_then_at_once() {
        assert_eq!(grown(0, 10, 1 << 20), 10);
        assert_eq!(grown(10, 11, 1 << 20), 20);
        assert_eq!(grown(40_000, 40_001, 1 << 20), 1 << 20);
        assert_eq!(grown(1 << 19, (1 << 20) + 5, 1 << 20), (1 << 20) + 5);
        assert_eq!(grown(5, 6, usize::MAX), 10);
    }

    #[test]
    fn copies_far_apart_match_a_byte_loop_either_way() {
        let original: Vec<u8> = (0..2000_u32).map(|i| (i * 7 + i / 256) as u8).collect();
        for (from, at) in [(0, 1000), (1000, 0)] {
            for length in (1..=100).chain([900]) {
                let mut wide = original.clone();
                copy_apart(&mut wide, from, at, length);
                assert_eq!(wide[at..at + length], original[from..from + length]);
                assert_eq!(wide[from..from + length], original[from..from + length]);
                assert!(wide[at + length + WIDE..][..50] == original[at + length + WIDE..][..50]);
            }
        }
    }

    #[test]
    fn wide_copies_match_a_byte_loop_at_every_length() {
        let start = 300;
        let original: Vec<u8> = (0..5000_u32).map(|i| (i * 7 + i / 256) as u8).collect();
        for distance in (1..=40).chain([64, 255, 257, 258, 259, 300]) {
            for length in (1..=258).chain([1000, 4097]) {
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
}
