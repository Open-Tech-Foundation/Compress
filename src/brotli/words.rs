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

/// One of [`TRANSFORMS`], laid out for moves of a fixed size.
#[derive(Clone, Copy)]
struct Form {
    /// Zeros follow the prefix and the suffix.
    prefix: [u8; 8],
    suffix: [u8; 8],
    prefix_length: u8,
    suffix_length: u8,
    /// How many bytes of the word are omitted at its start, and at its end.
    skip: u8,
    drop: u8,
    /// Whether its first character is fermented, or all of them.
    ferment: Ferment,
}

#[derive(Clone, Copy, PartialEq)]
enum Ferment {
    None,
    First,
    All,
}

#[allow(
    clippy::indexing_slicing,
    reason = "evaluated at compile time, where a bad index fails the build"
)]
static FORMS: [Form; 121] = {
    const fn padded(text: &[u8]) -> [u8; 8] {
        let mut out = [0; 8];
        let mut i = 0;
        while i < text.len() {
            out[i] = text[i];
            i += 1;
        }
        out
    }
    let mut forms = [Form {
        prefix: [0; 8],
        suffix: [0; 8],
        prefix_length: 0,
        suffix_length: 0,
        skip: 0,
        drop: 0,
        ferment: Ferment::None,
    }; 121];
    let mut i = 0;
    while i < 121 {
        let (prefix, change, suffix) = TRANSFORMS[i];
        let (skip, drop, ferment) = match change {
            0 => (0, 0, Ferment::None),
            1 => (0, 0, Ferment::First),
            2 => (0, 0, Ferment::All),
            3..=11 => (change - 2, 0, Ferment::None),
            _ => (0, change - 11, Ferment::None),
        };
        forms[i] = Form {
            prefix: padded(prefix),
            suffix: padded(suffix),
            prefix_length: prefix.len() as u8,
            suffix_length: suffix.len() as u8,
            skip,
            drop,
            ferment,
        };
        i += 1;
    }
    forms
};

/// The dictionary word a copy of `length` bytes from `id` past the furthest
/// distance stands for, at the front of a buffer, and its length; what is
/// after that means nothing. `None` if there is no such word.
#[inline]
pub(super) fn word(length: usize, id: usize) -> Option<([u8; WORD_ROOM], usize)> {
    let bits = *WORD_BITS.get(length)?;
    if bits == 0 {
        return None;
    }
    let index = id & ((1 << bits) - 1);
    let form = FORMS.get(id >> bits)?;
    // Omitting more than there is leaves nothing.
    let skip = usize::from(form.skip).min(length);
    let start = *OFFSETS.get(length)? as usize + index * length + skip;
    let length = (length - skip).saturating_sub(form.drop.into());

    let mut out = [0; WORD_ROOM];
    *out.first_chunk_mut()? = form.prefix;
    let at = usize::from(form.prefix_length);
    // Words are at most 24 bytes: all of that, but at the dictionary's end.
    let to = out.get_mut(at..)?;
    let from = DICTIONARY.get(start..)?;
    if let (Some(to), Some(from)) = (to.first_chunk_mut::<24>(), from.first_chunk::<24>()) {
        *to = *from;
    } else {
        to.get_mut(..length)?.copy_from_slice(from.get(..length)?);
    }
    if form.ferment != Ferment::None {
        let mut rest = to.get_mut(..length)?;
        while !rest.is_empty() {
            let step = ferment(rest).min(rest.len());
            if form.ferment == Ferment::First {
                break;
            }
            rest = rest.get_mut(step..)?;
        }
    }
    *to.get_mut(length..)?.first_chunk_mut()? = form.suffix;
    Some((out, at + length + usize::from(form.suffix_length)))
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

    /// [`word`] moves fixed sizes from tables made at compile time. This is
    /// the RFC's description step by step, for every word in every form.
    #[test]
    fn every_word_in_every_form_is_as_described() {
        let mut start = 0;
        for length in 4..=24 {
            let count = 1 << WORD_BITS.get(length).unwrap();
            for index in 0..count {
                let plain = DICTIONARY.get(start..start + length).unwrap();
                start += length;
                for (transform, (prefix, change, suffix)) in TRANSFORMS.iter().enumerate() {
                    let mut body = plain.to_vec();
                    match usize::from(*change) {
                        0 => {}
                        1 => {
                            ferment(&mut body);
                        }
                        2 => {
                            let mut at = 0;
                            while at < length {
                                at += ferment(body.get_mut(at..).unwrap());
                            }
                        }
                        first @ 3..=11 => drop(body.drain(..(first - 2).min(length))),
                        last => body.truncate(length.saturating_sub(last - 11)),
                    }
                    let (bytes, end) = word(length, transform * count + index).unwrap();
                    let expected = [prefix, &body[..], suffix].concat();
                    assert_eq!(bytes.get(..end), Some(&expected[..]));
                }
            }
        }
        assert_eq!(start, DICTIONARY.len());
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
