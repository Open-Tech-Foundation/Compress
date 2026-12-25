//! Compress arbitrary bytes with our Zstandard encoder at a level the input
//! picks, one-shot and streamed, and decode both back exactly. Flag bits
//! add flushes, each of which must make everything pushed so far
//! decodable, and a raw dictionary cut from the input's start.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::zstd::{self, Decoder, Dictionary, Encoder, Level, Options};
use otf_compress_fuzz::{expand, record};

fuzz_target!(|input: &[u8]| {
    let Some((&[level, chunk, flags], data)) = input.split_first_chunk::<3>() else {
        return record(false);
    };
    // As it is, and as a recipe for more.
    let step = usize::from(chunk).max(1) * 64;
    check(data, level, chunk, flags, step);
    check(&expand(data), level, chunk, flags, step * 16);
    record(!data.is_empty());
});

fn check(data: &[u8], level: u8, chunk: u8, flags: u8, step: usize) {
    // Levels above 19 differ only in window size, which costs memory per run.
    let options = Options {
        level: Level::new(1 + level % 19).unwrap(),
        checksum: flags & 1 == 1,
    };
    let flush = flags & 2 != 0;
    // With bit 2, the first `chunk` bytes are the dictionary for the rest.
    let (dictionary, data) = if flags & 4 != 0 {
        let (content, rest) = data.split_at(usize::from(chunk).min(data.len()));
        (Some(Dictionary::new(content).unwrap()), rest)
    } else {
        (None, data)
    };
    let decode = |packed: &[u8]| match &dictionary {
        Some(d) => zstd::decompress_with_dictionary(packed, d, data.len()).unwrap(),
        None => zstd::decompress(packed, data.len()).unwrap(),
    };

    let packed = match &dictionary {
        Some(d) => zstd::compress_with_dictionary(data, &options, d).unwrap(),
        None => zstd::compress_with(data, &options).unwrap(),
    };
    assert_eq!(decode(&packed), data);

    let mut encoder = match &dictionary {
        Some(d) => Encoder::with_dictionary(&options, d),
        None => Encoder::new(&options),
    };
    let mut decoder = match &dictionary {
        Some(d) => Decoder::with_dictionary(d.clone(), data.len()),
        None => Decoder::new(data.len()),
    };
    let mut streamed = Vec::new();
    let mut decoded = Vec::new();
    let mut pushed = 0;
    for piece in data.chunks(step) {
        let mut out = encoder.push(piece).unwrap();
        pushed += piece.len();
        if flush {
            out.extend(encoder.flush().unwrap());
        }
        decoded.extend(decoder.push(&out).unwrap());
        if flush {
            assert_eq!(decoded.len(), pushed);
        }
        streamed.extend(out);
    }
    let out = encoder.finish().unwrap();
    decoded.extend(decoder.push(&out).unwrap());
    decoded.extend(decoder.finish().unwrap());
    streamed.extend(out);
    assert_eq!(decoded, data);
    assert_eq!(decode(&streamed), data);
}
