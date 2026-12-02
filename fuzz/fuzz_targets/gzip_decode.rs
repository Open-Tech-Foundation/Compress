//! Decode arbitrary bytes as gzip, one-shot and streamed. Nothing panics, the
//! output bound holds, and streaming agrees with one-shot.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::gzip;

const LIMIT: usize = 1 << 22;

fuzz_target!(|data: &[u8]| {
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
    match (whole, result) {
        (Ok(out), Ok(())) => assert_eq!(out, streamed, "streaming and one-shot disagree"),
        (Err(_), Err(_)) => {}
        (whole, streamed) => panic!(
            "one-shot {:?} but streamed {:?}",
            whole.map(|o| o.len()),
            streamed
        ),
    }
});
