//! Decoding work grows linearly with input plus output, even for inputs
//! built to make per-unit overhead dominate: many empty members, blocks,
//! frames or clear codes, tiny units that each carry their own tables, and
//! streams fed one byte per `push`, or taken one byte per `decode_into`.
//!
//! Each case is timed at size N and 8N. Linear work scales by about 8;
//! quadratic by 64. A ratio above 24 fails. Timings are the best of three,
//! so a busy machine makes a test slower, not wrong.

#![cfg(all(
    feature = "deflate",
    feature = "gzip",
    feature = "lzw",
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

use std::time::{Duration, Instant};

use otf_compress::{
    BitOrder, Error, Level, LzwDecoder, Progress, Status, brotli, deflate, gzip, lz4, snappy, zstd,
};

const LIMIT: usize = 1 << 30;

/// The best of three timings of `f`.
fn time(mut f: impl FnMut()) -> Duration {
    (0..3)
        .map(|_| {
            let start = Instant::now();
            f();
            start.elapsed()
        })
        .min()
        .unwrap()
}

/// Fail if decoding `make(8n)` costs much more than 8 × `make(n)`.
///
/// Debug builds run several times slower, so they use a quarter of `n`: the
/// test compares two sizes in the same build, so the ratio still holds.
fn assert_linear(name: &str, n: usize, make: impl Fn(usize) -> Vec<u8>, decode: impl Fn(&[u8])) {
    let n = if cfg!(debug_assertions) {
        (n / 4).max(1)
    } else {
        n
    };
    let small = make(n);
    let large = make(8 * n);
    let t_small = time(|| decode(&small));
    let t_large = time(|| decode(&large));
    let ratio = t_large.as_secs_f64() / t_small.as_secs_f64().max(1e-6);
    eprintln!(
        "{name}: {} → {} bytes, {t_small:?} → {t_large:?}, ×{ratio:.1}",
        small.len(),
        large.len()
    );
    assert!(
        ratio < 24.0,
        "{name}: work grew ×{ratio:.1} for 8× the input"
    );
}

/// LSB-first bit packing, for hand-built streams.
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, value: u64, bits: u32) {
        self.acc |= value << self.n;
        self.n += bits;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    fn done(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

/// Feed `data` one byte per push.
fn bytewise<D>(data: &[u8], mut decoder: D, push: fn(&mut D, &[u8]), finish: fn(&mut D)) {
    for byte in data.chunks(1) {
        push(&mut decoder, byte);
    }
    finish(&mut decoder);
}

/// Mostly incompressible bytes, so a stream's size follows its content's.
fn noise(len: usize) -> Vec<u8> {
    (0..len as u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 21) as u8 ^ (i as u8 & 0x0F))
        .collect()
}

fn text(len: usize) -> Vec<u8> {
    b"Decoding work grows linearly with input plus output. "
        .iter()
        .copied()
        .cycle()
        .take(len)
        .collect()
}

#[test]
fn deflate_many_empty_blocks() {
    // Empty fixed-Huffman blocks: a 3-bit header and the 7-bit end code.
    let make = |count: usize| {
        let mut bits = Bits::default();
        for i in 0..count {
            bits.put(u64::from(i + 1 == count), 1);
            bits.put(1, 2);
            bits.put(0, 7);
        }
        bits.done()
    };
    assert_linear("deflate: empty fixed blocks", 100_000, make, |d| {
        deflate::decompress(d, LIMIT).unwrap();
    });
    // Empty stored blocks, each five bytes.
    let make = |count: usize| {
        (0..count)
            .flat_map(|i| [u8::from(i + 1 == count), 0, 0, 0xFF, 0xFF])
            .collect::<Vec<u8>>()
    };
    assert_linear("deflate: empty stored blocks", 50_000, make, |d| {
        deflate::decompress(d, LIMIT).unwrap();
    });
}

#[test]
fn gzip_many_empty_members() {
    let member = gzip::compress(b"", Level::FAST).unwrap();
    let make = |count: usize| member.repeat(count);
    assert_linear("gzip: empty members, one push", 20_000, make, |d| {
        gzip::decompress(d, LIMIT).unwrap();
    });
    let make = |count: usize| member.repeat(count);
    assert_linear("gzip: empty members, 4 KiB pushes", 20_000, make, |d| {
        let mut decoder = gzip::Decoder::new(LIMIT);
        for chunk in d.chunks(4096) {
            decoder.push(chunk).unwrap();
        }
        decoder.finish().unwrap();
    });
}

#[test]
fn lzw_many_clear_codes() {
    // GIF dialect, width 2: codes are 3 bits and 4 is clear.
    let make = |count: usize| {
        let mut bits = Bits::default();
        for _ in 0..count {
            bits.put(4, 3);
        }
        bits.put(5, 3);
        bits.done()
    };
    assert_linear("lzw: clear codes", 200_000, make, |d| {
        LzwDecoder::new(BitOrder::LsbFirst, 2)
            .unwrap()
            .decode(d, LIMIT)
            .unwrap();
    });
}

#[test]
fn zstd_many_small_units() {
    // One frame of empty raw blocks, three bytes each.
    let make = |count: usize| {
        let mut out = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x58];
        for i in 0..count {
            let last = u8::from(i + 1 == count);
            out.extend_from_slice(&[last, 0, 0]);
        }
        out
    };
    assert_linear("zstd: empty raw blocks", 50_000, make, |d| {
        zstd::decompress(d, LIMIT).unwrap();
    });
    // Empty skippable frames, then one real frame.
    let real = zstd::compress(b"x", zstd::Level::FASTEST).unwrap();
    let make = |count: usize| {
        let mut out = [0x50, 0x2A, 0x4D, 0x18, 0, 0, 0, 0].repeat(count);
        out.extend_from_slice(&real);
        out
    };
    assert_linear("zstd: skippable frames", 50_000, make, |d| {
        zstd::decompress(d, LIMIT).unwrap();
    });
    // Tiny frames that each carry Huffman and FSE tables.
    let tiny = zstd::compress(&text(300), zstd::Level::new(9).unwrap()).unwrap();
    let make = |count: usize| tiny.repeat(count);
    assert_linear("zstd: tiny frames with tables", 2_000, make, |d| {
        zstd::decompress(d, LIMIT).unwrap();
    });
}

#[test]
fn brotli_many_meta_blocks() {
    let make = |count: usize| {
        let options = brotli::Options {
            quality: brotli::Quality::FASTEST,
            window_bits: 16,
        };
        let mut encoder = brotli::Encoder::new(&options).unwrap();
        let mut out = Vec::new();
        for byte in text(count).chunks(1) {
            out.extend(encoder.push(byte).unwrap());
            out.extend(encoder.flush().unwrap());
        }
        out.extend(encoder.finish().unwrap());
        out
    };
    assert_linear("brotli: a meta-block per byte", 5_000, make, |d| {
        brotli::decompress(d, LIMIT).unwrap();
    });
}

#[test]
fn every_format_fed_a_byte_at_a_time() {
    let n = 4_000;
    assert_linear(
        "deflate, bytewise",
        n,
        |len| deflate::compress(&noise(len), Level::DEFAULT).unwrap(),
        |d| {
            bytewise(
                d,
                deflate::Decoder::new(LIMIT),
                |s, b| drop(s.push(b).unwrap()),
                |s| drop(s.finish().unwrap()),
            )
        },
    );
    assert_linear(
        "gzip, bytewise",
        n,
        |len| gzip::compress(&noise(len), Level::DEFAULT).unwrap(),
        |d| {
            bytewise(
                d,
                gzip::Decoder::new(LIMIT),
                |s, b| drop(s.push(b).unwrap()),
                |s| drop(s.finish().unwrap()),
            )
        },
    );
    assert_linear(
        "brotli, bytewise",
        n,
        |len| brotli::compress(&noise(len), brotli::Quality::BALANCED).unwrap(),
        |d| {
            bytewise(
                d,
                brotli::Decoder::new(LIMIT),
                |s, b| drop(s.push(b).unwrap()),
                |s| drop(s.finish().unwrap()),
            )
        },
    );
    assert_linear(
        "zstd, bytewise",
        n,
        |len| zstd::compress(&noise(len), zstd::Level::DEFAULT).unwrap(),
        |d| {
            bytewise(
                d,
                zstd::Decoder::new(LIMIT),
                |s, b| drop(s.push(b).unwrap()),
                |s| drop(s.finish().unwrap()),
            )
        },
    );
}

/// Take the output of `data` a byte per call, all the rest of the input being
/// there each time, as a caller with a small buffer has it.
fn taken_bytewise(
    mut data: &[u8],
    mut decode_into: impl FnMut(&[u8], &mut [u8]) -> Result<Progress, Error>,
) {
    let mut byte = [0];
    loop {
        let progress = decode_into(data, &mut byte).unwrap();
        data = &data[progress.consumed..];
        if progress.status != Status::NeedsOutput {
            assert!(data.is_empty());
            break;
        }
    }
}

#[test]
fn every_format_taken_a_byte_at_a_time() {
    macro_rules! check {
        ($name:literal, $decoder:ty, $compress:expr) => {
            for (kind, plain) in [("noise", noise as fn(usize) -> Vec<u8>), ("text", text)] {
                assert_linear(
                    &format!("{}, {kind}, a byte out at a time", $name),
                    40_000,
                    |len| $compress(&plain(len)).unwrap(),
                    |d| {
                        let mut decoder = <$decoder>::new(LIMIT);
                        taken_bytewise(d, |i, o| decoder.decode_into(i, o));
                    },
                );
            }
        };
    }
    check!("deflate", deflate::Decoder, |d: &[u8]| deflate::compress(
        d,
        Level::DEFAULT
    ));
    check!("gzip", gzip::Decoder, |d: &[u8]| gzip::compress(
        d,
        Level::DEFAULT
    ));
    check!("brotli", brotli::Decoder, |d: &[u8]| {
        brotli::compress(d, brotli::Quality::BALANCED)
    });
    check!("zstd", zstd::Decoder, |d: &[u8]| zstd::compress(
        d,
        zstd::Level::DEFAULT
    ));
    check!("snappy", snappy::frame::Decoder, snappy::frame::compress);
    check!("lz4", lz4::frame::Decoder, |d: &[u8]| {
        lz4::frame::compress(d, lz4::Level::FAST)
    });
}
