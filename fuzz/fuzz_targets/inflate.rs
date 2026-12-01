//! Inflate arbitrary bytes, one-shot and streamed. The properties are that
//! nothing panics, that the output bound is honoured, and that streaming
//! agrees with one-shot.
//!
//! This is the component where a bad back-reference would be a memory-safety
//! bug in a language that allowed one; `unsafe_code = "forbid"` makes that
//! unrepresentable, and this checks the remaining failure mode — a panic.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::{ZlibStream, inflate_to, zlib_decompress};

const LIMIT: usize = 1 << 22;

fuzz_target!(|data: &[u8]| {
    if let Ok(out) = inflate_to(data, LIMIT) {
        assert!(out.len() <= LIMIT, "inflate exceeded its own bound");
    }
    let whole = zlib_decompress(data, LIMIT);
    if let Ok(out) = &whole {
        assert!(out.len() <= LIMIT, "zlib_decompress exceeded its own bound");
    }

    // The same bytes in small pieces must give the same answer.
    let mut stream = ZlibStream::new(LIMIT);
    let mut streamed = Vec::new();
    let mut failed = false;
    for chunk in data.chunks(13) {
        match stream.push(chunk) {
            Ok(out) => streamed.extend(out),
            Err(_) => {
                failed = true;
                break;
            }
        }
    }
    if !failed {
        match stream.finish() {
            Ok(out) => streamed.extend(out),
            Err(_) => failed = true,
        }
    }
    if let Ok(out) = whole {
        assert!(!failed, "streaming rejected what one-shot accepted");
        assert_eq!(out, streamed, "streaming and one-shot disagree");
    }
});
