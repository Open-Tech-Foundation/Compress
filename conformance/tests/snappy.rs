//! Snappy against `snap`, the main Rust implementation: raw and framed
//! streams both ways on the shared corpus and Google's test files, in any
//! chunking for the framed decoder.

use std::io::{Read, Write};

use otf_compress::snappy::{self, frame};
use otf_compress_conformance::corpus;

/// The shared corpus and the Canterbury files Google's own Snappy tests use.
fn inputs() -> Vec<(String, Vec<u8>)> {
    let mut inputs = corpus();
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vectors/brotli");
    for name in [
        "alice29.txt",
        "asyoulik.txt",
        "lcet10.txt",
        "plrabn12.txt",
        "mapsdatazrh",
    ] {
        if let Ok(data) = std::fs::read(dir.join(name)) {
            inputs.push((name.to_string(), data));
        }
    }
    inputs
}

#[test]
fn snap_decodes_our_raw_streams() {
    for (name, data) in inputs() {
        let ours = snappy::compress(&data).unwrap();
        let back = snap::raw::Decoder::new().decompress_vec(&ours).unwrap();
        assert!(back == data, "{name}");
    }
}

#[test]
fn we_decode_snap_raw_streams() {
    for (name, data) in inputs() {
        let theirs = snap::raw::Encoder::new().compress_vec(&data).unwrap();
        assert_eq!(snappy::decompressed_len(&theirs).unwrap(), data.len());
        assert!(
            snappy::decompress(&theirs, data.len()).unwrap() == data,
            "{name}"
        );
    }
}

#[test]
fn snap_decodes_our_framed_streams() {
    for (name, data) in inputs() {
        let ours = frame::compress(&data).unwrap();
        let mut back = Vec::new();
        snap::read::FrameDecoder::new(&ours[..])
            .read_to_end(&mut back)
            .unwrap();
        assert!(back == data, "{name}");
    }
}

#[test]
fn we_decode_snap_framed_streams_in_any_chunking() {
    for (name, data) in inputs() {
        let mut writer = snap::write::FrameEncoder::new(Vec::new());
        writer.write_all(&data).unwrap();
        let theirs = writer.into_inner().unwrap();
        assert!(
            frame::decompress(&theirs, data.len()).unwrap() == data,
            "{name}"
        );
        for size in [1, 7, 4096, 100_000] {
            let mut decoder = frame::Decoder::new(data.len());
            let mut out = Vec::new();
            for piece in theirs.chunks(size) {
                out.extend(decoder.push(piece).unwrap());
            }
            out.extend(decoder.finish().unwrap());
            assert!(out == data, "{name}, pieces of {size}");
        }
    }
}
