//! Brotli against Google's `brotli` tool at every quality (0–11) and every
//! RFC 7932 window (10–24): what it writes, we decode exactly, and what we
//! write, it decodes exactly.

#![cfg(feature = "brotli")]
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

use common::{missing, noise};
use otf_compress::brotli;

/// Run `brotli args` with `input` on stdin; `None` if there is no `brotli`.
fn brotli_tool(args: &[String], input: &[u8]) -> Option<Vec<u8>> {
    let Ok(mut child) = Command::new("brotli")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        missing("brotli");
        return None;
    };
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(
        out.status.success(),
        "brotli {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(out.stdout)
}

#[test]
fn we_decode_brotli_at_every_quality_and_window() {
    let mut seed = 0xB207_0001;
    let mut mixed = noise(&mut seed, 20_000, 256);
    mixed.extend(b"Brotli is a generic-purpose lossless compression algorithm. ".repeat(600));
    mixed.extend(noise(&mut seed, 30_000, 5));
    for data in [Vec::new(), b"z".to_vec(), mixed, vec![0xAB; 100_000]] {
        for quality in 0..=11 {
            for window in 10..=24 {
                let args = [
                    // The `brotli` tool takes a flag's value as its own
                    // argument: `-q 0`, not `-q0`.
                    "-c".to_string(),
                    "-q".to_string(),
                    quality.to_string(),
                    "-w".to_string(),
                    window.to_string(),
                ];
                let Some(theirs) = brotli_tool(&args, &data) else {
                    return;
                };
                let out = brotli::decompress(&theirs, data.len()).unwrap();
                assert!(
                    out == data,
                    "{} bytes, quality {quality}, window {window}",
                    data.len()
                );
            }
        }
    }
}

#[cfg(feature = "brotli-encode")]
#[test]
fn brotli_decodes_ours_at_every_quality_and_window() {
    use otf_compress::brotli::{Options, Quality};

    let mut seed = 0xB207_0002;
    let mut mixed = noise(&mut seed, 20_000, 256);
    mixed.extend(b"Brotli is a generic-purpose lossless compression algorithm. ".repeat(600));
    mixed.extend(noise(&mut seed, 30_000, 5));
    for data in [Vec::new(), b"z".to_vec(), mixed, vec![0xAB; 100_000]] {
        for quality in 0..=11 {
            for window_bits in 10..=24 {
                let options = Options {
                    quality: Quality::new(quality).unwrap(),
                    window_bits,
                };
                let ours = brotli::compress_with(&data, &options).unwrap();
                let Some(back) = brotli_tool(&["-d".to_string(), "-c".to_string()], &ours) else {
                    return;
                };
                assert!(
                    back == data,
                    "{} bytes, quality {quality}, window {window_bits}",
                    data.len()
                );
            }
        }
    }
}
