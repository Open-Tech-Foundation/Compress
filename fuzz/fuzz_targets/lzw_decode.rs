//! Decode arbitrary bytes as LZW in every dialect and code width. The
//! properties are that nothing panics, that the output bound is honoured, and
//! that whatever decodes re-encodes to the same bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::{BitOrder, LzwDecoder, LzwEncoder};

const LIMIT: usize = 1 << 20;

fuzz_target!(|data: &[u8]| {
    // The first byte picks the dialect and width, so the fuzzer explores both.
    let Some((&selector, data)) = data.split_first() else {
        return;
    };
    let order = if selector & 0x80 == 0 {
        BitOrder::LsbFirst
    } else {
        BitOrder::MsbFirst
    };
    let width = 2 + u32::from(selector & 0x0F) % 10; // 2..=11

    let Ok(decoder) = LzwDecoder::new(order, width) else {
        return;
    };
    let Ok(out) = decoder.decode(data, LIMIT) else {
        return;
    };
    assert!(out.len() <= LIMIT, "lzw decode exceeded its own bound");

    // Symbols above the alphabet are not encodable at this width.
    if out.iter().all(|&b| u32::from(b) < (1 << width)) {
        if let Ok(encoder) = LzwEncoder::new(order, width) {
            let again = decoder
                .decode(&encoder.encode(&out), LIMIT)
                .unwrap_or_else(|e| panic!("our own encoding failed to decode: {e}"));
            assert_eq!(again, out, "re-encoding changed the data");
        }
    }
});
