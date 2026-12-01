//! Brotli decoding: Google's test vectors, and the reference encoder at every
//! quality (0–11) and every RFC 7932 window (10–24).
//!
//! The vectors come from `fetch-vectors.sh`; without them this fails rather
//! than passing vacuously.

use std::path::PathBuf;

use otf_compress::brotli;
use otf_compress_conformance::{Rng, corpus};

fn vectors() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vectors/brotli");
    assert!(
        dir.join("alice29.txt").exists(),
        "run conformance/fetch-vectors.sh first"
    );
    dir
}

/// Decode one-shot and in `chunk`-byte pieces; both must agree.
fn decode_both_ways(data: &[u8], limit: usize, chunk: usize) -> Vec<u8> {
    let whole = brotli::decompress(data, limit).unwrap();
    let mut decoder = brotli::Decoder::new(limit);
    let mut streamed = Vec::new();
    for piece in data.chunks(chunk) {
        streamed.extend(decoder.push(piece).unwrap());
    }
    streamed.extend(decoder.finish().unwrap());
    assert!(whole == streamed, "streaming and one-shot disagree");
    whole
}

fn reference_compress(data: &[u8], quality: i32, lgwin: i32, large_window: bool) -> Vec<u8> {
    let params = ::brotli::enc::BrotliEncoderParams {
        quality,
        lgwin,
        large_window,
        ..Default::default()
    };
    let mut out = Vec::new();
    ::brotli::BrotliCompress(&mut &data[..], &mut out, &params).unwrap();
    out
}

#[test]
fn google_test_vectors_decode_exactly() {
    let dir = vectors();
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_string();
        let Some(original) = name
            .split(".compressed")
            .next()
            .filter(|_| name.contains(".compressed"))
        else {
            continue;
        };
        let expected = std::fs::read(dir.join(original)).unwrap();
        let packed = std::fs::read(&path).unwrap();
        for chunk in [1, 7, 4096, usize::MAX] {
            let chunk = chunk.min(packed.len().max(1));
            let out = decode_both_ways(&packed, expected.len(), chunk);
            assert!(out == expected, "{name}, chunk {chunk}");
        }
        // One byte short of the output is a limit error, never a short read.
        if !expected.is_empty() {
            assert!(
                brotli::decompress(&packed, expected.len() - 1).is_err(),
                "{name}: limit"
            );
        }
        checked += 1;
    }
    assert!(checked >= 40, "only {checked} vectors found");
}

#[test]
fn truncated_vectors_are_errors() {
    let dir = vectors();
    for name in [
        "alice29.txt.compressed",
        "quickfox_repeated.compressed",
        "backward65536.compressed",
        "x.compressed",
    ] {
        let packed = std::fs::read(dir.join(name)).unwrap();
        let step = (packed.len() / 300).max(1);
        for len in (0..packed.len()).step_by(step) {
            assert!(
                brotli::decompress(&packed[..len], 1 << 24).is_err(),
                "{name} truncated to {len}"
            );
        }
    }
}

#[test]
fn every_quality_and_window_decodes() {
    let mut rng = Rng::new(0xB207_1150);
    let text: Vec<u8> = include_str!("../src/lib.rs")
        .bytes()
        .cycle()
        .take(60_000)
        .collect();
    let mut mixed = rng.bytes(20_000, 256);
    mixed.extend_from_slice(&text[..30_000]);
    mixed.extend(rng.bytes(500, 3).iter().cycle().take(40_000));
    let inputs = [Vec::new(), b"a".to_vec(), text, mixed, vec![0; 100_000]];
    for data in &inputs {
        for quality in 0..=11 {
            for lgwin in 10..=24 {
                let packed = reference_compress(data, quality, lgwin, false);
                let out = decode_both_ways(&packed, data.len(), 1000);
                assert!(
                    out == *data,
                    "{} bytes, quality {quality}, window {lgwin}",
                    data.len()
                );
            }
        }
    }
}

#[test]
fn the_shared_corpus_round_trips_through_the_reference() {
    for (name, data) in corpus() {
        for quality in [1, 5, 9] {
            let packed = reference_compress(&data, quality, 22, false);
            assert!(
                decode_both_ways(&packed, data.len(), 65_536) == data,
                "{name}, quality {quality}"
            );
        }
    }
}

#[test]
fn large_window_streams_are_refused() {
    // A valid stream in the non-RFC large-window format, as Dropbox's own
    // decoder in large-window mode confirms. RFC 7932 has no such format,
    // and accepting it would let input demand a window of up to 1 GiB.
    let data = b"large window ".repeat(1000);
    let packed = reference_compress(&data, 5, 26, true);
    let mut check = Vec::new();
    ::brotli::BrotliDecompress(&mut &packed[..], &mut check).unwrap();
    assert_eq!(
        check, data,
        "the reference accepts its own large-window stream"
    );
    let error = brotli::decompress(&packed, 1 << 20).unwrap_err();
    assert!(error.detail().contains("window bits"), "{error}");
}
