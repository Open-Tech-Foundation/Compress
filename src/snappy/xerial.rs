//! The framing snappy-java's `SnappyOutputStream` writes, which Kafka's
//! Java client uses for Snappy-compressed record batches: an 8-byte magic
//! (`\x82SNAPPY\0`), a big-endian version and minimum compatible version,
//! then blocks, each a big-endian 32-bit length and a raw Snappy stream.
//! There is no checksum. Decoding only.
//!
//! Kafka clients also accept a plain raw stream in the same place, so
//! [`decompress`] decodes one if the magic is absent, as snappy-java's
//! `SnappyInputStream` does.

use alloc::{format, vec::Vec};

use crate::{Error, Result};

const FORMAT: &str = "snappy";

/// snappy-java's `SnappyCodec.MAGIC_HEADER`.
pub const MAGIC: [u8; 8] = [0x82, b'S', b'N', b'A', b'P', b'P', b'Y', 0];
/// The header: the magic, then the version and the minimum compatible
/// version, each a big-endian `i32`.
const HEADER: usize = 16;

/// Decompress a snappy-java stream, or a plain raw stream if it does not
/// begin with [`MAGIC`], producing at most `limit` bytes.
///
/// # Errors
///
/// Returns [`Error`] for a truncated header or block, a malformed block, or
/// more than `limit` bytes of output.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    if !data.starts_with(&MAGIC) {
        return super::decompress(data, limit);
    }
    let Some(mut rest) = data.get(HEADER..) else {
        return Err(Error::truncated(
            FORMAT,
            "the snappy-java header is cut short",
        ));
    };
    let mut out = Vec::new();
    while !rest.is_empty() {
        let Some((&length, tail)) = rest.split_first_chunk::<4>() else {
            return Err(Error::truncated(FORMAT, "a block's length is cut short"));
        };
        let length = u32::from_be_bytes(length) as usize;
        let Some(block) = tail.get(..length) else {
            return Err(Error::truncated(
                FORMAT,
                format!("a block of {length} bytes is cut short"),
            ));
        };
        let room = limit - out.len();
        super::decompress_into(block, room, &mut out).map_err(|e| {
            if e.kind() == crate::ErrorKind::LimitExceeded {
                Error::limit(
                    FORMAT,
                    format!("the stream expands beyond the {limit} byte limit"),
                )
            } else {
                e
            }
        })?;
        rest = tail.get(length..).unwrap_or(&[]);
    }
    Ok(out)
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

    /// A stream laid out as snappy-java writes it: version 1, compatible 1,
    /// one block per 32 KiB of input (its default block size).
    fn xerial(data: &[u8]) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&1_i32.to_be_bytes());
        out.extend_from_slice(&1_i32.to_be_bytes());
        for block in data.chunks(32 * 1024) {
            let packed = super::super::compress(block).unwrap();
            out.extend_from_slice(&(packed.len() as u32).to_be_bytes());
            out.extend(packed);
        }
        out
    }

    #[test]
    fn blocks_decode_in_order() {
        let data = b"kafka record batch payload ".repeat(5_000);
        assert_eq!(decompress(&xerial(&data), data.len()).unwrap(), data);
        assert_eq!(decompress(&xerial(&[]), 0).unwrap(), b"");
    }

    #[test]
    fn a_plain_raw_stream_is_accepted() {
        let data = b"not framed at all, not framed at all".to_vec();
        let raw = super::super::compress(&data).unwrap();
        assert_eq!(decompress(&raw, 100).unwrap(), data);
    }

    #[test]
    fn bad_streams_are_errors() {
        let data = b"kafka record batch payload ".repeat(5_000);
        let good = xerial(&data);
        for cut in [MAGIC.len(), HEADER - 1, HEADER + 2, good.len() - 1] {
            assert_eq!(
                decompress(&good[..cut], usize::MAX).unwrap_err().kind(),
                ErrorKind::Truncated,
                "cut at {cut}"
            );
        }
        assert_eq!(
            decompress(&good, data.len() - 1).unwrap_err().kind(),
            ErrorKind::LimitExceeded
        );
        let mut corrupt = good.clone();
        corrupt[HEADER + 4] ^= 0x40; // the first block's preamble
        assert!(decompress(&corrupt, usize::MAX).is_err());
        let mut huge = MAGIC.to_vec();
        huge.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(
            decompress(&huge, usize::MAX).unwrap_err().kind(),
            ErrorKind::Truncated
        );
    }
}
