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

/// Decode with `zlib.decompressobj(wbits)`, requiring the stream to end
/// exactly where the input does.
fn reference_decode(wbits: i32, input: &[u8]) -> Option<Vec<u8>> {
    python(
        &format!(
            "import sys,zlib; d=zlib.decompressobj({wbits}); \
             out=d.decompress(sys.stdin.buffer.read()); \
             assert d.eof and not d.unused_data, 'not one whole stream'; \
             sys.stdout.buffer.write(out)"
        ),
        input,
    )
}

/// Decode a stream that has not ended, returning what zlib can produce
/// from it so far (`Z_SYNC_FLUSH`).
fn reference_decode_so_far(wbits: i32, input: &[u8]) -> Option<Vec<u8>> {
    python(
        &format!(
            "import sys,zlib; d=zlib.decompressobj({wbits}); \
             sys.stdout.buffer.write(d.decompress(sys.stdin.buffer.read()))"
        ),
        input,
    )
}

/// A raw, zlib or gzip streaming encoder, driven uniformly.
enum Streaming {
    Raw(deflate::Encoder),
    Zlib(otf_compress::zlib::Encoder),
    #[cfg(feature = "gzip")]
    Gzip(otf_compress::gzip::Encoder),
}

impl Streaming {
    fn push(&mut self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Raw(e) => e.push(data),
            Self::Zlib(e) => e.push(data),
            #[cfg(feature = "gzip")]
            Self::Gzip(e) => e.push(data),
        }
        .unwrap()
    }

    fn flush(&mut self, mode: deflate::Flush) -> Vec<u8> {
        match self {
            Self::Raw(e) => e.flush(mode),
            Self::Zlib(e) => e.flush(mode),
            #[cfg(feature = "gzip")]
            Self::Gzip(e) => e.flush(mode),
        }
        .unwrap()
    }

    fn finish(&mut self) -> Vec<u8> {
        match self {
            Self::Raw(e) => e.finish(),
            Self::Zlib(e) => e.finish(),
            #[cfg(feature = "gzip")]
            Self::Gzip(e) => e.finish(),
        }
        .unwrap()
    }
}

/// A format's name, its `wbits` for Python's zlib, and a maker of encoders.
type Format = (&'static str, i32, fn(Level) -> Streaming);

/// Every format's streaming encoder, with pushes and flushes of both kinds
/// interleaved, decodes with zlib to the input.
#[test]
fn reference_decodes_our_streams_with_flushes() {
    use deflate::Flush;
    #[cfg_attr(not(feature = "gzip"), allow(unused_mut))]
    let mut formats: Vec<Format> = vec![
        ("raw", -15, |l| Streaming::Raw(deflate::Encoder::new(l))),
        ("zlib", 15, |l| {
            Streaming::Zlib(otf_compress::zlib::Encoder::new(l))
        }),
    ];
    #[cfg(feature = "gzip")]
    formats.push(("gzip", 31, |l| {
        Streaming::Gzip(otf_compress::gzip::Encoder::new(l))
    }));
    for (name, data) in samples() {
        for (format, wbits, make) in &formats {
            for level in [0, 1, 4, 9] {
                let mut encoder = make(Level::new(level).unwrap());
                let mut out = Vec::new();
                for (i, piece) in data.chunks(23_456).enumerate() {
                    out.extend(encoder.push(piece));
                    match i % 3 {
                        0 => out.extend(encoder.flush(Flush::Sync)),
                        1 => out.extend(encoder.flush(Flush::Full)),
                        _ => {}
                    }
                }
                out.extend(encoder.finish());
                let Some(back) = reference_decode(*wbits, &out) else {
                    return;
                };
                assert!(
                    back == data,
                    "{format} {name} level {level}: zlib decoded different bytes"
                );
            }
        }
    }
}

/// After a sync flush, zlib's inflate returns every byte pushed so far; after
/// a full flush, a fresh inflate started there decodes the rest.
#[test]
fn flush_points_are_what_zlib_expects() {
    use deflate::Flush;
    for (name, data) in samples() {
        let (head, tail) = data.split_at(data.len() / 2);
        for level in [0, 1, 6, 9] {
            let mut encoder = deflate::Encoder::new(Level::new(level).unwrap());
            let mut first = encoder.push(head).unwrap();
            first.extend(encoder.flush(Flush::Sync).unwrap());
            let Some(so_far) = reference_decode_so_far(-15, &first) else {
                return;
            };
            assert!(
                so_far == head,
                "{name} level {level}: zlib did not get everything before a sync flush"
            );

            let mut second = encoder.push(tail).unwrap();
            second.extend(encoder.flush(Flush::Full).unwrap());
            let mut third = encoder.push(head).unwrap();
            third.extend(encoder.finish().unwrap());
            let alone = reference_decode(-15, &third).unwrap();
            assert!(
                alone == head,
                "{name} level {level}: what follows a full flush did not decode alone"
            );
        }
    }
}

/// With a window of 2^n, zlib inflating with a window of 2^n, which refuses
/// any distance "too far back", decodes the stream.
#[test]
fn limited_windows_decode_with_that_window() {
    let mut data = Vec::new();
    for i in 0..30_000_u32 {
        data.extend_from_slice(format!("record {:05}; ", i % 4_000).as_bytes());
    }
    for bits in 8..=15_u8 {
        for level in [1, 6, 9] {
            let mut encoder =
                deflate::Encoder::with_window_bits(Level::new(level).unwrap(), bits).unwrap();
            let mut out = encoder.push(&data).unwrap();
            out.extend(encoder.finish().unwrap());
            let Some(back) = reference_decode(-i32::from(bits), &out) else {
                return;
            };
            assert!(back == data, "{bits} bits, level {level}");
        }
    }
}
