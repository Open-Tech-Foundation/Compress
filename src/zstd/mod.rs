//! Zstandard (RFC 8878), written here from the RFC (P1: Meta's reference is
//! C, and the pure-Rust implementations are community projects).
//!
//! Decoding covers the whole format: every block and literals type, FSE and
//! Huffman tables with their repeat modes, the content checksum, multiple and
//! skippable frames, and dictionaries, raw or formatted (§5).
//!
//! Encoding ([`compress`], [`compress_with`], [`Encoder`]) uses hash-chain
//! LZ77 with repeat offsets and lazy matching, Huffman-coded literals, and
//! FSE-coded sequences with per-block choice of predefined, RLE or custom
//! tables; blocks that do not shrink are stored. It does not write
//! dictionaries or long-distance matching.
//!
//! ```
//! # fn main() -> Result<(), otf_compress::Error> {
//! use otf_compress::zstd;
//!
//! // `printf 'hello hello hello' | zstd -c`
//! let packed = [
//!     0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x58, 0x65, 0x00, 0x00, 0x30, 0x68, 0x65, 0x6c, 0x6c,
//!     0x6f, 0x20, 0x01, 0x00, 0x31, 0x4a, 0x11, 0xa2, 0xed, 0x1e, 0x0c,
//! ];
//! assert_eq!(zstd::decompress(&packed, 1024)?, b"hello hello hello");
//! # Ok(())
//! # }
//! ```

mod bits;
mod encode;
mod fse;
mod huffman;
mod sequences;

use alloc::{format, vec::Vec};

pub use encode::{Encoder, Level, Options, compress, compress_with, compress_with_dictionary};

use crate::checksum::Xxh64;
use crate::copies::{SLACK, grown};
use crate::lifecycle::{self, Lifecycle, Stage, Stream};
use crate::{Error, Progress, Result};
use huffman::Table as HuffmanTable;
use sequences::{Failure, Field, Output, Tables};

/// A Zstandard frame's magic number (§3.1.1).
const MAGIC: u32 = 0xFD2F_B528;
/// Skippable frames use `0x184D2A50` to `0x184D2A5F` (§3.1.2).
const SKIPPABLE: u32 = 0x184D_2A50;
/// A formatted dictionary's magic number (§5).
const DICTIONARY_MAGIC: u32 = 0xEC30_A437;
/// The largest block, compressed or not (§3.1.1.2.3).
const MAX_BLOCK: usize = 128 * 1024;
/// The repeat offsets every frame starts with (§3.1.1.5).
const INITIAL_REPEATS: [u32; 3] = [1, 4, 8];

fn le(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .rev()
        .fold(0, |value, &b| value << 8 | u64::from(b))
}

/// A decoding dictionary (§5): raw content, or a formatted dictionary with
/// its own entropy tables and repeat offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dictionary {
    id: u32,
    content: Vec<u8>,
    huffman: Option<HuffmanTable>,
    tables: Tables,
    repeats: [u32; 3],
    /// A formatted dictionary's tables as an encoder uses them.
    entropy: Option<Entropy>,
}

/// A formatted dictionary's entropy tables in the form an encoder codes
/// with: Huffman weights, and each sequence field's normalized counts and
/// accuracy log (literal lengths, offsets, match lengths).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entropy {
    pub(crate) weights: Vec<u8>,
    pub(crate) fields: [(Vec<i16>, u8); 3],
}

impl Dictionary {
    /// Parse `bytes`: a formatted dictionary if they begin with its magic
    /// number, otherwise raw content.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] of kind [`ErrorKind::Dictionary`](crate::ErrorKind)
    /// for a malformed formatted dictionary.
    pub fn new(bytes: &[u8]) -> Result<Self> {
        Self::parse(bytes)
            .map_err(|e| Error::dictionary("zstd", format!("in the dictionary: {}", e.detail())))
    }

    fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 8 || le(bytes.get(..4).unwrap_or(&[])) != u64::from(DICTIONARY_MAGIC) {
            return Ok(Self {
                id: 0,
                content: bytes.to_vec(),
                huffman: None,
                tables: Tables::default(),
                repeats: INITIAL_REPEATS,
                entropy: None,
            });
        }
        let truncated = || Error::malformed("zstd", "a dictionary is truncated");
        let id = le(bytes.get(4..8).ok_or_else(truncated)?) as u32;
        let mut rest = bytes.get(8..).ok_or_else(truncated)?;
        let (huffman, used) = HuffmanTable::read(rest)?;
        rest = rest.get(used..).ok_or_else(truncated)?;
        let (offset_counts, offset_log, used) = fse::read_counts(rest, 31, 8)?;
        let offsets = fse::Table::build(&offset_counts, offset_log)?;
        rest = rest.get(used..).ok_or_else(truncated)?;
        let (match_counts, match_log, used) = fse::read_counts(rest, 52, 9)?;
        let matches = fse::Table::build(&match_counts, match_log)?;
        rest = rest.get(used..).ok_or_else(truncated)?;
        let (literal_counts, literal_log, used) = fse::read_counts(rest, 35, 9)?;
        let literals = fse::Table::build(&literal_counts, literal_log)?;
        rest = rest.get(used..).ok_or_else(truncated)?;
        let (repeat_bytes, content) = rest.split_at_checked(12).ok_or_else(truncated)?;
        let mut repeats = [0_u32; 3];
        for (slot, bytes) in repeats.iter_mut().zip(repeat_bytes.chunks_exact(4)) {
            *slot = le(bytes) as u32;
            if *slot == 0 || *slot as usize > content.len() {
                return Err(Error::malformed(
                    "zstd",
                    "a dictionary repeat offset is out of range",
                ));
            }
        }
        let entropy = Entropy {
            weights: huffman.weights.clone(),
            fields: [
                (literal_counts, literal_log),
                (offset_counts, offset_log),
                (match_counts, match_log),
            ],
        };
        Ok(Self {
            id,
            content: content.to_vec(),
            entropy: Some(entropy),
            huffman: Some(huffman),
            tables: Tables {
                literals: Some(sequences::Table::new(&literals, Field::Literals)),
                offsets: Some(sequences::Table::new(&offsets, Field::Offsets)),
                matches: Some(sequences::Table::new(&matches, Field::Matches)),
            },
            repeats,
        })
    }

    /// The dictionary's ID: 0 for raw content.
    #[must_use]
    pub const fn id(&self) -> u32 {
        self.id
    }
}

/// Decompress every frame of `data`, producing at most `limit` bytes.
///
/// # Errors
///
/// Returns [`Error`] for a malformed or truncated frame, a checksum or
/// content-size mismatch, a frame that needs a dictionary, or output beyond
/// `limit`.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    Decoder::new(limit).decode_whole(data)
}

/// As [`decompress`], with a dictionary.
///
/// # Errors
///
/// As [`decompress`], and for a frame naming a different dictionary.
pub fn decompress_with_dictionary(
    data: &[u8],
    dictionary: &Dictionary,
    limit: usize,
) -> Result<Vec<u8>> {
    Decoder::with_dictionary(dictionary.clone(), limit).decode_whole(data)
}

/// Per-frame state.
#[derive(Debug)]
struct Frame {
    window: u64,
    block_max: usize,
    content_size: Option<u64>,
    checksum: Option<Xxh64>,
    /// Whether the last block has been decoded.
    ended: bool,
    /// Index in `Decoder::history` where this frame's output begins.
    start: usize,
    /// Output of this frame dropped from history; while 0, the dictionary
    /// is still reachable behind it.
    dropped: u64,
    /// Output of this frame so far.
    size: u64,
    huffman: Option<HuffmanTable>,
    tables: Tables,
    repeats: [u32; 3],
    use_dictionary: bool,
}

/// Which fields follow a frame header's descriptor byte (§3.1.1.1.1).
struct FrameLayout {
    /// The content is a single segment: there is no window size field.
    single: bool,
    id_size: usize,
    content_size_size: usize,
}

impl FrameLayout {
    const fn new(descriptor: u8) -> Self {
        let single = descriptor & 0x20 != 0;
        Self {
            single,
            id_size: match descriptor & 3 {
                3 => 4,
                size => size as usize,
            },
            content_size_size: match descriptor >> 6 {
                0 => single as usize,
                flag => 1 << flag,
            },
        }
    }

    /// The whole header's length, the magic number included.
    const fn length(&self) -> usize {
        5 + !self.single as usize + self.id_size + self.content_size_size
    }
}

/// An incremental Zstandard decompressor.
///
/// It buffers one block of input at a time (at most 128 KiB) and keeps the
/// frame's window of output (at most the window size, and never more than
/// the output limit), so memory does not grow with the length of the output.
#[derive(Debug)]
pub struct Decoder {
    life: Lifecycle,
    /// The unit being gathered: a header, a block or a checksum.
    input: Vec<u8>,
    frame: Option<Frame>,
    /// Bytes of a skippable frame still to skip.
    skipping: usize,
    dictionary: Option<Dictionary>,
    history: Vec<u8>,
    /// Index in `history` of the first byte not yet handed out.
    emitted: usize,
    produced: usize,
    limit: usize,
    frames: usize,
    /// One-shot mode, if there is all the input at once: how much of it is
    /// left. Every frame's output then stays in `history`, to be returned
    /// as it is rather than copied out block by block.
    whole: Option<usize>,
    /// The block's literals, kept to reuse the allocation.
    literals: Vec<u8>,
}

impl Decoder {
    /// A decompressor that will produce at most `limit` bytes in total.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            life: Lifecycle::default(),
            input: Vec::new(),
            frame: None,
            skipping: 0,
            dictionary: None,
            history: Vec::new(),
            emitted: 0,
            produced: 0,
            limit,
            frames: 0,
            whole: None,
            literals: Vec::new(),
        }
    }

    /// A decompressor that uses `dictionary` for every frame.
    #[must_use]
    pub fn with_dictionary(dictionary: Dictionary, limit: usize) -> Self {
        Self {
            dictionary: Some(dictionary),
            ..Self::new(limit)
        }
    }

    /// Supply more compressed bytes and return whatever they decoded to.
    ///
    /// An empty `data` returns nothing. After an error, every call returns
    /// that error again; after [`Self::finish`], more input is an error.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] for malformed input, output beyond the
    /// limit, input after `finish`, or an earlier error.
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        lifecycle::push(self, data)
    }

    /// Decode from `input` into `output`, stopping when it is full: see
    /// [`Progress`].
    ///
    /// # Errors
    ///
    /// As [`Self::push`], once the output before the error has been handed
    /// over.
    pub fn decode_into(&mut self, input: &[u8], output: &mut [u8]) -> Result<Progress> {
        lifecycle::decode_into(self, input, output)
    }

    /// Declare the input over and return the last of the output. Calling it
    /// again returns nothing.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if the input ended early or was invalid, or
    /// for an earlier error.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        lifecycle::finish(self)
    }

    /// Decode all of `data` at once.
    fn decode_whole(mut self, data: &[u8]) -> Result<Vec<u8>> {
        let mut at = 0;
        loop {
            let rest = data.get(at..).unwrap_or(&[]);
            self.whole = Some(rest.len());
            let (used, stage) = self.unit(rest)?;
            at += used;
            if stage == Stage::Hungry {
                break;
            }
        }
        self.end()?;
        Ok(self.history)
    }

    /// How long the next unit is, as far as the part of it gathered so far
    /// can tell.
    fn needed(&self) -> Result<usize> {
        let input = &self.input;
        let Some(frame) = &self.frame else {
            let Some(magic) = input.get(..4) else {
                return Ok(4);
            };
            let magic = le(magic) as u32;
            if magic & 0xFFFF_FFF0 == SKIPPABLE {
                return Ok(8);
            }
            return Ok(match input.get(4) {
                _ if magic != MAGIC => 4,
                // Enough to refuse one with its reserved bit set.
                None => 5,
                Some(&descriptor) if descriptor & 0x08 != 0 => 5,
                Some(&descriptor) => FrameLayout::new(descriptor).length(),
            });
        };
        if frame.ended {
            return Ok(4);
        }
        let Some(header) = input.get(..3) else {
            return Ok(3);
        };
        let header = le(header) as u32;
        let size = (header >> 3) as usize;
        if size > frame.block_max {
            return Err(block_too_large(size, frame.block_max));
        }
        Ok(match header >> 1 & 3 {
            1 => 4,
            3 => return Err(Error::malformed("zstd", "a block has the reserved type")),
            _ => 3 + size,
        })
    }

    /// Gather the next unit from `input` and act on it. Returns how much of
    /// `input` that took, and whether it was enough.
    fn unit(&mut self, input: &[u8]) -> Result<(usize, Stage)> {
        if self.skipping > 0 {
            let used = self.skipping.min(input.len());
            self.skipping -= used;
            let stage = if used > 0 {
                Stage::Working
            } else {
                Stage::Hungry
            };
            return Ok((used, stage));
        }
        let mut used = 0;
        loop {
            // What is needed can grow as what says so is gathered.
            let missing = self.needed()?.saturating_sub(self.input.len());
            if missing == 0 {
                break;
            }
            let rest = input.get(used..).unwrap_or(&[]);
            let piece = rest.get(..missing).unwrap_or(rest);
            self.input.extend_from_slice(piece);
            used += piece.len();
            if piece.len() < missing {
                return Ok((used, Stage::Hungry));
            }
        }
        // Out of the way while it is acted on, then back for its allocation.
        let mut unit = core::mem::take(&mut self.input);
        let result = self.step(&unit);
        unit.clear();
        self.input = unit;
        result?;
        Ok((used, Stage::Working))
    }

    /// Act on a whole unit.
    fn step(&mut self, unit: &[u8]) -> Result<()> {
        let Some(frame) = &mut self.frame else {
            return self.frame_header(unit);
        };
        if frame.ended {
            // Only the checksum can remain.
            if let Some(hasher) = &frame.checksum {
                let actual = hasher.finish() as u32;
                let declared = le(unit) as u32;
                if actual != declared {
                    return Err(Error::check(
                        "zstd",
                        format!(
                            "checksum mismatch: frame declares {declared:#010x}, content is {actual:#010x}"
                        ),
                    ));
                }
            }
            return self.end_frame();
        }
        let (header, body) = unit.split_at_checked(3).unwrap_or((&[], &[]));
        let header = le(header) as u32;
        let size = (header >> 3) as usize;
        let before = self.history.len();
        match header >> 1 & 3 {
            0 => {
                self.check_room(size)?;
                self.make_room(size);
                self.history.extend_from_slice(body);
            }
            1 => {
                self.check_room(size)?;
                self.make_room(size);
                let byte = body.first().copied().unwrap_or(0);
                self.history.resize(before + size, byte);
            }
            _ => {
                if let Err(error) = self.compressed_block(body) {
                    // What it had written of the block is not output.
                    self.history.truncate(before);
                    return Err(error);
                }
            }
        }
        self.after_block(before, header & 1 == 1)
    }

    /// Act on a frame's header, or a skippable frame's.
    fn frame_header(&mut self, header: &[u8]) -> Result<()> {
        let magic = le(header.get(..4).unwrap_or(&[])) as u32;
        if magic & 0xFFFF_FFF0 == SKIPPABLE {
            self.skipping = le(header.get(4..8).unwrap_or(&[])) as usize;
            self.frames += 1;
            return Ok(());
        }
        if magic != MAGIC {
            let what = if self.frames == 0 {
                "the input"
            } else {
                "data after the last frame"
            };
            return Err(Error::malformed(
                "zstd",
                format!("{what} is not a Zstandard frame"),
            ));
        }
        let descriptor = header.get(4).copied().unwrap_or(0);
        if descriptor & 0x08 != 0 {
            return Err(Error::malformed(
                "zstd",
                "a frame header's reserved bit is set",
            ));
        }
        let has_checksum = descriptor & 0x04 != 0;
        let FrameLayout {
            single,
            id_size,
            content_size_size,
        } = FrameLayout::new(descriptor);
        let mut pos = 5;
        let mut window = 0_u64;
        if !single {
            let byte = header.get(5).copied().unwrap_or(0);
            let log = 10 + u32::from(byte >> 3);
            let base = 1_u64 << log;
            window = base + (base / 8) * u64::from(byte & 7);
            pos += 1;
        }
        let id = le(header.get(pos..pos + id_size).unwrap_or(&[])) as u32;
        pos += id_size;
        let content_size = (content_size_size > 0).then(|| {
            let value = le(header.get(pos..pos + content_size_size).unwrap_or(&[]));
            if content_size_size == 2 {
                value + 256
            } else {
                value
            }
        });
        if single {
            window = content_size.unwrap_or(0);
        }
        if let Some(size) = content_size {
            if size > (self.limit - self.produced) as u64 {
                return Err(over_limit(self.limit));
            }
        }
        let use_dictionary = match (&self.dictionary, id) {
            (_, 0) => self.dictionary.is_some(),
            (Some(dictionary), id) if dictionary.id == id => true,
            (Some(dictionary), id) => {
                return Err(Error::dictionary(
                    "zstd",
                    format!(
                        "the frame needs dictionary {id}, but dictionary {} was given",
                        dictionary.id
                    ),
                ));
            }
            (None, id) => {
                return Err(Error::dictionary(
                    "zstd",
                    format!("the frame needs dictionary {id}"),
                ));
            }
        };
        let (huffman, tables, repeats) = match (&self.dictionary, use_dictionary) {
            (Some(d), true) => (d.huffman.clone(), d.tables.clone(), d.repeats),
            _ => (None, Tables::default(), INITIAL_REPEATS),
        };
        if self.whole.is_none() {
            // Earlier frames are out of reach; drop what has been handed out,
            // and keep what has not until `take` collects it.
            self.history.drain(..self.emitted);
            self.emitted = 0;
        } else if let (Some(size), Some(left)) = (content_size, self.whole) {
            // All at once rather than by doubling, but no more than so much
            // input is likely to need: the header may not be telling the
            // truth. The limit was checked above.
            let likely = left.saturating_mul(64);
            let size = usize::try_from(size).unwrap_or(usize::MAX).min(likely);
            self.history.reserve(size.saturating_add(MAX_BLOCK + SLACK));
        }
        self.frame = Some(Frame {
            window,
            block_max: window.min(MAX_BLOCK as u64) as usize,
            content_size,
            checksum: has_checksum.then(|| Xxh64::new(0)),
            ended: false,
            start: self.history.len(),
            dropped: 0,
            size: 0,
            huffman,
            tables,
            repeats,
            use_dictionary,
        });
        Ok(())
    }

    /// Have room for `more` bytes in the history. Streaming, it can come to
    /// the window, two blocks before it is trimmed and the next one.
    fn make_room(&mut self, more: usize) {
        let least = self.history.len() + more;
        let (Some(frame), None) = (&self.frame, self.whole) else {
            return;
        };
        if self.history.capacity() < least {
            let window = frame.window.min(self.limit as u64) as usize;
            let most = frame.start + window + 3 * MAX_BLOCK + 2 * SLACK;
            let target = grown(self.history.len(), least, most);
            self.history.reserve_exact(target - self.history.len());
        }
    }

    /// Account for a decoded block: limits, checksum, history trimming.
    fn after_block(&mut self, before: usize, last: bool) -> Result<()> {
        let Some(frame) = &mut self.frame else {
            return Ok(());
        };
        let new = self.history.get(before..).unwrap_or(&[]);
        if new.len() > frame.block_max {
            return Err(Error::malformed(
                "zstd",
                "a block decodes to more than its maximum size",
            ));
        }
        if let Some(hasher) = &mut frame.checksum {
            hasher.update(new);
        }
        frame.size += new.len() as u64;
        self.produced += new.len();
        if self.produced > self.limit {
            return Err(over_limit(self.limit));
        }
        if self.whole.is_none() {
            // Keep the window, which back-references can still reach, and
            // let older output go once it has been handed out.
            let keep = frame.window.min(self.limit as u64) as usize;
            let held = self.history.len() - frame.start;
            if held > keep + 2 * MAX_BLOCK {
                let drop = (held - keep).min(self.emitted - frame.start);
                self.history.drain(frame.start..frame.start + drop);
                self.emitted -= drop;
                frame.dropped += drop as u64;
            }
        }
        if last {
            frame.ended = true;
            if frame.checksum.is_none() {
                self.end_frame()?;
            }
        }
        Ok(())
    }

    fn end_frame(&mut self) -> Result<()> {
        if let Some(frame) = self.frame.take() {
            if let Some(declared) = frame.content_size {
                if declared != frame.size {
                    return Err(Error::check(
                        "zstd",
                        format!(
                            "the frame declares {declared} bytes but holds {}",
                            frame.size
                        ),
                    ));
                }
            }
        }
        self.frames += 1;
        Ok(())
    }

    /// Fail early if `more` bytes would pass the output limit.
    fn check_room(&self, more: usize) -> Result<()> {
        if self.produced + more > self.limit {
            return Err(over_limit(self.limit));
        }
        Ok(())
    }

    /// Decode a compressed block (§3.1.1.3) onto the history.
    fn compressed_block(&mut self, block: &[u8]) -> Result<()> {
        let most = self.frame.as_ref().map_or(0, |f| f.block_max);
        self.make_room(most.min(self.limit - self.produced) + SLACK);
        let Some(frame) = &mut self.frame else {
            return Ok(());
        };
        let mut literals = core::mem::take(&mut self.literals);
        literals.clear();
        let used = literals_section(block, frame, &mut literals)?;
        let rest = block.get(used..).unwrap_or(&[]);
        literals.resize(literals.len() + SLACK, 0);
        let (count, stream) = sequences::header(rest, &mut frame.tables)?;
        let dictionary: &[u8] = match (&self.dictionary, frame.use_dictionary) {
            // Out of reach once any of the frame has been dropped.
            (Some(d), true) if frame.dropped == 0 => &d.content,
            _ => &[],
        };
        let at = self.history.len();
        let room = (self.limit - self.produced).min(frame.block_max);
        self.history.resize(at + room + SLACK, 0);
        let output = Output {
            out: &mut self.history,
            at,
            room,
            start: frame.start,
            dictionary,
        };
        let end = sequences::execute(
            count,
            stream,
            &frame.tables,
            &mut frame.repeats,
            &literals,
            output,
        );
        let end = match end {
            Ok(end) => end,
            Err(Failure::Other(error)) => return Err(error),
            Err(Failure::Room) if room < frame.block_max => return Err(over_limit(self.limit)),
            Err(Failure::Room) => {
                return Err(Error::malformed(
                    "zstd",
                    "a block decodes to more than its maximum size",
                ));
            }
        };
        self.history.truncate(end);
        self.literals = literals;
        Ok(())
    }
}

impl Stream for Decoder {
    const FORMAT: &'static str = "zstd";

    fn life(&mut self) -> &mut Lifecycle {
        &mut self.life
    }

    fn held(&self) -> &[u8] {
        self.history.get(self.emitted..).unwrap_or(&[])
    }

    fn release(&mut self, count: usize) {
        self.emitted += count;
    }

    fn advance(&mut self, input: &[u8], _want: usize) -> Result<(usize, Stage)> {
        let mut used = 0;
        loop {
            let (unit, stage) = self.unit(input.get(used..).unwrap_or(&[]))?;
            used += unit;
            // A block at a time: they are at most 128 KiB.
            if stage != Stage::Working || !self.held().is_empty() {
                return Ok((used, stage));
            }
        }
    }

    fn end(&mut self) -> Result<()> {
        if self.frame.is_some() || self.skipping > 0 || !self.input.is_empty() {
            return Err(Error::truncated("zstd", "the input ends inside a frame"));
        }
        if self.frames == 0 {
            return Err(Error::truncated("zstd", "the input holds no frame"));
        }
        Ok(())
    }
}

/// Decode a block's literals section (§3.1.1.3.1); returns its size.
fn literals_section(block: &[u8], frame: &mut Frame, out: &mut Vec<u8>) -> Result<usize> {
    let truncated = || Error::malformed("zstd", "a literals section is truncated");
    let &first = block.first().ok_or_else(truncated)?;
    let kind = first & 3;
    let format = first >> 2 & 3;
    let byte = |i: usize| block.get(i).map(|&b| usize::from(b)).ok_or_else(truncated);
    match kind {
        0 | 1 => {
            let (size, header) = match format {
                0 | 2 => (usize::from(first >> 3), 1),
                1 => (usize::from(first >> 4) + (byte(1)? << 4), 2),
                _ => (
                    usize::from(first >> 4) + (byte(1)? << 4) + (byte(2)? << 12),
                    3,
                ),
            };
            if size > frame.block_max {
                return Err(Error::malformed(
                    "zstd",
                    "a literals section exceeds the block size",
                ));
            }
            if kind == 0 {
                let run = block.get(header..header + size).ok_or_else(truncated)?;
                out.extend_from_slice(run);
                Ok(header + size)
            } else {
                out.resize(size, byte(header)? as u8);
                Ok(header + 1)
            }
        }
        _ => {
            let (header, bits) = match format {
                0 | 1 => (3, 10),
                2 => (4, 14),
                _ => (5, 18),
            };
            let value = le(block.get(..header).ok_or_else(truncated)?);
            let mask = (1_u64 << bits) - 1;
            let size = (value >> 4 & mask) as usize;
            let compressed = (value >> (4 + bits) & mask) as usize;
            if size > frame.block_max {
                return Err(Error::malformed(
                    "zstd",
                    "a literals section exceeds the block size",
                ));
            }
            let mut data = block
                .get(header..header + compressed)
                .ok_or_else(truncated)?;
            if kind == 2 {
                let (table, used) = HuffmanTable::read(data)?;
                data = data.get(used..).ok_or_else(truncated)?;
                frame.huffman = Some(table);
            }
            let Some(table) = &frame.huffman else {
                return Err(Error::malformed(
                    "zstd",
                    "treeless literals, but there is no previous Huffman table",
                ));
            };
            table.decode(data, format != 0, size, out)?;
            Ok(header + compressed)
        }
    }
}

fn block_too_large(size: usize, max: usize) -> Error {
    Error::malformed(
        "zstd",
        format!("a block of {size} bytes exceeds the maximum {max}"),
    )
}

fn over_limit(limit: usize) -> Error {
    Error::limit(
        "zstd",
        format!("the data expands beyond the {limit} byte limit"),
    )
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values and assert shapes directly"
)]
mod tests {
    use super::*;
    use alloc::borrow::ToOwned;
    use alloc::vec;

    /// `printf 'hello hello hello' | zstd -c`: a compressed block with a
    /// content checksum.
    const HELLO: [u8; 25] = [
        0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x58, 0x65, 0x00, 0x00, 0x30, 0x68, 0x65, 0x6c, 0x6c, 0x6f,
        0x20, 0x01, 0x00, 0x31, 0x4a, 0x11, 0xa2, 0xed, 0x1e, 0x0c,
    ];
    const HELLO_PLAIN: &[u8] = b"hello hello hello";

    fn streamed(data: &[u8], chunk: usize, limit: usize) -> Result<Vec<u8>> {
        let mut decoder = Decoder::new(limit);
        let mut out = Vec::new();
        for piece in data.chunks(chunk.max(1)) {
            out.extend(decoder.push(piece)?);
        }
        out.extend(decoder.finish()?);
        Ok(out)
    }

    #[test]
    fn a_reference_frame_decodes_in_any_chunking() {
        assert_eq!(decompress(&HELLO, 17).unwrap(), HELLO_PLAIN);
        for chunk in 1..=HELLO.len() {
            assert_eq!(
                streamed(&HELLO, chunk, 17).unwrap(),
                HELLO_PLAIN,
                "chunk {chunk}"
            );
        }
    }

    /// Regression: a push that ended one frame and began the next lost the
    /// first frame's output in streaming mode.
    #[test]
    fn frames_concatenate_in_one_push() {
        let three = [HELLO, HELLO, HELLO].concat();
        let expected = HELLO_PLAIN.repeat(3);
        assert_eq!(decompress(&three, 51).unwrap(), expected);
        assert_eq!(streamed(&three, three.len(), 51).unwrap(), expected);
        assert_eq!(streamed(&three, 30, 51).unwrap(), expected);
    }

    #[test]
    fn skippable_frames_are_skipped() {
        let mut data = vec![0x50, 0x2A, 0x4D, 0x18, 2, 0, 0, 0, 0xAA, 0xBB];
        data.extend_from_slice(&HELLO);
        data.extend_from_slice(&[0x5F, 0x2A, 0x4D, 0x18, 0, 0, 0, 0]);
        assert_eq!(decompress(&data, 17).unwrap(), HELLO_PLAIN);
        assert_eq!(streamed(&data, 3, 17).unwrap(), HELLO_PLAIN);
        // Skippable frames alone are a valid, empty input.
        assert_eq!(decompress(&data[..10], 0).unwrap(), b"");
    }

    #[test]
    fn every_truncation_is_an_error() {
        for len in 0..HELLO.len() {
            assert!(
                decompress(&HELLO[..len], 100).is_err(),
                "truncated to {len}"
            );
            assert!(
                streamed(&HELLO[..len], 4, 100).is_err(),
                "truncated to {len}, streamed"
            );
        }
    }

    #[test]
    fn corruption_is_detected() {
        let flip = |at: usize, bit: u8| {
            let mut bad = HELLO;
            bad[at] ^= bit;
            decompress(&bad, 1000).unwrap_err().detail().to_owned()
        };
        assert!(flip(0, 1).contains("not a Zstandard frame"));
        assert!(flip(4, 0x08).contains("reserved bit"));
        assert!(flip(24, 1).contains("checksum mismatch"));
        // The block header is 0x65: last, type 2 (compressed). Setting bit 1
        // makes type 3, which is reserved.
        assert!(flip(6, 0x02).contains("reserved type"));
        let mut trailing = HELLO.to_vec();
        trailing.push(0);
        assert!(decompress(&trailing, 100).is_err());
        assert!(
            decompress(&[], 100)
                .unwrap_err()
                .detail()
                .contains("no frame")
        );
    }

    #[test]
    fn the_declared_size_is_checked() {
        // Single-segment frame, raw block of 3, declaring 4 bytes.
        let frame = [
            0x28, 0xb5, 0x2f, 0xfd, 0x20, 4, 0x19, 0, 0, b'a', b'b', b'c',
        ];
        assert!(
            decompress(&frame, 100)
                .unwrap_err()
                .detail()
                .contains("declares 4")
        );
        let ok = [
            0x28, 0xb5, 0x2f, 0xfd, 0x20, 3, 0x19, 0, 0, b'a', b'b', b'c',
        ];
        assert_eq!(decompress(&ok, 100).unwrap(), b"abc");
        // A raw block larger than the window (here 3) is refused.
        let big = [
            0x28, 0xb5, 0x2f, 0xfd, 0x20, 3, 0x21, 0, 0, b'a', b'b', b'c', b'd',
        ];
        assert!(decompress(&big, 100).is_err());
    }

    #[test]
    fn the_limit_holds_exactly() {
        assert!(
            decompress(&HELLO, 16)
                .unwrap_err()
                .detail()
                .contains("limit")
        );
        assert!(streamed(&HELLO, 5, 16).is_err());
        // An RLE block of 100,000: refused against a smaller limit before any
        // output is made.
        let rle = [0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x58, 0x03, 0x35, 0x0c, b'z'];
        assert!(decompress(&rle, 99_999).is_err());
        assert_eq!(decompress(&rle, 100_000).unwrap(), vec![b'z'; 100_000]);
    }

    #[test]
    fn dictionaries_must_match() {
        // A frame naming dictionary 7 (1-byte ID), with a raw block.
        let frame = [0x28, 0xb5, 0x2f, 0xfd, 0x21, 7, 2, 0x11, 0, 0, b'h', b'i'];
        assert!(
            decompress(&frame, 10)
                .unwrap_err()
                .detail()
                .contains("needs dictionary 7")
        );
        let raw = Dictionary::new(b"some raw content").unwrap();
        assert_eq!(raw.id(), 0);
        assert!(
            decompress_with_dictionary(&frame, &raw, 10)
                .unwrap_err()
                .detail()
                .contains("dictionary 0 was given")
        );
        // Formatted, but truncated after its magic and ID.
        assert!(Dictionary::new(&[0x37, 0xa4, 0x30, 0xec, 7, 0, 0, 0]).is_err());
    }

    /// Streaming memory: the decoder holds at most one block of input beyond
    /// the push, and the window (bounded by the limit) plus three blocks of
    /// history, however long the stream.
    #[test]
    fn streaming_memory_is_bounded() {
        let data: Vec<u8> = (0..4_000_000_u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 25) as u8)
            .collect();
        let packed = compress(&data, Level::FASTEST).unwrap();
        let window = 1 << 19;
        for chunk in [1_000, 300_000] {
            let mut decoder = Decoder::new(data.len());
            let mut total = 0;
            for piece in packed.chunks(chunk) {
                total += decoder.push(piece).unwrap().len();
                assert!(
                    decoder.input.len() <= MAX_BLOCK + 3,
                    "{} input bytes held",
                    decoder.input.len()
                );
                assert!(
                    decoder.history.len() <= window + 3 * MAX_BLOCK,
                    "{} history bytes",
                    decoder.history.len()
                );
            }
            total += decoder.finish().unwrap().len();
            assert_eq!(total, data.len());
        }
        // A window larger than the limit costs no more than the limit.
        let mut decoder = Decoder::new(300_000);
        let small = compress(&data[..300_000], Level::FASTEST).unwrap();
        for piece in small.chunks(10_000) {
            decoder.push(piece).unwrap();
            assert!(decoder.history.len() <= 300_000 + 3 * MAX_BLOCK);
        }
    }
}
