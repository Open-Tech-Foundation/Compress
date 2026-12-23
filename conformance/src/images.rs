//! Images as a PNG encoder hands them to deflate: RGBA rows, each behind its
//! filter byte. Most of what deflate compresses besides text looks like
//! this, and it behaves unlike text: long runs in flat areas, near-noise in
//! photographs, and matches at multiples of the row.

use std::io::Read;
use std::path::PathBuf;

/// Bytes per RGBA pixel, the distance PNG's filters look left.
const PIXEL: usize = 4;

/// The filtered RGBA rows of `vectors/images/<name>.png`, filtered as most
/// encoders do: per row, the filter with the least sum of absolute values.
pub fn filtered_rgba(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("vectors/images")
        .join(format!("{name}.png"));
    let png = std::fs::read(path).expect("run conformance/fetch-vectors.sh first");
    let (width, pixels) = read_png(&png);
    filter(width * PIXEL, &pixels)
}

/// Decode an 8-bit RGB or RGBA PNG without interlacing, which the vectors
/// are, to its width and RGBA pixels.
fn read_png(png: &[u8]) -> (usize, Vec<u8>) {
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1A\n", "a PNG file");
    let be = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
    let (width, height) = (be(16), be(20));
    let samples = match png[24..29] {
        [8, 2, 0, 0, 0] => 3,
        [8, 6, 0, 0, 0] => 4,
        ref other => panic!("unsupported PNG header {other:?}"),
    };
    let mut packed = Vec::new();
    let mut at = 8;
    while at < png.len() {
        let len = be(at);
        if &png[at + 4..at + 8] == b"IDAT" {
            packed.extend_from_slice(&png[at + 8..at + 8 + len]);
        }
        at += 12 + len;
    }
    let mut rows = Vec::new();
    flate2::read::ZlibDecoder::new(&packed[..])
        .read_to_end(&mut rows)
        .unwrap();
    let stride = width * samples;
    assert_eq!(rows.len(), height * (stride + 1));
    let mut above = vec![0; stride];
    let mut pixels = Vec::with_capacity(width * height * PIXEL);
    for coded in rows.chunks_exact(stride + 1) {
        let mut row = coded[1..].to_vec();
        for i in 0..stride {
            let left = if i < samples { 0 } else { row[i - samples] };
            let corner = if i < samples { 0 } else { above[i - samples] };
            row[i] = row[i].wrapping_add(predict(coded[0], left, above[i], corner));
        }
        for pixel in row.chunks_exact(samples) {
            pixels.extend_from_slice(&pixel[..3]);
            pixels.push(pixel.get(3).copied().unwrap_or(255));
        }
        above = row;
    }
    (width, pixels)
}

/// What filter `kind` predicts a byte to be (PNG specification, §9.2).
fn predict(kind: u8, left: u8, above: u8, corner: u8) -> u8 {
    match kind {
        0 => 0,
        1 => left,
        2 => above,
        3 => ((u16::from(left) + u16::from(above)) / 2) as u8,
        4 => {
            let (a, b, c) = (i32::from(left), i32::from(above), i32::from(corner));
            let p = a + b - c;
            let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
            if pa <= pb && pa <= pc {
                left
            } else if pb <= pc {
                above
            } else {
                corner
            }
        }
        _ => panic!("PNG filter {kind}"),
    }
}

/// Filter rows of `stride` bytes, each by the filter whose output, as signed
/// bytes, has the least sum of absolute values (PNG specification, §12.7).
fn filter(stride: usize, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.len() + pixels.len() / stride);
    let blank = vec![0; stride];
    let mut above = &blank[..];
    for row in pixels.chunks_exact(stride) {
        let best = (0..5_u8)
            .map(|kind| {
                let coded: Vec<u8> = (0..stride)
                    .map(|i| {
                        let left = if i < PIXEL { 0 } else { row[i - PIXEL] };
                        let corner = if i < PIXEL { 0 } else { above[i - PIXEL] };
                        row[i].wrapping_sub(predict(kind, left, above[i], corner))
                    })
                    .collect();
                let cost: u64 = coded
                    .iter()
                    .map(|&b| u64::from((b as i8).unsigned_abs()))
                    .sum();
                (cost, kind, coded)
            })
            .min_by_key(|(cost, kind, _)| (*cost, *kind))
            .unwrap();
        out.push(best.1);
        out.extend_from_slice(&best.2);
        above = row;
    }
    out
}
