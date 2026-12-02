//! PDF's LZW dialect against Ghostscript's `LZWEncode` and `LZWDecode`
//! filters (ISO 32000-1 §7.4.4), with `EarlyChange` 1 (the default) and 0.
//!
//! Both directions decode, and below the point where the table can fill the
//! encodings are byte-identical. There they differ by design: Ghostscript
//! fills all 4096 entries before its clear, which PDF permits, while we clear
//! at entry 4094 as TIFF 6.0 §13 requires, which PDF also permits (the
//! encoder may clear at any point). One encoding then serves both formats.
//!
//! Ghostscript, like libtiff, tolerates an end code of the wrong width, so
//! `reference_lzw.rs` (byte equality with libtiff) is what guards that.

#![cfg(any(feature = "lzw", feature = "runlength"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "tests operate on known-good values and assert shapes directly"
)]

mod common;

use common::{TempDir, ghostscript, noise, ps_decode, ps_encode};

/// Each code consumes at least one input byte and adds at most one entry to
/// the 258 the table starts with, so shorter inputs cannot reach entry 4094.
#[cfg(feature = "lzw")]
const TABLE_FILLS_AT: usize = 4094 - 258;

#[cfg(feature = "lzw")]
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

#[cfg(feature = "lzw")]
#[test]
fn pdf_lzw_against_ghostscript() {
    lzw_against_ghostscript(true);
}

#[cfg(feature = "lzw")]
#[test]
fn pdf_lzw_early_change_0_against_ghostscript() {
    lzw_against_ghostscript(false);
}

/// Both directions with `EarlyChange` 1 (`early`) or 0.
#[cfg(feature = "lzw")]
fn lzw_against_ghostscript(early: bool) {
    use otf_compress::{LzwDecoder, LzwEncoder};

    let dir = TempDir::new(if early { "gs-lzw" } else { "gs-lzw-late" });
    let inputs = inputs();
    let encoder = LzwEncoder::tiff().with_early_change(early);
    let params = format!("<< /EarlyChange {} >>", u8::from(early));
    let mut program = String::new();
    for (i, data) in inputs.iter().enumerate() {
        std::fs::write(dir.file(&format!("{i}.raw")), data).unwrap();
        std::fs::write(dir.file(&format!("{i}.ours")), encoder.encode(data)).unwrap();
        program += &ps_decode(
            &dir.file(&format!("{i}.ours")),
            &dir.file(&format!("{i}.gsdec")),
            &format!("{params} /LZWDecode filter"),
        );
        program += &ps_encode(
            &dir.file(&format!("{i}.raw")),
            &dir.file(&format!("{i}.gsenc")),
            &format!("{params} /LZWEncode filter"),
        );
    }
    let Some(()) = ghostscript(dir.path(), &program) else {
        return;
    };

    let decoder = LzwDecoder::tiff().with_early_change(early);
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
                theirs == encoder.encode(data),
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

/// PDF's RunLength against Ghostscript's `RunLengthEncode` and
/// `RunLengthDecode` filters (ISO 32000-1 §7.4.5): both ways, and the
/// encodings byte for byte.
#[cfg(feature = "runlength")]
#[test]
fn pdf_runlength_against_ghostscript() {
    use otf_compress::runlength;

    let dir = TempDir::new("gs-runlength");
    let mut seed = 0x00C0_FFEE_u32;
    let mut inputs: Vec<Vec<u8>> = vec![
        Vec::new(),
        vec![7],
        vec![7, 7],
        vec![1, 2],
        vec![9; 128],
        vec![9; 129],
        vec![9; 1000],
    ];
    for len in (1..300).chain((300..50_000).step_by(3_331)) {
        for alphabet in [2, 3, 256] {
            inputs.push(noise(&mut seed, len, alphabet));
        }
    }
    let mut program = String::new();
    for (i, data) in inputs.iter().enumerate() {
        std::fs::write(dir.file(&format!("{i}.raw")), data).unwrap();
        std::fs::write(dir.file(&format!("{i}.ours")), runlength::compress(data)).unwrap();
        program += &ps_decode(
            &dir.file(&format!("{i}.ours")),
            &dir.file(&format!("{i}.gsdec")),
            "/RunLengthDecode filter",
        );
        program += &ps_encode(
            &dir.file(&format!("{i}.raw")),
            &dir.file(&format!("{i}.gsenc")),
            "0 /RunLengthEncode filter",
        );
    }
    let Some(()) = ghostscript(dir.path(), &program) else {
        return;
    };

    for (i, data) in inputs.iter().enumerate() {
        let theirs_decoded = std::fs::read(dir.file(&format!("{i}.gsdec"))).unwrap();
        assert!(
            theirs_decoded == *data,
            "input {i} ({} bytes): Ghostscript decoded ours differently",
            data.len()
        );

        let theirs = std::fs::read(dir.file(&format!("{i}.gsenc"))).unwrap();
        assert!(
            theirs == runlength::compress(data),
            "input {i} ({} bytes): Ghostscript encoded differently",
            data.len()
        );
        assert_eq!(
            theirs.last(),
            Some(&128),
            "input {i}: Ghostscript ends with EOD"
        );
        let ours_decoded = runlength::decompress(&theirs, data.len()).unwrap();
        assert!(
            ours_decoded == *data,
            "input {i} ({} bytes): we decoded Ghostscript's differently",
            data.len()
        );
    }
}
