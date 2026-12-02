//! LZ4 against its reference library (`liblz4`), through its C API from
//! Python's `ctypes`, so neither the crate nor its tests need `unsafe` or a
//! binding.
//!
//! Blocks: liblz4 decodes ours at every level; our level 1 is
//! `LZ4_compress_default`'s output byte for byte; we decode its fast and
//! high compression blocks; and over corrupted blocks, whatever liblz4
//! accepts we accept with the same output. The one exception the format
//! itself makes: an offset of 0 is invalid (`lz4_Block_format.md`, "offset
//! 0 scenario, which is invalid"), which we refuse though liblz4's decoder
//! may not. liblz4 also enforces the end-of-block conditions, which a
//! decoder may but need not (we do not), so it may refuse what we accept.
//!
//! Frames: liblz4's `LZ4F_decompress` decodes ours, and we decode
//! `LZ4F_compressFrame`'s, at every block size, both block modes, with and
//! without each checksum and the content size; over corrupted frames we
//! accept exactly what it accepts.
//!
//! The `lz4` tool, when installed: it decodes our frames, and we decode its
//! own at every level and block size, linked or independent, with each
//! checksum, and in the legacy format (`lz4 -l`).

#![cfg(feature = "lz4")]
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
use otf_compress::lz4::frame::{self, BlockSize};
use otf_compress::lz4::{self, Level};

/// Python that loads liblz4 and runs `mode` over records on stdin, each a
/// 32-bit parameter, a 32-bit length and the bytes:
///
/// - `b`: compress a block at level `param` (1 is `LZ4_compress_default`,
///   more is `LZ4_compress_HC`).
/// - `d`: `LZ4_decompress_safe` with a capacity of `param` bytes.
/// - `f`: `LZ4F_compressFrame` with preferences packed into `param`.
/// - `u`: `LZ4F_decompress` every frame, producing at most `param` bytes.
///
/// It writes a status byte (0 ok, 1 refused) and a length-prefixed result
/// per record, and exits 3 if the library is missing.
const SCRIPT: &str = r#"
import ctypes, ctypes.util, struct, sys
from ctypes import POINTER, byref, c_char_p, c_int, c_uint, c_ulonglong, c_void_p
name = ctypes.util.find_library("lz4") or "liblz4.so.1"
try:
    lib = ctypes.CDLL(name)
except OSError:
    sys.exit(3)
size_t = ctypes.c_size_t

class FrameInfo(ctypes.Structure):
    _fields_ = [("blockSizeID", c_int), ("blockMode", c_int),
                ("contentChecksumFlag", c_int), ("frameType", c_int),
                ("contentSize", c_ulonglong), ("dictID", c_uint),
                ("blockChecksumFlag", c_int)]

class Prefs(ctypes.Structure):
    _fields_ = [("frameInfo", FrameInfo), ("compressionLevel", c_int),
                ("autoFlush", c_uint), ("favorDecSpeed", c_uint),
                ("reserved", c_uint * 3)]

lib.LZ4_compressBound.argtypes = [c_int]
lib.LZ4_compress_default.argtypes = [c_char_p, c_void_p, c_int, c_int]
lib.LZ4_compress_HC.argtypes = [c_char_p, c_void_p, c_int, c_int, c_int]
lib.LZ4_decompress_safe.argtypes = [c_char_p, c_void_p, c_int, c_int]
lib.LZ4F_compressFrameBound.restype = size_t
lib.LZ4F_compressFrameBound.argtypes = [size_t, POINTER(Prefs)]
lib.LZ4F_compressFrame.restype = size_t
lib.LZ4F_compressFrame.argtypes = [c_void_p, size_t, c_char_p, size_t, POINTER(Prefs)]
lib.LZ4F_isError.restype = c_uint
lib.LZ4F_isError.argtypes = [size_t]
lib.LZ4F_createDecompressionContext.argtypes = [POINTER(c_void_p), c_uint]
lib.LZ4F_freeDecompressionContext.argtypes = [c_void_p]
lib.LZ4F_decompress.restype = size_t
lib.LZ4F_decompress.argtypes = [c_void_p, c_void_p, POINTER(size_t), c_void_p, POINTER(size_t), c_void_p]

def block(level, record):
    cap = lib.LZ4_compressBound(len(record))
    dst = ctypes.create_string_buffer(max(cap, 1))
    if level == 1:
        n = lib.LZ4_compress_default(record, dst, len(record), cap)
    else:
        n = lib.LZ4_compress_HC(record, dst, len(record), cap, level)
    return dst.raw[:n] if n > 0 else None

def unblock(cap, record):
    dst = ctypes.create_string_buffer(max(cap, 1))
    n = lib.LZ4_decompress_safe(record, dst, len(record), cap)
    return dst.raw[:n] if n >= 0 else None

def frame(param, record):
    prefs = Prefs()
    prefs.compressionLevel = param & 0xFF
    prefs.frameInfo.blockSizeID = (param >> 8) & 7
    prefs.frameInfo.blockMode = (param >> 12) & 1
    prefs.frameInfo.contentChecksumFlag = (param >> 13) & 1
    prefs.frameInfo.blockChecksumFlag = (param >> 14) & 1
    prefs.frameInfo.contentSize = len(record) if (param >> 15) & 1 else 0
    cap = lib.LZ4F_compressFrameBound(len(record), byref(prefs))
    dst = ctypes.create_string_buffer(cap)
    n = lib.LZ4F_compressFrame(dst, cap, record, len(record), byref(prefs))
    return None if lib.LZ4F_isError(n) else dst.raw[:n]

def unframe(limit, record):
    if not record:
        return None
    src = ctypes.create_string_buffer(record, len(record))
    dst = ctypes.create_string_buffer(limit + 1)
    ctx = c_void_p()
    if lib.LZ4F_isError(lib.LZ4F_createDecompressionContext(byref(ctx), 100)):
        return None
    taken = made = 0
    hint = 1
    ok = True
    while taken < len(record):
        src_size = size_t(len(record) - taken)
        dst_size = size_t(limit + 1 - made)
        hint = lib.LZ4F_decompress(ctx, ctypes.addressof(dst) + made, byref(dst_size),
                                   ctypes.addressof(src) + taken, byref(src_size), None)
        if lib.LZ4F_isError(hint):
            ok = False
            break
        taken += src_size.value
        made += dst_size.value
        if made > limit or (src_size.value == 0 and dst_size.value == 0):
            ok = False
            break
    lib.LZ4F_freeDecompressionContext(ctx)
    # A hint of 0 means the last frame ended; anything else, it was cut.
    return dst.raw[:made] if ok and hint == 0 else None

modes = {"b": block, "d": unblock, "f": frame, "u": unframe}
run = modes[sys.argv[1]]
data = sys.stdin.buffer.read()
out = sys.stdout.buffer
at = 0
while at < len(data):
    param, n = struct.unpack_from("<II", data, at)
    result = run(param, data[at + 8 : at + 8 + n])
    at += 8 + n
    if result is None:
        out.write(b"\1" + struct.pack("<I", 0))
    else:
        out.write(b"\0" + struct.pack("<I", len(result)) + result)
"#;

/// Run liblz4 over `(param, record)`s: `Some(result)` per record, `None`
/// where it refused. `None` overall if Python or liblz4 is missing.
fn liblz4(mode: &str, records: &[(u32, Vec<u8>)]) -> Option<Vec<Option<Vec<u8>>>> {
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
    for (param, record) in records {
        input.extend_from_slice(&param.to_le_bytes());
        input.extend_from_slice(&(record.len() as u32).to_le_bytes());
        input.extend_from_slice(record);
    }
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    if out.status.code() == Some(3) {
        missing("liblz4");
        return None;
    }
    assert!(out.status.success(), "the liblz4 script failed");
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
    let mut seed = 0x1A2B_3C4D;
    let text =
        b"LZ4 is lossless compression algorithm, providing compression speed. ".repeat(4_000);
    let mut mixed = noise(&mut seed, 50_000, 256);
    mixed.extend_from_slice(&text[..90_000]);
    mixed.extend(noise(&mut seed, 60_000, 5));
    let mut out = vec![
        Vec::new(),
        b"a".to_vec(),
        vec![0; 300_000],
        text,
        noise(&mut seed, 100_000, 256),
        noise(&mut seed, 100_000, 2),
        noise(&mut seed, 100_000, 16),
        mixed,
    ];
    // Around the all-literals threshold, and the 16-bit table's limit.
    for len in [12, 13, 14, 20, 65_546, 65_547, 65_548, 70_000] {
        out.push(noise(&mut seed, len, 4));
    }
    out
}

#[test]
fn liblz4_decodes_our_blocks_at_every_level() {
    let samples = samples();
    let mut records = Vec::new();
    for data in &samples {
        for level in 1..=12 {
            let packed = lz4::compress(data, Level::new(level).unwrap()).unwrap();
            records.push((data.len() as u32, packed));
        }
    }
    let Some(back) = liblz4("d", &records) else {
        return;
    };
    for (i, back) in back.iter().enumerate() {
        let data = &samples[i / 12];
        assert!(
            back.as_ref() == Some(data),
            "sample {} at level {}: liblz4 decoded ours differently",
            i / 12,
            i % 12 + 1
        );
    }
}

/// Our level 1 follows `LZ4_compress_generic` exactly, tables and hashes
/// included, so its blocks are liblz4's byte for byte; and we decode
/// liblz4's high compression blocks at every level.
#[test]
fn fast_blocks_match_liblz4_byte_for_byte_and_we_decode_its_hc_blocks() {
    let samples = samples();
    let mut records = Vec::new();
    for data in &samples {
        for level in [1, 3, 6, 9, 10, 12] {
            records.push((level, data.clone()));
        }
    }
    let Some(theirs) = liblz4("b", &records) else {
        return;
    };
    for ((level, data), theirs) in records.iter().zip(theirs) {
        let theirs = theirs.unwrap();
        assert!(
            lz4::decompress(&theirs, data.len()).unwrap() == *data,
            "{} bytes at level {level}: we decoded liblz4's differently",
            data.len()
        );
        if *level == 1 {
            assert!(
                lz4::compress(data, Level::FAST).unwrap() == theirs,
                "{} bytes: our level 1 differs from LZ4_compress_default",
                data.len()
            );
        }
    }
}

/// Every combination the frame format offers, as `(ours, liblz4's param)`.
fn frame_options() -> Vec<(frame::Options, u32)> {
    let mut all = Vec::new();
    for level in [1_u8, 9, 12] {
        for (block_size, id) in [
            (BlockSize::Max64KiB, 4),
            (BlockSize::Max256KiB, 5),
            (BlockSize::Max1MiB, 6),
            (BlockSize::Max4MiB, 7),
        ] {
            for independent in [false, true] {
                for checks in 0..4_u32 {
                    let content_checksum = checks & 1 != 0;
                    let block_checksum = checks & 2 != 0;
                    let content_size = checks == 3 || checks == 0;
                    let options = frame::Options {
                        level: Level::new(level).unwrap(),
                        block_size,
                        independent_blocks: independent,
                        content_checksum,
                        block_checksum,
                        content_size,
                    };
                    let param = u32::from(level)
                        | id << 8
                        | u32::from(independent) << 12
                        | u32::from(content_checksum) << 13
                        | u32::from(block_checksum) << 14
                        | u32::from(content_size) << 15;
                    all.push((options, param));
                }
            }
        }
    }
    all
}

/// The samples frames are tested on: fewer, as there are many options.
fn frame_samples() -> Vec<Vec<u8>> {
    let samples = samples();
    vec![
        samples[0].clone(),
        samples[1].clone(),
        samples[2].clone(),
        samples[4].clone(),
        samples[7].clone(),
    ]
}

#[test]
fn liblz4_decodes_our_frames_with_every_option() {
    let mut records = Vec::new();
    let mut expected = Vec::new();
    for data in frame_samples() {
        for (options, _) in frame_options() {
            records.push((1 << 24, frame::compress_with(&data, &options).unwrap()));
            expected.push((data.clone(), options));
        }
        // And a streamed frame with flushes, which has many small blocks.
        let mut encoder = frame::Encoder::new(&frame::Options {
            independent_blocks: false,
            ..frame::Options::default()
        });
        let mut packed = Vec::new();
        for piece in data.chunks(7_777) {
            packed.extend(encoder.push(piece).unwrap());
            packed.extend(encoder.flush().unwrap());
        }
        packed.extend(encoder.finish().unwrap());
        records.push((1 << 24, packed));
        expected.push((data.clone(), frame::Options::default()));
    }
    let Some(back) = liblz4("u", &records) else {
        return;
    };
    for ((data, options), back) in expected.iter().zip(back) {
        assert!(
            back.as_ref() == Some(data),
            "{} bytes with {options:?}: liblz4 decoded our frame differently",
            data.len()
        );
    }
}

#[test]
fn we_decode_liblz4_frames_with_every_option() {
    let mut records = Vec::new();
    for data in frame_samples() {
        for (_, param) in frame_options() {
            records.push((param, data.clone()));
        }
    }
    let Some(theirs) = liblz4("f", &records) else {
        return;
    };
    for ((param, data), theirs) in records.iter().zip(theirs) {
        let theirs = theirs.unwrap();
        assert!(
            frame::decompress(&theirs, data.len()).unwrap() == *data,
            "{} bytes with preferences {param:#x}: we decoded liblz4's frame differently",
            data.len()
        );
    }
}

/// Corrupt `packed` streams a byte at a time, sometimes cutting them there.
fn corruptions(packed: &[Vec<u8>], per_stream: usize) -> Vec<Vec<u8>> {
    let mut seed = 0xBAD_C0DE_u32;
    let mut out = Vec::new();
    for packed in packed.iter().filter(|p| !p.is_empty()) {
        for _ in 0..per_stream {
            let mut corrupt = packed.clone();
            let at = noise(&mut seed, 1, u32::MAX)[0] as usize * 7919 % corrupt.len();
            corrupt[at] ^= noise(&mut seed, 1, 255)[0] + 1;
            if noise(&mut seed, 1, 4)[0] == 0 {
                corrupt.truncate(at);
            }
            out.push(corrupt);
        }
    }
    out
}

fn verdict(accepted: bool) -> &'static str {
    if accepted { "accepted" } else { "refused" }
}

#[test]
fn we_accept_what_liblz4_accepts_on_corrupt_blocks() {
    let samples: Vec<Vec<u8>> = samples()
        .into_iter()
        .filter(|d| d.len() < 120_000)
        .collect();
    let mut packed = Vec::new();
    for data in &samples {
        packed.push(lz4::compress(data, Level::FAST).unwrap());
        packed.push(lz4::compress(data, Level::HIGH).unwrap());
    }
    // liblz4 decodes with the original length as the capacity.
    let capacity = |stream: usize| samples[stream / 2].len() as u32;
    let mut records = Vec::new();
    for (i, p) in packed.iter().enumerate() {
        for corrupt in corruptions(std::slice::from_ref(p), 150) {
            records.push((capacity(i), corrupt));
        }
    }
    let Some(theirs) = liblz4("d", &records) else {
        return;
    };
    let (mut refused, mut stricter) = (0, 0);
    for (i, ((capacity, stream), theirs)) in records.iter().zip(theirs).enumerate() {
        let ours = lz4::decompress(stream, *capacity as usize);
        match (&ours, &theirs) {
            (Ok(ours), Some(theirs)) => assert!(ours == theirs, "stream {i}: different output"),
            (Err(e), Some(_)) => assert!(
                e.detail().contains("reaches back 0 bytes"),
                "stream {i}: liblz4 accepted but we refused: {e}"
            ),
            (Ok(_), None) => stricter += 1,
            (Err(_), None) => {}
        }
        refused += usize::from(ours.is_err());
    }
    assert!(
        refused > records.len() / 4,
        "too few corruptions were caught to mean much"
    );
    // liblz4 refuses more only through the end-of-block conditions; most
    // corruptions break something both check.
    assert!(
        stricter < records.len() / 4,
        "{stricter} of {}",
        records.len()
    );
}

#[test]
fn we_agree_with_liblz4_on_corrupt_frames() {
    let mut packed = Vec::new();
    for data in frame_samples() {
        for (options, _) in frame_options().into_iter().step_by(5) {
            packed.push(frame::compress_with(&data, &options).unwrap());
        }
    }
    let records: Vec<(u32, Vec<u8>)> = corruptions(&packed, 20)
        .into_iter()
        .map(|c| (1 << 24, c))
        .collect();
    let Some(theirs) = liblz4("u", &records) else {
        return;
    };
    let mut refused = 0;
    for (i, ((_, stream), theirs)) in records.iter().zip(theirs).enumerate() {
        let ours = frame::decompress(stream, 1 << 24).ok();
        assert!(
            ours == theirs,
            "frame {i}: liblz4 {} but we {}",
            verdict(theirs.is_some()),
            verdict(ours.is_some()),
        );
        refused += usize::from(ours.is_none());
    }
    assert!(
        refused > records.len() / 2,
        "too few corruptions were caught to mean much"
    );
}

/// Run `lz4 args` with `input` on stdin; `None` if there is no `lz4`.
fn lz4_tool(args: &[&str], input: &[u8]) -> Option<Vec<u8>> {
    let Ok(mut child) = Command::new("lz4")
        .args(args)
        .args(["-q", "-c"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        missing("lz4");
        return None;
    };
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(
        out.status.success(),
        "lz4 {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(out.stdout)
}

/// What the tool's tests run on: text and a mix, past 4 MiB so every block
/// size gives several blocks.
fn tool_sample() -> Vec<u8> {
    let samples = samples();
    let mut data = Vec::new();
    while data.len() < 5 << 20 {
        data.extend_from_slice(&samples[7]);
        data.extend_from_slice(&samples[3]);
    }
    data
}

#[test]
fn the_lz4_tool_and_we_decode_each_others_frames_at_every_level_and_block_size() {
    let data = tool_sample();
    for level in 1..=12_u8 {
        for (id, block_size) in [
            (4, BlockSize::Max64KiB),
            (5, BlockSize::Max256KiB),
            (6, BlockSize::Max1MiB),
            (7, BlockSize::Max4MiB),
        ] {
            // Levels past 9 are slow in both; one block size suffices.
            if level > 9 && id != 7 {
                continue;
            }
            let flags = [format!("-{level}"), format!("-B{id}")];
            let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
            let Some(theirs) = lz4_tool(&flags, &data) else {
                return;
            };
            assert!(
                frame::decompress(&theirs, data.len()).unwrap() == data,
                "lz4 {flags:?}: we decoded its frame differently"
            );
            let ours = frame::compress_with(
                &data,
                &frame::Options {
                    level: Level::new(level).unwrap(),
                    block_size,
                    ..frame::Options::default()
                },
            )
            .unwrap();
            let back = lz4_tool(&["-d"], &ours).unwrap();
            assert!(
                back == data,
                "level {level}, -B{id}: lz4 decoded ours differently"
            );
        }
    }
}

#[test]
fn the_lz4_tool_and_we_agree_on_every_frame_option() {
    let data = tool_sample();
    let dir = TempDir::new("lz4-options");
    let path = dir.file("input.bin");
    std::fs::write(&path, &data).unwrap();
    let path = path.to_str().unwrap();
    for flags in [
        &["-BD"][..],
        &["-BX"],
        &["--no-frame-crc"],
        &["-BD", "-BX", "--no-frame-crc", "-9"],
        &["--content-size", path],
        &["-l"],
        &["-l", "-9"],
    ] {
        // Given a file, the tool reads it and not stdin, which then gets
        // nothing: writing to a pipe it never reads would fail.
        let stdin: &[u8] = if flags.contains(&path) { &[] } else { &data };
        let Some(theirs) = lz4_tool(flags, stdin) else {
            return;
        };
        assert!(
            frame::decompress(&theirs, data.len()).unwrap() == data,
            "lz4 {flags:?}: we decoded its frame differently"
        );
        let mut decoder = frame::Decoder::new(data.len());
        let mut out = Vec::new();
        for piece in theirs.chunks(100_003) {
            out.extend(decoder.push(piece).unwrap());
        }
        out.extend(decoder.finish().unwrap());
        assert!(out == data, "lz4 {flags:?}, streamed");
    }
    for independent_blocks in [false, true] {
        for (content_checksum, block_checksum) in [(false, false), (true, true)] {
            let options = frame::Options {
                block_size: BlockSize::Max64KiB,
                independent_blocks,
                content_checksum,
                block_checksum,
                ..frame::Options::default()
            };
            let ours = frame::compress_with(&data, &options).unwrap();
            let back = lz4_tool(&["-d"], &ours).unwrap();
            assert!(back == data, "{options:?}: lz4 decoded ours differently");
        }
    }
}
