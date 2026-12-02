//! Decode arbitrary bytes as Zstandard, one-shot and streamed, with and
//! without a dictionary. Nothing panics, the output bound holds, and
//! streaming agrees with one-shot.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::zstd::{self, Decoder, Dictionary};

const LIMIT: usize = 1 << 22;

/// Raw content, so frames that reach back into a dictionary can be explored.
const DICTIONARY: &[u8] = b"the quick brown fox jumps over the lazy dog 0123456789 \
    {\"key\": \"value\", \"list\": [1, 2, 3]} <html><body></body></html>";

fuzz_target!(|input: &[u8]| {
    let Some((&mode, data)) = input.split_first() else {
        return;
    };
    let dictionary = (mode & 1 == 1).then(|| Dictionary::new(DICTIONARY).unwrap());
    let whole = match &dictionary {
        Some(d) => zstd::decompress_with_dictionary(data, d, LIMIT),
        None => zstd::decompress(data, LIMIT),
    };
    if let Ok(out) = &whole {
        assert!(out.len() <= LIMIT, "zstd exceeded its own bound");
    }
    let mut decoder = match dictionary {
        Some(d) => Decoder::with_dictionary(d, LIMIT),
        None => Decoder::new(LIMIT),
    };
    let chunk = usize::from(mode >> 1).max(1);
    let mut streamed = Vec::new();
    let mut result = Ok(());
    for piece in data.chunks(chunk) {
        match decoder.push(piece) {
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
