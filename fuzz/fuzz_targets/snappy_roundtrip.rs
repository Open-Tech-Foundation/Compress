//! Compress arbitrary bytes as raw and framed Snappy, the framed stream
//! through its streaming encoder in pieces the input picks, and decode
//! them back exactly.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::snappy::{self, frame};
use otf_compress_fuzz::{expand, record};

fuzz_target!(|input: &[u8]| {
    let Some((&step, data)) = input.split_first() else {
        return record(false);
    };
    // As it is, and as a recipe for more.
    let step = usize::from(step) + 1;
    check(data, step);
    check(&expand(data), step * 512);
    record(!data.is_empty());
});

fn check(data: &[u8], step: usize) {
    let packed = snappy::compress(data).unwrap();
    assert!(packed.len() <= snappy::max_compressed_len(data.len()));
    assert_eq!(snappy::decompress(&packed, data.len()).unwrap(), data);

    let mut encoder = frame::Encoder::new();
    let mut packed = Vec::new();
    for (i, piece) in data.chunks(step).enumerate() {
        packed.extend(encoder.push(piece).unwrap());
        if i % 3 == 2 {
            packed.extend(encoder.flush().unwrap());
        }
    }
    packed.extend(encoder.finish().unwrap());
    assert_eq!(frame::decompress(&packed, data.len()).unwrap(), data);
}
