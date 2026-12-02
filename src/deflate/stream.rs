//! Streaming deflate compression: the one-shot encoder's parse and blocks,
//! run over a sliding buffer, with flushes.

use alloc::{format, vec::Vec};

use super::encode::{
    BLOCK_SYMBOLS, BitWriter, Block, LOOKAHEAD, Level, MAX_STORED, Parser, Token, WINDOW,
    write_block,
};
use crate::{Error, Result};

/// How a [`Encoder::flush`] ends the output so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Flush {
    /// Everything pushed so far becomes decodable, and the output ends on a
    /// byte boundary with an empty stored block (`00 00 FF FF`). Later
    /// matches may still refer back across the flush. zlib's
    /// `Z_SYNC_FLUSH`; what RFC 7692 permessage-deflate ends a message with.
    Sync,
    /// As [`Flush::Sync`], and nothing after the flush refers to anything
    /// before it, so a decoder can start afresh at that point. zlib's
    /// `Z_FULL_FLUSH`; costs compression, since the window starts empty.
    Full,
}

/// Input taken into the buffer at a time, so one large `push` does not
/// make the buffer hold all of it.
const PIECE: usize = 64 * 1024;
/// Drop history from the front of the buffer once this much is droppable,
/// so the cost of rebasing the matcher is spread over many bytes.
const SLIDE: usize = 4 * WINDOW;
/// The most input a block can cover and still be cheapest stored. A block
/// has at most [`BLOCK_SYMBOLS`] symbols, and with the fixed code none costs
/// more than 31 bits (an 8-bit length code, 5 extra bits, a 5-bit distance
/// code and 13 extra bits), so the fixed form costs under 16,385 × 31 + 10 =
/// 507,945 bits. Stored costs 8 bits a byte, which is more past 63,494
/// bytes. So a block's input past this need not be kept: write_block will
/// not choose to store it.
const STORABLE: usize = 64 * 1024;

/// An incremental raw deflate (RFC 1951) compressor.
///
/// With no flushes its output is byte for byte what [`super::compress`]
/// produces for all the input at once. Its memory is fixed, under 1 MiB
/// whatever the input, besides the output each call returns: the window and
/// its hash tables, one block's symbols, at most 64 KiB of the input of the
/// block in progress, and 64 KiB of input not yet parsed.
///
/// ```
/// use otf_compress::deflate::{self, Encoder, Flush, Level};
///
/// let mut encoder = Encoder::new(Level::DEFAULT);
/// let mut packed = encoder.push(b"hello, ")?;
/// packed.extend(encoder.flush(Flush::Sync)?);
/// // Everything so far decodes, without the end of the stream.
/// let mut decoder = deflate::Decoder::new(1024);
/// assert_eq!(decoder.push(&packed)?, b"hello, ");
/// packed.extend(encoder.push(b"world")?);
/// packed.extend(encoder.finish()?);
/// assert_eq!(deflate::decompress(&packed, 1024)?, b"hello, world");
/// # Ok::<(), otf_compress::Error>(())
/// ```
pub struct Encoder {
    level: Level,
    window: usize,
    /// `None` at level 0, which stores.
    parser: Option<Parser>,
    /// History for matching, then input not yet written to a block.
    buffer: Vec<u8>,
    /// Level 0: where in `buffer` the bytes not yet stored start.
    block_start: usize,
    /// Parsed symbols not yet written.
    tokens: Vec<Token>,
    /// The input `tokens` cover, which ends at the parser's position. Its
    /// start may have been dropped from `buffer` once past [`STORABLE`].
    pending: usize,
    writer: BitWriter,
    finished: bool,
}

impl core::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Encoder")
            .field("level", &self.level)
            .field("window", &self.window)
            .field("buffered", &self.buffer.len())
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl Encoder {
    /// An encoder at `level` with the full 32 KiB window.
    #[must_use]
    pub fn new(level: Level) -> Self {
        Self::build(level, WINDOW)
    }

    /// An encoder at `level` whose matches reach back at most
    /// `2^window_bits` bytes, for a decoder that keeps only that much: RFC
    /// 7692's `server_max_window_bits` and `client_max_window_bits`.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if `window_bits` is outside 8..=15.
    pub fn with_window_bits(level: Level, window_bits: u8) -> Result<Self> {
        if !(8..=15).contains(&window_bits) {
            return Err(Error::argument(
                "deflate",
                format!("window of {window_bits} bits is outside 8..=15"),
            ));
        }
        Ok(Self::build(level, 1 << window_bits))
    }

    fn build(level: Level, window: usize) -> Self {
        Self {
            level,
            window,
            parser: (level != Level::NONE).then(|| Parser::new(level, window)),
            buffer: Vec::new(),
            block_start: 0,
            tokens: Vec::new(),
            pending: 0,
            writer: BitWriter::default(),
            finished: false,
        }
    }

    /// Compress `data`, returning whatever output is ready. Up to a block's
    /// worth of input may be held back until later calls.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after [`Encoder::finish`].
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        self.check_open()?;
        for piece in data.chunks(PIECE) {
            self.buffer.extend_from_slice(piece);
            self.compress(false)?;
            self.slide();
        }
        Ok(self.take())
    }

    /// Make everything pushed so far decodable, as `mode` says, and return
    /// the output; the stream continues.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after [`Encoder::finish`].
    pub fn flush(&mut self, mode: Flush) -> Result<Vec<u8>> {
        self.check_open()?;
        self.compress(true)?;
        if let Some(at) = self.parser.as_ref().map(|p| p.at) {
            if !self.tokens.is_empty() {
                let count = self.tokens.len();
                self.block(at, count, false)?;
            }
        } else if self.block_start < self.buffer.len() {
            let rest = self.buffer.get(self.block_start..).unwrap_or(&[]);
            store(&mut self.writer, rest, false);
            self.block_start = self.buffer.len();
        }
        // Then an empty stored block, non-final, which ends byte-aligned.
        self.writer.write(0, 3);
        self.writer.align();
        self.writer.out.extend_from_slice(&[0, 0, 0xFF, 0xFF]);
        if mode == Flush::Full {
            self.buffer.clear();
            self.block_start = 0;
            self.pending = 0;
            self.parser = (self.level != Level::NONE).then(|| Parser::new(self.level, self.window));
        }
        Ok(self.take())
    }

    /// End the stream and return the rest of the output.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the stream has already been finished.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        self.check_open()?;
        self.compress(true)?;
        // What is left goes out as the last block, empty or not.
        match self.parser.as_ref().map(|p| p.at) {
            Some(at) => {
                let count = self.tokens.len();
                self.block(at, count, true)?;
            }
            None => {
                let rest = self.buffer.get(self.block_start..).unwrap_or(&[]);
                store(&mut self.writer, rest, true);
                self.block_start = self.buffer.len();
            }
        }
        self.writer.align();
        self.finished = true;
        Ok(self.take())
    }

    fn check_open(&self) -> Result<()> {
        if self.finished {
            return Err(Error::usage(
                "deflate",
                "the stream has already been finished",
            ));
        }
        Ok(())
    }

    /// Write every block known not to be the last. A block is known not
    /// to be the last when more input follows it, so the last is held back
    /// for `finish` to mark final, exactly as the one-shot encoder marks it.
    /// When `all`, the parse runs to the end of the buffer instead of
    /// stopping short of it by the lookahead; at most one block's worth is
    /// then left pending, for the caller to write.
    fn compress(&mut self, all: bool) -> Result<()> {
        let Some(mut parser) = self.parser.take() else {
            while self.buffer.len() - self.block_start > MAX_STORED {
                let at = self.block_start;
                let block = self.buffer.get(at..at + MAX_STORED).unwrap_or(&[]);
                store(&mut self.writer, block, false);
                self.block_start += MAX_STORED;
            }
            return Ok(());
        };
        let end = if all {
            self.buffer.len()
        } else {
            self.buffer.len().saturating_sub(LOOKAHEAD)
        };
        let result = loop {
            let from = parser.at;
            parser.run(&self.buffer, end, &mut self.tokens, BLOCK_SYMBOLS + 1);
            self.pending += parser.at - from;
            if self.tokens.len() <= BLOCK_SYMBOLS {
                break Ok(());
            }
            if let Err(e) = self.block(parser.at, BLOCK_SYMBOLS, false) {
                break Err(e);
            }
        };
        self.parser = Some(parser);
        result
    }

    /// Write the first `count` pending symbols as a block; `at` is the
    /// parser's position, where the pending input ends.
    fn block(&mut self, at: usize, count: usize, last: bool) -> Result<()> {
        let tokens = self.tokens.get(..count).unwrap_or(&[]);
        let covered: usize = tokens.iter().map(|t| t.covers()).sum();
        // Empty when the block's input was dropped as too long to store.
        let bytes = at
            .checked_sub(self.pending)
            .and_then(|start| self.buffer.get(start..start + covered))
            .unwrap_or(&[]);
        write_block(
            &mut self.writer,
            &Block {
                tokens,
                bytes,
                last,
            },
        )?;
        self.pending -= covered;
        self.tokens.drain(..count);
        Ok(())
    }

    /// Drop history no longer needed from the front of the buffer: what is
    /// behind the window, and the pending input once it is too long to
    /// store. What a block left pending after a full one covers is the last
    /// parse step's, at most 513 bytes, inside the window, so it is kept.
    fn slide(&mut self) {
        let keep_from = match &self.parser {
            None => self.block_start,
            Some(parser) => {
                let behind = parser.at.saturating_sub(WINDOW);
                match parser.at.checked_sub(self.pending) {
                    Some(start) if self.pending <= STORABLE => start.min(behind),
                    _ => behind,
                }
            }
        };
        // A multiple of the window, so the matcher's ring stays aligned.
        let by = keep_from / WINDOW * WINDOW;
        if by < SLIDE {
            return;
        }
        self.buffer.drain(..by);
        match &mut self.parser {
            Some(parser) => parser.rebase(by),
            None => self.block_start -= by,
        }
    }

    /// The whole bytes written so far; a partial byte stays in the writer.
    fn take(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.writer.out)
    }
}

/// Write `data` as stored blocks of at most 65,535 bytes, the last marked
/// final if `last`; an empty `data` still makes one block.
fn store(writer: &mut BitWriter, data: &[u8], last: bool) {
    let mut chunks = data.chunks(MAX_STORED).peekable();
    if data.is_empty() {
        writer.write(u32::from(last), 1);
        writer.write(0, 2);
        writer.align();
        writer.out.extend_from_slice(&[0, 0, 0xFF, 0xFF]);
    }
    while let Some(chunk) = chunks.next() {
        writer.write(u32::from(last && chunks.peek().is_none()), 1);
        writer.write(0, 2);
        writer.align();
        let len = chunk.len() as u16;
        writer.out.extend_from_slice(&len.to_le_bytes());
        writer.out.extend_from_slice(&(!len).to_le_bytes());
        writer.out.extend_from_slice(chunk);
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
    use crate::deflate::{Decoder, compress, decompress};
    use alloc::vec;

    /// Inputs that cross every boundary the encoder has: stored blocks,
    /// 16K-symbol blocks, the lookahead, and several slides of the buffer.
    fn corpus() -> Vec<Vec<u8>> {
        let mut seed = 0x1234_5678_u32;
        let mut noise = |len: usize, alphabet: u32| -> Vec<u8> {
            (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    (seed % alphabet) as u8
                })
                .collect()
        };
        let text = b"It was the best of times, it was the worst of times. ".repeat(8_000);
        let mut mixed = noise(150_000, 256);
        mixed.extend_from_slice(&text[..150_000]);
        mixed.extend(noise(150_000, 3));
        vec![
            Vec::new(),
            b"a".to_vec(),
            b"abcabcabcabcabc".to_vec(),
            vec![0; 600_000],
            text,
            noise(100_000, 256),
            noise(80_000, 4),
            mixed,
        ]
    }

    /// Split points from a small generator: lengths of 0, 1, a few bytes,
    /// and runs past the piece size.
    fn splits(len: usize, seed: u32) -> Vec<usize> {
        let mut state = seed | 1;
        let mut at = 0;
        let mut cuts = vec![0];
        while at < len {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let step = match state % 5 {
                0 => 0,
                1 => 1,
                2 => (state >> 8) as usize % 100,
                3 => (state >> 8) as usize % 5_000,
                _ => (state >> 8) as usize % 200_000,
            };
            at = (at + step).min(len);
            cuts.push(at);
        }
        cuts
    }

    fn stream(data: &[u8], level: Level, seed: u32) -> Vec<u8> {
        let mut encoder = Encoder::new(level);
        let mut out = Vec::new();
        for pair in splits(data.len(), seed).windows(2) {
            out.extend(encoder.push(&data[pair[0]..pair[1]]).unwrap());
        }
        out.extend(encoder.finish().unwrap());
        out
    }

    #[test]
    fn without_flushes_a_stream_equals_one_shot_at_every_level() {
        for data in corpus() {
            // Every level on the smaller inputs; on the large ones, stored,
            // greedy, lazy and the deepest search, to keep debug runs short.
            let levels: &[u8] = if data.len() > 200_000 {
                &[0, 1, 4, 9]
            } else {
                &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]
            };
            for &level in levels {
                let level = Level::new(level).unwrap();
                let expected = compress(&data, level).unwrap();
                // A second split where it is cheap: levels 0 and 1.
                let seeds: &[u32] = if level.get() <= 1 { &[1, 2] } else { &[1] };
                for &seed in seeds {
                    assert!(
                        stream(&data, level, seed) == expected,
                        "{} bytes at {level:?}, split {seed}",
                        data.len()
                    );
                }
            }
        }
    }

    #[test]
    fn whole_input_in_one_push_equals_one_shot() {
        for data in corpus() {
            for level in [Level::NONE, Level::FAST, Level::DEFAULT] {
                let mut encoder = Encoder::new(level);
                let mut out = encoder.push(&data).unwrap();
                out.extend(encoder.finish().unwrap());
                assert!(out == compress(&data, level).unwrap(), "{level:?}");
            }
        }
    }

    /// After a sync flush, a decoder given only the output so far returns
    /// every byte pushed so far.
    #[test]
    fn a_sync_flush_makes_everything_so_far_decodable() {
        let data = &corpus()[7];
        for level in [Level::NONE, Level::FAST, Level::DEFAULT, Level::BEST] {
            let mut encoder = Encoder::new(level);
            let mut decoder = Decoder::new(data.len());
            let mut decoded = Vec::new();
            for pair in splits(data.len(), 3).windows(2) {
                let piece = &data[pair[0]..pair[1]];
                let mut out = encoder.push(piece).unwrap();
                let flushed = encoder.flush(Flush::Sync).unwrap();
                assert!(flushed.ends_with(&[0, 0, 0xFF, 0xFF]), "{level:?}");
                out.extend(flushed);
                decoded.extend(decoder.push(&out).unwrap());
                assert_eq!(decoded.len(), pair[1], "{level:?}: short after a flush");
            }
            decoded.extend(decoder.push(&encoder.finish().unwrap()).unwrap());
            decoded.extend(decoder.finish().unwrap());
            assert!(decoded == *data, "{level:?}");
        }
    }

    /// After a full flush, what follows decodes on its own.
    #[test]
    fn a_full_flush_lets_decoding_restart_there() {
        let data = &corpus()[4];
        let (head, tail) = data.split_at(250_000);
        for level in [Level::NONE, Level::FAST, Level::DEFAULT, Level::BEST] {
            let mut encoder = Encoder::new(level);
            let mut first = encoder.push(head).unwrap();
            first.extend(encoder.flush(Flush::Full).unwrap());
            let mut second = encoder.push(tail).unwrap();
            second.extend(encoder.finish().unwrap());
            assert_eq!(decompress(&second, tail.len()).unwrap(), tail, "{level:?}");
            let mut whole = first;
            whole.extend(second);
            assert!(decompress(&whole, data.len()).unwrap() == *data);
        }
    }

    #[test]
    fn flushes_with_nothing_pushed_are_harmless() {
        let mut encoder = Encoder::new(Level::DEFAULT);
        let mut out = encoder.flush(Flush::Sync).unwrap();
        out.extend(encoder.flush(Flush::Full).unwrap());
        out.extend(encoder.flush(Flush::Sync).unwrap());
        out.extend(encoder.push(b"after").unwrap());
        out.extend(encoder.finish().unwrap());
        assert_eq!(decompress(&out, 100).unwrap(), b"after");

        let mut encoder = Encoder::new(Level::DEFAULT);
        let mut out = encoder.push(b"before").unwrap();
        out.extend(encoder.flush(Flush::Sync).unwrap());
        out.extend(encoder.finish().unwrap());
        assert_eq!(decompress(&out, 100).unwrap(), b"before");
    }

    /// With a window of 2^n, every match reaches back less than 2^n bytes.
    #[test]
    fn matches_stay_inside_a_limited_window() {
        // Repeats at distances far beyond the smallest windows.
        let mut data = Vec::new();
        for i in 0..2_000_u32 {
            data.extend_from_slice(format!("record {:05} ", i % 700).as_bytes());
        }
        for bits in 8..=15_u8 {
            let mut parser = Parser::new(Level::BEST, 1 << bits);
            let mut tokens = Vec::new();
            parser.run(&data, data.len(), &mut tokens, usize::MAX);
            let farthest = tokens
                .iter()
                .filter_map(|t| match *t {
                    Token::Match { distance, .. } => Some(usize::from(distance)),
                    Token::Literal(_) => None,
                })
                .max()
                .unwrap();
            assert!(farthest < 1 << bits, "{bits} bits: distance {farthest}");

            let mut encoder = Encoder::with_window_bits(Level::BEST, bits).unwrap();
            let mut out = encoder.push(&data).unwrap();
            out.extend(encoder.finish().unwrap());
            assert!(decompress(&out, data.len()).unwrap() == data);
        }
        assert!(Encoder::with_window_bits(Level::BEST, 7).is_err());
        assert!(Encoder::with_window_bits(Level::BEST, 16).is_err());
    }

    #[test]
    fn calls_after_finish_are_errors() {
        let mut encoder = Encoder::new(Level::DEFAULT);
        encoder.push(b"x").unwrap();
        encoder.finish().unwrap();
        for result in [
            encoder.push(b"y"),
            encoder.push(b""),
            encoder.flush(Flush::Sync),
            encoder.finish(),
        ] {
            assert_eq!(result.unwrap_err().kind(), crate::ErrorKind::Usage);
        }
    }

    /// The buffer holds the window, a block's input and a piece, not the
    /// stream: here 16 MiB goes through, in pushes of 1 MiB.
    #[test]
    fn memory_is_bounded() {
        let chunk: Vec<u8> = (0..1_u32 << 20)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 27) as u8)
            .collect();
        for level in [Level::NONE, Level::FAST, Level::BEST] {
            let mut encoder = Encoder::new(level);
            let mut most = 0;
            for _ in 0..16 {
                encoder.push(&chunk).unwrap();
                most = most.max(encoder.buffer.capacity());
            }
            // Window, slide slack, a piece, and the bytes of one block of
            // literals (16K) or matches: well under 1 MiB on this input.
            assert!(most < 1 << 20, "{level:?}: buffer grew to {most}");
        }
    }
}
