//! Every failure carries the `ErrorKind` a caller would act on: truncated
//! input, a limit, corruption caught by a check, an unsupported feature, a
//! dictionary problem, a bad setting, a call out of order, or malformed data.

#![cfg(all(
    feature = "deflate",
    feature = "gzip",
    feature = "lzw",
    feature = "packbits",
    feature = "runlength",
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

use otf_compress::{
    BitOrder, Error, ErrorKind, Level, LzwDecoder, LzwEncoder, brotli, deflate, gzip, packbits,
    runlength, zlib, zstd,
};

fn sample() -> Vec<u8> {
    let mut data = b"error kinds let callers act without reading messages; ".repeat(40);
    data.extend((0..3_000_u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8));
    data
}

fn kind<T: core::fmt::Debug>(result: Result<T, Error>) -> ErrorKind {
    result.expect_err("expected an error").kind()
}

type OneShot = fn(&[u8], usize) -> Result<Vec<u8>, Error>;
type Push = Box<dyn FnMut(&[u8]) -> Result<Vec<u8>, Error>>;

fn decoders() -> Vec<(&'static str, Vec<u8>, OneShot)> {
    let data = sample();
    vec![
        (
            "deflate",
            deflate::compress(&data, Level::DEFAULT).unwrap(),
            deflate::decompress,
        ),
        (
            "zlib",
            zlib::compress(&data, Level::DEFAULT).unwrap(),
            zlib::decompress,
        ),
        (
            "gzip",
            gzip::compress(&data, Level::DEFAULT).unwrap(),
            gzip::decompress,
        ),
        (
            "brotli",
            brotli::compress(&data, brotli::Quality::BALANCED).unwrap(),
            brotli::decompress,
        ),
        (
            "zstd",
            zstd::compress(&data, zstd::Level::DEFAULT).unwrap(),
            zstd::decompress,
        ),
    ]
}

/// Streams the format's `Decoder` would produce for a truncated input.
fn streamed_kind(name: &str, data: &[u8], limit: usize) -> Option<ErrorKind> {
    macro_rules! run {
        ($d:expr) => {{
            let mut d = $d;
            d.push(data)
                .and_then(|_| d.finish())
                .err()
                .map(|e| e.kind())
        }};
    }
    match name {
        "deflate" => run!(deflate::Decoder::new(limit)),
        "zlib" => run!(zlib::Decoder::new(limit)),
        "gzip" => run!(gzip::Decoder::new(limit)),
        "brotli" => run!(brotli::Decoder::new(limit)),
        _ => run!(zstd::Decoder::new(limit)),
    }
}

#[test]
fn every_truncation_is_truncated() {
    for (name, packed, one_shot) in decoders() {
        for len in 0..packed.len() {
            let cut = &packed[..len];
            assert_eq!(
                kind(one_shot(cut, 1 << 20)),
                ErrorKind::Truncated,
                "{name} cut to {len}"
            );
            assert_eq!(
                streamed_kind(name, cut, 1 << 20),
                Some(ErrorKind::Truncated),
                "{name} cut to {len}, streamed"
            );
        }
    }
}

#[test]
fn run_length_truncation_is_truncated_or_a_shorter_input() {
    let data = sample();
    for (name, packed, one_shot) in [
        (
            "packbits",
            packbits::compress(&data),
            packbits::decompress as OneShot,
        ),
        (
            "runlength",
            runlength::compress(&data),
            runlength::decompress as OneShot,
        ),
    ] {
        for len in 0..packed.len() {
            match one_shot(&packed[..len], 1 << 20) {
                Ok(out) => assert!(data.starts_with(&out), "{name} cut to {len}"),
                Err(e) => assert_eq!(e.kind(), ErrorKind::Truncated, "{name} cut to {len}"),
            }
        }
    }
}

#[test]
fn one_byte_over_the_limit_is_limit_exceeded() {
    let data = sample();
    for (name, packed, one_shot) in decoders() {
        assert_eq!(
            kind(one_shot(&packed, data.len() - 1)),
            ErrorKind::LimitExceeded,
            "{name}"
        );
        assert_eq!(
            streamed_kind(name, &packed, data.len() - 1),
            Some(ErrorKind::LimitExceeded),
            "{name}, streamed"
        );
    }
    let lzw = LzwEncoder::tiff().encode(&data);
    assert_eq!(
        kind(LzwDecoder::tiff().decode(&lzw, data.len() - 1)),
        ErrorKind::LimitExceeded
    );
    assert_eq!(
        kind(packbits::decompress(
            &packbits::compress(&data),
            data.len() - 1
        )),
        ErrorKind::LimitExceeded
    );
    assert_eq!(
        kind(runlength::decompress(
            &runlength::compress(&data),
            data.len() - 1
        )),
        ErrorKind::LimitExceeded
    );
    // A header field past gzip's fixed limit is a limit too.
    let mut long_name = vec![0x1f, 0x8b, 8, 0x08, 0, 0, 0, 0, 0, 255];
    long_name.extend(vec![b'a'; gzip::MAX_FIELD + 1]);
    assert_eq!(
        kind(gzip::decompress(&long_name, 10)),
        ErrorKind::LimitExceeded
    );
}

#[test]
fn failed_checks_are_check_mismatch() {
    let data = sample();
    let flip_last = |mut bytes: Vec<u8>, from_end: usize| {
        let at = bytes.len() - from_end;
        bytes[at] ^= 1;
        bytes
    };
    let zlib_bad = flip_last(zlib::compress(&data, Level::DEFAULT).unwrap(), 1);
    assert_eq!(
        kind(zlib::decompress(&zlib_bad, 1 << 20)),
        ErrorKind::CheckMismatch,
        "Adler-32"
    );
    let gz = gzip::compress(&data, Level::DEFAULT).unwrap();
    assert_eq!(
        kind(gzip::decompress(&flip_last(gz.clone(), 8), 1 << 20)),
        ErrorKind::CheckMismatch,
        "CRC-32"
    );
    assert_eq!(
        kind(gzip::decompress(&flip_last(gz, 4), 1 << 20)),
        ErrorKind::CheckMismatch,
        "length"
    );
    let header = gzip::Header {
        header_crc: true,
        ..gzip::Header::default()
    };
    let mut gz = gzip::compress_with(&data, Level::DEFAULT, &header).unwrap();
    gz[10] ^= 1;
    assert_eq!(
        kind(gzip::decompress(&gz, 1 << 20)),
        ErrorKind::CheckMismatch,
        "header CRC"
    );
    let zs = zstd::compress(&data, zstd::Level::DEFAULT).unwrap();
    assert_eq!(
        kind(zstd::decompress(&flip_last(zs, 1), 1 << 20)),
        ErrorKind::CheckMismatch,
        "XXH64"
    );
    // A single-segment frame declaring 4 bytes, holding a 3-byte raw block.
    let short = [
        0x28, 0xb5, 0x2f, 0xfd, 0x20, 4, 0x19, 0, 0, b'a', b'b', b'c',
    ];
    assert_eq!(
        kind(zstd::decompress(&short, 100)),
        ErrorKind::CheckMismatch,
        "declared size"
    );
}

#[test]
fn unsupported_features_are_unsupported() {
    // zlib with FDICT set: 0x78 0xBB passes the header check.
    assert_eq!(
        kind(zlib::decompress(&[0x78, 0xBB, 0, 0, 0, 0], 100)),
        ErrorKind::Unsupported
    );
    // zlib and gzip with a compression method other than deflate.
    assert_eq!(
        kind(zlib::decompress(&[0x77, 0x01 + 0x1E, 0, 0], 100)),
        ErrorKind::Unsupported
    );
    let mut gz = gzip::compress(b"x", Level::DEFAULT).unwrap();
    gz[2] = 7;
    assert_eq!(kind(gzip::decompress(&gz, 100)), ErrorKind::Unsupported);
}

#[test]
fn dictionary_problems_are_dictionary() {
    // A frame naming dictionary 7.
    let frame = [0x28, 0xb5, 0x2f, 0xfd, 0x21, 7, 2, 0x11, 0, 0, b'h', b'i'];
    assert_eq!(
        kind(zstd::decompress(&frame, 10)),
        ErrorKind::Dictionary,
        "missing"
    );
    let other = zstd::Dictionary::new(b"raw content").unwrap();
    assert_eq!(
        kind(zstd::decompress_with_dictionary(&frame, &other, 10)),
        ErrorKind::Dictionary,
        "different"
    );
    let broken = [0x37, 0xa4, 0x30, 0xec, 7, 0, 0, 0, 0xFF, 0xFF];
    assert_eq!(
        kind(zstd::Dictionary::new(&broken)),
        ErrorKind::Dictionary,
        "malformed"
    );
}

#[test]
fn bad_settings_are_invalid_argument() {
    assert_eq!(kind(Level::new(10)), ErrorKind::InvalidArgument);
    assert_eq!(kind(zstd::Level::new(0)), ErrorKind::InvalidArgument);
    assert_eq!(kind(brotli::Quality::new(12)), ErrorKind::InvalidArgument);
    let narrow = brotli::Options {
        window_bits: 9,
        ..brotli::Options::default()
    };
    assert_eq!(
        kind(brotli::Encoder::new(&narrow)),
        ErrorKind::InvalidArgument
    );
    assert_eq!(
        kind(LzwDecoder::new(BitOrder::LsbFirst, 1)),
        ErrorKind::InvalidArgument
    );
    assert_eq!(
        kind(LzwEncoder::new(BitOrder::MsbFirst, 12)),
        ErrorKind::InvalidArgument
    );
    let zero = gzip::Header {
        name: Some(b"a\0b".to_vec()),
        ..gzip::Header::default()
    };
    assert_eq!(
        kind(gzip::compress_with(b"", Level::DEFAULT, &zero)),
        ErrorKind::InvalidArgument
    );
}

#[test]
fn calls_out_of_order_are_usage() {
    for (name, packed, _) in decoders() {
        let mut d: Push = match name {
            "deflate" => {
                let mut d = deflate::Decoder::new(1 << 20);
                d.push(&packed).unwrap();
                d.finish().unwrap();
                Box::new(move |b| d.push(b))
            }
            "zlib" => {
                let mut d = zlib::Decoder::new(1 << 20);
                d.push(&packed).unwrap();
                d.finish().unwrap();
                Box::new(move |b| d.push(b))
            }
            "gzip" => {
                let mut d = gzip::Decoder::new(1 << 20);
                d.push(&packed).unwrap();
                d.finish().unwrap();
                Box::new(move |b| d.push(b))
            }
            "brotli" => {
                let mut d = brotli::Decoder::new(1 << 20);
                d.push(&packed).unwrap();
                d.finish().unwrap();
                Box::new(move |b| d.push(b))
            }
            _ => {
                let mut d = zstd::Decoder::new(1 << 20);
                d.push(&packed).unwrap();
                d.finish().unwrap();
                Box::new(move |b| d.push(b))
            }
        };
        assert_eq!(kind(d(b"more")), ErrorKind::Usage, "{name}");
    }
    let mut e = zstd::Encoder::new(&zstd::Options::default());
    e.finish().unwrap();
    assert_eq!(kind(e.push(b"x")), ErrorKind::Usage);
    let mut e = brotli::Encoder::new(&brotli::Options::default()).unwrap();
    e.finish().unwrap();
    assert_eq!(kind(e.finish()), ErrorKind::Usage);
}

#[test]
fn invalid_data_is_malformed() {
    let mut gz = gzip::compress(b"x", Level::DEFAULT).unwrap();
    gz[0] = 0;
    assert_eq!(
        kind(gzip::decompress(&gz, 100)),
        ErrorKind::Malformed,
        "gzip magic"
    );
    assert_eq!(
        kind(zstd::decompress(b"not zstd", 100)),
        ErrorKind::Malformed,
        "zstd magic"
    );
    assert_eq!(
        kind(deflate::decompress(&[0b111], 100)),
        ErrorKind::Malformed,
        "deflate block type 3"
    );
    assert_eq!(
        kind(brotli::decompress(&[0x11, 0x3e], 100)),
        ErrorKind::Malformed,
        "brotli window bits"
    );
    // GIF width 2, 3-bit codes: clear (4), then 7, past the six entries the
    // table holds after a clear.
    let past_the_table = [4 | 7 << 3, 0];
    assert_eq!(
        kind(LzwDecoder::gif(2).unwrap().decode(&past_the_table, 100)),
        ErrorKind::Malformed,
        "lzw code"
    );
}

#[test]
fn messages_name_the_kind() {
    let e = zlib::decompress(&[0x78], 10).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Truncated);
    assert!(e.to_string().starts_with("truncated zlib data:"), "{e}");
    let e = Level::new(10).unwrap_err();
    assert!(e.to_string().starts_with("invalid deflate setting:"), "{e}");
}
