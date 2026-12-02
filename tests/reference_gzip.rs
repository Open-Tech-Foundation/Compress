//! gzip against GNU `gzip`, both ways: every level, every header flag, and
//! multi-member files made by either side.

#![cfg(feature = "gzip")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "tests operate on known-good values and assert shapes directly"
)]

mod common;

use std::io::Write;
use std::process::{Command, Stdio};

use common::{TempDir, missing, noise};
use otf_compress::deflate::Level;
use otf_compress::gzip::{self, Header};

/// Run `gzip args` with `input` on stdin; `None` if there is no `gzip`.
fn gzip_tool(args: &[&str], input: &[u8]) -> Option<Vec<u8>> {
    let Ok(mut child) = Command::new("gzip")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        missing("gzip");
        return None;
    };
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(
        out.status.success(),
        "gzip {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(out.stdout)
}

fn samples() -> Vec<Vec<u8>> {
    let mut seed = 0xFEED_F00D;
    let text =
        b"Two roads diverged in a yellow wood, and sorry I could not travel both. ".repeat(3000);
    vec![
        Vec::new(),
        b"x".to_vec(),
        vec![0; 300_000],
        text,
        noise(&mut seed, 100_000, 256),
        noise(&mut seed, 70_000, 4),
    ]
}

#[test]
fn gzip_decodes_ours_at_every_level() {
    for data in samples() {
        for level in 0..=9 {
            let ours = gzip::compress(&data, Level::new(level).unwrap()).unwrap();
            let Some(back) = gzip_tool(&["-dc"], &ours) else {
                return;
            };
            assert!(back == data, "{} bytes, level {level}", data.len());
        }
    }
}

#[test]
fn gzip_decodes_every_header_flag_of_ours() {
    let data = b"header flags ".repeat(100);
    for flags in 0..32_u8 {
        let header = Header {
            text: flags & 1 != 0,
            header_crc: flags & 2 != 0,
            extra: (flags & 4 != 0).then(|| b"AP\x02\x00hi".to_vec()),
            name: (flags & 8 != 0).then(|| b"name.txt".to_vec()),
            comment: (flags & 16 != 0).then(|| b"comment".to_vec()),
            mtime: 1_234_567_890,
            xfl: 0,
            os: 3,
        };
        let ours = gzip::compress_with(&data, Level::DEFAULT, &header).unwrap();
        // `-t` checks the whole member, header CRC included; `-l` lists it.
        let Some(_) = gzip_tool(&["-t"], &ours) else {
            return;
        };
        let back = gzip_tool(&["-dc"], &ours).unwrap();
        assert!(back == data, "flags {flags:#04x}");
    }
}

#[test]
fn we_decode_gzip_at_every_level() {
    for data in samples() {
        for level in 1..=9 {
            let Some(theirs) = gzip_tool(&[&format!("-{level}"), "-c"], &data) else {
                return;
            };
            assert!(
                gzip::decompress(&theirs, data.len()).unwrap() == data,
                "{} bytes, level {level}",
                data.len()
            );

            // Streaming, in an awkward chunk size, agrees.
            let mut decoder = gzip::Decoder::new(data.len());
            let mut out = Vec::new();
            for chunk in theirs.chunks(997) {
                out.extend(decoder.push(chunk).unwrap());
            }
            out.extend(decoder.finish().unwrap());
            assert!(out == data, "{} bytes, level {level}, streamed", data.len());
        }
    }
}

#[test]
fn we_read_the_header_gzip_writes() {
    // Compressing a named file records FNAME and MTIME.
    let dir = TempDir::new("gzip-header");
    let path = dir.file("poem.txt");
    std::fs::write(&path, b"a poem\n").unwrap();
    let mtime = 1_000_000_000;
    let touched = Command::new("touch")
        .arg("-d")
        .arg(format!("@{mtime}"))
        .arg(&path)
        .status();
    let Ok(Ok(out)) = touched.map(|_| Command::new("gzip").arg("-k").arg(&path).output()) else {
        missing("gzip");
        return;
    };
    assert!(out.status.success());
    let theirs = std::fs::read(dir.file("poem.txt.gz")).unwrap();
    let mut decoder = gzip::Decoder::new(100);
    let mut back = decoder.push(&theirs).unwrap();
    back.extend(decoder.finish().unwrap());
    assert_eq!(back, b"a poem\n");
    let header = decoder.header().unwrap();
    assert_eq!(header.name.as_deref(), Some(&b"poem.txt"[..]));
    assert_eq!(header.mtime, mtime);
    assert_eq!(header.os, 3, "GNU gzip on Unix records OS 3");
}

#[test]
fn multi_member_files_both_ways() {
    let parts = samples();
    let expected: Vec<u8> = parts.concat();

    // Theirs, concatenated as `cat a.gz b.gz` would.
    let mut theirs = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let Some(member) = gzip_tool(&[&format!("-{}", i % 9 + 1), "-c"], part) else {
            return;
        };
        theirs.extend(member);
    }
    assert!(
        gzip::decompress(&theirs, expected.len()).unwrap() == expected,
        "theirs"
    );

    // Ours, mixed with theirs, decoded by gzip.
    let mut mixed = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        if i % 2 == 0 {
            mixed.extend(gzip::compress(part, Level::new((i % 10) as u8).unwrap()).unwrap());
        } else {
            mixed.extend(gzip_tool(&["-c"], part).unwrap());
        }
    }
    assert!(
        gzip_tool(&["-dc"], &mixed).unwrap() == expected,
        "gzip on mixed members"
    );
    assert!(
        gzip::decompress(&mixed, expected.len()).unwrap() == expected,
        "us on mixed members"
    );
}

/// The streaming encoder's members, with sync and full flushes, decode with
/// `gzip`; so do several of them concatenated.
#[test]
fn gzip_decodes_our_streamed_members() {
    use otf_compress::gzip::{Encoder, Flush};
    let mut all_data = Vec::new();
    let mut all_packed = Vec::new();
    for data in samples() {
        for level in [0, 1, 6, 9] {
            let mut encoder = Encoder::new(Level::new(level).unwrap());
            let mut packed = Vec::new();
            for (i, piece) in data.chunks(17_000).enumerate() {
                packed.extend(encoder.push(piece).unwrap());
                if i % 4 == 1 {
                    packed.extend(encoder.flush(Flush::Sync).unwrap());
                } else if i % 4 == 3 {
                    packed.extend(encoder.flush(Flush::Full).unwrap());
                }
            }
            packed.extend(encoder.finish().unwrap());
            let Some(back) = gzip_tool(&["-dc"], &packed) else {
                return;
            };
            assert!(back == data, "level {level}: gzip decoded different bytes");
            all_data.extend_from_slice(&data);
            all_packed.extend(packed);
        }
    }
    let back = gzip_tool(&["-dc"], &all_packed).unwrap();
    assert!(back == all_data, "concatenated members");
}
