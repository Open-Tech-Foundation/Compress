//! The contract every streaming decoder keeps across calls, checked on all
//! of them: deflate, zlib, gzip, Brotli and Zstandard.
//!
//! - `push(&[])` returns nothing and changes nothing.
//! - After an error, every call returns that same error.
//! - After `finish`, more input is an error and `finish` again returns nothing.
//! - Any chunking, empty chunks included, decodes as one-shot does.

#![cfg(all(
    feature = "deflate",
    feature = "gzip",
    feature = "brotli-encode",
    feature = "zstd"
))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "tests operate on known-good values and assert shapes directly"
)]

use otf_compress::{Error, Level, brotli, deflate, gzip, zlib, zstd};

/// A streaming decoder behind one interface, for these tests.
trait Stream {
    fn push(&mut self, data: &[u8]) -> Result<Vec<u8>, Error>;
    fn finish(&mut self) -> Result<Vec<u8>, Error>;
}

macro_rules! stream {
    ($t:ty) => {
        impl Stream for $t {
            fn push(&mut self, data: &[u8]) -> Result<Vec<u8>, Error> {
                <$t>::push(self, data)
            }
            fn finish(&mut self) -> Result<Vec<u8>, Error> {
                <$t>::finish(self)
            }
        }
    };
}
stream!(deflate::Decoder);
stream!(zlib::Decoder);
stream!(gzip::Decoder);
stream!(brotli::Decoder);
stream!(zstd::Decoder);

struct Format {
    name: &'static str,
    packed: Vec<u8>,
    new: fn(usize) -> Box<dyn Stream>,
    one_shot: fn(&[u8], usize) -> Result<Vec<u8>, Error>,
}

fn sample() -> Vec<u8> {
    let mut data = b"streaming decoders keep one contract across calls; ".repeat(2000);
    data.extend((0..50_000_u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8));
    data
}

fn formats(data: &[u8]) -> Vec<Format> {
    vec![
        Format {
            name: "deflate",
            packed: deflate::compress(data, Level::DEFAULT).unwrap(),
            new: |limit| Box::new(deflate::Decoder::new(limit)),
            one_shot: deflate::decompress,
        },
        Format {
            name: "zlib",
            packed: zlib::compress(data, Level::DEFAULT).unwrap(),
            new: |limit| Box::new(zlib::Decoder::new(limit)),
            one_shot: zlib::decompress,
        },
        Format {
            name: "gzip",
            packed: [
                gzip::compress(data, Level::FAST).unwrap(),
                gzip::compress(b"two", Level::BEST).unwrap(),
            ]
            .concat(),
            new: |limit| Box::new(gzip::Decoder::new(limit)),
            one_shot: gzip::decompress,
        },
        Format {
            name: "brotli",
            packed: brotli::compress(data, brotli::Quality::BALANCED).unwrap(),
            new: |limit| Box::new(brotli::Decoder::new(limit)),
            one_shot: brotli::decompress,
        },
        Format {
            name: "zstd",
            packed: [
                zstd::compress(data, zstd::Level::DEFAULT).unwrap(),
                zstd::compress(b"two", zstd::Level::FASTEST).unwrap(),
            ]
            .concat(),
            new: |limit| Box::new(zstd::Decoder::new(limit)),
            one_shot: zstd::decompress,
        },
    ]
}

/// Chunk sizes from a seed: often 0 or 1, sometimes large.
fn schedule(seed: u64, total: usize) -> Vec<usize> {
    let mut state = seed | 1;
    let mut sizes = Vec::new();
    let mut left = total;
    while left > 0 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let size = match state % 8 {
            0 | 1 => 0,
            2 | 3 => 1,
            4 => (state >> 8) as usize % 17,
            5 => (state >> 8) as usize % 4_099,
            _ => (state >> 8) as usize % 70_000,
        }
        .min(left);
        sizes.push(size);
        left -= size;
    }
    sizes
}

#[test]
fn any_chunking_decodes_as_one_shot_does() {
    let data = sample();
    for format in formats(&data) {
        let limit = data.len() + 3;
        let expected = (format.one_shot)(&format.packed, limit).unwrap();
        for seed in 1..=12 {
            let mut decoder = (format.new)(limit);
            let mut out = Vec::new();
            let mut at = 0;
            for size in schedule(seed, format.packed.len()) {
                out.extend(decoder.push(&format.packed[at..at + size]).unwrap());
                at += size;
            }
            out.extend(decoder.finish().unwrap());
            assert!(out == expected, "{}, seed {seed}", format.name);
        }
    }
}

#[test]
fn after_finish_input_is_an_error_and_finish_is_idempotent() {
    let data = sample();
    for format in formats(&data) {
        let mut decoder = (format.new)(data.len() + 3);
        decoder.push(&format.packed).unwrap();
        decoder.finish().unwrap();
        assert!(
            decoder.push(&[]).unwrap().is_empty(),
            "{}: empty push after finish",
            format.name
        );
        assert!(
            decoder.finish().unwrap().is_empty(),
            "{}: second finish",
            format.name
        );
        let error = decoder.push(b"more").unwrap_err();
        assert!(
            error.detail().contains("after finish"),
            "{}: {error}",
            format.name
        );
    }
}

/// Check that once `bad` fails, the decoder keeps returning that error.
fn assert_error_sticks(format: &Format, bad: &[u8], limit: usize, what: &str) {
    let mut decoder = (format.new)(limit);
    let first = match decoder.push(bad) {
        Err(error) => error,
        Ok(_) => decoder.finish().expect_err(what),
    };
    assert_eq!(decoder.push(&[]).unwrap_err(), first, "{what}: empty push");
    assert_eq!(
        decoder.push(&format.packed).unwrap_err(),
        first,
        "{what}: push"
    );
    assert_eq!(decoder.finish().unwrap_err(), first, "{what}: finish");
    assert_eq!(decoder.finish().unwrap_err(), first, "{what}: finish again");
}

#[test]
fn errors_stick() {
    let data = sample();
    let limit = data.len() + 3;
    for format in formats(&data) {
        // A header no decoder accepts: always an error, at the first push.
        let mut bad = format.packed.clone();
        bad[0] ^= 0xFF;
        bad[1] ^= 0xFF;
        assert!(
            (format.one_shot)(&bad, limit).is_err(),
            "{}: a bad header",
            format.name
        );
        assert_error_sticks(
            &format,
            &bad,
            limit,
            &format!("{}, bad header", format.name),
        );

        // Mid-stream corruption. Not every change is detectable (Brotli and
        // raw deflate have no checksum, so some changes are other valid
        // streams), so use those the one-shot decoder rejects: streaming must
        // reject them too, and stay failed.
        let mut checked = 0;
        for fifth in 1..5 {
            let mut bad = format.packed.clone();
            let at = bad.len() * fifth / 5;
            bad[at] ^= 0xFF;
            bad[at + 1] ^= 0x55;
            if (format.one_shot)(&bad, limit).is_err() {
                assert_error_sticks(
                    &format,
                    &bad,
                    limit,
                    &format!("{}, corrupt at {at}", format.name),
                );
                checked += 1;
            }
        }
        assert!(
            checked > 0,
            "{}: no mid-stream corruption was detected",
            format.name
        );
    }
}

#[test]
fn a_truncated_stream_fails_at_finish_and_stays_failed() {
    let data = sample();
    for format in formats(&data) {
        let mut decoder = (format.new)(data.len() + 3);
        decoder
            .push(&format.packed[..format.packed.len() - 2])
            .unwrap();
        let error = decoder.finish().unwrap_err();
        assert_eq!(decoder.finish().unwrap_err(), error, "{}", format.name);
        assert_eq!(decoder.push(b"x").unwrap_err(), error, "{}", format.name);
    }
}

#[test]
fn the_limit_holds_at_the_boundary_under_any_chunking() {
    let data = sample();
    for format in formats(&data) {
        let exact = (format.one_shot)(&format.packed, usize::MAX).unwrap().len();
        for seed in [3, 7] {
            for limit in [exact - 1, exact] {
                let mut decoder = (format.new)(limit);
                let mut result = Ok(());
                let mut out = 0;
                let mut at = 0;
                for size in schedule(seed, format.packed.len()) {
                    match decoder.push(&format.packed[at..at + size]) {
                        Ok(o) => out += o.len(),
                        Err(e) => {
                            result = Err(e);
                            break;
                        }
                    }
                    at += size;
                }
                if result.is_ok() {
                    result = decoder.finish().map(|o| out += o.len());
                }
                assert!(out <= limit, "{}: produced past the limit", format.name);
                assert_eq!(
                    result.is_ok(),
                    limit == exact,
                    "{}, limit {limit}, seed {seed}",
                    format.name
                );
            }
        }
    }
}
