//! Decode arbitrary bytes as Brotli, one-shot and streamed. Nothing panics —
//! this is where a panic inside Dropbox's decoder would surface, since our
//! wrapper cannot catch one — the output bound holds, and streaming agrees
//! with one-shot.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::brotli::{self, Options, Quality};
use otf_compress_fuzz::{made, record};

const LIMIT: usize = 1 << 22;

fuzz_target!(|input: &[u8]| {
    let mut reached = check(input);
    let stream = made(input, |choice, plain| {
        let options = Options {
            quality: Quality::new(choice % 7).unwrap(),
            window_bits: 10 + choice / 7 % 9,
        };
        brotli::compress_with(plain, &options).unwrap()
    });
    if let Some(stream) = stream {
        reached |= check(&stream);
    }
    record(reached);
});

/// Returns whether anything was decoded.
fn check(data: &[u8]) -> bool {
    let whole = brotli::decompress(data, LIMIT);
    if let Ok(out) = &whole {
        assert!(out.len() <= LIMIT, "brotli exceeded its own bound");
    }
    let mut decoder = brotli::Decoder::new(LIMIT);
    let mut streamed = Vec::new();
    let mut result = Ok(());
    for chunk in data.chunks(17) {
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
