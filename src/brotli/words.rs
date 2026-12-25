//! The static dictionary (RFC 7932 section 8): 13,504 words of 4 to 24
//! bytes, each in 121 forms.

use super::tables::{TRANSFORMS, WORD_BITS};

/// Every word, by length and then by index.
static DICTIONARY: &[u8; 122_784] = include_bytes!("dictionary.bin");

/// Room for any transformed word, and to spare: the longest is 37 bytes.
pub(super) const WORD_ROOM: usize = 48;

/// Where the words of each length begin.
#[allow(
    clippy::indexing_slicing,
    reason = "evaluated at compile time, where a bad index fails the build"
)]
const OFFSETS: [u32; 25] = {
    let mut offsets = [0; 25];
    let mut at = 0;
    let mut length = 0;
    while length < 25 {
        offsets[length] = at;
        if WORD_BITS[length] > 0 {
            at += (length as u32) << WORD_BITS[length];
        }
        length += 1;
    }
    offsets
};

/// The dictionary word a copy of `length` bytes from `id` past the furthest
/// distance stands for, at the front of a buffer, and its length. `None` if
/// there is no such word.
pub(super) fn word(length: usize, id: usize) -> Option<([u8; WORD_ROOM], usize)> {
    let bits = *WORD_BITS.get(length)?;
    if bits == 0 {
        return None;
    }
    let index = id & ((1 << bits) - 1);
    let &(prefix, change, suffix) = TRANSFORMS.get(id >> bits)?;
    let start = *OFFSETS.get(length)? as usize + index * length;
    let word = DICTIONARY.get(start..start + length)?;
    // Omitting more than there is leaves nothing.
    let word = match change {
        3..=11 => word.get(usize::from(change) - 2..).unwrap_or(&[]),
        12..=20 => {
            let left = length.saturating_sub(usize::from(change) - 11);
            word.get(..left).unwrap_or(&[])
        }
        _ => word,
    };
    let mut out = [0; WORD_ROOM];
    let body = prefix.len()..prefix.len() + word.len();
    let end = body.end + suffix.len();
    out.get_mut(..body.start)?.copy_from_slice(prefix);
    out.get_mut(body.end..end)?.copy_from_slice(suffix);
    let copy = out.get_mut(body)?;
    copy.copy_from_slice(word);
    match change {
        1 => {
            ferment(copy);
        }
        2 => {
            let mut rest = copy;
            while !rest.is_empty() {
                let step = ferment(rest).min(rest.len());
                rest = rest.get_mut(step..)?;
            }
        }
        _ => {}
    }
    Some((out, end))
}

/// The RFC's `Ferment`: change the case of a word's first character, or what
/// amounts to that for one of two or three bytes in UTF-8. Returns how many
/// bytes the character has.
fn ferment(word: &mut [u8]) -> usize {
    match word {
        [first, ..] if *first < 192 => {
            if first.is_ascii_lowercase() {
                *first ^= 32;
            }
            1
        }
        [first, rest @ ..] if *first < 224 => {
            if let [second, ..] = rest {
                *second ^= 32;
            }
            2
        }
        [_, _, third, ..] => {
            *third ^= 5;
            3
        }
        _ => 3,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests operate on known-good values")]
mod tests {
    use alloc::vec::Vec;

    use super::super::tables::{LUT0, LUT1, LUT2};
    use super::*;
    use crate::Crc32;

    /// The check values RFC 7932 states, each computed as it describes.
    /// `conformance/tests/brotli_tables.rs` compares with the RFC's own text.
    #[test]
    fn the_tables_have_the_check_values_the_rfc_states() {
        assert_eq!(Crc32::of(DICTIONARY), 0x5136_cb04);
        assert_eq!(Crc32::of(&LUT0), 0x8e91_efb7);
        assert_eq!(Crc32::of(&LUT1), 0xd01a_32f4);
        assert_eq!(Crc32::of(&LUT2), 0x0dd7_a0d6);
        let mut sequence = Vec::new();
        for (prefix, change, suffix) in TRANSFORMS {
            sequence.extend_from_slice(prefix);
            sequence.extend([0, change]);
            sequence.extend_from_slice(suffix);
            sequence.push(0);
        }
        assert_eq!(sequence.len(), 648);
        assert_eq!(Crc32::of(&sequence), 0x3d96_5f81);
    }

    fn text(length: usize, id: usize) -> Vec<u8> {
        let (bytes, end) = word(length, id).unwrap();
        bytes.get(..end).unwrap().to_vec()
    }

    #[test]
    fn words_are_transformed_as_the_rfc_says() {
        // The first word of four bytes is "time".
        let form = |transform: usize| text(4, transform << 10);
        assert_eq!(form(0), b"time");
        assert_eq!(form(2), b" time ");
        assert_eq!(form(3), b"ime");
        assert_eq!(form(9), b"Time");
        assert_eq!(form(12), b"tim");
        assert_eq!(form(44), b"TIME");
        assert_eq!(form(64), b"", "OmitLast9");
        assert_eq!(form(54), b"", "OmitFirst9");
        assert_eq!(form(49), b"timing ");
        assert_eq!(form(73), b" the time of the ");
        assert_eq!(form(102), b"\xc2\xa0time");
        assert_eq!(form(120), b" Time='");
        assert!(word(4, 121 << 10).is_none());
        assert!(word(3, 0).is_none());
        assert!(word(25, 0).is_none());
        // Every word there is, in every form, fits.
        for length in 4..=24 {
            for transform in 0..121 {
                let count = 1 << WORD_BITS.get(length).unwrap();
                assert!(word(length, transform * count).unwrap().1 <= 37);
                assert!(word(length, transform * count + count - 1).is_some());
            }
        }
    }

    #[test]
    fn fermenting_steps_over_whole_characters() {
        // One, two and three bytes, and characters cut short by the end.
        for (from, to) in [
            (&b"a1b"[..], &b"A1B"[..]),
            (b"\xd0\xb0b", b"\xd0\x90B"),
            (b"\xe1\x80\x80c", b"\xe1\x80\x85C"),
            (b"a\xd0", b"A\xd0"),
            (b"\xe1\x80", b"\xe1\x80"),
        ] {
            let mut word = from.to_vec();
            let mut rest = &mut word[..];
            while !rest.is_empty() {
                let step = ferment(rest).min(rest.len());
                rest = rest.get_mut(step..).unwrap();
            }
            assert_eq!(word, to);
        }
    }
}
