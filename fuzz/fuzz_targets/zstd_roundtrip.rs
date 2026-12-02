//! Compress arbitrary bytes with our Zstandard encoder at a level the input
//! picks, one-shot and streamed, and decode both back exactly.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::zstd::{self, Encoder, Level, Options};

fuzz_target!(|input: &[u8]| {
    let Some((&[level, chunk, flags], data)) = input.split_first_chunk::<3>() else {
        return;
    };
    // Levels above 19 differ only in window size, which costs memory per run.
    let options = Options {
        level: Level::new(1 + level % 19).unwrap(),
        checksum: flags & 1 == 1,
    };
    let packed = zstd::compress_with(data, &options).unwrap();
    assert_eq!(zstd::decompress(&packed, data.len()).unwrap(), data);

    let mut encoder = Encoder::new(&options);
    let mut streamed = Vec::new();
    for piece in data.chunks(usize::from(chunk).max(1) * 64) {
        streamed.extend(encoder.push(piece).unwrap());
    }
    streamed.extend(encoder.finish().unwrap());
    assert_eq!(zstd::decompress(&streamed, data.len()).unwrap(), data);
});
