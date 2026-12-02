//! The checksums against their reference implementations: XXH32, XXH64 and
//! XXH3 against the xxHash library (`libxxhash`) through its C API from
//! Python's `ctypes`, and CRC-32 against zlib's (Python's `zlib.crc32`), at
//! every length from 0 to 2,100 bytes and at several large ones, with and
//! without seeds. (CRC-32C, which neither offers, is checked against its
//! bit-at-a-time definition and RFC 3720's vectors in `src/checksum.rs`.)

#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values and assert shapes directly"
)]

mod common;

use std::io::Write;
use std::process::{Command, Stdio};

use common::{missing, noise};
use otf_compress::{Crc32, Xxh3, Xxh32, Xxh64};

/// A seed that sets bits in both halves, to catch a seed applied to the
/// wrong half or with the wrong sign.
const SEED: u64 = 0x9E37_79B9_7F4A_7C15;

/// Python that reads length-prefixed records and writes, per record:
/// CRC-32, XXH32 (seed 0, then the low half of `SEED`), XXH64 (0, `SEED`)
/// and XXH3-64 (0, `SEED`), little-endian. Exits 3 without libxxhash.
const SCRIPT: &str = r#"
import ctypes, ctypes.util, struct, sys, zlib
from ctypes import c_char_p, c_size_t, c_uint32, c_uint64
name = ctypes.util.find_library("xxhash") or "libxxhash.so.0"
try:
    lib = ctypes.CDLL(name)
except OSError:
    sys.exit(3)
lib.XXH32.restype = c_uint32
lib.XXH32.argtypes = [c_char_p, c_size_t, c_uint32]
lib.XXH64.restype = c_uint64
lib.XXH64.argtypes = [c_char_p, c_size_t, c_uint64]
lib.XXH3_64bits_withSeed.restype = c_uint64
lib.XXH3_64bits_withSeed.argtypes = [c_char_p, c_size_t, c_uint64]
seed = int(sys.argv[1])
data = sys.stdin.buffer.read()
out = sys.stdout.buffer
at = 0
while at < len(data):
    (n,) = struct.unpack_from("<I", data, at)
    r = data[at + 4 : at + 4 + n]
    at += 4 + n
    out.write(struct.pack("<IIIQQQQ",
        zlib.crc32(r),
        lib.XXH32(r, n, 0), lib.XXH32(r, n, seed & 0xFFFFFFFF),
        lib.XXH64(r, n, 0), lib.XXH64(r, n, seed),
        lib.XXH3_64bits_withSeed(r, n, 0), lib.XXH3_64bits_withSeed(r, n, seed)))
"#;

const RECORD: usize = 4 * 3 + 8 * 4;

/// The reference's values for each record; `None` if Python or libxxhash is
/// missing.
fn reference(records: &[Vec<u8>]) -> Option<Vec<[u8; RECORD]>> {
    let Ok(mut child) = Command::new("python3")
        .args(["-I", "-c", SCRIPT, &SEED.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    else {
        missing("python3");
        return None;
    };
    let mut input = Vec::new();
    for record in records {
        input.extend_from_slice(&(record.len() as u32).to_le_bytes());
        input.extend_from_slice(record);
    }
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    if out.status.code() == Some(3) {
        missing("libxxhash");
        return None;
    }
    assert!(out.status.success(), "the reference script failed");
    assert_eq!(out.stdout.len(), records.len() * RECORD);
    Some(
        out.stdout
            .chunks_exact(RECORD)
            .map(|c| c.try_into().unwrap())
            .collect(),
    )
}

/// Ours, laid out as the script lays out the reference's.
fn ours(data: &[u8]) -> [u8; RECORD] {
    let mut out = Vec::with_capacity(RECORD);
    out.extend_from_slice(&Crc32::of(data).to_le_bytes());
    out.extend_from_slice(&Xxh32::of(data, 0).to_le_bytes());
    out.extend_from_slice(&Xxh32::of(data, SEED as u32).to_le_bytes());
    out.extend_from_slice(&Xxh64::of(data, 0).to_le_bytes());
    out.extend_from_slice(&Xxh64::of(data, SEED).to_le_bytes());
    out.extend_from_slice(&Xxh3::of(data, 0).to_le_bytes());
    out.extend_from_slice(&Xxh3::of(data, SEED).to_le_bytes());
    out.try_into().unwrap()
}

#[test]
fn checksums_match_their_references_at_every_length() {
    let mut seed = 0xC0FF_EE11;
    let big = noise(&mut seed, 1 << 20, 256);
    let mut records: Vec<Vec<u8>> = (0..=2100).map(|n| big[..n].to_vec()).collect();
    for n in [4095, 4096, 4097, 65_536, 100_003, 1 << 20] {
        records.push(big[..n].to_vec());
    }
    records.push(vec![0; 300_000]);
    let Some(theirs) = reference(&records) else {
        return;
    };
    let names = [
        "CRC-32",
        "XXH32",
        "XXH32 seeded",
        "XXH64",
        "XXH64 seeded",
        "XXH3",
        "XXH3 seeded",
    ];
    let offsets = [0, 4, 8, 12, 20, 28, 36, 44];
    for (record, theirs) in records.iter().zip(theirs) {
        let ours = ours(record);
        for (i, name) in names.iter().enumerate() {
            let range = offsets[i]..offsets[i + 1];
            assert_eq!(
                ours[range.clone()],
                theirs[range],
                "{name} of {} bytes",
                record.len()
            );
        }
    }
}

/// The streaming hashers agree with the reference too, fed in uneven pieces.
#[test]
fn streamed_hashes_match_the_reference() {
    let mut seed = 0x5EED_5EED;
    let data = noise(&mut seed, 200_000, 256);
    let Some(theirs) = reference(std::slice::from_ref(&data)) else {
        return;
    };
    let (mut crc, mut x32, mut x64, mut x3) =
        (Crc32::new(), Xxh32::new(0), Xxh64::new(0), Xxh3::new(SEED));
    let mut at = 0;
    for step in [1, 2, 3, 63, 64, 65, 239, 240, 241, 1000, 4096]
        .iter()
        .cycle()
    {
        if at == data.len() {
            break;
        }
        let piece = &data[at..(at + step).min(data.len())];
        crc.update(piece);
        x32.update(piece);
        x64.update(piece);
        x3.update(piece);
        at += piece.len();
    }
    let theirs = theirs[0];
    assert_eq!(crc.finish().to_le_bytes(), theirs[0..4]);
    assert_eq!(x32.finish().to_le_bytes(), theirs[4..8]);
    assert_eq!(x64.finish().to_le_bytes(), theirs[12..20]);
    assert_eq!(x3.finish().to_le_bytes(), theirs[36..44]);
}
