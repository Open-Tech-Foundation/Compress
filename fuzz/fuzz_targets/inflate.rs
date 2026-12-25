//! Inflate arbitrary bytes, one-shot and streamed. The properties are that
//! nothing panics, that the output bound is honoured, and that streaming
//! agrees with one-shot. Then the same for a stream made from the input
//! and damaged.
//!
//! This is the component where a bad back-reference would be a memory-safety
//! bug in a language that allowed one; `unsafe_code = "forbid"` makes that
//! unrepresentable, and this checks the remaining failure mode — a panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::{Level, ZlibStream, inflate_to, zlib, zlib_decompress};
use otf_compress_fuzz::{Rng, decode_cut, made, record};

const LIMIT: usize = 1 << 22;

fuzz_target!(|input: &[u8]| {
    let mut reached = check(input);
    let stream = made(input, |choice, plain| {
        zlib::compress(plain, Level::new(choice % 10).unwrap()).unwrap()
    });
    if let Some(stream) = stream {
        reached |= check(&stream);
        // Without the zlib header, a raw stream and some bytes after it.
        reached |= check(stream.get(2..).unwrap_or(&[]));
    }
    record(reached);
});

/// Returns whether anything was decoded.
fn check(data: &[u8]) -> bool {
    let mut reached = false;
    if let Ok(out) = inflate_to(data, LIMIT) {
        assert!(out.len() <= LIMIT, "inflate exceeded its own bound");
        reached = !out.is_empty();
    }
    let whole = zlib_decompress(data, LIMIT);
    if let Ok(out) = &whole {
        assert!(out.len() <= LIMIT, "zlib_decompress exceeded its own bound");
    }

    // The same bytes with input and output cut must give the same answer.
    let mut stream = ZlibStream::new(LIMIT);
    let mut rng = Rng::new(data.len() as u64 * 0x9E37_79B9 + 7);
    let (mut streamed, result) = decode_cut(data, &mut rng, LIMIT, |i, o| stream.decode_into(i, o));
    let mut failed = result.is_err();
    if !failed {
        match stream.finish() {
            Ok(out) => streamed.extend(out),
            Err(_) => failed = true,
        }
    }
    if let Ok(out) = whole {
        assert!(!failed, "streaming rejected what one-shot accepted");
        assert_eq!(out, streamed, "streaming and one-shot disagree");
    } else {
        assert!(failed, "streaming accepted what one-shot rejected");
    }
    reached || !streamed.is_empty()
}
