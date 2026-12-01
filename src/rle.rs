//! The run coding PackBits and PDF's RunLength share.
//!
//! A header byte `n` is followed by either a literal run or one byte to
//! repeat:
//!
//! | `n` | Meaning |
//! | --- | --- |
//! | 0–127 | copy the next `n + 1` bytes |
//! | 129–255 | repeat the next byte `257 − n` times (2–128) |
//! | 128 | PackBits: no operation. RunLength: end of data |
//!
//! That one byte is the only difference between the two, so it is a
//! parameter here rather than a second implementation.

use alloc::{format, vec::Vec};

use crate::{Error, Result};

/// The longest run either form of header can describe.
const MAX_RUN: usize = 128;

/// What header byte 128 means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(all(feature = "packbits", feature = "runlength")),
    allow(dead_code, reason = "each feature uses one dialect outside tests")
)]
pub(crate) enum Dialect {
    /// TIFF/Apple PackBits: 128 is skipped.
    PackBits,
    /// PDF `RunLengthDecode`: 128 ends the data.
    RunLength,
}

impl Dialect {
    const fn name(self) -> &'static str {
        match self {
            Self::PackBits => "packbits",
            Self::RunLength => "runlength",
        }
    }
}

/// Decode `data`, producing at most `limit` bytes.
///
/// Returns the output and how many input bytes were consumed, which for
/// RunLength stops at the end-of-data marker.
pub(crate) fn decode(data: &[u8], limit: usize, dialect: Dialect) -> Result<(Vec<u8>, usize)> {
    let format = dialect.name();
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(&header) = data.get(pos) {
        pos += 1;
        let (len, literal) = match header {
            0..=127 => (usize::from(header) + 1, true),
            128 => match dialect {
                Dialect::PackBits => continue,
                Dialect::RunLength => return Ok((out, pos)),
            },
            129..=255 => (257 - usize::from(header), false),
        };
        if out.len() + len > limit {
            return Err(Error::malformed(
                format,
                format!("data expands beyond the {limit} byte limit"),
            ));
        }
        if literal {
            let Some(run) = data.get(pos..pos + len) else {
                return Err(Error::malformed(
                    format,
                    format!("a literal run of {len} bytes is cut short at byte {pos}"),
                ));
            };
            out.extend_from_slice(run);
            pos += len;
        } else {
            let Some(&byte) = data.get(pos) else {
                return Err(Error::malformed(
                    format,
                    format!("a repeat run is missing its byte at {pos}"),
                ));
            };
            out.resize(out.len() + len, byte);
            pos += 1;
        }
    }
    Ok((out, pos))
}

/// Encode `data`.
///
/// Runs of three or more equal bytes become repeats, as does a run of two
/// that does not interrupt a literal: inside a literal, a two-byte repeat
/// costs as much as the two literal bytes and splits the literal in two.
pub(crate) fn encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / MAX_RUN + 2);
    let mut literal_start = 0;
    let mut pos = 0;
    while pos < data.len() {
        let byte = data.get(pos).copied().unwrap_or(0);
        let run = data
            .get(pos..)
            .unwrap_or(&[])
            .iter()
            .take(MAX_RUN)
            .take_while(|&&b| b == byte)
            .count();
        let in_literal = pos > literal_start;
        if run >= 3 || (run == 2 && !in_literal) {
            flush_literal(&mut out, data.get(literal_start..pos).unwrap_or(&[]));
            // 257 − run, as a header byte: 2..=128 maps to 255..=129.
            out.push((257 - run) as u8);
            out.push(byte);
            pos += run;
            literal_start = pos;
        } else {
            pos += 1;
            if pos - literal_start == MAX_RUN {
                flush_literal(&mut out, data.get(literal_start..pos).unwrap_or(&[]));
                literal_start = pos;
            }
        }
    }
    flush_literal(&mut out, data.get(literal_start..).unwrap_or(&[]));
    out
}

/// Emit `bytes` (at most [`MAX_RUN`]) as one literal run, if any.
fn flush_literal(out: &mut Vec<u8>, bytes: &[u8]) {
    if let Some(last) = bytes.len().checked_sub(1) {
        out.push(last as u8);
        out.extend_from_slice(bytes);
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values and assert shapes directly"
)]
mod tests {
    use super::*;
    use alloc::vec;

    fn round_trip(data: &[u8]) {
        let encoded = encode(data);
        let (decoded, used) = decode(&encoded, data.len(), Dialect::PackBits).unwrap();
        assert_eq!(decoded, data);
        assert_eq!(used, encoded.len());
        assert!(
            !encoded.contains(&128) || data.contains(&128),
            "an encoder never emits header 128"
        );
        // Worst case: one header per 128 literal bytes.
        assert!(encoded.len() <= data.len() + data.len().div_ceil(MAX_RUN));
    }

    #[test]
    fn apple_technical_note_example() {
        // The example from Apple Technical Note TN1023, also quoted in the
        // TIFF 6.0 specification's PackBits section.
        let packed = [
            0xFE, 0xAA, 0x02, 0x80, 0x00, 0x2A, 0xFD, 0xAA, 0x03, 0x80, 0x00, 0x2A, 0x22, 0xF7,
            0xAA,
        ];
        let unpacked = [
            0xAA, 0xAA, 0xAA, 0x80, 0x00, 0x2A, 0xAA, 0xAA, 0xAA, 0xAA, 0x80, 0x00, 0x2A, 0x22,
            0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA,
        ];
        assert_eq!(decode(&packed, 100, Dialect::PackBits).unwrap().0, unpacked);
        round_trip(&unpacked);
    }

    #[test]
    fn header_128_differs_by_dialect() {
        let data = [0x80, 0x01, b'a', b'b', 0x80, 0x00, b'c'];
        assert_eq!(
            decode(&data, 100, Dialect::PackBits).unwrap(),
            (b"abc".to_vec(), 7)
        );
        assert_eq!(
            decode(&data, 100, Dialect::RunLength).unwrap(),
            (Vec::new(), 1)
        );
        assert_eq!(
            decode(&data[1..], 100, Dialect::RunLength).unwrap(),
            (b"ab".to_vec(), 4)
        );
    }

    #[test]
    fn every_short_input_round_trips() {
        for len in 0..=8_u32 {
            for value in 0..3_u32.pow(len) {
                let data: Vec<u8> = (0..len).map(|i| (value / 3_u32.pow(i) % 3) as u8).collect();
                round_trip(&data);
            }
        }
    }

    #[test]
    fn long_runs_and_literals_split_at_128() {
        for len in [127, 128, 129, 255, 256, 257, 1000] {
            round_trip(&vec![9; len]);
            round_trip(&(0..len).map(|i| (i * 7 + i / 3) as u8).collect::<Vec<_>>());
        }
        assert_eq!(encode(&[5; 128]), [129, 5]);
        assert_eq!(encode(&[5; 129]), [129, 5, 0, 5]);
        assert_eq!(encode(&[5, 5]), [255, 5]);
        assert_eq!(encode(&[1, 5, 5, 2]), [3, 1, 5, 5, 2]);
    }

    #[test]
    fn truncation_is_an_error() {
        assert!(decode(&[2, 1, 2], 100, Dialect::PackBits).is_err());
        assert!(decode(&[0xFE], 100, Dialect::PackBits).is_err());
        assert!(decode(&[0xFE], 100, Dialect::RunLength).is_err());
    }

    #[test]
    fn the_limit_holds() {
        assert!(decode(&[0x81, 0], 127, Dialect::PackBits).is_err());
        assert_eq!(
            decode(&[0x81, 0], 128, Dialect::PackBits).unwrap().0,
            vec![0; 128]
        );
        assert!(decode(&[1, 1, 2], 1, Dialect::RunLength).is_err());
    }
}
