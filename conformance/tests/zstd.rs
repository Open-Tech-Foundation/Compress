//! Zstandard decoding against Meta's C libzstd: every level, explicit
//! windows, long-distance matching, checksums, content-size flags, trained
//! dictionaries, and the zstd repository's golden files.

use std::path::PathBuf;

use ::zstd::zstd_safe::CParameter;
use otf_compress::ErrorKind;
use otf_compress::zstd::{self, Dictionary};
use otf_compress_conformance::{Rng, corpus};

fn vectors() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vectors/zstd");
    assert!(
        dir.join("golden-decompression").exists(),
        "run conformance/fetch-vectors.sh first"
    );
    dir
}

/// Decode one-shot and in `chunk`-byte pieces; both must agree.
fn decode_both(packed: &[u8], limit: usize, chunk: usize) -> Vec<u8> {
    let whole = zstd::decompress(packed, limit).unwrap();
    let mut decoder = zstd::Decoder::new(limit);
    let mut streamed = Vec::new();
    for piece in packed.chunks(chunk.max(1)) {
        streamed.extend(decoder.push(piece).unwrap());
    }
    streamed.extend(decoder.finish().unwrap());
    assert!(whole == streamed, "streaming and one-shot disagree");
    whole
}

fn compress_with(data: &[u8], params: &[CParameter]) -> Vec<u8> {
    let mut cctx = ::zstd::bulk::Compressor::new(0).unwrap();
    for &param in params {
        cctx.set_parameter(param).unwrap();
    }
    cctx.compress(data).unwrap()
}

#[test]
fn every_level_decodes() {
    for (name, data) in corpus() {
        for level in (-7..=22).filter(|l| *l != 0) {
            let packed = ::zstd::bulk::compress(&data, level).unwrap();
            assert!(
                decode_both(&packed, data.len(), 32_771) == data,
                "{name}, level {level}"
            );
        }
    }
}

#[test]
fn frame_parameters_decode() {
    let mut rng = Rng::new(0x2575_0002);
    let mut data = rng.bytes(400_000, 256);
    let copy = data[..200_000].to_vec();
    data.extend_from_slice(&copy);
    data.extend(rng.bytes(300, 4).iter().cycle().take(300_000));
    for window_log in [10, 11, 17, 20, 23, 27] {
        for checksum in [false, true] {
            for content_size in [false, true] {
                let packed = compress_with(
                    &data,
                    &[
                        CParameter::CompressionLevel(7),
                        CParameter::WindowLog(window_log),
                        CParameter::ChecksumFlag(checksum),
                        CParameter::ContentSizeFlag(content_size),
                    ],
                );
                let out = decode_both(&packed, data.len(), 100_003);
                assert!(
                    out == data,
                    "window {window_log}, checksum {checksum}, size {content_size}"
                );
            }
        }
    }
    for params in [
        vec![
            CParameter::EnableLongDistanceMatching(true),
            CParameter::WindowLog(27),
        ],
        vec![
            CParameter::CompressionLevel(19),
            CParameter::EnableLongDistanceMatching(true),
        ],
        vec![
            CParameter::CompressionLevel(1),
            CParameter::TargetCBlockSize(1340),
        ],
        vec![CParameter::CompressionLevel(12), CParameter::MinMatch(3)],
        vec![
            CParameter::Strategy(::zstd::zstd_safe::Strategy::ZSTD_btultra2),
            CParameter::WindowLog(21),
        ],
    ] {
        let packed = compress_with(&data, &params);
        assert!(
            decode_both(&packed, data.len(), 65_536) == data,
            "{params:?}"
        );
    }
}

#[test]
fn trained_dictionaries_decode() {
    let mut rng = Rng::new(0xD1C7);
    let samples: Vec<Vec<u8>> = (0..500)
        .map(|i| {
            format!(
                "GET /api/v2/items/{i}?sort=desc&page={} HTTP/1.1\r\nHost: example.org\r\nAccept: application/json\r\nX-Request: {}\r\n\r\n",
                rng.next() % 40,
                rng.next() % 100_000
            )
            .into_bytes()
        })
        .collect();
    let trained = ::zstd::dict::from_samples(&samples, 8192).unwrap();
    let dictionary = Dictionary::new(&trained).unwrap();
    assert_ne!(dictionary.id(), 0);
    for level in [1, 3, 9, 19] {
        let mut cctx = ::zstd::bulk::Compressor::with_dictionary(level, &trained).unwrap();
        for sample in samples.iter().step_by(23) {
            let packed = cctx.compress(sample).unwrap();
            let back =
                zstd::decompress_with_dictionary(&packed, &dictionary, sample.len()).unwrap();
            assert!(back == *sample, "level {level}");
            let mut decoder = zstd::Decoder::with_dictionary(dictionary.clone(), sample.len());
            let mut streamed = Vec::new();
            for piece in packed.chunks(5) {
                streamed.extend(decoder.push(piece).unwrap());
            }
            streamed.extend(decoder.finish().unwrap());
            assert!(streamed == *sample, "level {level}, streamed");
        }
    }
    // A dictionary of raw content works the same way.
    let raw: Vec<u8> = samples[..40].concat();
    let raw_dictionary = Dictionary::new(&raw).unwrap();
    let mut cctx = ::zstd::bulk::Compressor::with_dictionary(5, &raw).unwrap();
    for sample in &samples[100..120] {
        let packed = cctx.compress(sample).unwrap();
        assert!(
            zstd::decompress_with_dictionary(&packed, &raw_dictionary, sample.len()).unwrap()
                == *sample
        );
    }
}

/// The decoder has a fast path away from the edges of its input and output
/// and a careful one at them: small frames of every size, and the output
/// limit at, over and just under the size.
#[test]
fn every_small_size_and_limit_decodes() {
    let mut rng = Rng::new(0x5A11_0004);
    let noise = rng.bytes(1200, 23);
    let text = corpus()
        .into_iter()
        .map(|(_, data)| data)
        .max_by_key(Vec::len)
        .unwrap();
    for size in 0..1200 {
        let mut mixed = text[..size.min(text.len())].to_vec();
        mixed.truncate(size / 2);
        mixed.extend_from_slice(&noise[..size - mixed.len()]);
        for level in [1, 19] {
            let packed = ::zstd::bulk::compress(&mixed, level).unwrap();
            for limit in [size, size + 1, size + 40, 1 << 20] {
                assert!(
                    decode_both(&packed, limit, 61) == mixed,
                    "{size} bytes, level {level}, limit {limit}"
                );
            }
            if let Some(short) = size.checked_sub(1) {
                let error = zstd::decompress(&packed, short).unwrap_err();
                assert_eq!(error.kind(), ErrorKind::LimitExceeded, "{size} bytes");
            }
        }
    }
}

/// Whatever is done to a frame, we decode it if libzstd does and to the same
/// bytes, and refuse it if libzstd does.
///
/// But for two rules on Huffman streams, which libzstd's portable loop checks
/// and its faster one for four streams, `HUF_decompress4X1_usingDTable_internal_fast`,
/// does not: that the last byte "cannot be 0" (RFC 8878 §4.2), and that a
/// stream is "entirely and exactly consumed" (§4.2.2).
#[test]
fn damaged_frames_decode_as_libzstd_does() {
    let mut rng = Rng::new(0xDA3A_6ED0);
    let (mut decoded, mut refused) = (0, 0);
    for (name, data) in corpus() {
        let data = &data[..data.len().min(3000)];
        for level in [1, 3, 19] {
            let packed = ::zstd::bulk::compress(data, level).unwrap();
            for _ in 0..200 {
                let mut damaged = packed.clone();
                // Not the frame header: what it may state is another matter.
                let at = 6 + rng.next() as usize % packed.len().saturating_sub(6).max(1);
                if let Some(byte) = damaged.get_mut(at) {
                    *byte ^= 1 << (rng.next() % 8);
                }
                let limit = 1 << 18;
                let ours = zstd::decompress(&damaged, limit);
                match ::zstd::bulk::decompress(&damaged, limit) {
                    Ok(theirs) => {
                        decoded += 1;
                        match ours {
                            Ok(ours) => {
                                assert!(ours == theirs, "{name}, level {level}, byte {at}");
                            }
                            Err(error) => {
                                let error = error.to_string();
                                assert!(
                                    error.contains("a Huffman stream does not end where")
                                        || error.contains("lacks its end marker"),
                                    "{name}, level {level}, byte {at}: {error}"
                                );
                            }
                        }
                    }
                    Err(_) => {
                        refused += 1;
                        assert!(ours.is_err(), "{name}, level {level}, byte {at}");
                    }
                }
            }
        }
    }
    assert!(decoded > 500 && refused > 500, "{decoded} and {refused}");
}

/// Matches that begin in the dictionary and run on into the frame, at every
/// distance from the seam and longer than a wide copy.
#[test]
fn matches_across_the_end_of_a_dictionary_decode() {
    let mut rng = Rng::new(0xD1C7_0005);
    let raw = rng.bytes(4096, 256);
    let dictionary = Dictionary::new(&raw).unwrap();
    for level in [1, 9, 19] {
        let mut cctx = ::zstd::bulk::Compressor::with_dictionary(level, &raw).unwrap();
        for tail in 1..120 {
            for length in [tail + 1, tail + 17, tail + 70, 900] {
                // The dictionary's last `tail` bytes over and over.
                let period = &raw[raw.len() - tail..];
                let mut data: Vec<u8> = period.iter().copied().cycle().take(length).collect();
                data.extend_from_slice(&raw[100..180]);
                let packed = cctx.compress(&data).unwrap();
                let back = zstd::decompress_with_dictionary(&packed, &dictionary, data.len());
                assert!(back.unwrap() == data, "level {level}, {tail} then {length}");
            }
        }
    }
}

#[test]
fn golden_files_decode_as_libzstd_does() {
    let dir = vectors().join("golden-decompression");
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let packed = std::fs::read(&path).unwrap();
        let expected = ::zstd::stream::decode_all(&packed[..]).unwrap();
        let out = decode_both(&packed, expected.len(), 1000);
        assert!(out == expected, "{}", path.display());
        checked += 1;
    }
    assert_eq!(checked, 4);
}

#[test]
fn golden_errors_are_rejected() {
    let dir = vectors().join("golden-decompression-errors");
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "zst") {
            continue;
        }
        let packed = std::fs::read(&path).unwrap();
        assert!(
            ::zstd::stream::decode_all(&packed[..]).is_err(),
            "libzstd rejects {}",
            path.display()
        );
        assert!(
            zstd::decompress(&packed, 1 << 20).is_err(),
            "we must reject {}",
            path.display()
        );
        checked += 1;
    }
    assert_eq!(checked, 3);
}

#[test]
fn the_golden_dictionary_loads_and_decodes() {
    let bytes =
        std::fs::read(vectors().join("golden-dictionaries/http-dict-missing-symbols")).unwrap();
    let dictionary = Dictionary::new(&bytes).unwrap();
    let data =
        b"GET /index.html HTTP/1.1\r\nHost: example.com\r\nUser-Agent: test\r\n\r\n".repeat(3);
    let mut cctx = ::zstd::bulk::Compressor::with_dictionary(3, &bytes).unwrap();
    let packed = cctx.compress(&data).unwrap();
    assert!(zstd::decompress_with_dictionary(&packed, &dictionary, data.len()).unwrap() == data);
}

/// What we write, libzstd decodes exactly: every level, one-shot and
/// streamed, with and without checksums.
#[test]
fn libzstd_decodes_ours() {
    use otf_compress::zstd::{Encoder, Level, Options};

    for (name, data) in corpus() {
        for level in 1..=22 {
            let ours = zstd::compress(&data, Level::new(level).unwrap()).unwrap();
            let back = ::zstd::stream::decode_all(&ours[..]).unwrap();
            assert!(back == data, "{name}, level {level}");
            // libzstd agrees about the declared content size.
            let declared = ::zstd::zstd_safe::get_frame_content_size(&ours).unwrap();
            assert_eq!(declared, Some(data.len() as u64), "{name}, level {level}");
        }
        let mut encoder = Encoder::new(&Options {
            level: Level::new(6).unwrap(),
            checksum: false,
        });
        let mut ours = Vec::new();
        for piece in data.chunks(50_000) {
            ours.extend(encoder.push(piece).unwrap());
        }
        ours.extend(encoder.finish().unwrap());
        assert!(
            ::zstd::stream::decode_all(&ours[..]).unwrap() == data,
            "{name}, streamed"
        );
    }
}

/// libzstd's streaming decoder, fed our stream as it comes: what it has
/// output so far.
struct Follower {
    dctx: ::zstd::zstd_safe::DCtx<'static>,
    out: Vec<u8>,
}

impl Follower {
    fn new(dictionary: Option<&[u8]>, capacity: usize) -> Self {
        let mut dctx = ::zstd::zstd_safe::DCtx::create();
        if let Some(d) = dictionary {
            dctx.load_dictionary(d).unwrap();
        }
        Self {
            dctx,
            out: Vec::with_capacity(capacity + 1),
        }
    }

    /// Feed `bytes`, decoding all it can.
    fn feed(&mut self, bytes: &[u8]) {
        let mut input = ::zstd::zstd_safe::InBuffer::around(bytes);
        loop {
            let before = (input.pos(), self.out.len());
            let pos = self.out.len();
            let mut output = ::zstd::zstd_safe::OutBuffer::around_pos(&mut self.out, pos);
            self.dctx
                .decompress_stream(&mut output, &mut input)
                .unwrap();
            if (input.pos(), self.out.len()) == before {
                break;
            }
        }
        assert_eq!(input.pos(), bytes.len());
    }
}

/// After every flush, libzstd has decoded everything pushed so far: a
/// flush ends a block, and the frame goes on. At every level, in pieces
/// small and large, and the whole stream decodes at the end.
#[test]
fn libzstd_decodes_each_flush_as_it_arrives() {
    use otf_compress::zstd::{Encoder, Level, Options};

    for (name, data) in corpus() {
        for level in [1, 3, 9, 19] {
            for piece in [1_000, 70_000, 200_000] {
                let mut encoder = Encoder::new(&Options {
                    level: Level::new(level).unwrap(),
                    checksum: true,
                });
                let mut follower = Follower::new(None, data.len());
                let mut pushed = 0;
                for chunk in data.chunks(piece) {
                    follower.feed(&encoder.push(chunk).unwrap());
                    follower.feed(&encoder.flush().unwrap());
                    pushed += chunk.len();
                    assert_eq!(
                        follower.out.len(),
                        pushed,
                        "{name}, level {level}, pieces of {piece}"
                    );
                }
                // Once the header is out, a flush with nothing pending
                // writes nothing.
                if !data.is_empty() {
                    assert!(encoder.flush().unwrap().is_empty());
                }
                follower.feed(&encoder.finish().unwrap());
                assert!(follower.out == data, "{name}, level {level}");
            }
        }
    }
}

/// With a dictionary libzstd trained, one-shot and flushed record by
/// record, libzstd decodes ours; and our sizes are close to its own.
#[test]
fn libzstd_decodes_our_dictionary_compressed_frames() {
    use otf_compress::zstd::{Encoder, Level, Options};

    let mut rng = Rng::new(0xD1C8);
    let samples: Vec<Vec<u8>> = (0..500)
        .map(|i| {
            format!(
                "GET /api/v2/items/{i}?sort=desc&page={} HTTP/1.1\r\nHost: example.org\r\nAccept: application/json\r\nX-Request: {}\r\n\r\n",
                rng.next() % 40,
                rng.next() % 100_000
            )
            .into_bytes()
        })
        .collect();
    let trained = ::zstd::dict::from_samples(&samples, 8192).unwrap();
    let dictionary = Dictionary::new(&trained).unwrap();
    let mut decompressor = ::zstd::bulk::Decompressor::with_dictionary(&trained).unwrap();
    for level in [1, 3, 9, 19] {
        // No checksum, as libzstd's bulk compressor writes none.
        let options = Options {
            level: Level::new(level).unwrap(),
            checksum: false,
        };
        let mut cctx =
            ::zstd::bulk::Compressor::with_dictionary(i32::from(level), &trained).unwrap();
        let (mut ours, mut theirs) = (0, 0);
        for sample in samples.iter().step_by(11) {
            let packed = zstd::compress_with_dictionary(sample, &options, &dictionary).unwrap();
            let back = decompressor.decompress(&packed, sample.len()).unwrap();
            assert!(back == *sample, "level {level}");
            ours += packed.len();
            theirs += cctx.compress(sample).unwrap().len();
        }
        println!("level {level}: with a trained dictionary ours {ours}, libzstd {theirs}");
        assert!(
            ours * 100 <= theirs * 115,
            "level {level}: {ours} against {theirs}"
        );

        let mut encoder = Encoder::with_dictionary(&options, &dictionary);
        let mut follower = Follower::new(Some(&trained), 100_000);
        let mut pushed = Vec::new();
        for sample in &samples[..80] {
            follower.feed(&encoder.push(sample).unwrap());
            follower.feed(&encoder.flush().unwrap());
            pushed.extend_from_slice(sample);
            assert!(follower.out == pushed, "level {level}, streamed");
        }
        follower.feed(&encoder.finish().unwrap());
        assert!(follower.out == pushed);
    }
}
