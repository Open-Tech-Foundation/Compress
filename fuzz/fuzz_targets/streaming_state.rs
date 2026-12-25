//! The streaming contract under arbitrary input and arbitrary call
//! sequences, for every streaming decoder (deflate, zlib, gzip, Brotli,
//! Zstandard, framed Snappy, LZ4 frames):
//!
//! - any chunking, empty chunks included, agrees with one-shot decoding:
//!   the same output, or an error of the same kind;
//! - so does any cutting of the output, through `decode_into`, with the same
//!   output before an error too;
//! - output never passes the limit;
//! - after an error, every call returns that same error;
//! - after `finish`, input is an error and `finish` returns nothing.
//!
//! The first byte picks the format and the next eight seed the schedule of
//! chunk sizes, so the fuzzer explores boundaries as well as content.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::lz4::frame as lz4_frame;
use otf_compress::snappy::frame;
use otf_compress::{Error, ErrorKind, Level, Progress, brotli, deflate, gzip, zlib, zstd};
use otf_compress_fuzz::{Rng, decode_cut, made, record};

const LIMIT: usize = 1 << 20;

enum Decoder {
    Deflate(deflate::Decoder),
    Zlib(zlib::Decoder),
    Gzip(gzip::Decoder),
    Brotli(brotli::Decoder),
    Zstd(zstd::Decoder),
    Snappy(frame::Decoder),
    Lz4(lz4_frame::Decoder),
}

impl Decoder {
    fn new(which: u8, limit: usize) -> Self {
        match which % 7 {
            0 => Self::Deflate(deflate::Decoder::new(limit)),
            1 => Self::Zlib(zlib::Decoder::new(limit)),
            2 => Self::Gzip(gzip::Decoder::new(limit)),
            3 => Self::Brotli(brotli::Decoder::new(limit)),
            4 => Self::Zstd(zstd::Decoder::new(limit)),
            5 => Self::Snappy(frame::Decoder::new(limit)),
            _ => Self::Lz4(lz4_frame::Decoder::new(limit)),
        }
    }

    fn push(&mut self, data: &[u8]) -> Result<Vec<u8>, Error> {
        match self {
            Self::Deflate(d) => d.push(data),
            Self::Zlib(d) => d.push(data),
            Self::Gzip(d) => d.push(data),
            Self::Brotli(d) => d.push(data),
            Self::Zstd(d) => d.push(data),
            Self::Snappy(d) => d.push(data),
            Self::Lz4(d) => d.push(data),
        }
    }

    fn decode_into(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, Error> {
        match self {
            Self::Deflate(d) => d.decode_into(input, output),
            Self::Zlib(d) => d.decode_into(input, output),
            Self::Gzip(d) => d.decode_into(input, output),
            Self::Brotli(d) => d.decode_into(input, output),
            Self::Zstd(d) => d.decode_into(input, output),
            Self::Snappy(d) => d.decode_into(input, output),
            Self::Lz4(d) => d.decode_into(input, output),
        }
    }

    fn finish(&mut self) -> Result<Vec<u8>, Error> {
        match self {
            Self::Deflate(d) => d.finish(),
            Self::Zlib(d) => d.finish(),
            Self::Gzip(d) => d.finish(),
            Self::Brotli(d) => d.finish(),
            Self::Zstd(d) => d.finish(),
            Self::Snappy(d) => d.finish(),
            Self::Lz4(d) => d.finish(),
        }
    }
}

fn one_shot(which: u8, data: &[u8], limit: usize) -> Result<Vec<u8>, Error> {
    match which % 7 {
        0 => deflate::decompress(data, limit),
        1 => zlib::decompress(data, limit),
        2 => gzip::decompress(data, limit),
        3 => brotli::decompress(data, limit),
        4 => zstd::decompress(data, limit),
        5 => frame::decompress(data, limit),
        _ => lz4_frame::decompress(data, limit),
    }
}

/// Compress `plain` in the format `which` picks.
fn encode(which: u8, choice: u8, plain: &[u8]) -> Vec<u8> {
    let level = Level::new(choice % 10).unwrap();
    match which % 7 {
        0 => deflate::compress(plain, level).unwrap(),
        1 => zlib::compress(plain, level).unwrap(),
        2 => gzip::compress(plain, level).unwrap(),
        3 => {
            let options = brotli::Options {
                quality: brotli::Quality::new(choice % 6).unwrap(),
                window_bits: 10 + choice / 6 % 9,
            };
            brotli::compress_with(plain, &options).unwrap()
        }
        4 => zstd::compress(plain, zstd::Level::new(1 + choice % 9).unwrap()).unwrap(),
        5 => frame::compress(plain).unwrap(),
        _ => {
            let options = lz4_frame::Options {
                independent_blocks: choice & 1 != 0,
                content_checksum: choice & 2 != 0,
                ..lz4_frame::Options::default()
            };
            lz4_frame::compress_with(plain, &options).unwrap()
        }
    }
}

fuzz_target!(|input: &[u8]| {
    let Some((&which, rest)) = input.split_first() else {
        return record(false);
    };
    let Some((seed, data)) = rest.split_first_chunk::<8>() else {
        return record(false);
    };
    let mut reached = check(which, *seed, data);
    if let Some(stream) = made(data, |choice, plain| encode(which, choice, plain)) {
        reached |= check(which, *seed, &stream);
    }
    record(reached);
});

/// Returns whether anything was decoded.
fn check(which: u8, seed: [u8; 8], data: &[u8]) -> bool {
    let mut state = u64::from_le_bytes(seed) | 1;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    let expected = one_shot(which, data, LIMIT);
    let mut decoder = Decoder::new(which, LIMIT);
    let mut out = Vec::new();
    let mut result = Ok(());
    let mut at = 0;
    while at < data.len() {
        let size = match next() % 6 {
            0 => 0,
            1 => 1,
            2 => (next() % 16) as usize,
            _ => (next() % 4096) as usize,
        }
        .min(data.len() - at);
        match decoder.push(&data[at..at + size]) {
            Ok(o) => out.extend(o),
            Err(e) => {
                result = Err(e);
                break;
            }
        }
        at += size;
        assert!(out.len() <= LIMIT, "output passed the limit");
    }
    if result.is_ok() {
        result = decoder.finish().map(|o| out.extend(o));
    }
    assert!(out.len() <= LIMIT, "output passed the limit");

    match (&expected, &result) {
        (Ok(whole), Ok(())) => assert_eq!(*whole, out, "streaming and one-shot disagree"),
        // The same input fails the same way, whatever its chunking; only
        // whether the limit or a later fault is met first may differ.
        (Err(a), Err(b)) => assert!(
            a.kind() == b.kind()
                || a.kind() == ErrorKind::LimitExceeded
                || b.kind() == ErrorKind::LimitExceeded,
            "one-shot {a}, streamed {b}"
        ),
        _ => panic!(
            "one-shot {:?}, streamed {:?}",
            expected.as_ref().map(Vec::len),
            result
        ),
    }

    // Through `decode_into`, whatever the cuts: the same answer, and the same
    // output even before an error.
    let limited = |seed| {
        let mut decoder = Decoder::new(which, LIMIT);
        let mut rng = Rng::new(seed);
        let (out, result) = decode_cut(data, &mut rng, LIMIT, |i, o| decoder.decode_into(i, o));
        let result = result.and_then(|()| {
            assert!(decoder.finish()?.is_empty(), "output was left");
            Ok(())
        });
        (out, result)
    };
    let (first, second) = (limited(next()), limited(next()));
    assert_eq!(first.1, second.1, "the cuts change the error");
    assert!(first.0 == second.0, "the cuts change the output");
    match &result {
        Ok(()) => assert!(first.1.is_ok() && first.0 == out),
        Err(_) => assert!(first.1.is_err() && first.0.starts_with(&out)),
    }

    // Whatever happened, later calls keep the contract.
    match result {
        Err(error) => {
            assert_eq!(decoder.push(&[]).unwrap_err(), error);
            assert_eq!(decoder.push(b"more").unwrap_err(), error);
            assert_eq!(decoder.finish().unwrap_err(), error);
        }
        Ok(()) => {
            assert!(decoder.push(&[]).unwrap().is_empty());
            assert!(decoder.finish().unwrap().is_empty());
            assert!(decoder.push(b"more").is_err());
            // A rejected push after finish leaves the decoder finished.
            assert!(decoder.finish().unwrap().is_empty());
        }
    }
    !out.is_empty()
}
