//! Decode arbitrary bytes as an LZ4 block and as LZ4 frames. Nothing
//! panics, the output bound holds, and whatever block decodes re-encodes
//! and decodes back to the same bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::ErrorKind;
use otf_compress::lz4::{self, Level, frame};
use otf_compress_fuzz::{Rng, decode_cut, made, record};

const LIMIT: usize = 1 << 20;

fuzz_target!(|input: &[u8]| {
    let mut reached = check(input);
    let level = |choice: u8| Level::new(1 + choice % 12).unwrap();
    let block = made(input, |choice, plain| {
        lz4::compress(plain, level(choice)).unwrap()
    });
    let framed = made(input, |choice, plain| {
        let options = frame::Options {
            level: level(choice),
            block_size: frame::BlockSize::Max64KiB,
            independent_blocks: choice & 0x10 != 0,
            content_checksum: choice & 0x20 != 0,
            block_checksum: choice & 0x40 != 0,
            content_size: choice & 0x80 != 0,
        };
        frame::compress_with(plain, &options).unwrap()
    });
    for stream in [block, framed].into_iter().flatten() {
        reached |= check(&stream);
    }
    record(reached);
});

/// Returns whether anything was decoded.
fn check(data: &[u8]) -> bool {
    // With no room at all, a block fails for want of it only once it has
    // something to put there.
    let first = lz4::decompress(data, 0);
    let mut reached = first.is_err_and(|e| e.kind() == ErrorKind::LimitExceeded);
    if let Ok(out) = lz4::decompress(data, LIMIT) {
        assert!(out.len() <= LIMIT);
        reached |= !out.is_empty();
        let again = lz4::compress(&out, Level::FAST).unwrap();
        assert_eq!(lz4::decompress(&again, out.len()).unwrap(), out);
    }
    reached |= frames(data);
    // Behind a frame header (linked 64 KiB blocks, no checksums), so the
    // fuzzer reaches block parsing without finding the header checksum.
    let mut framed = vec![0x04, 0x22, 0x4D, 0x18, 0x40, 0x40, 0xC0];
    framed.extend_from_slice(data);
    reached | frames(&framed)
}

/// Decode frames whole, and with input and output cut at random. Returns
/// whether anything was decoded.
fn frames(data: &[u8]) -> bool {
    let whole = frame::decompress(data, LIMIT);
    let mut decoder = frame::Decoder::new(LIMIT);
    let mut rng = Rng::new(data.len() as u64 * 0x9E37_79B9 + 7);
    let (out, result) = decode_cut(data, &mut rng, LIMIT, |i, o| decoder.decode_into(i, o));
    let result = result.and_then(|()| decoder.finish());
    match (whole, result) {
        (Ok(whole), Ok(rest)) => assert!(rest.is_empty() && whole == out, "streaming disagrees"),
        (Err(a), Err(b)) => assert_eq!(a.kind(), b.kind()),
        (a, b) => panic!("one-shot {:?}, streamed {b:?}", a.map(|o| o.len())),
    }
    !out.is_empty()
}
