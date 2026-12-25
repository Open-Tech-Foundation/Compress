//! Decode arbitrary bytes as gzip, one-shot and streamed. Nothing panics, the
//! output bound holds, and streaming, with its input and output cut at random,
//! agrees with one-shot.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::{Level, gzip};
use otf_compress_fuzz::{Rng, decode_cut, made, record};

const LIMIT: usize = 1 << 22;

fuzz_target!(|input: &[u8]| {
    let mut reached = check(input);
    let stream = made(input, |choice, plain| {
        let header = gzip::Header {
            name: (choice & 0x10 != 0).then(|| b"name".to_vec()),
            extra: (choice & 0x20 != 0).then(|| vec![choice; 6]),
            header_crc: choice & 0x40 != 0,
            ..gzip::Header::default()
        };
        let level = Level::new(choice % 10).unwrap();
        let mut stream = gzip::compress_with(plain, level, &header).unwrap();
        if choice & 0x80 != 0 {
            // A second member.
            stream.extend(gzip::compress(b"and more", level).unwrap());
        }
        stream
    });
    if let Some(stream) = stream {
        reached |= check(&stream);
    }
    record(reached);
});

/// Returns whether anything was decoded.
fn check(data: &[u8]) -> bool {
    let whole = gzip::decompress(data, LIMIT);
    if let Ok(out) = &whole {
        assert!(out.len() <= LIMIT, "gzip exceeded its own bound");
    }
    let mut decoder = gzip::Decoder::new(LIMIT);
    let mut rng = Rng::new(data.len() as u64 * 0x9E37_79B9 + 7);
    let (mut streamed, mut result) =
        decode_cut(data, &mut rng, LIMIT, |i, o| decoder.decode_into(i, o));
    if result.is_ok() {
        result = decoder.finish().map(|out| streamed.extend(out));
    }
    let reached = !streamed.is_empty();
    match (whole, result) {
        (Ok(out), Ok(())) => assert_eq!(out, streamed, "streaming and one-shot disagree"),
        (Err(_), Err(_)) => {}
        (whole, streamed) => panic!(
            "one-shot {:?} but streamed {:?}",
            whole.map(|o| o.len()),
            streamed
        ),
    }
    reached
}
