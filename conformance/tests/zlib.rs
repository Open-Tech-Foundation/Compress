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

/// The streaming encoder with sync flushes: after each flush, C zlib's
/// inflate (`Z_SYNC_FLUSH`, fed only the new output) has produced every
/// byte pushed so far; the finished stream decodes with zlib and with
/// `miniz_oxide`. Without flushes, the stream is the one-shot encoding.
#[test]
fn zlib_follows_our_stream_flush_by_flush() {
    use flate2::{Decompress, FlushDecompress};
    use otf_compress::deflate::{Encoder, Flush};
    for (name, data) in corpus() {
        for level in [0, 1, 6, 9] {
            let level_ = Level::new(level).unwrap();
            let mut encoder = Encoder::new(level_);
            let mut inflate = Decompress::new(false);
            let mut decoded = vec![0_u8; data.len() + 1];
            let mut whole = Vec::new();
            let mut pushed = 0;
            for (i, piece) in data.chunks(10_000).enumerate() {
                let mut out = encoder.push(piece).unwrap();
                pushed += piece.len();
                if i % 2 == 0 {
                    out.extend(encoder.flush(Flush::Sync).unwrap());
                }
                let start = inflate.total_in();
                while inflate.total_in() - start < out.len() as u64 {
                    let at = usize::try_from(inflate.total_in() - start).unwrap();
                    let produced = usize::try_from(inflate.total_out()).unwrap();
                    inflate
                        .decompress(&out[at..], &mut decoded[produced..], FlushDecompress::Sync)
                        .unwrap();
                }
                if i % 2 == 0 {
                    assert_eq!(
                        inflate.total_out(),
                        pushed as u64,
                        "{name} level {level}: zlib is behind after a sync flush"
                    );
                }
                whole.extend(out);
            }
            whole.extend(encoder.finish().unwrap());
            assert!(raw_decode(&whole) == data, "{name} level {level}: zlib");
            assert!(
                miniz_oxide::inflate::decompress_to_vec(&whole).unwrap() == data,
                "{name} level {level}: miniz_oxide"
            );

            let mut unflushed = Encoder::new(level_);
            let mut out = Vec::new();
            for piece in data.chunks(10_000) {
                out.extend(unflushed.push(piece).unwrap());
            }
            out.extend(unflushed.finish().unwrap());
            assert!(
                out == deflate(&data, level_).unwrap(),
                "{name} level {level}: stream differs from one-shot"
            );
        }
    }
}
