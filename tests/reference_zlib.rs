//! Our zlib against the reference zlib, both ways.
//!
//! Our decoder cannot validate our encoder: a shared misreading of RFC 1950/1951
//! would round-trip perfectly and still be wrong. The reference here is the
//! zlib library behind Python's `zlib` module, driven as an external process
//! so the crate keeps no dependencies (P1). If `python3` is missing the test
//! says so and does nothing; set `OTF_REQUIRE_REFERENCE=1` (as CI does) to
//! make that a failure instead.

#![cfg(feature = "deflate")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "tests operate on known-good values and assert shapes directly"
)]

use std::io::Write;
use std::process::{Command, Stdio};

use otf_compress::{
    Inflater, Level, ZlibStream, deflate, inflate_to, zlib_compress, zlib_decompress,
};

/// Run `python3 -c script` with `input` on stdin; `None` if there is no `python3`.
fn python(script: &str, input: &[u8]) -> Option<Vec<u8>> {
    let child = Command::new("python3")
        .args(["-I", "-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn();
    let Ok(mut child) = child else {
        assert!(
            std::env::var_os("OTF_REQUIRE_REFERENCE").is_none(),
            "python3 is required but was not found"
        );
        eprintln!("python3 not found: skipping the reference zlib comparison");
        return None;
    };
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "python3 failed on {script}");
    Some(out.stdout)
}

const REF_COMPRESS: &str = "import sys,zlib; \
sys.stdout.buffer.write(zlib.compress(sys.stdin.buffer.read(), {level}))";
const REF_RAW_COMPRESS: &str = "import sys,zlib; c=zlib.compressobj({level}, zlib.DEFLATED, -15); \
sys.stdout.buffer.write(c.compress(sys.stdin.buffer.read()) + c.flush())";
const REF_DECOMPRESS: &str =
    "import sys,zlib; sys.stdout.buffer.write(zlib.decompress(sys.stdin.buffer.read()))";
const REF_RAW_DECOMPRESS: &str =
    "import sys,zlib; sys.stdout.buffer.write(zlib.decompress(sys.stdin.buffer.read(), -15))";

/// Inputs that exercise stored, literal-heavy and match-heavy paths, and the
/// 32 KiB window and 64 KiB stored-block boundaries.
fn samples() -> Vec<(&'static str, Vec<u8>)> {
    let mut seed = 0x2545_F491_u32;
    let mut noise = |n: usize| -> Vec<u8> {
        (0..n)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect()
    };
    let text: Vec<u8> = b"The quick brown fox jumps over the lazy dog. "
        .iter()
        .copied()
        .cycle()
        .take(100_000)
        .collect();
    let mut mixed = noise(40_000);
    mixed.extend_from_slice(&text[..40_000]);
    mixed.extend(noise(1_000).iter().cycle().take(70_000));
    vec![
        ("empty", Vec::new()),
        ("one byte", vec![0x42]),
        ("zeros", vec![0; 200_000]),
        ("text", text),
        ("noise", noise(150_000)),
        ("mixed", mixed),
    ]
}

#[test]
fn reference_decodes_ours() {
    for (name, data) in samples() {
        for level in 0..=9 {
            let ours = zlib_compress(&data, Level::new(level).unwrap()).unwrap();
            let Some(back) = python(REF_DECOMPRESS, &ours) else {
                return;
            };
            assert!(
                back == data,
                "zlib {name} level {level}: reference decoded different bytes"
            );

            let raw = deflate(&data, Level::new(level).unwrap()).unwrap();
            let back = python(REF_RAW_DECOMPRESS, &raw).unwrap();
            assert!(
                back == data,
                "deflate {name} level {level}: reference decoded different bytes"
            );
        }
    }
}

#[test]
fn we_decode_the_reference() {
    for (name, data) in samples() {
        for level in 0..=9 {
            let script = REF_COMPRESS.replace("{level}", &level.to_string());
            let Some(theirs) = python(&script, &data) else {
                return;
            };
            let back = zlib_decompress(&theirs, data.len()).unwrap();
            assert!(
                back == data,
                "zlib {name} level {level}: we decoded different bytes"
            );

            // Streaming, in awkward chunk sizes, must agree with one-shot.
            let mut stream = ZlibStream::new(data.len());
            let mut out = Vec::new();
            for chunk in theirs.chunks(7) {
                out.extend(stream.push(chunk).unwrap());
            }
            out.extend(stream.finish().unwrap());
            assert!(
                out == data,
                "zlib stream {name} level {level}: different bytes"
            );

            let script = REF_RAW_COMPRESS.replace("{level}", &level.to_string());
            let theirs = python(&script, &data).unwrap();
            let back = inflate_to(&theirs, data.len()).unwrap();
            assert!(
                back == data,
                "deflate {name} level {level}: we decoded different bytes"
            );

            let mut inflater = Inflater::new(data.len());
            let mut out = Vec::new();
            for chunk in theirs.chunks(1000) {
                inflater.feed(chunk);
                inflater.decode().unwrap();
                out.extend(inflater.take_output());
            }
            inflater.end_of_input();
            inflater.decode().unwrap();
            out.extend(inflater.take_output());
            assert!(
                inflater.is_finished(),
                "deflate stream {name} level {level}: not finished"
            );
            assert!(
                out == data,
                "deflate stream {name} level {level}: different bytes"
            );
        }
    }
}

#[test]
fn the_limit_holds_on_reference_output() {
    let data = vec![0_u8; 1 << 20];
    let Some(bomb) = python(&REF_COMPRESS.replace("{level}", "9"), &data) else {
        return;
    };
    assert!(
        bomb.len() < 2048,
        "a megabyte of zeros should compress to almost nothing"
    );
    assert!(
        zlib_decompress(&bomb, data.len() - 1).is_err(),
        "one byte over the limit must fail"
    );
    assert_eq!(zlib_decompress(&bomb, data.len()).unwrap(), data);
}
