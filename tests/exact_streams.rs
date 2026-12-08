//! `exact()`: a decoder held to exactly one stream refuses any input after
//! it — in the chunk that ends the stream, in a later chunk, or as a second
//! gzip member — while the default goes on ignoring it (deflate, zlib) or
//! reading the next member (gzip). Brotli refuses trailing input either way,
//! so it is checked here for the same contract.

#![cfg(all(feature = "deflate", feature = "gzip", feature = "brotli-encode"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "tests operate on known-good values and assert shapes directly"
)]

use otf_compress::{Error, ErrorKind, Level, brotli, deflate, gzip, zlib};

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

/// Decode `chunks` in order, then finish; the output, or the first error.
fn run(mut decoder: impl Stream, chunks: &[&[u8]]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    for chunk in chunks {
        out.extend(decoder.push(chunk)?);
    }
    out.extend(decoder.finish()?);
    Ok(out)
}

const LIMIT: usize = 1 << 20;

fn formats() -> Vec<(&'static str, Vec<u8>, Vec<u8>)> {
    let text = b"hello, hello, hello".repeat(40);
    let other = b"world".repeat(10);
    vec![
        (
            "deflate",
            deflate::compress(&text, Level::DEFAULT).unwrap(),
            deflate::compress(&other, Level::DEFAULT).unwrap(),
        ),
        (
            "zlib",
            zlib::compress(&text, Level::DEFAULT).unwrap(),
            zlib::compress(&other, Level::DEFAULT).unwrap(),
        ),
        (
            "gzip",
            gzip::compress(&text, Level::DEFAULT).unwrap(),
            gzip::compress(&other, Level::DEFAULT).unwrap(),
        ),
        (
            "brotli",
            brotli::compress(&text, brotli::Quality::new(5).unwrap()).unwrap(),
            brotli::compress(&other, brotli::Quality::new(5).unwrap()).unwrap(),
        ),
    ]
}

/// Decodes a list of chunks with one format's decoder.
type Decode = Box<dyn FnMut(&[&[u8]]) -> Result<Vec<u8>, Error>>;

fn exact(format: &str) -> Decode {
    match format {
        "deflate" => Box::new(|c| run(deflate::Decoder::new(LIMIT).exact(), c)),
        "zlib" => Box::new(|c| run(zlib::Decoder::new(LIMIT).exact(), c)),
        "gzip" => Box::new(|c| run(gzip::Decoder::new(LIMIT).exact(), c)),
        "brotli" => Box::new(|c| run(brotli::Decoder::new(LIMIT), c)),
        _ => unreachable!(),
    }
}

fn lenient(format: &str) -> Decode {
    match format {
        "deflate" => Box::new(|c| run(deflate::Decoder::new(LIMIT), c)),
        "zlib" => Box::new(|c| run(zlib::Decoder::new(LIMIT), c)),
        "gzip" => Box::new(|c| run(gzip::Decoder::new(LIMIT), c)),
        "brotli" => Box::new(|c| run(brotli::Decoder::new(LIMIT), c)),
        _ => unreachable!(),
    }
}

fn joined(a: &[u8], b: &[u8]) -> Vec<u8> {
    [a, b].concat()
}

#[test]
fn an_exact_decoder_reads_one_whole_stream_in_any_chunking() {
    let text = b"hello, hello, hello".repeat(40);
    for (format, packed, _) in formats() {
        let mut decode = exact(format);
        assert_eq!(decode(&[&packed]).unwrap(), text, "{format}: one chunk");
        let bytes: Vec<&[u8]> = packed.chunks(1).collect();
        assert_eq!(decode(&bytes).unwrap(), text, "{format}: a byte at a time");
        let (a, b) = packed.split_at(packed.len() - 1);
        assert_eq!(
            decode(&[a, b, &[]]).unwrap(),
            text,
            "{format}: split before the last byte"
        );
    }
}

#[test]
fn an_exact_decoder_refuses_input_after_the_stream() {
    let junk: &[u8] = &[1, 2, 3];
    for (format, packed, second) in formats() {
        let mut decode = exact(format);
        let with_junk = joined(&packed, junk);
        let with_second = joined(&packed, &second);
        let cases: [(&str, Vec<&[u8]>); 5] = [
            ("junk in the same chunk", vec![&with_junk]),
            ("junk in the next chunk", vec![&packed, junk]),
            ("one byte after", vec![&packed, &[0]]),
            ("a second stream, same chunk", vec![&with_second]),
            ("a second stream, next chunk", vec![&packed, &second]),
        ];
        for (case, chunks) in cases {
            let error = decode(&chunks).expect_err(&format!("{format}: {case} was accepted"));
            assert_eq!(
                error.kind(),
                ErrorKind::Malformed,
                "{format}: {case}: {error}"
            );
        }
    }
}

/// The default is unchanged: deflate and zlib ignore what follows, as PDF's
/// Flate streams need; gzip reads a second member, as `gzip -d` does.
#[test]
fn the_default_still_ignores_or_continues_after_the_stream() {
    let text = b"hello, hello, hello".repeat(40);
    let other = b"world".repeat(10);
    for (format, packed, second) in formats() {
        let mut decode = lenient(format);
        let after = decode(&[&packed, &[1, 2, 3, 4, 5, 6]]);
        let two = decode(&[&packed, &second]);
        match format {
            "deflate" | "zlib" => {
                assert_eq!(after.unwrap(), text, "{format}");
                assert_eq!(two.unwrap(), text, "{format}");
            }
            "gzip" => {
                assert!(after.is_err(), "gzip: junk that is not a member");
                assert_eq!(two.unwrap(), [text.clone(), other.clone()].concat());
            }
            _ => {
                assert!(after.is_err(), "{format}");
                assert!(two.is_err(), "{format}");
            }
        }
    }
}
