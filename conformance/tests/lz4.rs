//! LZ4 against `lz4_flex`, the main Rust implementation, blocks and frames
//! both ways; and against liblz4 1.10 as the `lz4` crate bundles it: our
//! level 1 is its default compressor byte for byte, and it decodes our
//! blocks at every level and we its high compression ones.

use std::io::{Read, Write};

use lz4_flex::frame::{
    BlockMode, BlockSize as FlexBlockSize, FrameDecoder, FrameEncoder, FrameInfo,
};
use otf_compress::lz4::frame::{self, BlockSize};
use otf_compress::lz4::{self, Level};
use otf_compress_conformance::corpus;

/// The shared corpus and the Canterbury files.
fn inputs() -> Vec<(String, Vec<u8>)> {
    let mut inputs = corpus();
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vectors/brotli");
    for name in ["alice29.txt", "lcet10.txt", "plrabn12.txt", "mapsdatazrh"] {
        if let Ok(data) = std::fs::read(dir.join(name)) {
            inputs.push((name.to_string(), data));
        }
    }
    inputs
}

#[test]
fn lz4_flex_decodes_our_blocks() {
    for (name, data) in inputs() {
        for level in [1, 4, 9, 12] {
            let ours = lz4::compress(&data, Level::new(level).unwrap()).unwrap();
            let back = lz4_flex::block::decompress(&ours, data.len()).unwrap();
            assert!(back == data, "{name} at level {level}");
        }
    }
}

#[test]
fn we_decode_lz4_flex_blocks() {
    for (name, data) in inputs() {
        let theirs = lz4_flex::block::compress(&data);
        assert!(
            lz4::decompress(&theirs, data.len()).unwrap() == data,
            "{name}"
        );
    }
}

#[test]
fn level_1_is_bundled_liblz4_byte_for_byte() {
    for (name, data) in inputs() {
        let theirs = ::lz4::block::compress(&data, None, false).unwrap();
        assert!(
            lz4::compress(&data, Level::FAST).unwrap() == theirs,
            "{name}"
        );
    }
}

#[test]
fn bundled_liblz4_and_we_decode_each_others_blocks() {
    for (name, data) in inputs() {
        let n = i32::try_from(data.len()).unwrap();
        for level in [3, 9, 12] {
            let ours = lz4::compress(&data, Level::new(level).unwrap()).unwrap();
            assert!(
                ::lz4::block::decompress(&ours, Some(n)).unwrap() == data,
                "{name} at {level}"
            );
            // liblz4's level 12 crashes given an empty Rust slice, whose
            // pointer is dangling; `tests/reference_lz4.rs` covers the
            // empty input at level 12 with a real buffer.
            if data.is_empty() && level == 12 {
                continue;
            }
            let mode = ::lz4::block::CompressionMode::HIGHCOMPRESSION(i32::from(level));
            let theirs = ::lz4::block::compress(&data, Some(mode), false).unwrap();
            assert!(
                lz4::decompress(&theirs, data.len()).unwrap() == data,
                "{name} at {level}"
            );
        }
    }
}

/// The option sets both sides are tried with: (ours, `lz4_flex`'s).
fn options() -> Vec<(frame::Options, FrameInfo)> {
    let mut all = Vec::new();
    for (ours, theirs) in [
        (BlockSize::Max64KiB, FlexBlockSize::Max64KB),
        (BlockSize::Max256KiB, FlexBlockSize::Max256KB),
        (BlockSize::Max4MiB, FlexBlockSize::Max4MB),
    ] {
        for independent in [true, false] {
            for checks in [false, true] {
                let options = frame::Options {
                    block_size: ours,
                    independent_blocks: independent,
                    content_checksum: checks,
                    block_checksum: checks,
                    ..frame::Options::default()
                };
                let info = FrameInfo::new()
                    .block_size(theirs)
                    .block_mode(if independent {
                        BlockMode::Independent
                    } else {
                        BlockMode::Linked
                    })
                    .content_checksum(checks)
                    .block_checksums(checks);
                all.push((options, info));
            }
        }
    }
    all
}

#[test]
fn lz4_flex_decodes_our_frames() {
    for (name, data) in inputs() {
        for (options, _) in options() {
            let ours = frame::compress_with(&data, &options).unwrap();
            let mut back = Vec::new();
            FrameDecoder::new(&ours[..]).read_to_end(&mut back).unwrap();
            assert!(back == data, "{name} with {options:?}");
        }
    }
}

#[test]
fn we_decode_lz4_flex_frames_in_any_chunking() {
    for (name, data) in inputs() {
        for (_, info) in options() {
            let mut encoder = FrameEncoder::with_frame_info(info.clone(), Vec::new());
            encoder.write_all(&data).unwrap();
            let theirs = encoder.finish().unwrap();
            assert!(
                frame::decompress(&theirs, data.len()).unwrap() == data,
                "{name}"
            );
            for size in [1, 4093] {
                if size == 1 && data.len() > 100_000 {
                    continue;
                }
                let mut decoder = frame::Decoder::new(data.len());
                let mut out = Vec::new();
                for piece in theirs.chunks(size) {
                    out.extend(decoder.push(piece).unwrap());
                }
                out.extend(decoder.finish().unwrap());
                assert!(out == data, "{name} in pieces of {size}");
            }
        }
    }
}
