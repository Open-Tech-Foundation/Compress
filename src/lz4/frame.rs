//! LZ4's frame format (`lz4_Frame_format.md`): what the `lz4` tool writes
//! and reads (`.lz4` files), and what liblz4's `LZ4F_*` functions produce.
//!
//! A frame is a magic number, a descriptor (version, block size, whether
//! blocks are linked, which checksums follow, optionally the content
//! size), then blocks, an end mark and optionally an XXH32 of the content.
//! Decoding also accepts concatenated frames, skippable frames, and the
//! legacy format older `lz4` tools and the Linux kernel write. Frames
//! naming a dictionary are refused as unsupported.
//!
//! ```
//! use otf_compress::lz4::{frame, Level};
//!
//! let packed = frame::compress(b"framed, framed, framed, framed", Level::FAST)?;
//! assert_eq!(frame::decompress(&packed, 1024)?, b"framed, framed, framed, framed");
//! # Ok::<(), otf_compress::Error>(())
//! ```

use alloc::{format, vec::Vec};

use super::{Level, State, compress_bound, decode_block};
use crate::checksum::Xxh32;
use crate::lifecycle::{self, Lifecycle, Stage, Stream};
use crate::{Error, Progress, Result};

const FORMAT: &str = "lz4";

const MAGIC: u32 = 0x184D_2204;
const LEGACY_MAGIC: u32 = 0x184C_2102;
/// Skippable frames: 0x184D2A50 to 0x184D2A5F.
const SKIPPABLE: u32 = 0x184D_2A50;
/// A legacy frame's blocks each decode to at most 8 MiB.
const LEGACY_BLOCK: usize = 8 << 20;
/// History linked blocks can refer to.
const WINDOW: usize = 64 * 1024;

/// The largest data a block may hold, set per frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BlockSize {
    /// 64 KiB.
    Max64KiB,
    /// 256 KiB.
    Max256KiB,
    /// 1 MiB.
    Max1MiB,
    /// 4 MiB, the `lz4` tool's default.
    Max4MiB,
}

impl BlockSize {
    const fn bytes(self) -> usize {
        match self {
            Self::Max64KiB => 64 << 10,
            Self::Max256KiB => 256 << 10,
            Self::Max1MiB => 1 << 20,
            Self::Max4MiB => 4 << 20,
        }
    }

    const fn id(self) -> u8 {
        match self {
            Self::Max64KiB => 4,
            Self::Max256KiB => 5,
            Self::Max1MiB => 6,
            Self::Max4MiB => 7,
        }
    }
}

/// How a frame is written. The default is the `lz4` tool's: level 1,
/// 4 MiB independent blocks, a content checksum and no block checksums;
/// one-shot compression also records the content size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Compression level.
    pub level: Level,
    /// The most data in one block.
    pub block_size: BlockSize,
    /// Blocks that do not refer to earlier ones, so each decodes alone;
    /// linked blocks compress better, especially small ones.
    pub independent_blocks: bool,
    /// An XXH32 of the whole content after the last block.
    pub content_checksum: bool,
    /// An XXH32 of each block as stored.
    pub block_checksum: bool,
    /// Record the content size in the header ([`compress_with`] only; a
    /// streaming encoder does not know it).
    pub content_size: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            level: Level::FAST,
            block_size: BlockSize::Max4MiB,
            independent_blocks: true,
            content_checksum: true,
            block_checksum: false,
            content_size: true,
        }
    }
}

/// Compress `data` into one frame at `level`, with the other options at
/// their defaults.
///
/// # Errors
///
/// Never in practice; the signature matches the other formats'.
pub fn compress(data: &[u8], level: Level) -> Result<Vec<u8>> {
    compress_with(
        data,
        &Options {
            level,
            ..Options::default()
        },
    )
}

/// Compress `data` into one frame with `options`.
///
/// # Errors
///
/// Never in practice; the signature matches the other formats'.
pub fn compress_with(data: &[u8], options: &Options) -> Result<Vec<u8>> {
    let size = options.content_size.then_some(data.len() as u64);
    let mut encoder = Encoder::build(options, size);
    let mut out = encoder.push(data)?;
    out.extend(encoder.finish()?);
    Ok(out)
}

/// Decompress every frame in `data`, producing at most `limit` bytes.
///
/// # Errors
///
/// Returns [`Error`] for an unknown magic number, a malformed or truncated
/// frame, a failed checksum or content size, a frame that names a
/// dictionary, or more than `limit` bytes of output.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut decoder = Decoder::new(limit);
    let mut out = decoder.push(data)?;
    out.extend(decoder.finish()?);
    Ok(out)
}

/// What the decoder is waiting for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expect {
    /// A magic number: the next frame (or the end of the input).
    Magic,
    /// The frame descriptor's first two bytes, then all of it.
    Descriptor,
    /// A block's size field, or the end mark.
    BlockSize,
    /// A block's data and checksum: `size`, whether it is stored.
    Block { size: usize, stored: bool },
    /// The content checksum.
    Checksum,
    /// A skippable frame's size field.
    SkipSize,
    /// Within a legacy frame: a block's size, or another magic number.
    LegacySize,
    /// A legacy block of `size` bytes.
    LegacyBlock { size: usize },
}

/// The current frame's settings.
#[derive(Debug, Clone)]
struct Frame {
    independent: bool,
    block_checksum: bool,
    content_checksum: bool,
    content_size: Option<u64>,
    block_max: usize,
    produced: u64,
    hash: Xxh32,
}

/// An incremental frame decompressor. Between calls it holds at most one
/// block as stored (4 MiB, or 8 MiB in the legacy format), what the block
/// before decoded to, and 64 KiB of history; skippable frames are skipped as
/// they arrive.
#[derive(Debug)]
pub struct Decoder {
    limit: usize,
    produced: usize,
    expect: Expect,
    /// Input gathered for what is expected.
    pending: Vec<u8>,
    /// Bytes still to skip of a skippable frame.
    skipping: usize,
    frame: Option<Frame>,
    /// Recent output, which linked blocks may refer back into.
    window: Vec<u8>,
    /// Index in `window` of the first byte not yet handed out.
    emitted: usize,
    frames: usize,
    life: Lifecycle,
}

impl Decoder {
    /// A decoder that refuses to produce more than `limit` bytes.
    #[must_use]
    pub const fn new(limit: usize) -> Self {
        Self {
            limit,
            produced: 0,
            expect: Expect::Magic,
            pending: Vec::new(),
            skipping: 0,
            frame: None,
            window: Vec::new(),
            emitted: 0,
            frames: 0,
            life: Lifecycle::Open,
        }
    }

    /// Decode `data`, returning the output of every block it completes.
    ///
    /// # Errors
    ///
    /// As [`decompress`]; and after an error, the same error again.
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

    /// End the input: an error if it stops inside a frame, or held none.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if a frame is incomplete or there was no frame, or
    /// after an error.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        lifecycle::finish(self)
    }

    /// How many bytes `expect` needs in `pending` before it can be read.
    fn needed(&self) -> usize {
        match self.expect {
            Expect::Magic | Expect::BlockSize | Expect::Checksum => 4,
            Expect::SkipSize | Expect::LegacySize => 4,
            Expect::Descriptor => match self.pending.first() {
                None => 2,
                Some(&flags) => {
                    3 + if flags & 0x08 != 0 { 8 } else { 0 }
                        + if flags & 0x01 != 0 { 4 } else { 0 }
                }
            },
            Expect::Block { size, .. } => {
                let checked = self.frame.as_ref().is_some_and(|f| f.block_checksum);
                size + if checked { 4 } else { 0 }
            }
            Expect::LegacyBlock { size } => size,
        }
    }

    /// Gather the next piece from `input` and act on it. Returns how much of
    /// `input` that took, and whether it was enough.
    fn piece(&mut self, input: &[u8]) -> Result<(usize, Stage)> {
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
            // A descriptor's length is known only from its first byte.
            let missing = self.needed().saturating_sub(self.pending.len());
            if missing == 0 {
                break;
            }
            let rest = input.get(used..).unwrap_or(&[]);
            let piece = rest.get(..missing).unwrap_or(rest);
            self.pending.extend_from_slice(piece);
            used += piece.len();
            if piece.len() < missing {
                return Ok((used, Stage::Hungry));
            }
        }
        // Out of the way while it is acted on, then back for its allocation.
        let mut piece = core::mem::take(&mut self.pending);
        let result = self.step(&piece);
        piece.clear();
        self.pending = piece;
        result?;
        Ok((used, Stage::Working))
    }

    /// Act on one complete piece for what was expected.
    fn step(&mut self, piece: &[u8]) -> Result<()> {
        let word = || match piece.get(..4) {
            Some(&[a, b, c, d]) => u32::from_le_bytes([a, b, c, d]),
            _ => 0,
        };
        match self.expect {
            Expect::Magic => {
                let magic = word();
                match magic {
                    MAGIC => self.expect = Expect::Descriptor,
                    LEGACY_MAGIC => {
                        self.frames += 1;
                        self.forget(0);
                        self.expect = Expect::LegacySize;
                    }
                    _ if magic & 0xFFFF_FFF0 == SKIPPABLE => self.expect = Expect::SkipSize,
                    _ => {
                        return Err(Error::malformed(
                            FORMAT,
                            format!("{magic:#010x} is not an LZ4 magic number"),
                        ));
                    }
                }
            }
            Expect::SkipSize => {
                self.skipping = word() as usize;
                self.frames += 1;
                self.expect = Expect::Magic;
            }
            Expect::Descriptor => self.descriptor(piece)?,
            Expect::BlockSize => {
                let field = word();
                if field == 0 {
                    self.expect = if self.frame.as_ref().is_some_and(|f| f.content_checksum) {
                        Expect::Checksum
                    } else {
                        self.end_frame(None)?;
                        Expect::Magic
                    };
                    return Ok(());
                }
                let size = (field & 0x7FFF_FFFF) as usize;
                let max = self.frame.as_ref().map_or(0, |f| f.block_max);
                if size > max {
                    return Err(Error::malformed(
                        FORMAT,
                        format!("a block of {size} bytes exceeds the frame's {max} byte blocks"),
                    ));
                }
                self.expect = Expect::Block {
                    size,
                    stored: field & 0x8000_0000 != 0,
                };
            }
            Expect::Block { size, stored } => {
                self.block(piece, size, stored)?;
                self.expect = Expect::BlockSize;
            }
            Expect::Checksum => {
                self.end_frame(Some(word()))?;
                self.expect = Expect::Magic;
            }
            Expect::LegacySize => {
                let size = word();
                if size == MAGIC || size == LEGACY_MAGIC || size & 0xFFFF_FFF0 == SKIPPABLE {
                    // The legacy frame ended; another frame begins.
                    self.expect = Expect::Magic;
                    return self.step(piece);
                }
                let size = size as usize;
                if size == 0 || size > compress_bound(LEGACY_BLOCK) {
                    return Err(Error::malformed(
                        FORMAT,
                        format!("a legacy block of {size} bytes"),
                    ));
                }
                self.expect = Expect::LegacyBlock { size };
            }
            Expect::LegacyBlock { .. } => {
                // The blocks of a legacy frame do not refer to each other.
                self.forget(0);
                let room = self.limit - self.produced;
                let limit = self.limit;
                let block = LEGACY_BLOCK.min(room);
                let result = decode_block(piece, &mut self.window, 0, block, || {
                    if room < LEGACY_BLOCK {
                        Error::limit(
                            FORMAT,
                            format!("the input expands beyond the {limit} byte limit"),
                        )
                    } else {
                        Error::malformed(FORMAT, "a legacy block decodes past 8 MiB")
                    }
                });
                if result.is_err() {
                    // What it had written of the block is not output.
                    self.window.clear();
                }
                result?;
                self.produced += self.window.len();
                self.expect = Expect::LegacySize;
            }
        }
        Ok(())
    }

    /// Read a complete frame descriptor.
    fn descriptor(&mut self, piece: &[u8]) -> Result<()> {
        let Some((&[flags, bd], rest)) = piece.split_first_chunk::<2>() else {
            return Err(Error::truncated(
                FORMAT,
                "the frame descriptor is cut short",
            ));
        };
        if flags >> 6 != 1 {
            return Err(Error::unsupported(
                FORMAT,
                format!("frame version {} (only 1 is defined)", flags >> 6),
            ));
        }
        if flags & 0x02 != 0 || bd & 0x8F != 0 {
            return Err(Error::malformed(
                FORMAT,
                "reserved bits are set in the frame descriptor",
            ));
        }
        if flags & 0x01 != 0 {
            return Err(Error::unsupported(
                FORMAT,
                "the frame needs a dictionary, which this decoder does not take",
            ));
        }
        let block_max = match bd >> 4 {
            4 => BlockSize::Max64KiB,
            5 => BlockSize::Max256KiB,
            6 => BlockSize::Max1MiB,
            7 => BlockSize::Max4MiB,
            other => {
                return Err(Error::malformed(
                    FORMAT,
                    format!("block size code {other} is not defined"),
                ));
            }
        }
        .bytes();
        let content_size = if flags & 0x08 != 0 {
            let Some((&size, _)) = rest.split_first_chunk::<8>() else {
                return Err(Error::truncated(FORMAT, "the content size is cut short"));
            };
            Some(u64::from_le_bytes(size))
        } else {
            None
        };
        let described = piece.get(..piece.len() - 1).unwrap_or(&[]);
        let expected = piece.last().copied().unwrap_or(0);
        if (Xxh32::of(described, 0) >> 8) as u8 != expected {
            return Err(Error::check(
                FORMAT,
                "the frame descriptor's checksum does not match",
            ));
        }
        if let Some(size) = content_size {
            if size > (self.limit - self.produced) as u64 {
                return Err(Error::limit(
                    FORMAT,
                    format!(
                        "the frame states {size} bytes, beyond the {} byte limit",
                        self.limit
                    ),
                ));
            }
        }
        self.frame = Some(Frame {
            independent: flags & 0x20 != 0,
            block_checksum: flags & 0x10 != 0,
            content_checksum: flags & 0x04 != 0,
            content_size,
            block_max,
            produced: 0,
            hash: Xxh32::new(0),
        });
        self.forget(0);
        self.frames += 1;
        self.expect = Expect::BlockSize;
        Ok(())
    }

    /// Decode one block (`piece` is its data, then its checksum if any).
    fn block(&mut self, piece: &[u8], size: usize, stored: bool) -> Result<()> {
        // Keep only what a linked block can refer to.
        let independent = self.frame.as_ref().is_none_or(|f| f.independent);
        self.forget(if independent { 0 } else { WINDOW });
        let Some(frame) = &mut self.frame else {
            return Err(Error::malformed(FORMAT, "a block outside a frame"));
        };
        let (data, check) = piece.split_at(size.min(piece.len()));
        if frame.block_checksum {
            let expected = match check {
                &[a, b, c, d] => u32::from_le_bytes([a, b, c, d]),
                _ => 0,
            };
            if Xxh32::of(data, 0) != expected {
                return Err(Error::check(FORMAT, "a block's checksum does not match"));
            }
        }
        let room = self.limit - self.produced;
        let limit = self.limit;
        let block_max = frame.block_max;
        let start = self.window.len();
        if stored {
            if data.len() > room {
                return Err(Error::limit(
                    FORMAT,
                    format!("the input expands beyond the {limit} byte limit"),
                ));
            }
            self.window.extend_from_slice(data);
        } else {
            let result = decode_block(data, &mut self.window, 0, block_max.min(room), || {
                if room < block_max {
                    Error::limit(
                        FORMAT,
                        format!("the input expands beyond the {limit} byte limit"),
                    )
                } else {
                    Error::malformed(FORMAT, "a block decodes past the frame's block size")
                }
            });
            if result.is_err() {
                // What it had written of the block is not output.
                self.window.truncate(start);
            }
            result?;
        }
        let decoded = self.window.get(start..).unwrap_or(&[]);
        frame.hash.update(decoded);
        frame.produced += decoded.len() as u64;
        self.produced += decoded.len();
        Ok(())
    }

    /// Drop all but the last `keep` bytes of the window. All of it has been
    /// handed out: nothing is decoded while there is output that has not.
    fn forget(&mut self, keep: usize) {
        let drop = self.window.len().saturating_sub(keep);
        self.window.drain(..drop);
        self.emitted = self.window.len();
    }

    /// Check the frame's content size and checksum as it ends.
    fn end_frame(&mut self, checksum: Option<u32>) -> Result<()> {
        let Some(frame) = self.frame.take() else {
            return Ok(());
        };
        if let Some(declared) = frame.content_size {
            if declared != frame.produced {
                return Err(Error::check(
                    FORMAT,
                    format!(
                        "the frame declares {declared} bytes but holds {}",
                        frame.produced
                    ),
                ));
            }
        }
        if let Some(expected) = checksum {
            if frame.hash.finish() != expected {
                return Err(Error::check(FORMAT, "the content checksum does not match"));
            }
        }
        Ok(())
    }
}

impl Stream for Decoder {
    const FORMAT: &'static str = FORMAT;

    fn life(&mut self) -> &mut Lifecycle {
        &mut self.life
    }

    fn held(&self) -> &[u8] {
        self.window.get(self.emitted..).unwrap_or(&[])
    }

    fn release(&mut self, count: usize) {
        self.emitted += count;
    }

    fn advance(&mut self, input: &[u8], _want: usize) -> Result<(usize, Stage)> {
        let mut used = 0;
        loop {
            let (piece, stage) = self.piece(input.get(used..).unwrap_or(&[]))?;
            used += piece;
            // A block at a time, whole: its size is the frame's choice.
            if stage != Stage::Working || !self.held().is_empty() {
                return Ok((used, stage));
            }
        }
    }

    fn end(&mut self) -> Result<()> {
        let at_boundary = self.pending.is_empty()
            && self.skipping == 0
            && matches!(self.expect, Expect::Magic | Expect::LegacySize);
        if !at_boundary {
            return Err(Error::truncated(FORMAT, "the input ends inside a frame"));
        }
        if self.frames == 0 {
            return Err(Error::truncated(FORMAT, "the input holds no frame"));
        }
        Ok(())
    }
}

/// An incremental frame compressor: input is gathered into blocks of the
/// chosen size. It holds one block of input, and for linked blocks up to
/// 128 KiB of history besides.
pub struct Encoder {
    options: Options,
    content_size: Option<u64>,
    state: State,
    /// History (linked blocks only), then the block being gathered.
    buffer: Vec<u8>,
    /// Where the block being gathered starts in `buffer`.
    start: usize,
    hash: Xxh32,
    started: bool,
    finished: bool,
}

impl core::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Encoder")
            .field("options", &self.options)
            .field("buffered", &self.buffer.len())
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl Encoder {
    /// An encoder writing one frame with `options`; the content size is
    /// not recorded, whatever `options.content_size` says.
    #[must_use]
    pub fn new(options: &Options) -> Self {
        Self::build(options, None)
    }

    fn build(options: &Options, content_size: Option<u64>) -> Self {
        Self {
            options: *options,
            content_size,
            state: State::new(options.level, !options.independent_blocks),
            buffer: Vec::new(),
            start: 0,
            hash: Xxh32::new(0),
            started: false,
            finished: false,
        }
    }

    /// Compress `data`, returning every whole block it completes.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after [`Encoder::finish`].
    pub fn push(&mut self, mut data: &[u8]) -> Result<Vec<u8>> {
        let mut out = self.start()?;
        self.hash.update(data);
        let block = self.options.block_size.bytes();
        while !data.is_empty() {
            let have = self.buffer.len() - self.start;
            let n = (block - have).min(data.len());
            self.buffer.extend_from_slice(data.get(..n).unwrap_or(&[]));
            data = data.get(n..).unwrap_or(&[]);
            if self.buffer.len() - self.start == block {
                self.block(&mut out);
            }
        }
        Ok(out)
    }

    /// Write what has been pushed as a block, so a reader can decode it
    /// now.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after [`Encoder::finish`].
    pub fn flush(&mut self) -> Result<Vec<u8>> {
        let mut out = self.start()?;
        self.block(&mut out);
        Ok(out)
    }

    /// End the frame and return the rest of the output.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the frame has already been finished.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        let mut out = self.flush()?;
        out.extend_from_slice(&[0; 4]);
        if self.options.content_checksum {
            out.extend_from_slice(&self.hash.finish().to_le_bytes());
        }
        self.finished = true;
        Ok(out)
    }

    /// The header, the first time any output is asked for.
    fn start(&mut self) -> Result<Vec<u8>> {
        if self.finished {
            return Err(Error::usage(FORMAT, "the frame has already been finished"));
        }
        if self.started {
            return Ok(Vec::new());
        }
        self.started = true;
        let o = &self.options;
        let flag = |set: bool, bit: u8| if set { bit } else { 0 };
        let flags = 0x40
            | flag(o.independent_blocks, 0x20)
            | flag(o.block_checksum, 0x10)
            | flag(self.content_size.is_some(), 0x08)
            | flag(o.content_checksum, 0x04);
        let mut descriptor = alloc::vec![flags, o.block_size.id() << 4];
        if let Some(size) = self.content_size {
            descriptor.extend_from_slice(&size.to_le_bytes());
        }
        let check = (Xxh32::of(&descriptor, 0) >> 8) as u8;
        let mut out = MAGIC.to_le_bytes().to_vec();
        out.extend(descriptor);
        out.push(check);
        Ok(out)
    }

    /// Write the gathered input, if any, as one block: compressed, or
    /// stored if compressing does not make it smaller.
    fn block(&mut self, out: &mut Vec<u8>) {
        let size = self.buffer.len() - self.start;
        if size == 0 {
            return;
        }
        let mut packed = Vec::with_capacity(super::compress_bound(size));
        self.state.compress(&self.buffer, self.start, &mut packed);
        let data = self.buffer.get(self.start..).unwrap_or(&[]);
        let (field, body) = if packed.len() < size {
            (packed.len() as u32, packed.as_slice())
        } else {
            (size as u32 | 0x8000_0000, data)
        };
        out.extend_from_slice(&field.to_le_bytes());
        out.extend_from_slice(body);
        if self.options.block_checksum {
            out.extend_from_slice(&Xxh32::of(body, 0).to_le_bytes());
        }
        if self.options.independent_blocks {
            self.buffer.clear();
            self.start = 0;
        } else {
            // Keep 64 to 128 KiB of history, dropping a multiple of 64 KiB
            // so the compressor's chain ring stays aligned.
            let drop = self.buffer.len().saturating_sub(WINDOW) / WINDOW * WINDOW;
            if drop > 0 {
                self.buffer.drain(..drop);
                self.state.rebase(drop);
            }
            self.start = self.buffer.len();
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
    use crate::ErrorKind;
    use alloc::vec;

    fn corpus() -> Vec<Vec<u8>> {
        crate::lz4::tests::corpus()
    }

    fn every_options() -> Vec<Options> {
        let mut all = Vec::new();
        for level in [1, 3, 9] {
            for block_size in [BlockSize::Max64KiB, BlockSize::Max4MiB] {
                for independent_blocks in [true, false] {
                    for (content_checksum, block_checksum) in [(true, false), (false, true)] {
                        all.push(Options {
                            level: Level::new(level).unwrap(),
                            block_size,
                            independent_blocks,
                            content_checksum,
                            block_checksum,
                            content_size: block_checksum,
                        });
                    }
                }
            }
        }
        all
    }

    #[test]
    fn every_option_round_trips_in_any_chunking() {
        for data in corpus() {
            for options in every_options() {
                let packed = compress_with(&data, &options).unwrap();
                assert!(
                    decompress(&packed, data.len()).unwrap() == data,
                    "{options:?}"
                );
                for size in [1, 6, 7, 4096] {
                    if data.len() > 100_000 && size < 4096 {
                        continue;
                    }
                    let mut decoder = Decoder::new(data.len());
                    let mut out = Vec::new();
                    for piece in packed.chunks(size) {
                        out.extend(decoder.push(piece).unwrap());
                    }
                    out.extend(decoder.finish().unwrap());
                    assert!(out == data, "{options:?}, pieces of {size}");
                }
            }
        }
    }

    /// Linked blocks refer back across block boundaries, so they compress
    /// repetitive input split into small blocks better.
    #[test]
    fn linked_blocks_reach_back_across_blocks() {
        // Incompressible on its own, so only reaching back helps.
        let mut seed = 0x9E37_79B9_u32;
        let unit: Vec<u8> = (0..40_000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect();
        let data = unit.repeat(5);
        let options = Options {
            block_size: BlockSize::Max64KiB,
            ..Options::default()
        };
        let independent = compress_with(&data, &options).unwrap();
        let linked = compress_with(
            &data,
            &Options {
                independent_blocks: false,
                ..options
            },
        )
        .unwrap();
        // Linked: one copy of the unit, the rest matched. Independent:
        // each 64 KiB block repeats what an earlier block already held.
        assert!(
            linked.len() < 42_000 && independent.len() > 80_000,
            "{} linked against {} independent",
            linked.len(),
            independent.len()
        );
        assert!(decompress(&linked, data.len()).unwrap() == data);
    }

    #[test]
    fn the_encoder_streams_and_flushes() {
        let data = &corpus()[11];
        for independent_blocks in [true, false] {
            let options = Options {
                block_size: BlockSize::Max64KiB,
                independent_blocks,
                ..Options::default()
            };
            let mut encoder = Encoder::new(&options);
            let mut decoder = Decoder::new(data.len());
            let mut decoded = Vec::new();
            for (i, piece) in data.chunks(9_999).enumerate() {
                let mut out = encoder.push(piece).unwrap();
                if i % 2 == 0 {
                    out.extend(encoder.flush().unwrap());
                    decoded.extend(decoder.push(&out).unwrap());
                    assert_eq!(decoded.len(), ((i + 1) * 9_999).min(data.len()));
                } else {
                    decoded.extend(decoder.push(&out).unwrap());
                }
            }
            decoded.extend(decoder.push(&encoder.finish().unwrap()).unwrap());
            decoded.extend(decoder.finish().unwrap());
            assert!(decoded == *data);
            assert!(encoder.push(b"x").is_err());
            assert!(encoder.finish().is_err());
        }
    }

    #[test]
    fn concatenated_skippable_and_legacy_frames() {
        let a = compress(b"first frame, first frame", Level::FAST).unwrap();
        let b = compress(b"second", Level::HIGH).unwrap();
        let mut stream = a.clone();
        stream.extend_from_slice(&(SKIPPABLE + 7).to_le_bytes());
        stream.extend_from_slice(&3_u32.to_le_bytes());
        stream.extend_from_slice(b"xyz");
        stream.extend_from_slice(&b);
        // A legacy frame of two blocks, then a modern frame after it.
        stream.extend_from_slice(&LEGACY_MAGIC.to_le_bytes());
        for part in [&b"legacy one, legacy one"[..], b"legacy two"] {
            let block = crate::lz4::compress(part, Level::FAST).unwrap();
            stream.extend_from_slice(&(block.len() as u32).to_le_bytes());
            stream.extend_from_slice(&block);
        }
        stream.extend_from_slice(&a);
        assert_eq!(
            decompress(&stream, 1000).unwrap(),
            b"first frame, first framesecondlegacy one, legacy onelegacy twofirst frame, first frame"
        );
        // A legacy frame may simply end with the input.
        let mut legacy = LEGACY_MAGIC.to_le_bytes().to_vec();
        let block = crate::lz4::compress(b"just legacy", Level::FAST).unwrap();
        legacy.extend_from_slice(&(block.len() as u32).to_le_bytes());
        legacy.extend_from_slice(&block);
        assert_eq!(decompress(&legacy, 100).unwrap(), b"just legacy");
    }

    #[test]
    fn bad_frames_are_errors_of_the_right_kind() {
        let kind = |data: &[u8]| decompress(data, 1 << 20).unwrap_err().kind();
        let good = compress_with(
            b"a frame with a block checksum and a content checksum, repeated, repeated",
            &Options {
                block_checksum: true,
                ..Options::default()
            },
        )
        .unwrap();
        assert_eq!(kind(&[]), ErrorKind::Truncated);
        assert_eq!(kind(&[1, 2, 3, 4]), ErrorKind::Malformed);
        for cut in 1..good.len() {
            assert!(decompress(&good[..cut], 1 << 20).is_err(), "cut at {cut}");
        }
        // The descriptor's checksum, a block's, the content's, the size.
        let mut header = good.clone();
        header[6 + 8] ^= 1;
        assert_eq!(kind(&header), ErrorKind::CheckMismatch);
        let mut block = good.clone();
        block[4 + 2 + 8 + 1 + 4] ^= 1;
        assert_eq!(kind(&block), ErrorKind::CheckMismatch);
        let mut content = good.clone();
        let last = content.len() - 1;
        content[last] ^= 1;
        assert_eq!(kind(&content), ErrorKind::CheckMismatch);
        // Version 2, reserved bits, a dictionary, an undefined block size.
        let frame = |flags: u8, bd: u8| {
            let mut f = MAGIC.to_le_bytes().to_vec();
            f.extend_from_slice(&[flags, bd, (Xxh32::of(&[flags, bd], 0) >> 8) as u8]);
            f.extend_from_slice(&[0; 4]);
            f
        };
        assert_eq!(kind(&frame(0x40, 0xF0)), ErrorKind::Malformed);
        // Bit 5 is block independence, not reserved.
        assert!(decompress(&frame(0x60, 0x70), 10).unwrap().is_empty());
        assert_eq!(kind(&frame(0x80, 0x70)), ErrorKind::Unsupported);
        assert_eq!(kind(&frame(0x42, 0x70)), ErrorKind::Malformed);
        assert_eq!(kind(&frame(0x40, 0x71)), ErrorKind::Malformed);
        assert_eq!(kind(&frame(0x40, 0x30)), ErrorKind::Malformed);
        assert!(decompress(&frame(0x40, 0x70), 10).unwrap().is_empty());
        let mut dict = MAGIC.to_le_bytes().to_vec();
        // Flags, block size, a 4-byte dictionary ID, the header checksum.
        dict.extend_from_slice(&[0x41, 0x70, 1, 2, 3, 4]);
        dict.push((Xxh32::of(&dict[4..10], 0) >> 8) as u8);
        assert_eq!(kind(&dict), ErrorKind::Unsupported);
        // A block larger than the frame's block size.
        let mut big = frame(0x40, 0x40);
        big.truncate(7);
        big.extend_from_slice(&(70_000_u32 | 0x8000_0000).to_le_bytes());
        assert_eq!(kind(&big), ErrorKind::Malformed);
    }

    #[test]
    fn the_declared_size_and_the_limit_hold() {
        let data = vec![9_u8; 100_000];
        let packed = compress(&data, Level::FAST).unwrap();
        assert_eq!(decompress(&packed, 100_000).unwrap(), data);
        // The header states the size, so the limit fails before decoding.
        assert_eq!(
            decompress(&packed, 99_999).unwrap_err().kind(),
            ErrorKind::LimitExceeded
        );
        let unsized_ = compress_with(
            &data,
            &Options {
                content_size: false,
                ..Options::default()
            },
        )
        .unwrap();
        assert_eq!(
            decompress(&unsized_, 99_999).unwrap_err().kind(),
            ErrorKind::LimitExceeded
        );
        // A content size one off is a mismatch.
        let mut wrong = packed.clone();
        wrong[6] = wrong[6].wrapping_add(1);
        let descriptor_end = 6 + 8;
        wrong[descriptor_end] = (Xxh32::of(&wrong[4..descriptor_end], 0) >> 8) as u8;
        assert_eq!(
            decompress(&wrong, 1 << 20).unwrap_err().kind(),
            ErrorKind::CheckMismatch
        );
    }

    #[test]
    fn the_streaming_contract() {
        let packed = compress(&corpus()[6], Level::FAST).unwrap();
        let mut decoder = Decoder::new(10);
        assert!(decoder.push(&[]).unwrap().is_empty());
        let error = decoder.push(&packed).unwrap_err();
        assert_eq!(decoder.push(&packed).unwrap_err(), error);
        assert_eq!(decoder.finish().unwrap_err(), error);
        let mut decoder = Decoder::new(1 << 20);
        decoder.push(&packed).unwrap();
        decoder.finish().unwrap();
        assert_eq!(decoder.push(b"x").unwrap_err().kind(), ErrorKind::Usage);
    }
}
