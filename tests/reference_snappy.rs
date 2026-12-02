//! Snappy against Google's C++ library (`libsnappy`), through its C API
//! from Python's `ctypes`, so neither the crate nor its tests need `unsafe`
//! or a binding. Both ways on every sample, encodings byte for byte (against
//! a portable build of libsnappy 1.2 or later, when asked for; see
//! `we_decode_libsnappy_and_encode_byte_for_byte_as_it_does`), and a
//! differential run over corrupted streams: whatever libsnappy accepts we
//! accept with the same output, and whatever it rejects we reject.

#![cfg(feature = "snappy")]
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

use common::{missing, noise};
use otf_compress::{Crc32, snappy};

/// Python that loads libsnappy and runs `mode` over length-prefixed records
/// on stdin: `c` compresses each, `d` decompresses each, writing a status
/// byte (0 ok, 1 refused) and a length-prefixed result per record; `v`
/// writes the path of the library file it loaded, whose name carries the
/// version (`libsnappy.so.1.2.2`). Exits 3 if the library is missing.
const SCRIPT: &str = r#"
import ctypes, ctypes.util, os, struct, sys
name = ctypes.util.find_library("snappy") or "libsnappy.so.1"
try:
    lib = ctypes.CDLL(name)
except OSError:
    sys.exit(3)
if sys.argv[1] == "v":
    for line in open("/proc/self/maps"):
        fields = line.split()
        if len(fields) >= 6 and "libsnappy" in fields[-1]:
            sys.stdout.write(os.path.realpath(fields[-1]))
            break
    sys.exit(0)
size_t = ctypes.c_size_t
lib.snappy_max_compressed_length.restype = size_t
lib.snappy_max_compressed_length.argtypes = [size_t]
mode = sys.argv[1]
data = sys.stdin.buffer.read()
out = sys.stdout.buffer
at = 0
while at < len(data):
    (n,) = struct.unpack_from("<I", data, at)
    record = data[at + 4 : at + 4 + n]
    at += 4 + n
    if mode == "c":
        size = size_t(lib.snappy_max_compressed_length(len(record)))
        buf = ctypes.create_string_buffer(size.value)
        status = lib.snappy_compress(record, size_t(len(record)), buf, ctypes.byref(size))
    else:
        size = size_t(0)
        status = lib.snappy_uncompressed_length(record, size_t(len(record)), ctypes.byref(size))
        if status == 0 and size.value <= 1 << 26:
            buf = ctypes.create_string_buffer(max(size.value, 1))
            status = lib.snappy_uncompress(record, size_t(len(record)), buf, ctypes.byref(size))
        else:
            status = 1
    if status == 0:
        out.write(b"\0" + struct.pack("<I", size.value) + buf.raw[: size.value])
    else:
        out.write(b"\1" + struct.pack("<I", 0))
"#;

/// Run libsnappy over `records`: `Some(result)` per record, `None` where it
/// refused. `None` overall if Python or libsnappy is missing.
fn libsnappy(mode: &str, records: &[Vec<u8>]) -> Option<Vec<Option<Vec<u8>>>> {
    let Ok(mut child) = Command::new("python3")
        .args(["-I", "-c", SCRIPT, mode])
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
        missing("libsnappy");
        return None;
    }
    assert!(out.status.success(), "the libsnappy script failed");
    let mut results = Vec::new();
    let mut at = 0;
    let bytes = out.stdout;
    while at < bytes.len() {
        let ok = bytes[at] == 0;
        let n = u32::from_le_bytes(bytes[at + 1..at + 5].try_into().unwrap()) as usize;
        results.push(ok.then(|| bytes[at + 5..at + 5 + n].to_vec()));
        at += 5 + n;
    }
    assert_eq!(results.len(), records.len());
    Some(results)
}

fn samples() -> Vec<Vec<u8>> {
    let mut seed = 0x5EED_1234;
    let text = b"Snappy is a compression/decompression library. ".repeat(4_000);
    let mut mixed = noise(&mut seed, 50_000, 256);
    mixed.extend_from_slice(&text[..90_000]);
    mixed.extend(noise(&mut seed, 60_000, 5));
    let mut out = vec![
        Vec::new(),
        b"a".to_vec(),
        b"aaaaaaaaaaaaaaa".to_vec(),
        vec![0; 300_000],
        text,
        noise(&mut seed, 100_000, 256),
        noise(&mut seed, 100_000, 2),
        noise(&mut seed, 100_000, 16),
        mixed,
    ];
    for len in [1, 14, 15, 16, 60, 61, 65_535, 65_536, 65_537] {
        out.push(noise(&mut seed, len, 4));
    }
    out
}

#[test]
fn libsnappy_decodes_ours() {
    let samples = samples();
    let ours: Vec<Vec<u8>> = samples
        .iter()
        .map(|d| snappy::compress(d).unwrap())
        .collect();
    let Some(back) = libsnappy("d", &ours) else {
        return;
    };
    for (i, (data, back)) in samples.iter().zip(back).enumerate() {
        assert!(
            back.as_ref() == Some(data),
            "sample {i}: libsnappy decoded ours differently"
        );
    }
}

/// The first libsnappy whose output ours matches byte for byte. 1.2 raised
/// `kMaxHashTableBits` from 14 to 15, doubling the hash table: older ones
/// find different matches, equally valid, and we follow the current one.
/// The build matters too: compiled for SSE4.2 (as Ubuntu 26.04's is),
/// libsnappy hashes with the CRC32 instruction, and again finds other
/// matches. Ours is the portable hash, a multiply.
const BYTES_SINCE: (u32, u32) = (1, 2);

/// The file the loaded libsnappy came from, whose name carries its version;
/// `None` if Python or libsnappy is missing.
fn libsnappy_path() -> Option<String> {
    let out = Command::new("python3")
        .args(["-I", "-c", SCRIPT, "v"])
        .output()
        .ok()?;
    String::from_utf8(out.stdout).ok().filter(|p| !p.is_empty())
}

/// `(major, minor)` from a path ending `libsnappy.so.MAJOR.MINOR[.PATCH]`.
fn parse_version(path: &str) -> Option<(u32, u32)> {
    let (_, version) = path.rsplit_once("libsnappy.so.")?;
    let mut parts = version.split('.').map(|p| p.parse::<u32>().ok());
    Some((parts.next()??, parts.next()??))
}

#[test]
fn versions_are_read_from_library_file_names() {
    assert_eq!(
        parse_version("/usr/lib/x86_64-linux-gnu/libsnappy.so.1.2.2"),
        Some((1, 2))
    );
    assert_eq!(parse_version("/usr/lib/libsnappy.so.1.1.10"), Some((1, 1)));
    assert_eq!(parse_version("/usr/lib/libsnappy.so.1"), None);
    assert_eq!(parse_version(""), None);
}

/// We decode libsnappy's output, and, with `OTF_REQUIRE_LIBSNAPPY_BYTES`
/// set, ours is the same, byte for byte: the encoder follows the portable
/// `CompressFragment` exactly, hash and table size included. Neither the
/// version nor the hash a library was built with can be asked of it, so the
/// bytes are compared only where the variable says the libsnappy installed
/// is a portable 1.2 or later: CI's Debian 13 job (`tsr test:snappy-bytes`),
/// whose build flags have no SSE4.2. There an old or unknown version is a
/// failure, so that job cannot quietly stop comparing. Elsewhere only the
/// decoding is checked.
#[test]
fn we_decode_libsnappy_and_encode_byte_for_byte_as_it_does() {
    let samples = samples();
    let Some(theirs) = libsnappy("c", &samples) else {
        return;
    };
    let path = libsnappy_path();
    let version = path.as_deref().and_then(parse_version);
    let bytes = std::env::var_os("OTF_REQUIRE_LIBSNAPPY_BYTES").is_some();
    assert!(
        !bytes || version.is_some_and(|v| v >= BYTES_SINCE),
        "OTF_REQUIRE_LIBSNAPPY_BYTES is set but libsnappy is {version:?}, \
         older than {BYTES_SINCE:?} or unknown"
    );
    if !bytes {
        eprintln!(
            "OTF_REQUIRE_LIBSNAPPY_BYTES is not set: checking decoding only, not the \
             bytes, against libsnappy {version:?}, whose build is unknown"
        );
    }
    for (i, (data, theirs)) in samples.iter().zip(theirs).enumerate() {
        let theirs = theirs.unwrap();
        assert!(
            snappy::decompress(&theirs, data.len()).unwrap() == *data,
            "sample {i}: we decoded libsnappy's differently"
        );
        if !bytes {
            continue;
        }
        let ours = snappy::compress(data).unwrap();
        // Where and how they differ, to tell which build of libsnappy made
        // theirs: its hash depends on the version and on the CPU features
        // it was compiled for.
        let first = ours.iter().zip(&theirs).position(|(a, b)| a != b);
        assert!(
            ours == theirs,
            "sample {i} ({} bytes): our encoding differs from libsnappy's ({}) \
             from byte {first:?}: ours {} bytes, CRC-32 {:08x}; theirs {} bytes, \
             CRC-32 {:08x}",
            data.len(),
            path.as_deref().unwrap_or("unknown file"),
            ours.len(),
            Crc32::of(&ours),
            theirs.len(),
            Crc32::of(&theirs),
        );
    }
}

/// Corrupt valid streams one byte at a time: libsnappy and we agree on
/// every one, accepting with the same output or both refusing.
#[test]
fn we_agree_with_libsnappy_on_corrupt_streams() {
    let mut seed = 0xBAD_C0DE_u32;
    let mut streams = Vec::new();
    for data in samples().iter().filter(|d| d.len() < 70_000) {
        let packed = snappy::compress(data).unwrap();
        for _ in 0..200 {
            let mut corrupt = packed.clone();
            if corrupt.is_empty() {
                break;
            }
            let at = noise(&mut seed, 1, u32::MAX)[0] as usize * 7919 % corrupt.len();
            corrupt[at] ^= noise(&mut seed, 1, 255)[0] + 1;
            let cut = noise(&mut seed, 1, 4)[0];
            if cut == 0 {
                corrupt.truncate(at);
            }
            streams.push(corrupt);
        }
    }
    let Some(theirs) = libsnappy("d", &streams) else {
        return;
    };
    let mut refused = 0;
    for (i, (stream, theirs)) in streams.iter().zip(theirs).enumerate() {
        let ours = snappy::decompress(stream, 1 << 26).ok();
        assert!(
            ours == theirs,
            "stream {i}: libsnappy {} but we {}",
            if theirs.is_some() {
                "accepted"
            } else {
                "refused"
            },
            if ours.is_some() {
                "accepted"
            } else {
                "refused"
            },
        );
        refused += usize::from(ours.is_none());
    }
    assert!(
        refused > streams.len() / 4,
        "too few corruptions were caught to mean much"
    );
}
