//! What the fuzz targets share.
//!
//! A decoder handed arbitrary bytes nearly always refuses them at the header
//! or a checksum, and a target that does only that tests little. So besides
//! decoding each input as it is, the decoder targets take it as a recipe
//! ([`made`]): plain data, compressed by our own encoder, then damaged in a
//! few places. Every target reports through [`record`] what share of its
//! inputs got as far as the codec, and `scripts/fuzz.sh` fails one that is
//! under a fifth.
//!
//! The streaming decoders are driven through [`decode_cut`], which takes the
//! output a few bytes at a time.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use otf_compress::{Error, Progress, Status};

#[path = "../../conformance/src/dropbox.rs"]
pub mod dropbox;

/// The most a recipe expands to: past zstd's 128 KiB block, LZ4's 64 KiB
/// window and twice deflate's.
const MOST: usize = 200_000;
/// The most that seven in eight of them do, which leaves time for many more.
const USUAL: usize = 1 << 14;

struct Tally {
    inputs: u64,
    reached: u64,
    printed: Option<Instant>,
}

static TALLY: Mutex<Tally> = Mutex::new(Tally {
    inputs: 0,
    reached: 0,
    printed: None,
});

/// Count an input, and whether it reached the codec: got past any header and
/// had data decoded or encoded. The totals go to stderr about once a second,
/// as libFuzzer ends the process without a chance to do it last.
pub fn record(reached: bool) {
    let mut tally = TALLY.lock().unwrap();
    tally.inputs += 1;
    tally.reached += u64::from(reached);
    if tally
        .printed
        .is_none_or(|at| at.elapsed() >= Duration::from_secs(1))
    {
        tally.printed = Some(Instant::now());
        eprintln!(
            "reached the codec: {} of {} inputs, {}%",
            tally.reached,
            tally.inputs,
            tally.reached * 100 / tally.inputs
        );
    }
}

/// Take `input` as a recipe for a compressed stream: `encode` is given a byte
/// to choose its options by and the plain data, and what it returns is
/// damaged in up to three places, or none. `None` if the input is too short.
pub fn made(input: &[u8], encode: impl FnOnce(u8, &[u8]) -> Vec<u8>) -> Option<Vec<u8>> {
    let (&[damages, choice], rest) = input.split_first_chunk::<2>()?;
    let (edits, rest) = rest.split_at_checked(usize::from(damages & 3) * 4)?;
    let mut stream = encode(choice, &expand(rest));
    for edit in edits.chunks_exact(4) {
        let &[low, high, what, value] = edit else {
            break;
        };
        if stream.is_empty() {
            break;
        }
        let at = usize::from(u16::from_le_bytes([low, high]));
        // Small numbers count from the start, where the headers are, and the
        // rest spread over it all.
        let at = if at < 1 << 15 {
            at % stream.len()
        } else {
            (at - (1 << 15)) * stream.len() >> 15
        };
        match what % 5 {
            0 => stream[at] ^= 1 << (value % 8),
            1 => stream[at] = value,
            2 => stream.truncate(at),
            3 => stream.insert(at, value),
            _ => {
                stream.remove(at);
            }
        }
    }
    Some(stream)
}

/// Plain data from a few bytes: literal runs, copies from any distance, noise
/// over an alphabet of any size, and rows like a filtered image's. A few
/// dozen bytes can so fill a window or several blocks.
pub fn expand(recipe: &[u8]) -> Vec<u8> {
    let most = if recipe.len() % 8 == 0 { MOST } else { USUAL };
    let mut plain = Vec::new();
    let mut rest = recipe.iter().copied();
    while let Some(op) = rest.next() {
        let size = usize::from(op & 0x3F) + 1;
        let left = most - plain.len();
        if left == 0 {
            break;
        }
        match op >> 6 {
            0 => plain.extend(rest.by_ref().take(size.min(left))),
            1 if !plain.is_empty() => {
                let (low, high) = (rest.next().unwrap_or(0), rest.next().unwrap_or(0));
                let distance = usize::from(u16::from_le_bytes([low, high])) % plain.len() + 1;
                // Mostly short; a few of thousands of bytes.
                let length = if size > 56 { size * 97 } else { size + 2 };
                for _ in 0..length.min(left) {
                    plain.push(plain[plain.len() - distance]);
                }
            }
            1 | 2 => {
                let length = usize::from(rest.next().unwrap_or(0)) * 16 + 1;
                let mut state = u32::from(op) << 8 | 1 | (plain.len() as u32) << 16;
                plain.extend((0..length.min(left)).map(|_| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    (state % (size as u32 * 4)) as u8
                }));
            }
            _ => {
                let row = usize::from(rest.next().unwrap_or(0)) * 4 + 1;
                let value = rest.next().unwrap_or(0);
                plain.extend((0..(row * size.min(16)).min(left)).map(|i| match i % row {
                    0 => 1,
                    x if x / 4 % 16 == 5 => value.wrapping_add((x / 64) as u8),
                    _ => 0,
                }));
            }
        }
    }
    plain
}

/// A small generator for schedules.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A size to cut by: often none or one, mostly small.
    fn size(&mut self) -> usize {
        let any = self.next() >> 8;
        match self.next() % 8 {
            0 => 0,
            1 => 1,
            2..5 => (any % 16) as usize,
            5 | 6 => (any % 300) as usize,
            _ => (any % 5000) as usize,
        }
    }
}

/// Decode all of `data` with a decoder's `decode_into`, cutting the input and
/// limiting the output of each call at random, and check what it promises of
/// every call. Returns the output, and the error if it came to one; the
/// caller still has to finish the decoder.
pub fn decode_cut(
    data: &[u8],
    rng: &mut Rng,
    limit: usize,
    mut decode_into: impl FnMut(&[u8], &mut [u8]) -> Result<Progress, Error>,
) -> (Vec<u8>, Result<(), Error>) {
    let mut out = Vec::new();
    let mut buffer = [0; 5000];
    let mut rest = data;
    // Output that is long gets larger limits, or a bomb would take minutes.
    let mut calls = 0;
    loop {
        let (piece, after) = rest.split_at(rng.size().min(rest.len()));
        let last = after.is_empty();
        let mut piece = piece;
        loop {
            calls += 1;
            let room = if calls > 2000 { 5000 } else { rng.size() };
            let progress = match decode_into(piece, &mut buffer[..room]) {
                Ok(progress) => progress,
                Err(error) => {
                    let again = decode_into(piece, &mut buffer).unwrap_err();
                    assert_eq!(again, error, "an error sticks");
                    return (out, Err(error));
                }
            };
            assert!(progress.consumed <= piece.len() && progress.produced <= room);
            out.extend_from_slice(&buffer[..progress.produced]);
            assert!(out.len() <= limit, "output passed the limit");
            piece = &piece[progress.consumed..];
            match progress.status {
                Status::NeedsOutput => {}
                Status::NeedsInput => {
                    assert!(piece.is_empty(), "input left while it needs more");
                    break;
                }
                // What follows the end is not the stream's.
                _ if progress.consumed == 0 => break,
                _ => {}
            }
        }
        rest = after;
        if last {
            return (out, Ok(()));
        }
    }
}
