//! Decode arbitrary bytes as raw Snappy, framed Snappy and snappy-java's
//! framing. Nothing panics, the output bound holds, and whatever raw input
//! decodes re-encodes and decodes back to the same bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::snappy::{self, frame, xerial};

const LIMIT: usize = 1 << 20;

fuzz_target!(|data: &[u8]| {
    if let Ok(out) = snappy::decompress(data, LIMIT) {
        assert!(out.len() <= LIMIT);
        assert_eq!(snappy::decompressed_len(data).unwrap(), out.len());
        let again = snappy::compress(&out).unwrap();
        assert_eq!(snappy::decompress(&again, LIMIT).unwrap(), out);
    }
    if let Ok(out) = frame::decompress(data, LIMIT) {
        assert!(out.len() <= LIMIT);
    }
    if let Ok(out) = xerial::decompress(data, LIMIT) {
        assert!(out.len() <= LIMIT);
    }
    // The framed decoder again, behind its stream identifier, so the
    // fuzzer reaches chunk parsing without having to find it.
    let mut framed = vec![0xFF, 6, 0, 0, b's', b'N', b'a', b'P', b'p', b'Y'];
    framed.extend_from_slice(data);
    if let Ok(out) = frame::decompress(&framed, LIMIT) {
        assert!(out.len() <= LIMIT);
    }
});
