//! Compress arbitrary bytes as an LZ4 block at a level the input picks, and
//! as a frame through the streaming encoder in pieces and with options the
//! input picks, and decode them back exactly.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::lz4::{self, Level, frame};
use otf_compress_fuzz::{expand, record};

fuzz_target!(|input: &[u8]| {
    let Some((&[choice, step], data)) = input.split_first_chunk::<2>() else {
        return record(false);
    };
    // As it is, and as a recipe for more.
    let step = usize::from(step) * 64 + 1;
    check(data, choice, step);
    check(&expand(data), choice, step * 16);
    record(!data.is_empty());
});

fn check(data: &[u8], choice: u8, step: usize) {
    let level = Level::new(choice % 12 + 1).unwrap();
    let packed = lz4::compress(data, level).unwrap();
    assert!(packed.len() <= lz4::compress_bound(data.len()));
    assert_eq!(lz4::decompress(&packed, data.len()).unwrap(), data);

    let options = frame::Options {
        level,
        block_size: frame::BlockSize::Max64KiB,
        independent_blocks: choice & 0x10 != 0,
        content_checksum: choice & 0x20 != 0,
        block_checksum: choice & 0x40 != 0,
        content_size: false,
    };
    let mut encoder = frame::Encoder::new(&options);
    let mut packed = Vec::new();
    for (i, piece) in data.chunks(step).enumerate() {
        packed.extend(encoder.push(piece).unwrap());
        if choice & 0x80 != 0 && i % 3 == 2 {
            packed.extend(encoder.flush().unwrap());
        }
    }
    packed.extend(encoder.finish().unwrap());
    assert_eq!(frame::decompress(&packed, data.len()).unwrap(), data);
}
