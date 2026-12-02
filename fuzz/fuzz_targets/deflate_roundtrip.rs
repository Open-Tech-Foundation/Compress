//! Compress arbitrary bytes with our deflate, zlib and gzip encoders at a
//! level the input picks, and decode them back exactly.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::{Level, deflate, gzip, zlib};

fuzz_target!(|input: &[u8]| {
    let Some((&level, data)) = input.split_first() else {
        return;
    };
    let level = Level::new(level % 10).unwrap();
    let packed = deflate::compress(data, level).unwrap();
    assert_eq!(deflate::decompress(&packed, data.len()).unwrap(), data);
    let packed = zlib::compress(data, level).unwrap();
    assert_eq!(zlib::decompress(&packed, data.len()).unwrap(), data);
    let packed = gzip::compress(data, level).unwrap();
    assert_eq!(gzip::decompress(&packed, data.len()).unwrap(), data);
});
