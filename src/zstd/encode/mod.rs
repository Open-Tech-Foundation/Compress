//! Zstandard compression (RFC 8878), written here: LZ77 over hash chains,
//! Huffman literals, FSE-coded sequences, and raw or RLE blocks where those
//! are smaller.

mod bits;
mod block;
mod fse;
mod huffman;
mod matcher;

use alloc::{format, vec, vec::Vec};

use super::{Dictionary, MAGIC, MAX_BLOCK};
use crate::checksum::Xxh64;
use crate::{Error, Result};
use matcher::{Matcher, Params, Sequence};

/// A compression level, 1 (fastest) to 22 (smallest), as the `zstd` tool
/// numbers them. Levels above 19 use windows of 32 to 128 MiB, which a
/// decoder must be able to hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Level(u8);

impl Level {
    /// Level 1: the fastest.
    pub const FASTEST: Self = Self(1);
    /// Level 3: the `zstd` tool's default.
    pub const DEFAULT: Self = Self(3);
    /// Level 19: the smallest without an outsized window.
    pub const BEST: Self = Self(19);

    /// A level from 1 to 22.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] outside 1..=22.
    pub fn new(level: u8) -> Result<Self> {
        if !(1..=22).contains(&level) {
            return Err(Error::argument(
                "zstd",
                format!("level {level} is outside 1..=22"),
            ));
        }
        Ok(Self(level))
    }

    /// The level as a number.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }

    fn params(self) -> Params {
        let (window_log, hash_log, depth, lazy) = match self.0 {
            1 => (19, 16, 1, false),
            2 => (20, 17, 2, false),
            3 => (21, 17, 4, false),
            4 => (21, 18, 8, true),
            5 => (21, 18, 16, true),
            6..=8 => (22, 19, 32, true),
            9..=12 => (22, 20, 64, true),
            13..=16 => (23, 20, 128, true),
            17..=19 => (23, 21, 512, true),
            20 => (25, 22, 1024, true),
            21 => (26, 22, 1024, true),
            _ => (27, 22, 2048, true),
        };
        Params {
            window_log,
            hash_log,
            chain_log: window_log.min(24),
            depth,
            lazy,
            good_enough: if self.0 >= 17 {
                1024
            } else {
                64 + 16 * usize::from(self.0)
            },
        }
    }
}

impl Default for Level {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Encoder settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// The compression level.
    pub level: Level,
    /// Whether to end each frame with a content checksum (the low 32 bits of
    /// XXH64), as the `zstd` tool does by default.
    pub checksum: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            level: Level::DEFAULT,
            checksum: true,
        }
    }
}

/// Compress `data` into one frame at `level`, with a checksum.
///
/// # Errors
///
/// Never, in practice; the signature matches the other formats.
pub fn compress(data: &[u8], level: Level) -> Result<Vec<u8>> {
    compress_with(
        data,
        &Options {
            level,
            ..Options::default()
        },
    )
}

/// Compress `data` into one frame with `options`. The frame records the
/// content size, so a decoder can check it and size its output.
///
/// # Errors
///
/// Never, in practice; the signature matches the other formats.
pub fn compress_with(data: &[u8], options: &Options) -> Result<Vec<u8>> {
    let params = options.level.params().for_size(data.len());
    let mut out = frame_header(options, params.window_log, Some(data.len() as u64), 0);
    let mut frame = FrameEncoder::new(params, None);
    frame.blocks(data, 0, &mut out);
    if options.checksum {
        out.extend_from_slice(&(Xxh64::of(data, 0) as u32).to_le_bytes());
    }
    Ok(out)
}

/// Compress `data` into one frame with `options` and `dictionary`, which
/// the decoder must be given too ([`decompress_with_dictionary`]).
///
/// Matches may reach into the dictionary's content as if it came just
/// before `data`. A formatted dictionary (one `zstd --train` writes) also
/// supplies starting repeat offsets and entropy tables the first blocks can
/// reuse instead of describing their own, and its ID is written in the
/// frame header so a decoder can tell which dictionary it needs.
///
/// [`decompress_with_dictionary`]: super::decompress_with_dictionary
///
/// # Errors
///
/// Never, in practice; the signature matches the other formats.
pub fn compress_with_dictionary(
    data: &[u8],
    options: &Options,
    dictionary: &Dictionary,
) -> Result<Vec<u8>> {
    let prefix = dictionary.content.len();
    let params = options
        .level
        .params()
        .for_size(data.len().saturating_add(prefix));
    let mut out = frame_header(
        options,
        params.window_log,
        Some(data.len() as u64),
        dictionary.id,
    );
    let mut buffer = Vec::with_capacity(prefix + data.len());
    buffer.extend_from_slice(&dictionary.content);
    buffer.extend_from_slice(data);
    let mut frame = FrameEncoder::new(params, Some(dictionary));
    frame.matcher.index(&buffer, prefix);
    frame.blocks(&buffer, prefix, &mut out);
    if options.checksum {
        out.extend_from_slice(&(Xxh64::of(data, 0) as u32).to_le_bytes());
    }
    Ok(out)
}

/// The frame header (§3.1.1.1), naming `dictionary_id` unless it is 0.
fn frame_header(
    options: &Options,
    window_log: u8,
    content_size: Option<u64>,
    dictionary_id: u32,
) -> Vec<u8> {
    let mut out = MAGIC.to_le_bytes().to_vec();
    // The dictionary ID's size code, in the descriptor's low two bits.
    let (id_flag, id_bytes) = match dictionary_id {
        0 => (0, 0),
        1..=0xFF => (1, 1),
        0x100..=0xFFFF => (2, 2),
        _ => (3, 4),
    };
    let checksum = if options.checksum { 0x04 } else { 0 } | id_flag;
    let id = dictionary_id.to_le_bytes();
    let id = id.get(..id_bytes).unwrap_or(&[]);
    let window = 1_u64 << window_log;
    match content_size {
        // Single segment: the content size stands in for the window.
        Some(size) if size <= window => {
            let (flag, bytes): (u8, Vec<u8>) = if size < 256 {
                (0, vec![size as u8])
            } else if size < 65_536 + 256 {
                (1, ((size - 256) as u16).to_le_bytes().to_vec())
            } else if size <= u64::from(u32::MAX) {
                (2, (size as u32).to_le_bytes().to_vec())
            } else {
                (3, size.to_le_bytes().to_vec())
            };
            out.push(flag << 6 | 0x20 | checksum);
            out.extend_from_slice(id);
            out.extend(bytes);
        }
        Some(size) => {
            let (flag, bytes): (u8, Vec<u8>) = if size <= u64::from(u32::MAX) {
                (2, (size as u32).to_le_bytes().to_vec())
            } else {
                (3, size.to_le_bytes().to_vec())
            };
            out.push(flag << 6 | checksum);
            out.push((window_log - 10) << 3);
            out.extend_from_slice(id);
            out.extend(bytes);
        }
        None => {
            out.push(checksum);
            out.push((window_log - 10) << 3);
            out.extend_from_slice(id);
        }
    }
    out
}

/// Block-by-block state within one frame.
#[derive(Debug)]
struct FrameEncoder {
    matcher: Matcher,
    repeats: [u32; 3],
    /// The tables the decoder holds, which a block may reuse.
    entropy: block::Entropy,
    sequences: Vec<Sequence>,
}

impl FrameEncoder {
    /// A frame's state at its start: a formatted `dictionary`'s repeat
    /// offsets and tables, or the format's initial ones.
    fn new(params: Params, dictionary: Option<&Dictionary>) -> Self {
        let mut entropy = block::Entropy::default();
        let mut repeats = [1, 4, 8];
        if let Some(d) = dictionary {
            repeats = d.repeats;
            if let Some(tables) = &d.entropy {
                entropy.huffman = huffman::Code::from_weights(&tables.weights);
                entropy.fields = tables.fields.clone().map(Some);
            }
        }
        Self {
            matcher: Matcher::new(params),
            repeats,
            entropy,
            sequences: Vec::new(),
        }
    }

    /// Encode `data[start..]` as blocks, the last one ending the frame.
    fn blocks(&mut self, data: &[u8], mut start: usize, out: &mut Vec<u8>) {
        loop {
            let end = (start + MAX_BLOCK).min(data.len());
            let last = end == data.len();
            self.block(data, start, end, last, out);
            if last {
                break;
            }
            start = end;
        }
    }

    /// Encode `data[start..end]` as one block, matching against everything
    /// before it in `data` (within the window).
    fn block(&mut self, data: &[u8], start: usize, end: usize, last: bool, out: &mut Vec<u8>) {
        let input = data.get(start..end).unwrap_or(&[]);
        let header = |kind: u32, size: usize| {
            let v = u32::from(last) | kind << 1 | (size as u32) << 3;
            [v as u8, (v >> 8) as u8, (v >> 16) as u8]
        };
        if let Some((&first, rest)) = input.split_first() {
            if input.len() > 4 && rest.iter().all(|&b| b == first) {
                out.extend_from_slice(&header(1, input.len()));
                out.push(first);
                // The matcher still learns the block, for later matches.
                self.matcher.index(data, end);
                return;
            }
        }
        let saved = self.repeats;
        let saved_entropy = self.entropy.clone();
        let mut sequences = core::mem::take(&mut self.sequences);
        let tail = self
            .matcher
            .sequences(data, start, end, &mut self.repeats, &mut sequences);
        let mut literals = Vec::with_capacity(input.len());
        let mut at = start;
        for s in &sequences {
            literals.extend_from_slice(data.get(at..at + s.literals as usize).unwrap_or(&[]));
            at += s.literals as usize + s.length as usize;
        }
        literals.extend_from_slice(data.get(tail..end).unwrap_or(&[]));
        let body = block::encode(&literals, &sequences, &mut self.entropy);
        self.sequences = sequences;
        if body.len() < input.len() {
            out.extend_from_slice(&header(2, body.len()));
            out.extend_from_slice(&body);
        } else {
            // Stored: the decoder's repeat offsets and tables do not move,
            // so ours must not either.
            self.repeats = saved;
            self.entropy = saved_entropy;
            out.extend_from_slice(&header(0, input.len()));
            out.extend_from_slice(input);
        }
    }
}

/// An incremental Zstandard compressor: input is buffered to whole blocks
/// (128 KiB) and the window of history is kept for matching.
#[derive(Debug)]
pub struct Encoder {
    options: Options,
    window_log: u8,
    /// The history the matcher's tables are sized for; they grow with the
    /// stream, so a short stream never allocates a large window's tables.
    capacity: usize,
    frame: FrameEncoder,
    /// History, then input not yet compressed from `pending`.
    buffer: Vec<u8>,
    pending: usize,
    checksum: Xxh64,
    /// The dictionary's ID, written in the frame header (0: none).
    dictionary_id: u32,
    started: bool,
    finished: bool,
}

impl Encoder {
    /// An encoder with `options`. The frame it writes does not record the
    /// content size, which is unknown until the end.
    #[must_use]
    pub fn new(options: &Options) -> Self {
        Self::build(options, None)
    }

    /// An encoder with `options` and `dictionary`, as
    /// [`compress_with_dictionary`]; the decoder must be given the same
    /// dictionary.
    #[must_use]
    pub fn with_dictionary(options: &Options, dictionary: &Dictionary) -> Self {
        Self::build(options, Some(dictionary))
    }

    fn build(options: &Options, dictionary: Option<&Dictionary>) -> Self {
        let params = options.level.params();
        let capacity = (2 * MAX_BLOCK).min(1 << params.window_log);
        let content = dictionary.map_or(&[][..], |d| d.content.as_slice());
        let mut encoder = Self {
            options: *options,
            window_log: params.window_log,
            capacity,
            frame: FrameEncoder::new(params.for_size(capacity), dictionary),
            // The dictionary's content is history the first block can reach.
            buffer: content.to_vec(),
            pending: content.len(),
            checksum: Xxh64::new(0),
            dictionary_id: dictionary.map_or(0, |d| d.id),
            started: false,
            finished: false,
        };
        encoder.grow(encoder.pending);
        encoder
            .frame
            .matcher
            .index(&encoder.buffer, encoder.pending);
        encoder
    }

    /// Compress `data`, returning whatever output is ready.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after [`Encoder::finish`].
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        if self.finished {
            return Err(Error::usage("zstd", "the frame has already been finished"));
        }
        let mut out = self.start();
        self.checksum.update(data);
        self.buffer.extend_from_slice(data);
        while self.buffer.len() - self.pending > MAX_BLOCK {
            let end = self.pending + MAX_BLOCK;
            self.grow(end);
            self.frame
                .block(&self.buffer, self.pending, end, false, &mut out);
            self.pending = end;
        }
        self.trim();
        Ok(out)
    }

    /// Compress everything pushed so far into a block, so the receiver can
    /// decode all of it now; the frame continues. Each flush ends a block
    /// early, which costs a little compression: a block header, and
    /// matches cut at the boundary. Once the frame header is out, nothing
    /// is written if nothing is pending.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after [`Encoder::finish`].
    pub fn flush(&mut self) -> Result<Vec<u8>> {
        if self.finished {
            return Err(Error::usage("zstd", "the frame has already been finished"));
        }
        let mut out = self.start();
        let end = self.buffer.len();
        if end > self.pending {
            self.grow(end);
            self.frame
                .block(&self.buffer, self.pending, end, false, &mut out);
            self.pending = end;
            self.trim();
        }
        Ok(out)
    }

    /// End the frame and return the rest of the output.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if called twice.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        if self.finished {
            return Err(Error::usage("zstd", "the frame has already been finished"));
        }
        let mut out = self.start();
        let end = self.buffer.len();
        self.grow(end);
        self.frame
            .block(&self.buffer, self.pending, end, true, &mut out);
        self.pending = end;
        if self.options.checksum {
            out.extend_from_slice(&(self.checksum.finish() as u32).to_le_bytes());
        }
        self.finished = true;
        Ok(out)
    }

    fn start(&mut self) -> Vec<u8> {
        if self.started {
            return Vec::new();
        }
        self.started = true;
        frame_header(&self.options, self.window_log, None, self.dictionary_id)
    }

    /// Before coding up to `end`, give the matcher tables big enough for
    /// that much history (doubling, up to the window), re-indexing what it
    /// had.
    fn grow(&mut self, end: usize) {
        let window = 1_usize << self.window_log;
        if end <= self.capacity || self.capacity >= window {
            return;
        }
        while self.capacity < end && self.capacity < window {
            self.capacity *= 2;
        }
        let params = self.options.level.params().for_size(self.capacity);
        self.frame.matcher = Matcher::new(params);
        self.frame.matcher.index(&self.buffer, self.pending);
    }

    /// Drop history beyond the window, rebuilding the matcher's view of it.
    fn trim(&mut self) {
        let window = 1_usize << self.window_log;
        if self.pending > 2 * window + MAX_BLOCK {
            let drop = self.pending - window;
            self.buffer.drain(..drop);
            self.pending -= drop;
            // Positions moved; index the kept window afresh.
            self.frame.matcher = Matcher::new(self.options.level.params().for_size(self.capacity));
            self.frame.matcher.index(&self.buffer, self.pending);
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values"
)]
mod tests {
    use super::*;
    use crate::zstd::decompress;

    fn samples() -> Vec<Vec<u8>> {
        let text = b"Zstandard frames, blocks, literals and sequences; ".repeat(9000);
        let noise: Vec<u8> = (0..300_000_u32)
            .map(|i| ((i.wrapping_mul(2_654_435_761)) >> 24) as u8)
            .collect();
        let mut mixed = noise[..60_000].to_vec();
        mixed.extend_from_slice(&text[..200_000]);
        mixed.extend(vec![0; 140_000]);
        mixed.extend((0..90_000_u32).map(|i| (i % 7) as u8 * 3));
        vec![
            Vec::new(),
            b"a".to_vec(),
            b"abcd".to_vec(),
            vec![9; 1000],
            text,
            noise,
            mixed,
        ]
    }

    #[test]
    fn every_level_round_trips() {
        for data in samples() {
            for level in [1, 2, 3, 4, 5, 7, 10, 14, 18, 19] {
                let packed = compress(&data, Level::new(level).unwrap()).unwrap();
                assert_eq!(
                    decompress(&packed, data.len()).unwrap(),
                    data,
                    "{} bytes, level {level}",
                    data.len()
                );
            }
        }
    }

    #[test]
    fn compressible_data_shrinks() {
        let text = &samples()[4];
        let fast = compress(text, Level::FASTEST).unwrap().len();
        let best = compress(text, Level::BEST).unwrap().len();
        assert!(
            best <= fast && fast < text.len() / 20,
            "level 1 {fast}, level 19 {best}, of {}",
            text.len()
        );
        // Incompressible data is stored, at a few bytes' overhead.
        let noise = &samples()[5];
        assert!(compress(noise, Level::DEFAULT).unwrap().len() <= noise.len() + 32);
    }

    #[test]
    fn small_inputs_get_small_tables() {
        let params = Level::new(22).unwrap().params().for_size(100);
        assert_eq!(
            (params.window_log, params.chain_log, params.hash_log),
            (10, 10, 11)
        );
        let params = Level::new(3).unwrap().params().for_size(5 << 20);
        assert_eq!(
            params.window_log, 21,
            "the level's window when the input is larger"
        );
        // And the frame still decodes, single-segment.
        let data = b"tiny input, tiny tables".to_vec();
        let packed = compress(&data, Level::new(22).unwrap()).unwrap();
        assert_eq!(packed[4] & 0x20, 0x20, "single segment");
        assert_eq!(decompress(&packed, data.len()).unwrap(), data);
    }

    #[test]
    fn options_are_honoured() {
        let data = samples().swap_remove(6);
        let with = compress_with(
            &data,
            &Options {
                checksum: true,
                ..Options::default()
            },
        )
        .unwrap();
        let without = compress_with(
            &data,
            &Options {
                checksum: false,
                ..Options::default()
            },
        )
        .unwrap();
        assert_eq!(with.len(), without.len() + 4);
        assert_eq!(decompress(&without, data.len()).unwrap(), data);
        assert!(Level::new(0).is_err());
        assert!(Level::new(23).is_err());
    }

    #[test]
    fn streaming_round_trips_and_bounds_its_history() {
        let mut data = Vec::new();
        for block in samples() {
            data.extend(block);
        }
        data.extend(data.clone());
        for (level, chunk) in [(1, 1000), (3, 65_536), (9, 300_001)] {
            let mut encoder = Encoder::new(&Options {
                level: Level::new(level).unwrap(),
                checksum: true,
            });
            let mut packed = Vec::new();
            let mut most = 0;
            for piece in data.chunks(chunk) {
                packed.extend(encoder.push(piece).unwrap());
                most = most.max(encoder.buffer.len());
            }
            packed.extend(encoder.finish().unwrap());
            assert_eq!(
                decompress(&packed, data.len()).unwrap(),
                data,
                "level {level}"
            );
            let window = 1 << encoder.window_log;
            assert!(
                most <= 2 * window + 2 * MAX_BLOCK + chunk,
                "held {most} bytes, window {window}"
            );
            assert!(encoder.push(b"x").is_err() && encoder.finish().is_err());
        }
    }

    #[test]
    fn each_flush_is_decodable_as_it_arrives() {
        let data = &samples()[6];
        for level in [1, 3, 9] {
            let mut encoder = Encoder::new(&Options {
                level: Level::new(level).unwrap(),
                checksum: true,
            });
            let mut decoder = crate::zstd::Decoder::new(data.len());
            let mut decoded = Vec::new();
            for (i, piece) in data.chunks(23_456).enumerate() {
                decoded.extend(decoder.push(&encoder.push(piece).unwrap()).unwrap());
                decoded.extend(decoder.push(&encoder.flush().unwrap()).unwrap());
                assert_eq!(decoded.len(), ((i + 1) * 23_456).min(data.len()));
            }
            assert!(encoder.flush().unwrap().is_empty());
            decoded.extend(decoder.push(&encoder.finish().unwrap()).unwrap());
            decoded.extend(decoder.finish().unwrap());
            assert!(decoded == *data, "level {level}");
            assert!(encoder.flush().is_err());
        }
    }

    /// A formatted dictionary built by hand: a Huffman code for `content`,
    /// tables giving every sequence code a share, repeat offsets 1, 4, 8.
    fn formatted(content: &[u8], id: u32) -> Vec<u8> {
        let mut out = crate::zstd::DICTIONARY_MAGIC.to_le_bytes().to_vec();
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(huffman::Code::new(content).unwrap().description());
        for max_symbol in [31, 52, 35] {
            let norm = fse::normalize(&vec![1; max_symbol + 1], 6);
            let mut writer = bits::BitWriter::new();
            fse::write_counts(&mut writer, &norm, 6);
            out.extend(writer.finish_forward());
        }
        for repeat in [1_u32, 4, 8] {
            out.extend_from_slice(&repeat.to_le_bytes());
        }
        out.extend_from_slice(content);
        out
    }

    #[test]
    fn dictionaries_round_trip_and_help() {
        let content =
            b"{\"user\": \"name\", \"active\": true, \"tags\": [\"x\", \"y\"]} ".repeat(40);
        let raw = Dictionary::new(&content).unwrap();
        let shaped = Dictionary::new(&formatted(&content, 0x1234_5678)).unwrap();
        assert_eq!(shaped.id(), 0x1234_5678);
        let record = b"{\"user\": \"other\", \"active\": false, \"tags\": [\"y\"]}";
        for level in [1, 3, 19] {
            let options = Options {
                level: Level::new(level).unwrap(),
                checksum: false,
            };
            let plain = compress_with(record, &options).unwrap().len();
            for dictionary in [&raw, &shaped] {
                let packed = compress_with_dictionary(record, &options, dictionary).unwrap();
                let back = crate::zstd::decompress_with_dictionary(&packed, dictionary, 100);
                assert_eq!(back.unwrap(), record, "level {level}");
                assert!(
                    packed.len() < plain,
                    "level {level}: {} against {plain}",
                    packed.len()
                );
            }
            // The formatted dictionary's frames name it; the raw one's do not.
            let named = compress_with_dictionary(record, &options, &shaped).unwrap();
            assert_eq!(
                crate::zstd::decompress(&named, 100).unwrap_err().kind(),
                crate::ErrorKind::Dictionary
            );
            let other = Dictionary::new(&formatted(&content, 7)).unwrap();
            assert!(crate::zstd::decompress_with_dictionary(&named, &other, 100).is_err());
        }
        // Literals the content's alphabet covers but no match finds: with
        // the formatted dictionary they reuse its Huffman table (treeless),
        // where the raw one's frame must describe a table of its own.
        let mut x = 7_u32;
        let letters: Vec<u8> = (0..600)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                content[(x >> 16) as usize % 60]
            })
            .collect();
        let small_id = Dictionary::new(&formatted(&content, 1)).unwrap();
        let options = Options {
            level: Level::FASTEST,
            checksum: false,
        };
        let with_raw = compress_with_dictionary(&letters, &options, &raw).unwrap();
        let with_tables = compress_with_dictionary(&letters, &options, &small_id).unwrap();
        assert!(
            with_tables.len() + 10 < with_raw.len(),
            "{} against {}",
            with_tables.len(),
            with_raw.len()
        );
        assert_eq!(
            crate::zstd::decompress_with_dictionary(&with_tables, &small_id, 600).unwrap(),
            letters
        );
        // Streamed with the dictionary, across blocks, with flushes.
        let data = samples()[6].clone();
        for dictionary in [&raw, &shaped] {
            let mut encoder = Encoder::with_dictionary(&Options::default(), dictionary);
            let mut packed = Vec::new();
            for piece in data.chunks(77_777) {
                packed.extend(encoder.push(piece).unwrap());
                packed.extend(encoder.flush().unwrap());
            }
            packed.extend(encoder.finish().unwrap());
            let back = crate::zstd::decompress_with_dictionary(&packed, dictionary, data.len());
            assert!(back.unwrap() == data);
        }
    }

    /// The dictionary ID takes the fewest bytes that hold it.
    #[test]
    fn dictionary_ids_are_written_at_their_size() {
        for (id, bytes) in [(0, 0), (1, 1), (255, 1), (256, 2), (65_535, 2), (65_536, 4)] {
            let header = frame_header(&Options::default(), 17, Some(10), id);
            let plain = frame_header(&Options::default(), 17, Some(10), 0);
            assert_eq!(header.len() - plain.len(), bytes, "id {id}");
            assert_eq!(header[4] & 3, [0, 1, 2, 0, 3][bytes], "id {id}");
        }
    }
}
