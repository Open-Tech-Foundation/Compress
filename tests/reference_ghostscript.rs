//! PDF's LZW dialect against Ghostscript's `LZWEncode` and `LZWDecode`
//! filters (ISO 32000-1 §7.4.4, `EarlyChange` 1, the default).
//!
//! Both directions decode, and below the point where the table can fill the
//! encodings are byte-identical. There they differ by design: Ghostscript
//! fills all 4096 entries before its clear, which PDF permits, while we clear
//! at entry 4094 as TIFF 6.0 §13 requires, which PDF also permits (the
//! encoder may clear at any point). One encoding then serves both formats.
//!
//! Ghostscript, like libtiff, tolerates an end code of the wrong width, so
//! `reference_lzw.rs` (byte equality with libtiff) is what guards that.

#![cfg(feature = "lzw")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "tests operate on known-good values and assert shapes directly"
)]

mod common;

use common::{TempDir, ghostscript, noise, ps_decode, ps_encode};
use otf_compress::LzwDecoder;
use otf_compress::LzwEncoder;

/// Each code consumes at least one input byte and adds at most one entry to
/// the 258 the table starts with, so shorter inputs cannot reach entry 4094.
const TABLE_FILLS_AT: usize = 4094 - 258;

fn inputs() -> Vec<Vec<u8>> {
    let mut seed = 0x0BAD_5EED_u32;
    let mut inputs = vec![Vec::new(), vec![0], b"-----A---B".to_vec()];
    for len in (1..600)
        .chain((600..TABLE_FILLS_AT).step_by(97))
        .chain((TABLE_FILLS_AT..70_000).step_by(4_999))
    {
        for alphabet in [2, 7, 256] {
            inputs.push(noise(&mut seed, len, alphabet));
        }
    }
    inputs
}

#[test]
fn pdf_lzw_against_ghostscript() {
    let dir = TempDir::new("gs-lzw");
    let inputs = inputs();
    let mut program = String::new();
    for (i, data) in inputs.iter().enumerate() {
        std::fs::write(dir.file(&format!("{i}.raw")), data).unwrap();
        std::fs::write(
            dir.file(&format!("{i}.ours")),
            LzwEncoder::tiff().encode(data),
        )
        .unwrap();
        program += &ps_decode(
            &dir.file(&format!("{i}.ours")),
            &dir.file(&format!("{i}.gsdec")),
            "/LZWDecode filter",
        );
        program += &ps_encode(
            &dir.file(&format!("{i}.raw")),
            &dir.file(&format!("{i}.gsenc")),
            "/LZWEncode filter",
        );
    }
    let Some(()) = ghostscript(dir.path(), &program) else {
        return;
    };

    let decoder = LzwDecoder::tiff();
    for (i, data) in inputs.iter().enumerate() {
        let theirs_decoded = std::fs::read(dir.file(&format!("{i}.gsdec"))).unwrap();
        assert!(
            theirs_decoded == *data,
            "input {i} ({} bytes): Ghostscript decoded ours differently",
            data.len()
        );

        let theirs = std::fs::read(dir.file(&format!("{i}.gsenc"))).unwrap();
        let ours_decoded = decoder.decode(&theirs, data.len()).unwrap();
        if data.len() < TABLE_FILLS_AT {
            assert!(
                theirs == LzwEncoder::tiff().encode(data),
                "input {i} ({} bytes): Ghostscript encoded differently",
                data.len()
            );
        }
        assert!(
            ours_decoded == *data,
            "input {i} ({} bytes): we decoded Ghostscript's differently",
            data.len()
        );
    }
}
