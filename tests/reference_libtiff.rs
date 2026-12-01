//! TIFF's LZW and PackBits against libtiff, through Pillow.
//!
//! LZW: our encoder against libtiff's, byte for byte. PackBits: each side
//! decodes the other's, and ours is no larger. The PackBits encodings differ
//! only in where a two-byte run is folded into a literal, a choice the format
//! leaves to the encoder.
//!
//! A round trip through our own decoder cannot catch a misreading the encoder
//! and decoder share; libtiff can. Byte equality is stronger than "libtiff
//! decodes it": libtiff stops once a strip's rows are full and never reads
//! the end code, so it accepts an end code written at the wrong width.
//!
//! libtiff is reached through Pillow, as an external `python3` process, so the
//! crate keeps no dependencies (P1). Without `python3`, Pillow or its libtiff
//! the test says so and does nothing; `OTF_REQUIRE_REFERENCE=1` (as CI sets)
//! makes that a failure.
//!
//! Inputs stay below 10,000 bytes. From there libtiff checks its compression
//! ratio every 10,000 input bytes (`CHECK_GAP`) and may clear early when it
//! worsens: an encoder heuristic outside the specification, which we do not
//! copy. Below it, both follow TIFF 6.0 §13 exactly, including the clear when
//! the table reaches entry 4094.

#![cfg(any(feature = "lzw", feature = "packbits"))]
#![cfg_attr(not(all(feature = "lzw", feature = "packbits")), allow(dead_code))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "tests operate on known-good values and assert shapes directly"
)]

use std::io::Write;
use std::process::{Command, Stdio};

/// Reads length-prefixed inputs from stdin, encodes each as a one-row 8-bit
/// TIFF strip with libtiff using the compression named in `argv[1]`, and
/// writes the strips back length-prefixed.
/// Exits 3 when Pillow or its libtiff is unavailable.
const LIBTIFF_ENCODE: &str = r#"
import io, struct, sys
try:
    from PIL import Image, features
    if not features.check("libtiff"):
        sys.exit(3)
except ImportError:
    sys.exit(3)
src = sys.stdin.buffer.read(); out = sys.stdout.buffer; pos = 0
while pos < len(src):
    (n,) = struct.unpack_from("<I", src, pos); pos += 4
    data = src[pos:pos + n]; pos += n
    buf = io.BytesIO()
    Image.frombytes("L", (n, 1), data).save(buf, "TIFF", compression=sys.argv[1])
    tif = Image.open(io.BytesIO(buf.getvalue()))
    first = lambda v: v[0] if isinstance(v, tuple) else v
    off, cnt = first(tif.tag_v2[273]), first(tif.tag_v2[279])
    out.write(struct.pack("<I", cnt) + buf.getvalue()[off:off + cnt])
"#;

/// Reads length-prefixed (strip, width) pairs, wraps each strip in a one-row
/// 8-bit TIFF with the compression tag in `argv[1]`, decodes it with libtiff
/// and writes the rows back length-prefixed.
const LIBTIFF_DECODE: &str = r#"
import io, struct, sys
try:
    from PIL import Image, TiffImagePlugin, features
    if not features.check("libtiff"):
        sys.exit(3)
except ImportError:
    sys.exit(3)
TiffImagePlugin.READ_LIBTIFF = True
tag = int(sys.argv[1])
src = sys.stdin.buffer.read(); out = sys.stdout.buffer; pos = 0
while pos < len(src):
    (n, width) = struct.unpack_from("<II", src, pos); pos += 8
    strip = src[pos:pos + n]; pos += n
    entries = [(256, 4, width), (257, 4, 1), (258, 3, 8), (259, 3, tag), (262, 3, 1),
               (273, 4, 8 + 2 + 9 * 12 + 4), (277, 3, 1), (278, 4, 1), (279, 4, n)]
    tif = b"II*\0" + struct.pack("<IH", 8, 9)
    for t, ty, v in entries:
        tif += struct.pack("<HHI", t, ty, 1) + (struct.pack("<HH", v, 0) if ty == 3 else struct.pack("<I", v))
    tif += struct.pack("<I", 0) + strip
    im = Image.open(io.BytesIO(tif)); im.load()
    row = im.tobytes()
    out.write(struct.pack("<I", len(row)) + row)
"#;

/// Run one of the scripts above with `payload` on stdin and split its
/// length-prefixed output. `None` when Python, Pillow or libtiff is missing.
fn run_script(script: &str, arg: &str, payload: Vec<u8>) -> Option<Vec<Vec<u8>>> {
    let required = std::env::var_os("OTF_REQUIRE_REFERENCE").is_some();
    let Ok(mut child) = Command::new("python3")
        .args(["-I", "-c", script, arg])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    else {
        assert!(!required, "python3 is required but was not found");
        eprintln!("python3 not found: skipping the libtiff comparison");
        return None;
    };
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(&payload).unwrap());
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap();
    if out.status.code() == Some(3) {
        assert!(
            !required,
            "Pillow with libtiff is required but was not found"
        );
        eprintln!("Pillow with libtiff not found: skipping the libtiff comparison");
        return None;
    }
    assert!(out.status.success(), "the libtiff script failed");
    let mut items = Vec::new();
    let mut rest = &out.stdout[..];
    while !rest.is_empty() {
        let n = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
        items.push(rest[4..4 + n].to_vec());
        rest = &rest[4 + n..];
    }
    Some(items)
}

/// libtiff's decoding of each `(strip, width)` as a TIFF with compression `tag`.
fn libtiff_decode(tag: u16, strips: &[(Vec<u8>, usize)]) -> Option<Vec<Vec<u8>>> {
    let payload: Vec<u8> = strips
        .iter()
        .flat_map(|(strip, width)| {
            (strip.len() as u32)
                .to_le_bytes()
                .into_iter()
                .chain((*width as u32).to_le_bytes())
                .chain(strip.iter().copied())
        })
        .collect();
    let rows = run_script(LIBTIFF_DECODE, &tag.to_string(), payload)?;
    assert_eq!(rows.len(), strips.len());
    Some(rows)
}

fn libtiff_encode(compression: &str, inputs: &[Vec<u8>]) -> Option<Vec<Vec<u8>>> {
    let payload: Vec<u8> = inputs
        .iter()
        .flat_map(|data| {
            (data.len() as u32)
                .to_le_bytes()
                .into_iter()
                .chain(data.iter().copied())
        })
        .collect();
    let strips = run_script(LIBTIFF_ENCODE, compression, payload)?;
    assert_eq!(strips.len(), inputs.len());
    Some(strips)
}

#[cfg(feature = "lzw")]
#[test]
fn tiff_lzw_matches_libtiff_byte_for_byte() {
    // Every length to 3000 crosses each code width boundary, and with it the
    // case where the end code lands exactly on one. The longer inputs fill
    // the table, some several times, and so cover the clear at entry 4094.
    let mut seed = 0x1357_9BDF_u32;
    let mut inputs = Vec::new();
    let lengths = (1..=3000).chain((3001..10_000).step_by(37)).chain([9_999]);
    for len in lengths {
        for alphabet in [2_u32, 16, 256] {
            inputs.push(
                (0..len)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 17;
                        seed ^= seed << 5;
                        (seed % alphabet) as u8
                    })
                    .collect::<Vec<u8>>(),
            );
        }
    }
    inputs.push(b"The quick brown fox jumps over the lazy dog".to_vec());
    inputs.push(vec![7; 2000]);

    let Some(reference) = libtiff_encode("tiff_lzw", &inputs) else {
        return;
    };
    let encoder = otf_compress::LzwEncoder::tiff();
    for (data, theirs) in inputs.iter().zip(&reference) {
        let ours = encoder.encode(data);
        assert!(
            ours == *theirs,
            "{} bytes: ours {} bytes, libtiff {} bytes",
            data.len(),
            ours.len(),
            theirs.len()
        );
    }
}

/// PackBits: libtiff's encoder (TIFF compression 32773) against ours, and
/// each side decoding the other's.
#[cfg(feature = "packbits")]
#[test]
fn packbits_against_libtiff() {
    use otf_compress::packbits;

    let mut seed = 0x7AC0_B175_u32;
    let mut inputs = vec![
        vec![7],
        vec![7, 7],
        vec![1, 2],
        vec![9; 128],
        vec![9; 129],
        vec![9; 1000],
    ];
    for len in (1..400).chain((400..20_000).step_by(1_234)) {
        for alphabet in [2_u32, 3, 256] {
            inputs.push(
                (0..len)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 17;
                        seed ^= seed << 5;
                        (seed % alphabet) as u8
                    })
                    .collect::<Vec<u8>>(),
            );
        }
    }
    let Some(reference) = libtiff_encode("packbits", &inputs) else {
        return;
    };
    let ours: Vec<(Vec<u8>, usize)> = inputs
        .iter()
        .map(|data| (packbits::compress(data), data.len()))
        .collect();
    let decoded = libtiff_decode(32_773, &ours).unwrap();
    let (mut our_size, mut their_size) = (0, 0);
    for ((data, theirs), ((ours, _), back)) in
        inputs.iter().zip(&reference).zip(ours.iter().zip(&decoded))
    {
        assert!(
            packbits::decompress(theirs, data.len()).unwrap() == *data,
            "{} bytes: we decoded libtiff's differently",
            data.len()
        );
        assert!(
            back == data,
            "{} bytes: libtiff decoded ours differently",
            data.len()
        );
        our_size += ours.len();
        their_size += theirs.len();
    }
    // The encoders choose differently where a two-byte run meets a literal;
    // ours must not be the worse for it.
    assert!(
        our_size <= their_size,
        "ours {our_size} bytes, libtiff {their_size}"
    );
    eprintln!("PACKBITS ours {our_size} bytes, libtiff {their_size}");
}
