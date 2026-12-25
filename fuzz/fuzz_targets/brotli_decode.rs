//! Decode arbitrary bytes as Brotli, one-shot, streamed with input and output
//! cut at random, and with Dropbox's decoder. Nothing panics, the output
//! bound holds, and all three agree.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::ErrorKind;
use otf_compress::brotli::{self, Options, Quality};
use otf_compress_fuzz::{Rng, decode_cut, dropbox, made, record};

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
    match (&whole, dropbox::decompress(data, LIMIT)) {
        (Ok(ours), theirs) => assert_eq!(Ok(ours), theirs.as_ref(), "not as Dropbox's"),
        (Err(e), Ok(_)) => panic!("{e}, but Dropbox's decodes"),
        // Dropbox's reads on past some faults, but never sees one ours does
        // not.
        (Err(e), Err(theirs)) => {
            assert!(
                theirs == "truncated" || e.kind() != ErrorKind::Truncated,
                "{e}: {theirs}"
            );
        }
    }
    let mut decoder = brotli::Decoder::new(LIMIT);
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
