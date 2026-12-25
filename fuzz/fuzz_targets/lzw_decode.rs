//! Decode arbitrary bytes as LZW in every dialect, code width and
//! early-change setting. The properties are that nothing panics, that the
//! output bound is honoured, and that whatever decodes re-encodes to the same
//! bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::{BitOrder, ErrorKind, LzwDecoder, LzwEncoder};
use otf_compress_fuzz::{made, record};

const LIMIT: usize = 1 << 20;

fuzz_target!(|data: &[u8]| {
    // The first byte picks the dialect and width, so the fuzzer explores both.
    let Some((&selector, data)) = data.split_first() else {
        return record(false);
    };
    let order = if selector & 0x80 == 0 {
        BitOrder::LsbFirst
    } else {
        BitOrder::MsbFirst
    };
    let width = 2 + u32::from(selector & 0x0F) % 10; // 2..=11
    // Bit 6 flips the order's usual early change (PDF's `EarlyChange`).
    let early = (selector & 0x80 != 0) != (selector & 0x40 != 0);

    let decoder = LzwDecoder::new(order, width)
        .unwrap()
        .with_early_change(early);
    let encoder = LzwEncoder::new(order, width)
        .unwrap()
        .with_early_change(early);
    let mut reached = check(&decoder, &encoder, width, data);
    let stream = made(data, |_, plain| {
        let mask = ((1_u32 << width) - 1) as u8;
        let symbols: Vec<u8> = plain.iter().map(|b| b & mask).collect();
        encoder.encode(&symbols)
    });
    if let Some(stream) = stream {
        reached |= check(&decoder, &encoder, width, &stream);
    }
    record(reached);
});

/// Returns whether anything was decoded.
fn check(decoder: &LzwDecoder, encoder: &LzwEncoder, width: u32, data: &[u8]) -> bool {
    // With no room at all, a stream fails for want of it only once it has
    // something to put there.
    let first = decoder.decode(data, 0);
    let reached = first.is_err_and(|e| e.kind() == ErrorKind::LimitExceeded);
    let Ok(out) = decoder.decode(data, LIMIT) else {
        return reached;
    };
    assert!(out.len() <= LIMIT, "lzw decode exceeded its own bound");

    // Symbols above the alphabet are not encodable at this width.
    if out.iter().all(|&b| u32::from(b) < (1 << width)) {
        let again = decoder
            .decode(&encoder.encode(&out), LIMIT)
            .unwrap_or_else(|e| panic!("our own encoding failed to decode: {e}"));
        assert_eq!(again, out, "re-encoding changed the data");
    }
    reached
}
