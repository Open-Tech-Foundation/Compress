//! `exact()` under arbitrary input and chunking, for deflate, zlib and gzip:
//!
//! - any chunking, empty chunks included, gives the same answer: the same
//!   output, or an error of the same kind;
//! - output never passes the limit;
//! - when an exact decoder succeeds, the default one succeeds with the same
//!   output: `exact()` only ever refuses more, never decodes differently.
//!
//! The first byte picks the format and the next eight seed the schedule of
//! chunk sizes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::{Error, ErrorKind, Level, Progress, deflate, gzip, zlib};
use otf_compress_fuzz::{Rng, decode_cut, made, record};

const LIMIT: usize = 1 << 20;

enum Decoder {
    Deflate(deflate::Decoder),
    Zlib(zlib::Decoder),
    Gzip(gzip::Decoder),
}

impl Decoder {
    fn new(which: u8, exact: bool) -> Self {
        match (which % 3, exact) {
            (0, false) => Self::Deflate(deflate::Decoder::new(LIMIT)),
            (0, true) => Self::Deflate(deflate::Decoder::new(LIMIT).exact()),
            (1, false) => Self::Zlib(zlib::Decoder::new(LIMIT)),
            (1, true) => Self::Zlib(zlib::Decoder::new(LIMIT).exact()),
            (_, false) => Self::Gzip(gzip::Decoder::new(LIMIT)),
            (_, true) => Self::Gzip(gzip::Decoder::new(LIMIT).exact()),
        }
    }

    fn push(&mut self, data: &[u8]) -> Result<Vec<u8>, Error> {
        match self {
            Self::Deflate(d) => d.push(data),
            Self::Zlib(d) => d.push(data),
            Self::Gzip(d) => d.push(data),
        }
    }

    fn decode_into(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress, Error> {
        match self {
            Self::Deflate(d) => d.decode_into(input, output),
            Self::Zlib(d) => d.decode_into(input, output),
            Self::Gzip(d) => d.decode_into(input, output),
        }
    }

    fn finish(&mut self) -> Result<Vec<u8>, Error> {
        match self {
            Self::Deflate(d) => d.finish(),
            Self::Zlib(d) => d.finish(),
            Self::Gzip(d) => d.finish(),
        }
    }
}

/// Decode `data` in the chunks `sizes` gives, then finish.
fn decode(
    mut decoder: Decoder,
    data: &[u8],
    mut sizes: impl FnMut() -> usize,
) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let size = sizes().min(data.len() - at);
        out.extend(decoder.push(&data[at..at + size])?);
        at += size;
        assert!(out.len() <= LIMIT, "output passed the limit");
    }
    out.extend(decoder.finish()?);
    assert!(out.len() <= LIMIT, "output passed the limit");
    Ok(out)
}

/// Compress `plain` in the format `which` picks.
fn encode(which: u8, choice: u8, plain: &[u8]) -> Vec<u8> {
    let level = Level::new(choice % 10).unwrap();
    match which % 3 {
        0 => deflate::compress(plain, level).unwrap(),
        1 => zlib::compress(plain, level).unwrap(),
        _ => gzip::compress(plain, level).unwrap(),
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
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let chunked = decode(Decoder::new(which, true), data, || match next() % 6 {
        0 => 0,
        1 => 1,
        2 => (next() % 16) as usize,
        _ => (next() % 4096) as usize,
    });
    let whole = decode(Decoder::new(which, true), data, || usize::MAX);
    match (&whole, &chunked) {
        (Ok(a), Ok(b)) => assert_eq!(a, b, "chunkings disagree"),
        (Err(a), Err(b)) => assert!(
            a.kind() == b.kind()
                || a.kind() == ErrorKind::LimitExceeded
                || b.kind() == ErrorKind::LimitExceeded,
            "whole {a}, chunked {b}"
        ),
        _ => panic!(
            "whole {:?}, chunked {:?}",
            whole.as_ref().map(Vec::len),
            chunked.as_ref().map(Vec::len)
        ),
    }
    // And with the output cut as well.
    let mut decoder = Decoder::new(which, true);
    let mut rng = Rng::new(u64::from_le_bytes(seed));
    let (out, result) = decode_cut(data, &mut rng, LIMIT, |i, o| decoder.decode_into(i, o));
    match (&whole, result.and_then(|()| decoder.finish())) {
        (Ok(a), Ok(rest)) => assert!(rest.is_empty() && *a == out, "the cuts change the output"),
        (Err(a), Err(b)) => assert_eq!(a.kind(), b.kind()),
        (a, b) => panic!("whole {:?}, cut {b:?}", a.as_ref().map(Vec::len)),
    }
    let mut reached = whole.as_ref().is_ok_and(|out| !out.is_empty());
    let lenient = decode(Decoder::new(which, false), data, || usize::MAX);
    if let Ok(exact) = whole {
        assert_eq!(
            lenient.ok(),
            Some(exact),
            "exact succeeded where the default did not, or differently"
        );
    }
    // For a stream that fails, what came out before it did.
    let mut decoder = Decoder::new(which, false);
    for piece in data.chunks(16) {
        match decoder.push(piece) {
            Ok(out) => reached |= !out.is_empty(),
            Err(_) => break,
        }
        if reached {
            break;
        }
    }
    reached
}
