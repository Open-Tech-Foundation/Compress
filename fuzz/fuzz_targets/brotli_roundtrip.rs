//! Compress arbitrary bytes with Brotli at a quality and window the input
//! picks, streamed in pieces with flushes, and decode them back exactly.
//!
//! Windows stop at 18 bits and qualities at 9: larger windows cost a large
//! allocation per run, and qualities 10–11 run an optimal parser that is
//! very slow under the sanitizer; both starve the fuzzer, and the
//! conformance and `brotli`-tool tests cover them.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::brotli::{self, Encoder, Options, Quality};
use otf_compress_fuzz::{expand, record};

fuzz_target!(|input: &[u8]| {
    let Some((&[q, w, c], data)) = input.split_first_chunk::<3>() else {
        return record(false);
    };
    let options = Options {
        quality: Quality::new(q % 10).unwrap(),
        window_bits: 10 + w % 9,
    };
    // As it is, and as a recipe for more.
    let step = usize::from(c).max(1) * 16;
    check(data, &options, step);
    check(&expand(data), &options, step * 64);
    record(!data.is_empty());
});

fn check(data: &[u8], options: &Options, step: usize) {
    let mut encoder = Encoder::new(options).unwrap();
    let mut packed = Vec::new();
    for (i, piece) in data.chunks(step).enumerate() {
        packed.extend(encoder.push(piece).unwrap());
        if i % 3 == 0 {
            packed.extend(encoder.flush().unwrap());
        }
    }
    packed.extend(encoder.finish().unwrap());
    assert_eq!(brotli::decompress(&packed, data.len()).unwrap(), data);
}
