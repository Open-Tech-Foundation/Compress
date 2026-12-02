//! Decode arbitrary bytes as an LZ4 block and as LZ4 frames. Nothing
//! panics, the output bound holds, and whatever block decodes re-encodes
//! and decodes back to the same bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::lz4::{self, Level, frame};

const LIMIT: usize = 1 << 20;

fuzz_target!(|data: &[u8]| {
    if let Ok(out) = lz4::decompress(data, LIMIT) {
        assert!(out.len() <= LIMIT);
        let again = lz4::compress(&out, Level::FAST).unwrap();
        assert_eq!(lz4::decompress(&again, out.len()).unwrap(), out);
    }
    if let Ok(out) = frame::decompress(data, LIMIT) {
        assert!(out.len() <= LIMIT);
    }
    // Behind a frame header (linked 64 KiB blocks, no checksums), so the
    // fuzzer reaches block parsing without finding the header checksum.
    let mut framed = vec![0x04, 0x22, 0x4D, 0x18, 0x40, 0x40, 0xC0];
    framed.extend_from_slice(data);
    if let Ok(out) = frame::decompress(&framed, LIMIT) {
        assert!(out.len() <= LIMIT);
    }
});
