//! Decode arbitrary bytes as raw Snappy, framed Snappy and snappy-java's
//! framing. Nothing panics, the output bound holds, and whatever raw input
//! decodes re-encodes and decodes back to the same bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::ErrorKind;
use otf_compress::snappy::{self, frame, xerial};
use otf_compress_fuzz::{Rng, decode_cut, made, record};

const LIMIT: usize = 1 << 20;

fuzz_target!(|input: &[u8]| {
    let mut reached = check(input);
    // The block format, or the framed one with its checksums.
    let stream = made(input, |choice, plain| match choice & 3 {
        3 => frame::compress(plain).unwrap(),
        _ => snappy::compress(plain).unwrap(),
    });
    if let Some(stream) = stream {
        reached |= check(&stream);
    }
    record(reached);
});

/// Returns whether anything was decoded.
fn check(data: &[u8]) -> bool {
    // Under a preamble that says it holds nothing, a first literal is refused
    // for making more than that only once all of it has been found.
    let body = snappy::decompressed_len(data)
        .ok()
        .and_then(|len| (1..=LIMIT).contains(&len).then(|| preamble(data)));
    let mut reached = body.is_some_and(|used| {
        let mut none = vec![0];
        none.extend_from_slice(&data[used..]);
        snappy::decompress(&none, 0).is_err_and(|e| e.kind() == ErrorKind::Malformed)
            && data[used..].first().is_some_and(|tag| tag & 3 == 0)
    });
    if let Ok(out) = snappy::decompress(data, LIMIT) {
        assert!(out.len() <= LIMIT);
        reached |= !out.is_empty();
        assert_eq!(snappy::decompressed_len(data).unwrap(), out.len());
        let again = snappy::compress(&out).unwrap();
        assert_eq!(snappy::decompress(&again, LIMIT).unwrap(), out);
    }
    reached |= frames(data);
    if let Ok(out) = xerial::decompress(data, LIMIT) {
        assert!(out.len() <= LIMIT);
        reached |= !out.is_empty();
    }
    // The framed decoder again, behind its stream identifier, so the
    // fuzzer reaches chunk parsing without having to find it.
    let mut framed = vec![0xFF, 6, 0, 0, b's', b'N', b'a', b'P', b'p', b'Y'];
    framed.extend_from_slice(data);
    reached | frames(&framed)
}

/// How many bytes the preamble takes.
fn preamble(data: &[u8]) -> usize {
    data.iter().take_while(|&&byte| byte & 0x80 != 0).count() + 1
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
