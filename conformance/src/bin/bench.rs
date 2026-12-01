//! Size and speed against the reference implementations (P8), printed as
//! Markdown for `docs/BENCHMARKS.md`.
//!
//!   cargo run --release --manifest-path conformance/Cargo.toml --bin bench
//!
//! Inputs are the classic corpus files shipped with Google's Brotli test
//! vectors (fetch them first with `conformance/fetch-vectors.sh`). Each
//! timing is the median of several runs; speed is uncompressed bytes per
//! second for both directions.

use std::hint::black_box;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use otf_compress::{LzwDecoder, LzwEncoder, brotli, deflate::Level, zlib, zstd};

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

/// One comparison row: ours and theirs, compressed size and both speeds.
struct Row {
    format: String,
    setting: String,
    input: String,
    ours: (usize, Duration, Duration),
    theirs: (usize, Duration, Duration),
}

fn measure<C, D>(compress: C, decompress: D) -> (usize, Duration, Duration)
where
    C: Fn() -> Vec<u8>,
    D: Fn(&[u8]) -> Vec<u8>,
{
    let packed = compress();
    let encode = median(|| {
        black_box(compress());
    });
    let decode = median(|| {
        black_box(decompress(&packed));
    });
    (packed.len(), encode, decode)
}

fn main() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("vectors/brotli");
    let inputs: Vec<(String, Vec<u8>)> =
        ["alice29.txt", "lcet10.txt", "plrabn12.txt", "mapsdatazrh"]
            .iter()
            .map(|name| {
                let data =
                    std::fs::read(dir.join(name)).expect("run conformance/fetch-vectors.sh first");
                (name.to_string(), data)
            })
            .collect();
    let mut rows = Vec::new();

    for (name, data) in &inputs {
        let n = data.len();
        for level in [1_u32, 6, 9] {
            let ours = measure(
                || zlib::compress(data, Level::new(level as u8).unwrap()).unwrap(),
                |p| zlib::decompress(p, n).unwrap(),
            );
            let theirs = measure(
                || {
                    let mut e = flate2::write::ZlibEncoder::new(
                        Vec::new(),
                        flate2::Compression::new(level),
                    );
                    e.write_all(data).unwrap();
                    e.finish().unwrap()
                },
                |p| {
                    let mut out = Vec::with_capacity(n);
                    flate2::read::ZlibDecoder::new(p)
                        .read_to_end(&mut out)
                        .unwrap();
                    out
                },
            );
            rows.push(Row {
                format: "zlib".into(),
                setting: format!("level {level}"),
                input: name.clone(),
                ours,
                theirs,
            });
        }

        let ours = measure(
            || LzwEncoder::tiff().encode(data),
            |p| LzwDecoder::tiff().decode(p, n).unwrap(),
        );
        let theirs = measure(
            || {
                weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
                    .encode(data)
                    .unwrap()
            },
            |p| {
                weezl::decode::Decoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
                    .decode(p)
                    .unwrap()
            },
        );
        rows.push(Row {
            format: "LZW (TIFF)".into(),
            setting: "-".into(),
            input: name.clone(),
            ours,
            theirs,
        });

        for level in [1_i32, 3, 9, 19] {
            let ours = measure(
                || zstd::compress(data, zstd::Level::new(level as u8).unwrap()).unwrap(),
                |p| zstd::decompress(p, n).unwrap(),
            );
            let theirs = measure(
                || ::zstd::bulk::compress(data, level).unwrap(),
                |p| ::zstd::bulk::decompress(p, n).unwrap(),
            );
            rows.push(Row {
                format: "Zstandard".into(),
                setting: format!("level {level}"),
                input: name.clone(),
                ours,
                theirs,
            });
        }

        for quality in [5_u8, 11] {
            let options = brotli::Options {
                quality: brotli::Quality::new(quality).unwrap(),
                window_bits: 22,
            };
            let ours = measure(
                || brotli::compress_with(data, &options).unwrap(),
                |p| brotli::decompress(p, n).unwrap(),
            );
            let theirs = measure(
                || {
                    let params = ::brotli::enc::BrotliEncoderParams {
                        quality: i32::from(quality),
                        lgwin: 22,
                        size_hint: n,
                        ..Default::default()
                    };
                    let mut out = Vec::new();
                    ::brotli::BrotliCompress(&mut &data[..], &mut out, &params).unwrap();
                    out
                },
                |p| {
                    let mut out = Vec::with_capacity(n);
                    ::brotli::BrotliDecompress(&mut &p[..], &mut out).unwrap();
                    out
                },
            );
            rows.push(Row {
                format: "Brotli".into(),
                setting: format!("quality {quality}"),
                input: name.clone(),
                ours,
                theirs,
            });
        }
    }

    println!(
        "| Format | Setting | Input | Size: ours / ref | Encode MB/s: ours / ref | Decode MB/s: ours / ref |"
    );
    println!("|---|---|---|---|---|---|");
    for (name, data) in &inputs {
        for row in rows.iter().filter(|r| &r.input == name) {
            let n = data.len();
            let (os, oe, od) = row.ours;
            let (ts, te, td) = row.theirs;
            println!(
                "| {} | {} | {} ({} KB) | {} / {} ({:+.1}%) | {} / {} | {} / {} |",
                row.format,
                row.setting,
                row.input,
                n / 1000,
                os,
                ts,
                (os as f64 / ts as f64 - 1.0) * 100.0,
                mbps(n, oe),
                mbps(n, te),
                mbps(n, od),
                mbps(n, td),
            );
        }
    }
}
