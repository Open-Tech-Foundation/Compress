//! Our TIFF-dialect LZW against libtiff's encoder, byte for byte.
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

#![cfg(feature = "lzw")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "tests operate on known-good values and assert shapes directly"
)]

use std::io::Write;
use std::process::{Command, Stdio};

use otf_compress::LzwEncoder;

/// Reads length-prefixed inputs from stdin, LZW-encodes each as a one-row
/// 8-bit TIFF strip with libtiff, and writes the strips back length-prefixed.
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
    Image.frombytes("L", (n, 1), data).save(buf, "TIFF", compression="tiff_lzw")
    tif = Image.open(io.BytesIO(buf.getvalue()))
    first = lambda v: v[0] if isinstance(v, tuple) else v
    off, cnt = first(tif.tag_v2[273]), first(tif.tag_v2[279])
    out.write(struct.pack("<I", cnt) + buf.getvalue()[off:off + cnt])
"#;

fn libtiff_encode(inputs: &[Vec<u8>]) -> Option<Vec<Vec<u8>>> {
    let required = std::env::var_os("OTF_REQUIRE_REFERENCE").is_some();
    let Ok(mut child) = Command::new("python3")
        .args(["-I", "-c", LIBTIFF_ENCODE])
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
    let payload: Vec<u8> = inputs
        .iter()
        .flat_map(|data| {
            (data.len() as u32)
                .to_le_bytes()
                .into_iter()
                .chain(data.iter().copied())
        })
        .collect();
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

    let mut strips = Vec::new();
    let mut rest = &out.stdout[..];
    while !rest.is_empty() {
        let n = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
        strips.push(rest[4..4 + n].to_vec());
        rest = &rest[4 + n..];
    }
    assert_eq!(strips.len(), inputs.len());
    Some(strips)
}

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

    let Some(reference) = libtiff_encode(&inputs) else {
        return;
    };
    let encoder = LzwEncoder::tiff();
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
