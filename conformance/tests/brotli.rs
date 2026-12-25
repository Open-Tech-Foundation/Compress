//! Brotli: decoding Google's test vectors and the reference encoder's output
//! at every quality (0–11) and RFC 7932 window (10–24); encoding byte for
//! byte as Dropbox's encoder does given the same settings, which shows our
//! wrapper passes them through. Our decoder is compared with Dropbox's too,
//! on streams damaged in every way a few edits can.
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

fn reference_whole(data: &[u8], quality: u8, window_bits: u8) -> Vec<u8> {
    use ::brotli::enc::encode::{
        BrotliEncoderOperation, BrotliEncoderParameter, BrotliEncoderStateStruct,
    };

    let mut state = BrotliEncoderStateStruct::new(::brotli::enc::StandardAlloc::default());
    state.set_parameter(
        BrotliEncoderParameter::BROTLI_PARAM_QUALITY,
        u32::from(quality),
    );
    state.set_parameter(
        BrotliEncoderParameter::BROTLI_PARAM_LGWIN,
        u32::from(window_bits),
    );
    state.set_parameter(
        BrotliEncoderParameter::BROTLI_PARAM_SIZE_HINT,
        data.len() as u32,
    );
    let mut out = Vec::new();
    let mut buffer = vec![0_u8; 1 << 16];
    for (operation, input) in [
        (BrotliEncoderOperation::BROTLI_OPERATION_PROCESS, data),
        (BrotliEncoderOperation::BROTLI_OPERATION_FINISH, &[][..]),
    ] {
        let mut available_in = input.len();
        let mut offset = 0;
        loop {
            let mut available_out = buffer.len();
            let mut written = 0;
            let mut total = None;
            assert!(state.compress_stream(
                operation,
                &mut available_in,
                input,
                &mut offset,
                &mut available_out,
                &mut buffer,
                &mut written,
                &mut total,
                &mut |_, _, _, _| ()
            ));
            out.extend_from_slice(&buffer[..written]);
            let done = match operation {
                BrotliEncoderOperation::BROTLI_OPERATION_FINISH => state.is_finished(),
                _ => available_in == 0 && !state.has_more_output(),
            };
            if done && written < buffer.len() {
                break;
            }
        }
    }
    out
}

#[test]
fn our_encoder_is_dropboxs_given_the_same_settings() {
    use otf_compress::brotli::{Options, Quality};

    let mut rng = Rng::new(0xB207_E7C0);
    let text: Vec<u8> = include_str!("../src/lib.rs")
        .bytes()
        .cycle()
        .take(80_000)
        .collect();
    let inputs = [
        Vec::new(),
        b"x".to_vec(),
        text,
        rng.bytes(50_000, 256),
        rng.bytes(70_000, 4),
    ];
    for data in &inputs {
        for quality in 0..=11 {
            for window_bits in [10, 16, 22, 24] {
                let options = Options {
                    quality: Quality::new(quality).unwrap(),
                    window_bits,
                };
                let ours = brotli::compress_with(data, &options).unwrap();
                // Dropbox's encoder with its own standard allocator, given the
                // whole input in one call and the same size hint, as ours is.
                // (`BrotliCompress` reads in pieces, and at qualities 0–1
                // Brotli's fast path encodes each piece as it comes, so its
                // bytes depend on that chunking.)
                let theirs = reference_whole(data, quality, window_bits);
                assert!(
                    ours == theirs,
                    "{} bytes, quality {quality}, window {window_bits}",
                    data.len()
                );
                let mut back = Vec::new();
                ::brotli::BrotliDecompress(&mut &ours[..], &mut back).unwrap();
                assert!(back == *data);
            }
        }
    }
}

/// Our decoder and Dropbox's on the same bytes: the same output, or an error
/// from both of the same kind. Returns whether it was output.
fn assert_agrees(stream: &[u8], what: &str) -> bool {
    use otf_compress::ErrorKind;

    const LIMIT: usize = 1 << 22;
    let ours = brotli::decompress(stream, LIMIT);
    let theirs = otf_compress_conformance::dropbox::decompress(stream, LIMIT);
    match (&ours, &theirs) {
        (Ok(a), Ok(b)) => assert!(a == b, "{what}: outputs differ"),
        // Ours refuses a meta-block that would pass the limit at its header,
        // so whatever else may be wrong with it goes unseen.
        (Err(a), _) if a.kind() == ErrorKind::LimitExceeded => {
            assert!(theirs.is_err(), "{what}: {a}, but theirs decodes");
        }
        // Ours refuses some faults at once that theirs sees only after reading
        // on. So with more to read, theirs must come to refuse it as well.
        (Err(a), Err("truncated")) if a.kind() == ErrorKind::Malformed => {
            let mut longer = stream.to_vec();
            longer.extend(Rng::new(0xB207_3000).bytes(5_000, 256));
            let theirs = otf_compress_conformance::dropbox::decompress(&longer, LIMIT);
            assert_eq!(theirs, Err("malformed"), "{what}: ours {a}");
        }
        (Err(a), Err(b)) => {
            let kind = match *b {
                "truncated" => ErrorKind::Truncated,
                _ => ErrorKind::Malformed,
            };
            assert_eq!(a.kind(), kind, "{what}: ours {a}, theirs {b}");
        }
        _ => panic!(
            "{what}: ours {:?}, theirs {:?}",
            ours.map(|o| o.len()),
            theirs.map(|o| o.len())
        ),
    }
    ours.is_ok()
}

/// Streams of every kind: Google's vectors, and small inputs at each quality
/// and several windows.
fn streams() -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(vectors()).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_string();
        let packed = std::fs::read(&path).unwrap();
        if name.contains(".compressed") && packed.len() < 200_000 {
            out.push((name, packed));
        }
    }
    let mut rng = Rng::new(0xB207_D1FF);
    let mut mixed = include_bytes!("../src/lib.rs").to_vec();
    mixed.extend(rng.bytes(1_000, 256));
    mixed.extend(rng.bytes(300, 5).iter().cycle().take(5_000));
    for quality in 0..=11 {
        for window in [10, 17, 24] {
            let packed = reference_compress(&mixed, quality, window, false);
            out.push((format!("mixed, quality {quality}, window {window}"), packed));
        }
    }
    out
}

#[test]
fn our_decoder_agrees_with_dropboxs_on_the_corpus() {
    for (name, stream) in streams() {
        assert!(assert_agrees(&stream, &name), "{name}");
    }
    for (name, data) in corpus() {
        for quality in [0, 3, 6, 10] {
            let packed = reference_compress(&data, quality, 18, false);
            assert!(assert_agrees(
                &packed,
                &format!("{name}, quality {quality}")
            ));
        }
    }
}

#[test]
fn our_decoder_agrees_with_dropboxs_on_damaged_streams() {
    let streams = streams();
    let (mut good, mut bad) = (0, 0);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..4_u64)
            .map(|worker| {
                let streams = &streams;
                scope.spawn(move || {
                    let mut rng = Rng::new(0xDA3A_6ED0 + 2 * worker);
                    let mut counts = (0, 0);
                    for round in 0..15_000 {
                        let (name, stream) = &streams[rng.next() as usize % streams.len()];
                        let mut stream = stream.clone();
                        for _ in 0..=rng.next() % 3 {
                            if stream.is_empty() {
                                break;
                            }
                            // Half of them in the headers at the start.
                            let within = if rng.next() % 2 == 0 { 64 } else { usize::MAX };
                            let at = rng.next() as usize % stream.len().min(within);
                            match rng.next() % 5 {
                                0 | 1 => stream[at] ^= 1 << (rng.next() % 8),
                                2 => stream[at] = rng.next() as u8,
                                3 => stream.truncate(at + 1),
                                _ => stream.insert(at, rng.next() as u8),
                            }
                        }
                        let what = format!("worker {worker}, round {round}, {name}");
                        if assert_agrees(&stream, &what) {
                            counts.0 += 1;
                        } else {
                            counts.1 += 1;
                        }
                    }
                    counts
                })
            })
            .collect();
        for worker in workers {
            let counts = worker.join().unwrap();
            good += counts.0;
            bad += counts.1;
        }
    });
    // Without a checksum in the format, plenty of damage decodes to
    // something: then both must decode it to the same thing.
    assert!(good > 1_000 && bad > 1_000, "{good} decoded, {bad} did not");
}
