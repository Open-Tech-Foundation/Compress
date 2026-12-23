//! Drive the streaming deflate, zlib and gzip encoders with pushes and
//! flushes the input chooses, at a level and window it chooses. Every
//! stream decodes back exactly, every sync or full flush leaves the decoder
//! with everything pushed so far, and a stream with no flushes equals the
//! one-shot encoding.
#![no_main]

use libfuzzer_sys::fuzz_target;
use otf_compress::deflate::{self, Flush, Level};
use otf_compress::{gzip, zlib};
use otf_compress_fuzz::{expand, record};

fuzz_target!(|input: &[u8]| {
    let Some((&settings, mut rest)) = input.split_first() else {
        return record(false);
    };
    let level = Level::new(settings % 10).unwrap();
    // Window 8..=15 bits for raw deflate.
    let bits = 8 + (settings >> 4) % 8;

    let mut raw = deflate::Encoder::with_window_bits(level, bits).unwrap();
    let mut wrapped = zlib::Encoder::new(level);
    let mut member = gzip::Encoder::new(level);
    // Each piece as it is, or as a recipe for more.
    let recipes = settings & 0x80 != 0;
    let mut decoder = deflate::Decoder::new(1 << 26);
    let (mut packed, mut data, mut decoded) = (Vec::new(), Vec::new(), Vec::new());
    let (mut zlib_packed, mut gzip_packed) = (Vec::new(), Vec::new());
    let mut flushed = false;

    // Each step: a control byte, then that many bytes (mod 64) to push, then
    // perhaps a flush.
    while let Some((&control, tail)) = rest.split_first() {
        let size = usize::from(control & 0x3F).min(tail.len());
        let (piece, tail) = tail.split_at(size);
        rest = tail;
        let piece = &if recipes {
            expand(piece)
        } else {
            piece.to_vec()
        };
        let mut out = raw.push(piece).unwrap();
        zlib_packed.extend(wrapped.push(piece).unwrap());
        gzip_packed.extend(member.push(piece).unwrap());
        data.extend_from_slice(piece);
        let flush = match control >> 6 {
            1 => Some(Flush::Sync),
            2 => Some(Flush::Full),
            _ => None,
        };
        if let Some(mode) = flush {
            flushed = true;
            out.extend(raw.flush(mode).unwrap());
            zlib_packed.extend(wrapped.flush(mode).unwrap());
            gzip_packed.extend(member.flush(mode).unwrap());
        }
        decoded.extend(decoder.push(&out).unwrap());
        if flush.is_some() {
            assert_eq!(decoded, data, "a flush left the decoder behind");
        }
        packed.extend(out);
    }
    let out = raw.finish().unwrap();
    decoded.extend(decoder.push(&out).unwrap());
    decoded.extend(decoder.finish().unwrap());
    packed.extend(out);
    zlib_packed.extend(wrapped.finish().unwrap());
    gzip_packed.extend(member.finish().unwrap());

    record(!data.is_empty());
    assert_eq!(decoded, data);
    assert_eq!(zlib::decompress(&zlib_packed, data.len()).unwrap(), data);
    assert_eq!(gzip::decompress(&gzip_packed, data.len()).unwrap(), data);
    if !flushed {
        assert_eq!(zlib_packed, zlib::compress(&data, level).unwrap());
        assert_eq!(gzip_packed, gzip::compress(&data, level).unwrap());
        if bits == 15 {
            assert_eq!(packed, deflate::compress(&data, level).unwrap());
        }
    }
});
