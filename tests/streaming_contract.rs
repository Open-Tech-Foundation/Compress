//! The contract every streaming decoder keeps across calls, checked on all
//! of them: deflate, zlib, gzip, Brotli, Zstandard, and framed Snappy and LZ4.
//!
//! - `push(&[])` returns nothing and changes nothing.
//! - After an error, every call returns that same error.
//! - After `finish`, more input is an error and `finish` again returns nothing.
//! - Any chunking, empty chunks included, decodes as one-shot does.
//! - `decode_into` gives the same output however input and output are cut,
//!   never more than it has room for, and what comes before an error before
//!   the error.

#![cfg(all(
    feature = "deflate",
    feature = "gzip",
    feature = "brotli-encode",
    feature = "zstd",
    feature = "snappy",
    feature = "lz4"
))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "tests operate on known-good values and assert shapes directly"
)]

use otf_compress::{
    Error, Level, Progress, Status, brotli, deflate, gzip, lz4, snappy, zlib, zstd,
};

/// A streaming decoder behind one interface, for these tests.
trait Stream {
    fn push(&mut self, data: &[u8]) -> Result<Vec<u8>, Error>;
    fn finish(&mut self) -> Result<Vec<u8>, Error>;
    fn decode_into(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, Error>;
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
            fn decode_into(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, Error> {
                <$t>::decode_into(self, input, output)
            }
        }
    };
}
stream!(deflate::Decoder);
stream!(zlib::Decoder);
stream!(gzip::Decoder);
stream!(brotli::Decoder);
stream!(zstd::Decoder);
stream!(snappy::frame::Decoder);
stream!(lz4::frame::Decoder);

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
            // So small a window that the decoder's ring closes on itself
            // several times over the sample.
            name: "brotli, 1 KiB window",
            packed: brotli::compress_with(
                data,
                &brotli::Options {
                    quality: brotli::Quality::BALANCED,
                    window_bits: 10,
                },
            )
            .unwrap(),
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
        Format {
            name: "snappy",
            packed: [
                snappy::frame::compress(data).unwrap(),
                snappy::frame::compress(b"two").unwrap(),
            ]
            .concat(),
            new: |limit| Box::new(snappy::frame::Decoder::new(limit)),
            one_shot: snappy::frame::decompress,
        },
        Format {
            name: "lz4",
            packed: [
                lz4::frame::compress(data, lz4::Level::FAST).unwrap(),
                lz4::frame::compress(b"two", lz4::Level::FAST).unwrap(),
            ]
            .concat(),
            new: |limit| Box::new(lz4::frame::Decoder::new(limit)),
            one_shot: lz4::frame::decompress,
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

/// Decode with `decode_into`, cutting input and output as `seed` says.
/// Returns the output, and the error if it came to one.
fn decode_cut(
    format: &Format,
    packed: &[u8],
    limit: usize,
    seed: u64,
) -> (Vec<u8>, Result<(), Error>) {
    let mut decoder = (format.new)(limit);
    let mut out = Vec::new();
    let mut rooms = schedule(!seed, 1 << 22).into_iter().cycle();
    let mut buffer = vec![0; 70_000];
    let mut at = 0;
    for size in schedule(seed, packed.len()).into_iter().chain([0]) {
        let mut piece = &packed[at..at + size];
        at += size;
        loop {
            let room = &mut buffer[..rooms.next().unwrap()];
            let progress = match decoder.decode_into(piece, room) {
                Ok(progress) => progress,
                Err(error) => {
                    let again = decoder.decode_into(piece, &mut [0; 9]).unwrap_err();
                    assert_eq!(again, error, "{}: the error sticks", format.name);
                    return (out, Err(error));
                }
            };
            assert!(progress.consumed <= piece.len(), "{}", format.name);
            out.extend_from_slice(&room[..progress.produced]);
            piece = &piece[progress.consumed..];
            match progress.status {
                Status::NeedsInput => {
                    assert!(piece.is_empty(), "{}: input was left", format.name);
                    break;
                }
                Status::Finished if piece.is_empty() || progress.consumed == 0 => break,
                _ => {}
            }
        }
    }
    let result = decoder.finish().map(|rest| {
        assert!(rest.is_empty(), "{}: output was left", format.name);
    });
    (out, result)
}

#[test]
fn output_is_the_same_however_input_and_output_are_cut() {
    let data = sample();
    for format in formats(&data) {
        let limit = data.len() + 3;
        let expected = (format.one_shot)(&format.packed, limit).unwrap();
        for seed in 1..=8 {
            let (out, result) = decode_cut(&format, &format.packed, limit, seed);
            assert_eq!(result, Ok(()), "{}, seed {seed}", format.name);
            assert!(out == expected, "{}, seed {seed}", format.name);
        }
    }
}

#[test]
fn an_error_comes_after_the_same_output_however_it_is_cut() {
    let data = sample();
    for format in formats(&data) {
        let mut checked = 0;
        for part in 1..12 {
            let mut bad = format.packed.clone();
            let at = bad.len() * part / 12;
            bad[at] ^= 0x55;
            let limit = data.len() + 3;
            let (expected, error) = decode_cut(&format, &bad, limit, 1);
            assert_eq!(
                error.is_err(),
                (format.one_shot)(&bad, limit).is_err(),
                "{}, damaged at {at}",
                format.name
            );
            checked += usize::from(error.is_err());
            for seed in 2..5 {
                let (out, result) = decode_cut(&format, &bad, limit, seed);
                assert_eq!(result, error, "{}, damaged at {at}", format.name);
                assert!(out == expected, "{}, damaged at {at}", format.name);
            }
        }
        assert!(checked > 0, "{}: no damage was detected", format.name);
    }
}

/// How the HTTP project met this: a small body that expands a thousandfold,
/// handed over whole. Each call gives only what it has room for.
#[test]
fn a_bomb_comes_out_a_buffer_at_a_time() {
    let data = vec![0; 6 << 20];
    for format in formats(&data) {
        let mut decoder = (format.new)(usize::MAX);
        let mut buffer = [1; 10_000];
        let mut input = format.packed.as_slice();
        let mut total = 0;
        for call in 0.. {
            assert!(call < 1000, "{}: too many calls", format.name);
            let progress = decoder.decode_into(input, &mut buffer).unwrap();
            assert!(
                buffer[..progress.produced.min(1)]
                    .iter()
                    .all(|&b| b == 0 || b == b't')
            );
            input = &input[progress.consumed..];
            total += progress.produced;
            if progress.status != Status::NeedsOutput {
                break;
            }
            assert_eq!(progress.produced, buffer.len(), "{}", format.name);
        }
        assert!(input.is_empty(), "{}", format.name);
        assert!(
            total == data.len() || total == data.len() + 3,
            "{}",
            format.name
        );
        decoder.finish().unwrap();
    }
}

/// `push` and `finish` pick up where `decode_into` ran out of room.
#[test]
fn the_calls_can_be_mixed() {
    let data = sample();
    for format in formats(&data) {
        let expected = (format.one_shot)(&format.packed, usize::MAX).unwrap();
        let mut decoder = (format.new)(usize::MAX);
        let (first, rest) = format.packed.split_at(format.packed.len() - 20);
        let mut room = [0; 100];
        let progress = decoder.decode_into(first, &mut room).unwrap();
        assert_eq!(progress.status, Status::NeedsOutput, "{}", format.name);
        let mut out = room[..progress.produced].to_vec();
        out.extend(decoder.push(&first[progress.consumed..]).unwrap());
        out.extend(decoder.push(rest).unwrap());
        out.extend(decoder.finish().unwrap());
        assert!(out == expected, "{}", format.name);
        let progress = decoder.decode_into(&[], &mut room).unwrap();
        assert_eq!((progress.produced, progress.status), (0, Status::Finished));
        assert!(decoder.decode_into(b"more", &mut room).is_err());
    }
}
