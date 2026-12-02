//! Snappy: the raw block format, the framing format ([`frame`]), and the
//! framing snappy-java writes for Kafka ([`xerial`]).
//!
//! The raw format (Google's `format_description.txt`) is a varint of the
//! uncompressed length, then literals and back-references; there is no
//! checksum and no streaming, so it suits messages a protocol already frames:
//! MongoDB's `OP_COMPRESSED`, Cassandra, Parquet pages, Prometheus
//! remote-write. Files and streams use the framing format, which adds
//! chunks of at most 64 KiB, each with a CRC-32C.
//!
//! ```
//! use otf_compress::snappy;
//!
//! let packed = snappy::compress(b"one two one two one two")?;
//! assert_eq!(snappy::decompress(&packed, 1024)?, b"one two one two one two");
//! # Ok::<(), otf_compress::Error>(())
//! ```

pub mod frame;
pub mod xerial;

use alloc::{format, vec, vec::Vec};

use crate::{Error, Result};

const FORMAT: &str = "snappy";

/// The encoder works on fragments of this size, each with its own hash
/// table, so every offset fits in two bytes.
const FRAGMENT: usize = 1 << 16;
/// The largest hash table: 32K entries of two bytes, as Google's
/// `kMaxHashTableBits`.
const MAX_TABLE_BITS: u32 = 15;
/// The encoder stops looking for matches this close to a fragment's end, so
/// it can read four bytes at a candidate without checking bounds.
const INPUT_MARGIN: usize = 15;

/// The most a valid stream expands: a 3-byte copy produces 64 bytes. Used
/// only to cap the memory reserved up front for a stated length.
const MAX_EXPANSION: usize = 22;

/// The longest compressed form [`compress`] can produce for `len` bytes of
/// input, as Google's `MaxCompressedLength`.
#[must_use]
pub const fn max_compressed_len(len: usize) -> usize {
    32 + len + len / 6
}

/// The uncompressed length a raw stream states in its preamble, without
/// decoding it.
///
/// # Errors
///
/// Returns [`Error`] if the preamble is missing, truncated or over 32 bits.
pub fn decompressed_len(data: &[u8]) -> Result<usize> {
    preamble(data).map(|(len, _)| len)
}

/// Read the varint preamble: the stated length and the bytes it took.
fn preamble(data: &[u8]) -> Result<(usize, usize)> {
    let mut value: u64 = 0;
    for (i, &byte) in data.iter().enumerate().take(5) {
        value |= u64::from(byte & 0x7F) << (7 * i);
        if byte & 0x80 == 0 {
            if value > u64::from(u32::MAX) {
                return Err(Error::malformed(
                    FORMAT,
                    "the stated length is over 32 bits",
                ));
            }
            return Ok((value as usize, i + 1));
        }
    }
    if data.len() < 5 {
        Err(Error::truncated(FORMAT, "the length preamble is cut short"))
    } else {
        Err(Error::malformed(
            FORMAT,
            "the length preamble is longer than 5 bytes",
        ))
    }
}

/// Decompress a raw Snappy stream, refusing to produce more than `limit`
/// bytes.
///
/// # Errors
///
/// Returns [`Error`] if the stated length exceeds `limit`, or the stream is
/// malformed, truncated, or does not produce exactly its stated length.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    decompress_into(data, limit, &mut out)?;
    Ok(out)
}

/// Decompress a raw stream, appending to `out`; the stream's own back
/// references reach only into what it produced itself.
pub(crate) fn decompress_into(data: &[u8], limit: usize, out: &mut Vec<u8>) -> Result<()> {
    let (len, used) = preamble(data)?;
    if len > limit {
        return Err(Error::limit(
            FORMAT,
            format!("the stream states {len} bytes, beyond the {limit} byte limit"),
        ));
    }
    let body = data.get(used..).unwrap_or(&[]);
    out.reserve(len.min(body.len().saturating_mul(MAX_EXPANSION)));
    let start = out.len();
    let end = start + len;
    let mut at = 0;
    while let Some(&tag) = body.get(at) {
        at += 1;
        let (length, offset) = match tag & 3 {
            0 => {
                let code = usize::from(tag >> 2);
                let length = if code < 60 {
                    code + 1
                } else {
                    let count = code - 59;
                    let Some(bytes) = body.get(at..at + count) else {
                        return Err(Error::truncated(FORMAT, "a literal's length is cut short"));
                    };
                    at += count;
                    let n = bytes
                        .iter()
                        .rev()
                        .fold(0_usize, |n, &b| (n << 8) | usize::from(b));
                    n + 1
                };
                let Some(literal) = body.get(at..at + length) else {
                    return Err(Error::truncated(FORMAT, "a literal is cut short"));
                };
                if out.len() + length > end {
                    return Err(Error::malformed(
                        FORMAT,
                        "the stream produces more than its stated length",
                    ));
                }
                out.extend_from_slice(literal);
                at += length;
                continue;
            }
            1 => {
                let Some(&low) = body.get(at) else {
                    return Err(Error::truncated(FORMAT, "a copy is cut short"));
                };
                at += 1;
                let length = 4 + usize::from((tag >> 2) & 7);
                (length, (usize::from(tag >> 5) << 8) | usize::from(low))
            }
            2 => {
                let Some(&[a, b]) = body.get(at..at + 2) else {
                    return Err(Error::truncated(FORMAT, "a copy is cut short"));
                };
                at += 2;
                (
                    usize::from(tag >> 2) + 1,
                    usize::from(u16::from_le_bytes([a, b])),
                )
            }
            _ => {
                let Some(&[a, b, c, d]) = body.get(at..at + 4) else {
                    return Err(Error::truncated(FORMAT, "a copy is cut short"));
                };
                at += 4;
                (
                    usize::from(tag >> 2) + 1,
                    u32::from_le_bytes([a, b, c, d]) as usize,
                )
            }
        };
        let produced = out.len() - start;
        if offset == 0 || offset > produced {
            return Err(Error::malformed(
                FORMAT,
                format!("a copy reaches back {offset} bytes, with {produced} produced"),
            ));
        }
        if out.len() + length > end {
            return Err(Error::malformed(
                FORMAT,
                "the stream produces more than its stated length",
            ));
        }
        copy_back(out, offset, length);
    }
    if out.len() != end {
        return Err(Error::truncated(
            FORMAT,
            format!(
                "the stream ends after {} of its {len} bytes",
                out.len() - start
            ),
        ));
    }
    Ok(())
}

/// Append `length` bytes copied from `offset` back, which may overlap what
/// is being appended (a repeat).
fn copy_back(out: &mut Vec<u8>, offset: usize, length: usize) {
    let from = out.len() - offset;
    if offset >= length {
        out.extend_from_within(from..from + length);
    } else {
        // Each pass copies what exists, doubling the period's reach.
        let mut left = length;
        while left > 0 {
            let n = left.min(out.len() - from);
            out.extend_from_within(from..from + n);
            left -= n;
        }
    }
}

/// Compress `data` into a raw Snappy stream.
///
/// # Errors
///
/// Returns [`Error`] if `data` is longer than 4 GiB − 1, which the length
/// preamble cannot state.
pub fn compress(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(max_compressed_len(data.len()));
    compress_into(data, &mut out)?;
    Ok(out)
}

/// Compress `data`, appending the raw stream to `out`.
pub(crate) fn compress_into(data: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let Ok(mut len) = u32::try_from(data.len()) else {
        return Err(Error::argument(
            FORMAT,
            "input longer than 4 GiB - 1 cannot be stated in the preamble",
        ));
    };
    while len >= 0x80 {
        out.push((len as u8) | 0x80);
        len >>= 7;
    }
    out.push(len as u8);
    let mut table = vec![0_u16; 1 << MAX_TABLE_BITS];
    for fragment in data.chunks(FRAGMENT) {
        compress_fragment(fragment, &mut table, out);
    }
    Ok(())
}

fn load32(data: &[u8], at: usize) -> u32 {
    match data.get(at..at + 4) {
        Some(&[a, b, c, d]) => u32::from_le_bytes([a, b, c, d]),
        _ => 0,
    }
}

/// Compress one fragment of at most [`FRAGMENT`] bytes, as Google's
/// `CompressFragment`: hash four bytes at a time, skip ahead faster the
/// longer nothing matches, and after a match look for the next at once.
fn compress_fragment(input: &[u8], table: &mut [u16], out: &mut Vec<u8>) {
    let len = input.len();
    if len < INPUT_MARGIN {
        emit_literal(input, out);
        return;
    }
    // As Google's `CalculateTableSize` and portable `TableEntry`: the
    // smallest power of two covering the fragment, 256 to 32K entries,
    // indexed by bits 17 and up of the product. Matching them exactly is
    // what makes the output byte for byte libsnappy's, from 1.2 on and when
    // built without SSE4.2: 1.1 capped the table at 16K entries and used
    // bits 18 and up, and an SSE4.2 build hashes with the CRC32 instruction.
    let size = len.next_power_of_two().clamp(1 << 8, 1 << MAX_TABLE_BITS);
    let table = table.get_mut(..size).unwrap_or(&mut []);
    table.fill(0);
    let hash =
        |at: usize| (load32(input, at).wrapping_mul(0x1E35_A7BD) >> 17) as usize & (size - 1);
    let set = |table: &mut [u16], h: usize, at: usize| {
        if let Some(slot) = table.get_mut(h) {
            *slot = at as u16;
        }
    };
    let limit = len - INPUT_MARGIN;

    let mut next_emit = 0;
    let mut at = 1;
    'outer: loop {
        // Look for a match, stepping by one for the first 32 misses, then
        // by two for the next 32, and so on.
        let mut skip = 32_usize;
        let mut next = at;
        let candidate = loop {
            at = next;
            let step = skip >> 5;
            skip += step;
            next = at + step;
            if next > limit {
                break 'outer;
            }
            let h = hash(at);
            let candidate = usize::from(table.get(h).copied().unwrap_or(0));
            set(table, h, at);
            if load32(input, at) == load32(input, candidate) && candidate < at {
                break candidate;
            }
        };
        emit_literal(input.get(next_emit..at).unwrap_or(&[]), out);

        // Emit the match, then keep matching while the next position does.
        let mut candidate = candidate;
        loop {
            let base = at;
            let matched = 4 + common_prefix(input, candidate + 4, at + 4);
            at += matched;
            emit_copy(base - candidate, matched, out);
            next_emit = at;
            if at >= limit {
                break 'outer;
            }
            set(table, hash(at - 1), at - 1);
            let h = hash(at);
            candidate = usize::from(table.get(h).copied().unwrap_or(0));
            set(table, h, at);
            if load32(input, at) != load32(input, candidate) || candidate >= at {
                break;
            }
        }
        at += 1;
    }
    emit_literal(input.get(next_emit..).unwrap_or(&[]), out);
}

/// How many bytes match at `a` and `b` (`a < b`), to the end of `data`.
fn common_prefix(data: &[u8], a: usize, b: usize) -> usize {
    let (Some(x), Some(y)) = (data.get(a..), data.get(b..)) else {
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

fn emit_literal(literal: &[u8], out: &mut Vec<u8>) {
    if literal.is_empty() {
        return;
    }
    let n = literal.len() - 1;
    if n < 60 {
        out.push((n as u8) << 2);
    } else {
        let count = (usize::BITS - n.leading_zeros()).div_ceil(8) as usize;
        out.push(((59 + count) as u8) << 2);
        out.extend_from_slice(n.to_le_bytes().get(..count).unwrap_or(&[]));
    }
    out.extend_from_slice(literal);
}

/// Emit a copy of `length` (at least 4) from `offset` (under 64 KiB) back,
/// as Google's `EmitCopy`: 64-byte pieces, then one of 60 if what would be
/// left is under 4, then the rest, in two bytes where it fits.
fn emit_copy(offset: usize, mut length: usize, out: &mut Vec<u8>) {
    let copy2 = |length: usize, out: &mut Vec<u8>| {
        out.push((((length - 1) as u8) << 2) | 2);
        out.extend_from_slice(&(offset as u16).to_le_bytes());
    };
    while length >= 68 {
        copy2(64, out);
        length -= 64;
    }
    if length > 64 {
        copy2(60, out);
        length -= 60;
    }
    if length < 12 && offset < 2048 {
        out.push(((((offset >> 8) as u8) << 5) | (((length - 4) as u8) << 2)) | 1);
        out.push(offset as u8);
    } else {
        copy2(length, out);
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values"
)]
mod tests {
    use super::*;
    use crate::ErrorKind;

    pub(super) fn corpus() -> Vec<Vec<u8>> {
        let mut seed = 0x9E37_79B9_u32;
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
        let text = b"Snappy is a compression library; it aims for speed. ".repeat(3_000);
        let mut mixed = noise(70_000, 256);
        mixed.extend_from_slice(&text[..70_000]);
        mixed.extend(noise(70_000, 3));
        vec![
            Vec::new(),
            b"a".to_vec(),
            b"abcdefghijklmn".to_vec(),
            b"abcdefghijklmno".to_vec(),
            vec![0; 200_000],
            text,
            noise(100_000, 256),
            noise(100_000, 4),
            mixed,
        ]
    }

    #[test]
    fn everything_round_trips() {
        for data in corpus() {
            let packed = compress(&data).unwrap();
            assert!(packed.len() <= max_compressed_len(data.len()));
            assert_eq!(decompressed_len(&packed).unwrap(), data.len());
            assert!(decompress(&packed, data.len()).unwrap() == data);
        }
    }

    #[test]
    fn compressible_data_compresses() {
        let data = &corpus()[5];
        assert!(compress(data).unwrap().len() < data.len() / 10);
        let zeros = &corpus()[4];
        assert!(compress(zeros).unwrap().len() < zeros.len() / 20);
    }

    /// Hand-built streams for every element form, from the format
    /// description.
    #[test]
    fn every_element_form_decodes() {
        // Literal "abcd", then copy-1 of length 4 at offset 4.
        assert_eq!(
            decompress(&[8, 3 << 2, b'a', b'b', b'c', b'd', 0b0000_0001, 4], 8).unwrap(),
            b"abcdabcd"
        );
        // A one-byte literal, then copy-2 of length 9 at offset 1: a run.
        assert_eq!(
            decompress(&[10, 0, b'z', (8 << 2) | 2, 1, 0], 10).unwrap(),
            [b'z'; 10]
        );
        // Copy-4 of length 2 at offset 2.
        assert_eq!(
            decompress(&[4, 1 << 2, b'x', b'y', (1 << 2) | 3, 2, 0, 0, 0], 4).unwrap(),
            b"xyxy"
        );
        // A 61-byte literal: tag 60, then length − 1 in one byte.
        let mut stream = vec![61, 60 << 2, 60];
        stream.extend_from_slice(&[7; 61]);
        assert_eq!(decompress(&stream, 61).unwrap(), [7; 61]);
        // The same with the length in four bytes (tag 63).
        let mut stream = vec![61, 63 << 2, 60, 0, 0, 0];
        stream.extend_from_slice(&[7; 61]);
        assert_eq!(decompress(&stream, 61).unwrap(), [7; 61]);
        // Copy-1 with the high offset bits: offset 0x123.
        let mut data: Vec<u8> = (0..=255).chain(0..=255).collect();
        data.truncate(0x123);
        let mut stream = vec![0xA7, 0x02]; // 0x123 + 4 = 295
        stream.push(62 << 2);
        stream.extend_from_slice(&[0x22, 0x01, 0x00]);
        stream.extend_from_slice(&data);
        stream.push((1 << 5) | 1);
        stream.push(0x23);
        let mut expected = data.clone();
        expected.extend_from_slice(&data[..4]);
        assert_eq!(decompress(&stream, 1000).unwrap(), expected);
    }

    #[test]
    fn literal_lengths_cross_every_width() {
        for n in [1, 59, 60, 61, 255, 256, 257, 65_535, 65_536, 65_537, 70_000] {
            let mut out = Vec::new();
            let data = vec![9_u8; n];
            emit_literal(&data, &mut out);
            let mut stream = Vec::new();
            let mut len = n;
            while len >= 0x80 {
                stream.push((len as u8) | 0x80);
                len >>= 7;
            }
            stream.push(len as u8);
            stream.extend(out);
            assert_eq!(decompress(&stream, n).unwrap(), data, "{n}");
        }
    }

    #[test]
    fn copy_lengths_cross_every_split() {
        for length in 4..=200 {
            for offset in [1, 7, 2047, 2048, 40_000] {
                let mut out = vec![];
                emit_copy(offset, length, &mut out);
                let mut history: Vec<u8> = (0..offset).map(|i| (i * 7) as u8).collect();
                let mut expected = history.clone();
                for _ in 0..length {
                    expected.push(expected[expected.len() - offset]);
                }
                let mut stream = vec![];
                let mut len = expected.len();
                while len >= 0x80 {
                    stream.push((len as u8) | 0x80);
                    len >>= 7;
                }
                stream.push(len as u8);
                let mut literal = vec![];
                emit_literal(&history, &mut literal);
                stream.extend(literal);
                stream.extend(out);
                history.clear();
                assert_eq!(
                    decompress(&stream, expected.len()).unwrap(),
                    expected,
                    "length {length} offset {offset}"
                );
            }
        }
    }

    #[test]
    fn bad_streams_are_errors_of_the_right_kind() {
        let kind = |data: &[u8], limit| decompress(data, limit).unwrap_err().kind();
        assert_eq!(kind(&[], 10), ErrorKind::Truncated);
        assert_eq!(kind(&[0x80], 10), ErrorKind::Truncated);
        assert_eq!(
            kind(&[0x80, 0x80, 0x80, 0x80, 0x80, 0], 10),
            ErrorKind::Malformed
        );
        assert_eq!(
            kind(&[0xFF, 0xFF, 0xFF, 0xFF, 0x1F], usize::MAX),
            ErrorKind::Malformed
        );
        assert_eq!(kind(&[5, 0, b'a'], 3), ErrorKind::LimitExceeded);
        assert_eq!(kind(&[5, 0, b'a'], 5), ErrorKind::Truncated);
        assert_eq!(kind(&[1, 4 << 2, b'a'], 5), ErrorKind::Truncated);
        // Offset 0, offset past the start, and more output than stated.
        assert_eq!(kind(&[5, 0, b'a', 1, 0], 5), ErrorKind::Malformed);
        assert_eq!(kind(&[5, 0, b'a', 1, 2], 5), ErrorKind::Malformed);
        assert_eq!(kind(&[2, 0, b'a', 1, 1], 5), ErrorKind::Malformed);
        assert_eq!(kind(&[1, 0, b'a', 0, b'b'], 5), ErrorKind::Malformed);
        // Every truncation of a valid stream is an error, not a panic.
        let packed = compress(&corpus()[8]).unwrap();
        for cut in (0..packed.len()).step_by(97) {
            assert!(decompress(&packed[..cut], usize::MAX).is_err());
        }
    }

    #[test]
    fn the_limit_holds_at_its_boundary() {
        let data = vec![1_u8; 1000];
        let packed = compress(&data).unwrap();
        assert_eq!(decompress(&packed, 1000).unwrap(), data);
        assert_eq!(
            decompress(&packed, 999).unwrap_err().kind(),
            ErrorKind::LimitExceeded
        );
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        let mut seed = 7_u32;
        for len in 0..300 {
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
