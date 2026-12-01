//! Decode arbitrary bytes as PackBits and as PDF RunLength. Nothing panics,
//! the output bound holds, and what decodes re-encodes to the same bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::{packbits, runlength};

const LIMIT: usize = 1 << 20;

fuzz_target!(|data: &[u8]| {
    if let Ok(out) = packbits::decompress(data, LIMIT) {
        assert!(out.len() <= LIMIT, "packbits exceeded its own bound");
        let again = packbits::decompress(&packbits::compress(&out), LIMIT).unwrap();
        assert_eq!(again, out, "packbits re-encoding changed the data");
    }
    if let Ok((out, used)) = runlength::decompress_prefix(data, LIMIT) {
        assert!(out.len() <= LIMIT, "runlength exceeded its own bound");
        assert!(used <= data.len());
        let again = runlength::decompress(&runlength::compress(&out), LIMIT).unwrap();
        assert_eq!(again, out, "runlength re-encoding changed the data");
    }
});
