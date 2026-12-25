//! Decode arbitrary bytes as PackBits and as PDF RunLength. Nothing panics,
//! the output bound holds, and what decodes re-encodes to the same bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::{packbits, runlength};
use otf_compress_fuzz::{made, record};

const LIMIT: usize = 1 << 20;

fuzz_target!(|input: &[u8]| {
    let mut reached = check(input);
    let stream = made(input, |choice, plain| match choice & 1 {
        0 => packbits::compress(plain),
        _ => runlength::compress(plain),
    });
    if let Some(stream) = stream {
        reached |= check(&stream);
    }
    record(reached);
});

/// Returns whether anything was decoded.
fn check(data: &[u8]) -> bool {
    let mut reached = false;
    if let Ok(out) = packbits::decompress(data, LIMIT) {
        assert!(out.len() <= LIMIT, "packbits exceeded its own bound");
        reached |= !out.is_empty();
        let again = packbits::decompress(&packbits::compress(&out), LIMIT).unwrap();
        assert_eq!(again, out, "packbits re-encoding changed the data");
    }
    if let Ok((out, used)) = runlength::decompress_prefix(data, LIMIT) {
        assert!(out.len() <= LIMIT, "runlength exceeded its own bound");
        reached |= !out.is_empty();
        assert!(used <= data.len());
        let again = runlength::decompress(&runlength::compress(&out), LIMIT).unwrap();
        assert_eq!(again, out, "runlength re-encoding changed the data");
    }
    reached
}
