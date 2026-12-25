//! How much memory each streaming decoder holds while a bomb, 64 MiB of
//! zeros in a few kilobytes, comes out of it a small buffer at a time. The
//! input is handed over whole; what bounds the decoder is only that the
//! caller asks for no more. Outside the crate, as counting allocations takes
//! `unsafe`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use otf_compress::{
    Error, Level, Progress, Status, brotli, deflate, gzip, lz4, snappy, zlib, zstd,
};

struct Counting;
static HELD: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system's allocator as it came.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        PEAK.fetch_max(
            HELD.fetch_add(layout.size(), Relaxed) + layout.size(),
            Relaxed,
        );
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        HELD.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(at, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const SIZE: usize = 64 << 20;
const KIB: usize = 1 << 10;

/// Decode all of `bomb` through a 4 KiB buffer, and check that the decoder
/// never held more than `most` bytes.
fn check(
    name: &str,
    bomb: &[u8],
    most: usize,
    mut decode: impl FnMut(&[u8], &mut [u8]) -> Result<Progress, Error>,
) {
    let mut buffer = [0; 4 * KIB];
    let before = HELD.load(Relaxed);
    PEAK.store(before, Relaxed);
    let (mut at, mut total) = (0, 0);
    loop {
        let progress = decode(&bomb[at..], &mut buffer).unwrap();
        at += progress.consumed;
        total += progress.produced;
        assert!(progress.produced <= buffer.len());
        if progress.status != Status::NeedsOutput {
            break;
        }
    }
    let peak = PEAK.load(Relaxed) - before;
    println!("{name}: {} bytes in, {} KiB held", bomb.len(), peak / KIB);
    assert_eq!((at, total), (bomb.len(), SIZE), "{name}");
    assert!(peak <= most, "{name} held {peak} bytes, not {most}");
}

/// One test, as the counters are the process's.
#[test]
fn a_bomb_never_takes_more_than_the_window_and_a_chunk() {
    let data = vec![0; SIZE];

    // A 32 KiB window, and as much again before it slides.
    let packed = deflate::compress(&data, Level::BEST).unwrap();
    let mut decoder = deflate::Decoder::new(SIZE);
    check("deflate", &packed, 256 * KIB, |i, o| {
        decoder.decode_into(i, o)
    });
    let packed = zlib::compress(&data, Level::BEST).unwrap();
    let mut decoder = zlib::Decoder::new(SIZE);
    check("zlib", &packed, 256 * KIB, |i, o| decoder.decode_into(i, o));
    let packed = gzip::compress(&data, Level::BEST).unwrap();
    let mut decoder = gzip::Decoder::new(SIZE);
    check("gzip", &packed, 256 * KIB, |i, o| decoder.decode_into(i, o));

    // The stream's window and 65 KiB more, a sixteenth again while it grows
    // to that, and the tables.
    for window_bits in [16, 22, 24] {
        let options = brotli::Options {
            quality: brotli::Quality::BALANCED,
            window_bits,
        };
        let packed = brotli::compress_with(&data, &options).unwrap();
        let mut decoder = brotli::Decoder::new(SIZE);
        let most = ((1 << window_bits) + 65 * KIB) * 17 / 16 + 160 * KIB;
        check(
            &format!("brotli, window {window_bits}"),
            &packed,
            most,
            |i, o| decoder.decode_into(i, o),
        );
    }

    // The limit, if that is less than the window.
    let small = vec![0; 100_000];
    let packed = brotli::compress(&small, brotli::Quality::BALANCED).unwrap();
    let before = HELD.load(Relaxed);
    PEAK.store(before, Relaxed);
    let mut decoder = brotli::Decoder::new(small.len());
    assert_eq!(decoder.push(&packed).unwrap().len(), small.len());
    let peak = PEAK.load(Relaxed) - before;
    // What `push` returned is held too, and its growth.
    assert!(peak < 700 * KIB, "{peak} bytes held");

    // The frame's window, at most 2 MiB at this level, and a few 128 KiB
    // blocks.
    let packed = zstd::compress(&data, zstd::Level::DEFAULT).unwrap();
    let mut decoder = zstd::Decoder::new(SIZE);
    let most = (2 << 20) + 6 * 128 * KIB;
    check("zstd", &packed, most, |i, o| decoder.decode_into(i, o));

    // A block as stored and as decoded, and 64 KiB before it.
    let options = lz4::frame::Options {
        block_size: lz4::frame::BlockSize::Max64KiB,
        ..lz4::frame::Options::default()
    };
    let packed = lz4::frame::compress_with(&data, &options).unwrap();
    let mut decoder = lz4::frame::Decoder::new(SIZE);
    check("lz4", &packed, 5 * 64 * KIB, |i, o| {
        decoder.decode_into(i, o)
    });

    // A chunk as stored and as decoded.
    let packed = snappy::frame::compress(&data).unwrap();
    let mut decoder = snappy::frame::Decoder::new(SIZE);
    check("snappy", &packed, 3 * 64 * KIB, |i, o| {
        decoder.decode_into(i, o)
    });
}
