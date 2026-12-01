//! Deflate and zlib against the reference C zlib (through `flate2`'s `zlib`
//! backend), both ways, at every level.

use std::io::{Read, Write};

use flate2::Compression;
use otf_compress::{Level, ZlibStream, deflate, inflate_to, zlib_compress, zlib_decompress};
use otf_compress_conformance::corpus;

fn zlib_decode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(data)
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn raw_decode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::DeflateDecoder::new(data)
        .read_to_end(&mut out)
        .unwrap();
    out
}

#[test]
fn zlib_decodes_ours() {
    for (name, data) in corpus() {
        for level in 0..=9 {
            let level_ = Level::new(level).unwrap();
            assert!(
                zlib_decode(&zlib_compress(&data, level_).unwrap()) == data,
                "{name} level {level}: zlib"
            );
            assert!(
                raw_decode(&deflate(&data, level_).unwrap()) == data,
                "{name} level {level}: deflate"
            );
        }
    }
}

#[test]
fn we_decode_zlib() {
    for (name, data) in corpus() {
        for level in 0..=9 {
            let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), Compression::new(level));
            enc.write_all(&data).unwrap();
            let theirs = enc.finish().unwrap();
            assert!(
                zlib_decompress(&theirs, data.len()).unwrap() == data,
                "{name} level {level}: zlib"
            );

            let mut stream = ZlibStream::new(data.len());
            let mut out = Vec::new();
            for chunk in theirs.chunks(4_093) {
                out.extend(stream.push(chunk).unwrap());
            }
            out.extend(stream.finish().unwrap());
            assert!(out == data, "{name} level {level}: zlib streamed");

            let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), Compression::new(level));
            enc.write_all(&data).unwrap();
            let theirs = enc.finish().unwrap();
            assert!(
                inflate_to(&theirs, data.len()).unwrap() == data,
                "{name} level {level}: deflate"
            );
        }
    }
}
