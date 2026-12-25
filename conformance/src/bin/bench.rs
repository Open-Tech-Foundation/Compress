//! Size and speed beside the C reference and the leading pure-Rust crate for
//! each format (P8), printed as Markdown for `docs/BENCHMARKS.md`.
//!
//!   cargo run --release --manifest-path conformance/Cargo.toml --bin bench
//!
//! Arguments name the sections to run (`-- zlib lz4`); none runs them all.
//!
//! Inputs are the classic corpus files shipped with Google's Brotli test
//! vectors, and three images as a PNG encoder hands them to deflate: RGBA
//! rows, each filtered (fetch them first with `conformance/fetch-vectors.sh`).
//!
//! Each row says what kind of implementation it is: C, safe Rust (no
//! `unsafe`, as this crate), or Rust that uses `unsafe` and perhaps explicit
//! SIMD. For a fair comparison of decoders, every decoder decodes the
//! same stream: the C reference's output, or the Rust reference's where
//! there is no C library. Size and encoding speed are each encoder's own.
//! Each timing is the median of repeated runs; speed is uncompressed bytes
//! per second in both directions.

use std::hint::black_box;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use otf_compress::{LzwDecoder, LzwEncoder, brotli, deflate::Level, lz4, snappy, zlib, zstd};

fn median(mut f: impl FnMut()) -> Duration {
    let mut runs = Vec::new();
    let start = Instant::now();
    while runs.len() < 5 || (start.elapsed() < Duration::from_millis(400) && runs.len() < 50) {
        let t = Instant::now();
        f();
        runs.push(t.elapsed());
    }
    runs.sort();
    runs[runs.len() / 2]
}

fn mbps(bytes: usize, time: Duration) -> String {
    format!("{:.0}", bytes as f64 / time.as_secs_f64() / 1e6)
}

type Encode<'a> = Box<dyn Fn() -> Vec<u8> + 'a>;
type Decode<'a> = Box<dyn Fn(&[u8]) -> Vec<u8> + 'a>;

/// One implementation in a comparison: `encode` is `None` where it has no
/// encoder at this setting.
struct Contender<'a> {
    name: &'static str,
    /// C, safe Rust (no `unsafe`), or Rust using `unsafe`, with or without
    /// explicit SIMD: the categories a fair reading has to keep apart.
    kind: &'static str,
    encode: Option<Encode<'a>>,
    decode: Decode<'a>,
}

/// Print one row per contender. `reference` is the contender whose stream
/// every decoder decodes.
fn compare(
    input: &str,
    data: &[u8],
    setting: &str,
    reference: usize,
    contenders: &[Contender<'_>],
) {
    let stream = contenders[reference]
        .encode
        .as_ref()
        .expect("the reference encodes")();
    for c in contenders {
        let decoded = (c.decode)(&stream);
        assert!(
            decoded == data,
            "{} did not decode the reference stream of {input}",
            c.name
        );
        let decode = median(|| {
            black_box((c.decode)(&stream));
        });
        let (size, encode) = match &c.encode {
            Some(encode) => {
                let own = encode();
                assert!(
                    (c.decode)(&own) == data,
                    "{} did not round-trip {input}",
                    c.name
                );
                let time = median(|| {
                    black_box(encode());
                });
                (format!("{}", own.len()), mbps(data.len(), time))
            }
            None => ("—".to_string(), "—".to_string()),
        };
        let name = if c.name == "otf-compress" {
            "**otf-compress**".to_string()
        } else {
            c.name.to_string()
        };
        println!(
            "| {input} | {setting} | {name} | {} | {size} | {encode} | {} |",
            c.kind,
            mbps(data.len(), decode)
        );
    }
}

fn header(title: &str, note: &str) {
    println!("\n### {title}\n\n{note}\n");
    println!("| Input | Setting | Implementation | Kind | Size | Encode MB/s | Decode MB/s |");
    println!("|---|---|---|---|---|---|---|");
}

/// Ours beside `miniz_oxide` at every level, one row per level: sizes and
/// encoding speeds.
fn every_level(inputs: &[(String, Vec<u8>)]) {
    println!("\n### zlib, every level\n");
    println!(
        "Encoding only, ours beside `miniz_oxide`: the levels the table above leaves out too.\n"
    );
    println!(
        "| Input | Level | Size | `miniz_oxide` size | Encode MB/s | `miniz_oxide` encode MB/s |"
    );
    println!("|---|---|---|---|---|---|");
    for (name, data) in inputs {
        for level in 1..=9_u8 {
            let ours = || zlib::compress(data, Level::new(level).unwrap()).unwrap();
            let theirs = || miniz_oxide::deflate::compress_to_vec_zlib(data, level);
            let (size, their_size) = (ours().len(), theirs().len());
            let time = median(|| {
                black_box(ours());
            });
            let their_time = median(|| {
                black_box(theirs());
            });
            println!(
                "| {name} | {level} | {size} | {their_size} | {} | {} |",
                mbps(data.len(), time),
                mbps(data.len(), their_time)
            );
        }
    }
}

fn main() {
    let sections: Vec<String> = std::env::args().skip(1).collect();
    let wanted = |name: &str| sections.is_empty() || sections.iter().any(|s| s == name);

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vectors/brotli");
    let mut inputs: Vec<(String, Vec<u8>)> =
        ["alice29.txt", "lcet10.txt", "plrabn12.txt", "mapsdatazrh"]
            .iter()
            .map(|name| {
                let data =
                    std::fs::read(dir.join(name)).expect("run conformance/fetch-vectors.sh first");
                (format!("{name} ({} KB)", data.len() / 1000), data)
            })
            .collect();
    for name in ["card", "photo", "screenshot"] {
        let rows = otf_compress_conformance::images::filtered_rgba(name);
        inputs.push((format!("{name}, PNG rows ({} KB)", rows.len() / 1000), rows));
    }
    if wanted("zlib") {
        bench_zlib(&inputs);
    }
    if wanted("levels") {
        every_level(&inputs);
    }
    if wanted("zstd") {
        bench_zstd(&inputs);
    }
    if wanted("brotli") {
        bench_brotli(&inputs);
    }
    if wanted("snappy") {
        bench_snappy(&inputs);
    }
    if wanted("lz4") {
        bench_lz4(&inputs);
    }
    if wanted("lzw") {
        bench_lzw(&inputs);
    }
}

fn bench_zlib(inputs: &[(String, Vec<u8>)]) {
    header("zlib", "Decoders decode C zlib's stream at each level.");
    for (name, data) in inputs {
        let n = data.len();
        for level in [1_u8, 6, 9] {
            let contenders = [
                Contender {
                    name: "zlib",
                    kind: "C",
                    encode: Some(Box::new(|| {
                        let mut e = flate2::write::ZlibEncoder::new(
                            Vec::new(),
                            flate2::Compression::new(level.into()),
                        );
                        e.write_all(data).unwrap();
                        e.finish().unwrap()
                    })),
                    decode: Box::new(|p| {
                        let mut out = Vec::with_capacity(n);
                        flate2::read::ZlibDecoder::new(p)
                            .read_to_end(&mut out)
                            .unwrap();
                        out
                    }),
                },
                Contender {
                    name: "otf-compress",
                    kind: "safe Rust",
                    encode: Some(Box::new(|| {
                        zlib::compress(data, Level::new(level).unwrap()).unwrap()
                    })),
                    decode: Box::new(|p| zlib::decompress(p, n).unwrap()),
                },
                Contender {
                    name: "miniz_oxide",
                    kind: "safe Rust",
                    encode: Some(Box::new(|| {
                        miniz_oxide::deflate::compress_to_vec_zlib(data, level)
                    })),
                    decode: Box::new(|p| miniz_oxide::inflate::decompress_to_vec_zlib(p).unwrap()),
                },
                Contender {
                    name: "zlib-rs",
                    kind: "Rust, `unsafe` + SIMD",
                    encode: Some(Box::new(|| {
                        let mut out = vec![0; zlib_rs::compress_bound(n)];
                        let (packed, code) = zlib_rs::compress_slice(
                            &mut out,
                            data,
                            zlib_rs::DeflateConfig::new(i32::from(level)),
                        );
                        assert_eq!(code, zlib_rs::ReturnCode::Ok);
                        packed.to_vec()
                    })),
                    decode: Box::new(|p| {
                        let mut out = vec![0; n];
                        let (unpacked, code) = zlib_rs::decompress_slice(
                            &mut out,
                            p,
                            zlib_rs::InflateConfig::default(),
                        );
                        assert_eq!(code, zlib_rs::ReturnCode::Ok);
                        unpacked.to_vec()
                    }),
                },
            ];
            compare(name, data, &format!("level {level}"), 0, &contenders);
        }
    }
}

fn bench_zstd(inputs: &[(String, Vec<u8>)]) {
    header(
        "Zstandard",
        "Decoders decode libzstd's stream at each level. `ruzstd`'s encoder implements only its \
         fastest level (about zstd's level 1), so it has no encoding figures at other levels.",
    );
    for (name, data) in inputs {
        let n = data.len();
        for level in [1_i32, 3, 9, 19] {
            let contenders = [
                Contender {
                    name: "libzstd",
                    kind: "C",
                    encode: Some(Box::new(move || {
                        ::zstd::bulk::compress(data, level).unwrap()
                    })),
                    decode: Box::new(|p| ::zstd::bulk::decompress(p, n).unwrap()),
                },
                Contender {
                    name: "otf-compress",
                    kind: "safe Rust",
                    encode: Some(Box::new(move || {
                        zstd::compress(data, zstd::Level::new(level as u8).unwrap()).unwrap()
                    })),
                    decode: Box::new(|p| zstd::decompress(p, n).unwrap()),
                },
                Contender {
                    name: "ruzstd",
                    kind: "Rust, some `unsafe`",
                    encode: (level == 1).then(|| -> Encode<'_> {
                        Box::new(|| {
                            ruzstd::encoding::compress_to_vec(
                                &data[..],
                                ruzstd::encoding::CompressionLevel::Fastest,
                            )
                        })
                    }),
                    decode: Box::new(|p| {
                        let mut out = Vec::with_capacity(n);
                        let mut source = p;
                        ruzstd::decoding::StreamingDecoder::new(&mut source)
                            .unwrap()
                            .read_to_end(&mut out)
                            .unwrap();
                        out
                    }),
                },
            ];
            compare(name, data, &format!("level {level}"), 0, &contenders);
        }
    }
}

fn bench_brotli(inputs: &[(String, Vec<u8>)]) {
    header(
        "Brotli",
        "Decoders decode Google's C Brotli stream at each quality (window 22). Our decoder is our \
         own; our encoder is Dropbox's Rust port, so those two rows are a check that wrapping it \
         costs nothing. The images are at quality 5 only: 11 takes minutes to encode them.",
    );
    for (name, data) in inputs {
        let n = data.len();
        let image = name.contains("PNG rows");
        for quality in [5_u8, 11] {
            if image && quality == 11 {
                continue;
            }
            let contenders = [
                Contender {
                    name: "Google brotli",
                    kind: "C",
                    encode: Some(Box::new(move || {
                        let mut out =
                            vec![
                                0;
                                brotlic::compress_bound(n, brotlic::Quality::new(quality).unwrap())
                                    .unwrap()
                            ];
                        let size = brotlic::compress(
                            data,
                            &mut out,
                            brotlic::Quality::new(quality).unwrap(),
                            brotlic::WindowSize::new(22).unwrap(),
                            brotlic::CompressionMode::Generic,
                        )
                        .unwrap();
                        out.truncate(size);
                        out
                    })),
                    decode: Box::new(|p| {
                        let mut out = vec![0; n];
                        let size = brotlic::decompress(p, &mut out).unwrap();
                        out.truncate(size);
                        out
                    }),
                },
                Contender {
                    name: "otf-compress",
                    kind: "safe Rust",
                    encode: Some(Box::new(move || {
                        let options = brotli::Options {
                            quality: brotli::Quality::new(quality).unwrap(),
                            window_bits: 22,
                        };
                        brotli::compress_with(data, &options).unwrap()
                    })),
                    decode: Box::new(|p| brotli::decompress(p, n).unwrap()),
                },
                Contender {
                    name: "brotli (Dropbox)",
                    kind: "safe Rust",
                    encode: Some(Box::new(move || {
                        let params = ::brotli::enc::BrotliEncoderParams {
                            quality: i32::from(quality),
                            lgwin: 22,
                            size_hint: n,
                            ..Default::default()
                        };
                        let mut out = Vec::new();
                        ::brotli::BrotliCompress(&mut &data[..], &mut out, &params).unwrap();
                        out
                    })),
                    decode: Box::new(|p| {
                        let mut out = Vec::with_capacity(n);
                        ::brotli::BrotliDecompress(&mut &p[..], &mut out).unwrap();
                        out
                    }),
                },
            ];
            compare(name, data, &format!("quality {quality}"), 0, &contenders);
        }
    }
}

fn bench_snappy(inputs: &[(String, Vec<u8>)]) {
    header(
        "Snappy (raw)",
        "Decoders decode our stream, which is byte for byte libsnappy's (C++), as \
         `tests/reference_snappy.rs` checks; `snap` is the main Rust implementation.",
    );
    for (name, data) in inputs {
        let n = data.len();
        let contenders = [
            Contender {
                name: "otf-compress",
                kind: "safe Rust",
                encode: Some(Box::new(|| snappy::compress(data).unwrap())),
                decode: Box::new(|p| snappy::decompress(p, n).unwrap()),
            },
            Contender {
                name: "snap",
                kind: "Rust, `unsafe`",
                encode: Some(Box::new(|| {
                    ::snap::raw::Encoder::new().compress_vec(data).unwrap()
                })),
                decode: Box::new(|p| ::snap::raw::Decoder::new().decompress_vec(p).unwrap()),
            },
        ];
        compare(name, data, "—", 0, &contenders);
    }
}

fn bench_lz4(inputs: &[(String, Vec<u8>)]) {
    header(
        "LZ4 (block)",
        "Decoders decode our block. At level 1 it is byte for byte liblz4's \
         `LZ4_compress_default`; higher levels are liblz4's high compression \
         against our hash-chain search. liblz4 is the C reference (1.10, through \
         the `lz4` crate); `lz4_flex` is the main Rust implementation, in its \
         default safe mode, which has one level.",
    );
    for (name, data) in inputs {
        let n = data.len();
        for level in [1_u8, 9, 12] {
            let ours = lz4::Level::new(level).unwrap();
            let mode = if level == 1 {
                None
            } else {
                Some(::lz4::block::CompressionMode::HIGHCOMPRESSION(i32::from(
                    level,
                )))
            };
            let size = i32::try_from(n).unwrap();
            let mut contenders = vec![
                Contender {
                    name: "otf-compress",
                    kind: "safe Rust",
                    encode: Some(Box::new(move || lz4::compress(data, ours).unwrap())),
                    decode: Box::new(move |p| lz4::decompress(p, n).unwrap()),
                },
                Contender {
                    name: "liblz4",
                    kind: "C",
                    encode: Some(Box::new(move || {
                        ::lz4::block::compress(data, mode, false).unwrap()
                    })),
                    decode: Box::new(move |p| ::lz4::block::decompress(p, Some(size)).unwrap()),
                },
            ];
            if level == 1 {
                contenders.push(Contender {
                    name: "lz4_flex",
                    kind: "safe Rust",
                    encode: Some(Box::new(|| lz4_flex::block::compress(data))),
                    decode: Box::new(move |p| lz4_flex::block::decompress(p, n).unwrap()),
                });
            }
            compare(name, data, &format!("level {level}"), 0, &contenders);
        }
    }
}

fn bench_lzw(inputs: &[(String, Vec<u8>)]) {
    header(
        "LZW (TIFF dialect)",
        "No common C library offers LZW on its own; decoders decode `weezl`'s stream.",
    );
    for (name, data) in inputs {
        let n = data.len();
        let contenders = [
            Contender {
                name: "weezl",
                kind: "safe Rust",
                encode: Some(Box::new(|| {
                    weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
                        .encode(data)
                        .unwrap()
                })),
                decode: Box::new(|p| {
                    weezl::decode::Decoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
                        .decode(p)
                        .unwrap()
                }),
            },
            Contender {
                name: "otf-compress",
                kind: "safe Rust",
                encode: Some(Box::new(|| LzwEncoder::tiff().encode(data))),
                decode: Box::new(|p| LzwDecoder::tiff().decode(p, n).unwrap()),
            },
        ];
        compare(name, data, "—", 0, &contenders);
    }
}
