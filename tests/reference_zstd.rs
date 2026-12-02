//! Zstandard against the `zstd` tool: every level, long-distance mode,
//! checksums on and off, content size present and absent, multiple frames,
//! and dictionaries it trains.

#![cfg(feature = "zstd")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "tests operate on known-good values and assert shapes directly"
)]

mod common;

use std::io::Write;
use std::process::{Command, Stdio};

use common::{TempDir, missing, noise};
use otf_compress::zstd::{self, Dictionary};

/// Run `zstd args` with `input` on stdin; `None` if there is no `zstd`.
fn zstd_tool(args: &[String], input: &[u8]) -> Option<Vec<u8>> {
    let Ok(mut child) = Command::new("zstd")
        .args(args)
        .arg("-q")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        missing("zstd");
        return None;
    };
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(
        out.status.success(),
        "zstd {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(out.stdout)
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_string()).collect()
}

/// Decode one-shot and streamed in `chunk`-byte pieces; both must agree.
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

fn samples() -> Vec<Vec<u8>> {
    let mut seed = 0x2575_7D00;
    let text =
        b"Zstandard is a fast lossless compression algorithm, targeting real-time scenarios. "
            .repeat(4000);
    let mut mixed = noise(&mut seed, 50_000, 256);
    mixed.extend_from_slice(&text[..100_000]);
    mixed.extend(noise(&mut seed, 2_000, 7).iter().cycle().take(150_000));
    mixed.extend(vec![0; 140_000]);
    vec![
        Vec::new(),
        b"a".to_vec(),
        text,
        noise(&mut seed, 300_000, 256),
        noise(&mut seed, 200_000, 3),
        mixed,
    ]
}

#[test]
fn every_level_decodes() {
    for data in samples() {
        for level in 1..=19 {
            let Some(theirs) = zstd_tool(&args(&[&format!("-{level}"), "-c"]), &data) else {
                return;
            };
            let out = decode_both(&theirs, data.len(), 4_099);
            assert!(out == data, "{} bytes, level {level}", data.len());
        }
        for level in [-5, -1] {
            let theirs = zstd_tool(&args(&[&format!("--fast={}", -level), "-c"]), &data).unwrap();
            assert!(
                decode_both(&theirs, data.len(), 65_536) == data,
                "{} bytes, fast {level}",
                data.len()
            );
        }
    }
}

#[test]
fn ultra_and_long_distance_modes_decode() {
    // A long input whose repeats are far apart, so long mode finds them.
    let mut seed = 0x10_6D15;
    let block = noise(&mut seed, 3 << 20, 256);
    let mut data = block.clone();
    data.extend(noise(&mut seed, 1 << 20, 256));
    data.extend_from_slice(&block);
    for flags in [
        vec!["--ultra", "-20"],
        vec!["--ultra", "-22"],
        vec!["--long=27", "-3"],
        vec!["--long=24", "-19"],
        vec!["-T4", "-5"],
    ] {
        let mut list = flags.clone();
        list.push("-c");
        let Some(theirs) = zstd_tool(&args(&list), &data) else {
            return;
        };
        // The long-window modes reach back past the 4 MiB gap; level 5's
        // default window does not, so it only has to decode.
        if flags[0] != "-T4" {
            assert!(
                theirs.len() < data.len() * 3 / 4,
                "{flags:?} should find the repeat"
            );
        }
        assert!(
            decode_both(&theirs, data.len(), 1 << 20) == data,
            "{flags:?}"
        );
    }
}

#[test]
fn checksum_and_content_size_variants_decode() {
    let data = samples().swap_remove(5);
    let dir = TempDir::new("zstd-variants");
    let path = dir.file("input.bin");
    std::fs::write(&path, &data).unwrap();
    for flags in [["--check"], ["--no-check"]] {
        // From a file, zstd records the content size; from a pipe it cannot.
        let Some(piped) = zstd_tool(&args(&[flags[0], "-c"]), &data) else {
            return;
        };
        assert!(
            decode_both(&piped, data.len(), 777) == data,
            "{flags:?}, piped"
        );
        let out = Command::new("zstd")
            .args([flags[0], "-q", "-c"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(
            decode_both(&out.stdout, data.len(), 777) == data,
            "{flags:?}, from a file"
        );
    }
}

#[test]
fn concatenated_frames_decode() {
    let parts = samples();
    let mut packed = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let Some(frame) = zstd_tool(&args(&[&format!("-{}", i * 3 + 1), "-c"]), part) else {
            return;
        };
        packed.extend(frame);
        // A skippable frame between them, as RFC 8878 §3.1.2 allows.
        packed.extend_from_slice(&[0x5A, 0x2A, 0x4D, 0x18, 3, 0, 0, 0, 1, 2, 3]);
    }
    let expected = parts.concat();
    assert!(decode_both(&packed, expected.len(), 10_000) == expected);
    // And the tool agrees on the same bytes.
    assert!(zstd_tool(&args(&["-d", "-c"]), &packed).unwrap() == expected);
}

/// Many small, similar records, what dictionaries are for, each written to
/// a file in `dir`.
fn json_samples(dir: &TempDir) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut seed = 0x0D1C_7000;
    let mut samples = Vec::new();
    for i in 0..400 {
        let record = format!(
            "{{\"id\":{i},\"name\":\"user{}\",\"tags\":[\"alpha\",\"beta\"],\"score\":{},\"active\":{}}}",
            i * 7,
            noise(&mut seed, 1, 100)[0],
            i % 2 == 0
        );
        let path = dir.file(&format!("sample{i}.json"));
        std::fs::write(&path, &record).unwrap();
        samples.push((path, record.into_bytes()));
    }
    samples
}

/// Train a dictionary on `samples` with `zstd --train`; `None` without the
/// tool.
fn train(
    dir: &TempDir,
    samples: &[(std::path::PathBuf, Vec<u8>)],
    max: usize,
) -> Option<std::path::PathBuf> {
    let dict_path = dir.file("dict");
    let Ok(out) = Command::new("zstd")
        .args(["--train", "-q", &format!("--maxdict={max}"), "-o"])
        .arg(&dict_path)
        .args(samples.iter().map(|(p, _)| p))
        .output()
    else {
        missing("zstd");
        return None;
    };
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(dict_path)
}

#[test]
fn trained_dictionaries_decode() {
    let dir = TempDir::new("zstd-dict");
    let samples = json_samples(&dir);
    let Some(dict_path) = train(&dir, &samples, 4096) else {
        return;
    };
    let dict_bytes = std::fs::read(&dict_path).unwrap();
    let dictionary = Dictionary::new(&dict_bytes).unwrap();
    assert_ne!(
        dictionary.id(),
        0,
        "zstd --train writes a formatted dictionary"
    );

    for (path, record) in samples.iter().step_by(37) {
        for level in [1, 3, 19] {
            let out = Command::new("zstd")
                .args(["-q", "-c", &format!("-{level}"), "-D"])
                .arg(&dict_path)
                .arg(path)
                .output()
                .unwrap();
            assert!(out.status.success());
            let back =
                zstd::decompress_with_dictionary(&out.stdout, &dictionary, record.len()).unwrap();
            assert!(back == *record, "level {level}");
            assert!(
                zstd::decompress(&out.stdout, record.len()).is_err(),
                "it needs the dictionary"
            );
        }
    }

    // Raw content as a dictionary: the frame names none.
    let raw_path = dir.file("raw-dict");
    let raw: Vec<u8> = samples
        .iter()
        .take(50)
        .flat_map(|(_, r)| r.clone())
        .collect();
    std::fs::write(&raw_path, &raw).unwrap();
    let raw_dictionary = Dictionary::new(&raw).unwrap();
    let (path, record) = &samples[200];
    let out = Command::new("zstd")
        .args(["-q", "-c", "-19", "-D"])
        .arg(&raw_path)
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success());
    let back =
        zstd::decompress_with_dictionary(&out.stdout, &raw_dictionary, record.len()).unwrap();
    assert!(back == *record);
}

#[test]
fn the_limit_holds_on_reference_output() {
    let data = vec![b'z'; 5 << 20];
    let Some(theirs) = zstd_tool(&args(&["-19", "-c"]), &data) else {
        return;
    };
    assert!(theirs.len() < 2048);
    assert!(zstd::decompress(&theirs, data.len() - 1).is_err());
    let mut decoder = zstd::Decoder::new(data.len() - 1);
    let streamed = decoder.push(&theirs).and_then(|_| decoder.finish());
    assert!(streamed.is_err());
    assert_eq!(zstd::decompress(&theirs, data.len()).unwrap(), data);
}

/// What we write, the `zstd` tool decodes, at every level, streamed or not.
#[test]
fn zstd_decodes_ours() {
    use otf_compress::zstd::{Encoder, Level, Options};

    for data in samples() {
        for level in 1..=22 {
            let ours = zstd::compress(&data, Level::new(level).unwrap()).unwrap();
            let Some(back) = zstd_tool(&args(&["-d", "-c"]), &ours) else {
                return;
            };
            assert!(back == data, "{} bytes, level {level}", data.len());
        }
        for (level, checksum, chunk) in
            [(1, true, 100_000), (3, false, 4_096), (12, true, 1_000_000)]
        {
            let mut encoder = Encoder::new(&Options {
                level: Level::new(level).unwrap(),
                checksum,
            });
            let mut ours = Vec::new();
            for piece in data.chunks(chunk) {
                ours.extend(encoder.push(piece).unwrap());
            }
            ours.extend(encoder.finish().unwrap());
            let back = zstd_tool(&args(&["-d", "-c"]), &ours).unwrap();
            assert!(
                back == data,
                "{} bytes, streamed at level {level}",
                data.len()
            );
        }
    }
}

/// Decode `packed` with the `zstd` tool and `dictionary` (a path).
fn zstd_decode_with(dictionary: &std::path::Path, packed: &[u8]) -> Vec<u8> {
    let path = dictionary.to_str().unwrap().to_string();
    zstd_tool(&args(&["-d", "-c", "-D", &path]), packed).unwrap()
}

/// We compress with trained and raw dictionaries, one-shot and streaming
/// with flushes, and the `zstd` tool decodes every frame. Sizes are set
/// beside its own with the same dictionary and level, printed for the
/// benchmark notes, and must be within 15% in total.
#[test]
fn zstd_decodes_our_dictionary_compressed_frames() {
    let dir = TempDir::new("zstd-dict-encode");
    let samples = json_samples(&dir);
    let Some(dict_path) = train(&dir, &samples, 4096) else {
        return;
    };
    let dictionary = Dictionary::new(&std::fs::read(&dict_path).unwrap()).unwrap();
    for level in [1_u8, 3, 9, 19] {
        let options = zstd::Options {
            level: zstd::Level::new(level).unwrap(),
            ..zstd::Options::default()
        };
        let (mut ours, mut theirs, mut plain, mut raw) = (0, 0, 0, 0);
        for (path, record) in samples.iter().step_by(13) {
            let packed = zstd::compress_with_dictionary(record, &options, &dictionary).unwrap();
            assert!(
                zstd_decode_with(&dict_path, &packed) == *record,
                "level {level}: zstd decoded ours differently"
            );
            // The frame names the dictionary, so ours alone refuses it.
            assert!(zstd::decompress(&packed, record.len()).is_err());
            ours += packed.len();
            plain += zstd::compress_with(record, &options).unwrap().len();
            raw += record.len();
            let out = Command::new("zstd")
                .args(["-q", "-c", &format!("-{level}"), "-D"])
                .arg(&dict_path)
                .arg(path)
                .output()
                .unwrap();
            assert!(out.status.success());
            theirs += out.stdout.len();
        }
        eprintln!(
            "level {level}: {raw} bytes; with the dictionary ours {ours}, libzstd {theirs}; \
             ours without {plain}"
        );
        assert!(
            ours * 2 < plain,
            "level {level}: the dictionary should more than halve"
        );
        assert!(
            ours * 100 <= theirs * 115,
            "level {level}: ours {ours} against libzstd's {theirs}"
        );
    }

    // Streaming, flushed after every record: one frame of many blocks.
    let mut encoder = zstd::Encoder::with_dictionary(&zstd::Options::default(), &dictionary);
    let mut packed = Vec::new();
    let mut all = Vec::new();
    for (_, record) in samples.iter().take(60) {
        packed.extend(encoder.push(record).unwrap());
        packed.extend(encoder.flush().unwrap());
        all.extend_from_slice(record);
    }
    packed.extend(encoder.finish().unwrap());
    assert!(zstd_decode_with(&dict_path, &packed) == all);
    assert!(zstd::decompress_with_dictionary(&packed, &dictionary, all.len()).unwrap() == all);

    // Raw content as a dictionary: the frame names none.
    let raw: Vec<u8> = samples
        .iter()
        .take(50)
        .flat_map(|(_, r)| r.clone())
        .collect();
    let raw_path = dir.file("raw-dict");
    std::fs::write(&raw_path, &raw).unwrap();
    let raw_dictionary = Dictionary::new(&raw).unwrap();
    for (_, record) in samples.iter().skip(100).step_by(29) {
        let packed =
            zstd::compress_with_dictionary(record, &zstd::Options::default(), &raw_dictionary)
                .unwrap();
        assert!(zstd_decode_with(&raw_path, &packed) == *record);
    }
}

/// A large input against a large dictionary: matches into the dictionary
/// from deep in the input, several blocks, streamed with flushes.
#[test]
fn zstd_decodes_large_dictionary_compressed_streams() {
    let dir = TempDir::new("zstd-dict-large");
    let mut seed = 0xD1C7_0002;
    let content = noise(&mut seed, 200_000, 256);
    let dict_path = dir.file("content");
    std::fs::write(&dict_path, &content).unwrap();
    let dictionary = Dictionary::new(&content).unwrap();
    // The dictionary's content, shuffled in pieces, with new bytes between.
    let mut data = Vec::new();
    for i in 0..40 {
        let at = (i * 7919 * 13) % (content.len() - 5000);
        data.extend_from_slice(&content[at..at + 5000]);
        data.extend(noise(&mut seed, 300, 256));
    }
    for level in [1_u8, 3, 19] {
        let options = zstd::Options {
            level: zstd::Level::new(level).unwrap(),
            ..zstd::Options::default()
        };
        let packed = zstd::compress_with_dictionary(&data, &options, &dictionary).unwrap();
        let Some(back) = zstd_tool(
            &args(&["-d", "-c", "-D", dict_path.to_str().unwrap()]),
            &packed,
        ) else {
            return;
        };
        assert!(back == data, "level {level}");
        assert!(
            packed.len() < data.len() / 5,
            "level {level}: {}",
            packed.len()
        );

        let mut encoder = zstd::Encoder::with_dictionary(&options, &dictionary);
        let mut streamed = Vec::new();
        for (i, piece) in data.chunks(33_333).enumerate() {
            streamed.extend(encoder.push(piece).unwrap());
            if i % 2 == 0 {
                streamed.extend(encoder.flush().unwrap());
            }
        }
        streamed.extend(encoder.finish().unwrap());
        assert!(
            zstd_decode_with(&dict_path, &streamed) == data,
            "level {level}, streamed"
        );
    }
}
