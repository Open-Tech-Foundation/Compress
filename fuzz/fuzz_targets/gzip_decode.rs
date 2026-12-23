//! Decode arbitrary bytes as gzip, one-shot and streamed. Nothing panics, the
//! output bound holds, and streaming agrees with one-shot.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::{Level, gzip};
use otf_compress_fuzz::{made, record};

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
    let mut streamed = Vec::new();
    let mut result = Ok(());
    for chunk in data.chunks(11) {
        match decoder.push(chunk) {
            Ok(out) => streamed.extend(out),
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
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
