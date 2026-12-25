//! LZW, in the GIF dialect and the TIFF dialect, which PDF also uses.
//!
//! # One implementation, two dialects
//!
//! GIF (§Appendix F) and TIFF (§Section 13) both use variable-width LZW with a
//! clear code and an end code, and they differ in exactly two ways:
//!
//! - **Bit order.** GIF packs codes least-significant-bit first; TIFF packs
//!   most-significant-bit first.
//! - **When the code width grows.** GIF widens *after* the table reaches
//!   `2^width` entries; TIFF widens one code *early*, a documented quirk of
//!   the original implementation that every conforming decoder must match.
//!
//! PDF (ISO 32000-1 §7.4.4) packs MSB-first like TIFF and names the second
//! difference: its `EarlyChange` parameter is 1 (TIFF's early widening, the
//! default) or 0 (GIF's). [`LzwDecoder::with_early_change`] and
//! [`LzwEncoder::with_early_change`] select it independently of the order.
//!
//! Everything else — the table, the deferred-clear behaviour, the special
//! first code — is identical. Two copies would be two chances to get the
//! table logic wrong, with nothing testing that they agree, so this is one
//! implementation with the differences named as [`BitOrder`].
//!
//! # The KwKwK case
//!
//! LZW's one genuinely subtle case: a code can refer to an entry that is only
//! being defined by this very code. It happens whenever the input contains
//! `KwKwK` — a sequence whose second occurrence begins before its first
//! finished being added. A decoder that looks the code up naively finds
//! nothing and either errors or reads uninitialized memory. It is handled
//! explicitly below, and tested directly, because it is rare enough in small
//! fixtures to escape casual testing and common enough in real images to break
//! immediately in production.

use alloc::{format, vec, vec::Vec};

use crate::copies::{SLACK, WIDE, put_sixteen};
use crate::{Error, Result};

/// Which end of a byte codes are packed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BitOrder {
    /// Least-significant bit first, as GIF packs codes.
    LsbFirst,
    /// Most-significant bit first, as TIFF packs codes.
    ///
    /// TIFF also widens the code one entry early; the two go together in
    /// TIFF and PDF's default, so [`BitOrder`] selects both unless
    /// `with_early_change` says otherwise.
    MsbFirst,
}

impl BitOrder {
    /// Whether this order's usual dialect increases the code width one code
    /// early: TIFF and PDF's default `EarlyChange` 1 do, GIF does not.
    const fn early_change(self) -> bool {
        matches!(self, Self::MsbFirst)
    }
}

/// The largest code width either dialect permits.
const MAX_WIDTH: u32 = 12;

/// The table size at which a decoder moves to the next code width.
///
/// TIFF widens one entry early — a documented quirk of the original
/// implementation that every conforming decoder must reproduce.
const fn widen_at(width: u32, early_change: bool) -> u16 {
    let full = 1_u16 << width;
    if early_change {
        full.saturating_sub(1)
    } else {
        full
    }
}
/// The largest table any dialect can reach.
const MAX_CODES: usize = 1 << MAX_WIDTH;

/// The table size at which an early-change (TIFF, PDF) encoder must clear:
/// one more entry and its decoder would widen past [`MAX_WIDTH`].
const EARLY_CHANGE_LIMIT: usize = MAX_CODES - 2;

/// Reads variable-width codes from a byte stream, packed from the most
/// significant bit first if `MSB`.
///
/// Where a code begins depends on the widths of those before it and not on
/// what they were, so reading one need not wait for the last to be decoded.
#[derive(Debug)]
struct CodeReader<'a, const MSB: bool> {
    data: &'a [u8],
    /// The next bit to read, and how many there are.
    bit: u64,
    bits: u64,
}

impl<'a, const MSB: bool> CodeReader<'a, MSB> {
    const fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            bit: 0,
            bits: data.len() as u64 * 8,
        }
    }

    /// Read one code of `width` bits, or `None` at end of input.
    #[inline(always)]
    fn next(&mut self, width: u32) -> Option<usize> {
        let bit = self.bit;
        if bit + u64::from(width) > self.bits {
            return None;
        }
        self.bit = bit + u64::from(width);
        let rest = self.data.get((bit / 8) as usize..)?;
        let bytes = match rest.first_chunk::<4>() {
            Some(&bytes) => bytes,
            None => last_bytes(rest),
        };
        // Seven bits to skip and twelve to read at most.
        let skip = (bit % 8) as u32;
        let code = if MSB {
            (u32::from_be_bytes(bytes) << skip) >> (32 - width)
        } else {
            (u32::from_le_bytes(bytes) >> skip) & ((1 << width) - 1)
        };
        Some(code as usize)
    }
}

/// Under four bytes, and zeros after them.
#[cold]
fn last_bytes(rest: &[u8]) -> [u8; 4] {
    let mut bytes = [0; 4];
    for (slot, &byte) in bytes.iter_mut().zip(rest) {
        *slot = byte;
    }
    bytes
}

/// Writes variable-width codes to a byte stream.
#[derive(Debug)]
struct CodeWriter {
    out: Vec<u8>,
    bits: u32,
    count: u32,
    order: BitOrder,
}

impl CodeWriter {
    const fn new(order: BitOrder) -> Self {
        Self {
            out: Vec::new(),
            bits: 0,
            count: 0,
            order,
        }
    }

    fn push(&mut self, code: u16, width: u32) {
        match self.order {
            BitOrder::LsbFirst => {
                self.bits |= u32::from(code) << self.count;
                self.count += width;
                while self.count >= 8 {
                    self.out.push((self.bits & 0xFF) as u8);
                    self.bits >>= 8;
                    self.count -= 8;
                }
            }
            BitOrder::MsbFirst => {
                self.bits = (self.bits << width) | u32::from(code);
                self.count += width;
                while self.count >= 8 {
                    let shift = self.count - 8;
                    self.out.push(((self.bits >> shift) & 0xFF) as u8);
                    self.count -= 8;
                    self.bits &= (1_u32 << self.count).wrapping_sub(1);
                }
            }
        }
    }

    /// Flush any partial byte and return the stream.
    fn finish(mut self) -> Vec<u8> {
        if self.count > 0 {
            let byte = match self.order {
                BitOrder::LsbFirst => (self.bits & 0xFF) as u8,
                // Pad with zeroes on the right, which is what both
                // specifications' encoders emit.
                BitOrder::MsbFirst => ((self.bits << (8 - self.count)) & 0xFF) as u8,
            };
            self.out.push(byte);
        }
        self.out
    }
}

/// Decompresses an LZW stream.
#[derive(Debug)]
pub struct LzwDecoder {
    order: BitOrder,
    minimum_width: u32,
    early_change: bool,
}

impl LzwDecoder {
    /// A decoder for `order`, with `minimum_width` bits per initial code.
    ///
    /// GIF carries the minimum width in the image block; TIFF fixes it at 8.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if `minimum_width` is outside 2..=11. A width of 1 has
    /// no room for both the clear and end codes, and 12 leaves none for the
    /// table.
    pub fn new(order: BitOrder, minimum_width: u32) -> Result<Self> {
        if !(2..=11).contains(&minimum_width) {
            return Err(Error::argument(
                "lzw",
                format!("minimum code width {minimum_width} is outside 2..=11"),
            ));
        }
        Ok(Self {
            order,
            minimum_width,
            early_change: order.early_change(),
        })
    }

    /// A decoder for GIF's dialect at `minimum_width`.
    ///
    /// # Errors
    ///
    /// As [`LzwDecoder::new`].
    pub fn gif(minimum_width: u32) -> Result<Self> {
        Self::new(BitOrder::LsbFirst, minimum_width)
    }

    /// A decoder for TIFF's dialect, whose minimum width is always 8.
    #[must_use]
    pub const fn tiff() -> Self {
        Self {
            order: BitOrder::MsbFirst,
            minimum_width: 8,
            early_change: true,
        }
    }

    /// Set whether the code width grows one entry early: PDF's `EarlyChange`
    /// parameter (ISO 32000-1 §7.4.4), `true` for 1 and `false` for 0.
    ///
    /// The default follows the bit order: early for MSB-first (TIFF, and
    /// PDF's default), not for LSB-first (GIF). A PDF stream with
    /// `/EarlyChange 0` decodes with `LzwDecoder::tiff().with_early_change(false)`.
    #[must_use]
    pub const fn with_early_change(mut self, early_change: bool) -> Self {
        self.early_change = early_change;
        self
    }

    /// Decompress `data`, refusing to produce more than `limit` bytes.
    ///
    /// The bound is what makes a decompression bomb a malformed-input error
    /// rather than an allocation the caller has to survive: LZW expands by up
    /// to 4096:1, so a caller states what it is prepared to accept.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] for an invalid code, a stream that ends mid-symbol
    /// without an end code, or output exceeding `limit`.
    pub fn decode(&self, data: &[u8], limit: usize) -> Result<Vec<u8>> {
        match self.order {
            BitOrder::LsbFirst => self.decode_codes::<false>(data, limit),
            BitOrder::MsbFirst => self.decode_codes::<true>(data, limit),
        }
    }

    fn decode_codes<const MSB: bool>(&self, data: &[u8], limit: usize) -> Result<Vec<u8>> {
        // Codes below this are literals. It is *not* 256: GIF derives the
        // minimum width from the palette size, so a 4-colour image has
        // literals 0..=3 and its table starts at code 6. Assuming 256 here
        // decodes small-palette images as gibberish while leaving 8-bit ones
        // perfect, which is exactly the bug that survives casual testing.
        let clear = 1_usize << self.minimum_width;
        let end = clear + 1;
        let mut reader = CodeReader::<MSB>::new(data);
        let mut out = Output::new(data.len(), limit);

        // An entry is the string one code gave and the first byte of what the
        // next gave, which follows it in the output. So the table need only
        // say where in the output each begins, and it ends one byte after the
        // next begins. That is from where the output was at the last clear,
        // and no farther than 2^23: each string is at most a byte longer than
        // the longest before it. Literals, all 0 here, come out as one byte
        // long.
        let mut starts = [0_u32; MAX_CODES + 1];

        // Running out of input without an end code is common enough in real
        // files — many encoders omit it — that treating it as malformed would
        // reject images every other decoder accepts. So the loops end on
        // either an end code or exhausted input, and both are success.
        'cleared: loop {
            let mut width = self.minimum_width + 1;
            let base = out.at;
            // The entry that the last code began and the next will finish.
            let mut open = end + 1;
            match reader.next(width) {
                None => break,
                Some(code) if code == clear => continue,
                Some(code) if code == end => break,
                Some(code) if code < clear => {
                    out.reserve(1)?;
                    out.put([code as u8; WIDE]);
                    out.at += 1;
                }
                Some(code) if code == open => {
                    return Err(Error::malformed(
                        "lzw",
                        "the first code after a clear cannot be a forward reference",
                    ));
                }
                Some(code) => return Err(undefined(code, open)),
            }
            let mut widen = usize::from(widen_at(width, self.early_change));
            while let Some(code) = reader.next(width) {
                if code.wrapping_sub(clear) < 2 {
                    if code == clear {
                        continue 'cleared;
                    }
                    break;
                }
                // Where this code's string will begin is where the open entry
                // ends, but for a byte, and where the next begins.
                if let Some(slot) = starts.get_mut(open + 1) {
                    *slot = (out.at - base) as u32;
                }
                if code > open {
                    return Err(undefined(code, open));
                }
                let (Some(&start), Some(&next)) = (starts.get(code), starts.get(code + 1)) else {
                    return Err(undefined(code, open));
                };
                let length = (next - start) as usize + 1;
                out.reserve(length)?;
                out.copy(
                    base + start as usize,
                    length,
                    (code < clear).then_some(code as u8),
                );
                if code == open {
                    // KwKwK: the entry this very code finishes, so that its
                    // last byte is its own first.
                    out.repeat_first(length);
                }
                out.at += length;
                if open < MAX_CODES {
                    open += 1;
                    if open >= widen && width < MAX_WIDTH {
                        width += 1;
                        widen = usize::from(widen_at(width, self.early_change));
                    }
                }
            }
            break;
        }
        Ok(out.finish())
    }
}

/// The error for a `code` beyond the `open` entries there are.
#[cold]
fn undefined(code: usize, open: usize) -> Error {
    Error::malformed(
        "lzw",
        format!("code {code} is beyond the {open} entries defined so far"),
    )
}

/// The decoder's output, written into bytes already there.
struct Output {
    /// Ends with [`SLACK`] bytes that copies may write past the output.
    bytes: Vec<u8>,
    /// How much has been written.
    at: usize,
    limit: usize,
}

impl Output {
    /// Room for four times the input, and more as it is needed: LZW can
    /// expand so much that a few bytes could claim the whole limit.
    fn new(input: usize, limit: usize) -> Self {
        let room = input.saturating_mul(4).saturating_add(1 << 12).min(limit);
        Self {
            bytes: vec![0; room.saturating_add(SLACK)],
            at: 0,
            limit,
        }
    }

    /// Make sure there is room for `length` more bytes and the slack.
    #[inline(always)]
    fn reserve(&mut self, length: usize) -> Result<()> {
        if length + SLACK > self.bytes.len() - self.at {
            self.grow(length)?;
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self, length: usize) -> Result<()> {
        let need = self.at.saturating_add(length);
        if need > self.limit {
            return Err(Error::limit(
                "lzw",
                format!("stream expands beyond the {} byte limit", self.limit),
            ));
        }
        let room = need.max(self.at.saturating_mul(2)).min(self.limit);
        self.bytes.resize(room.saturating_add(SLACK), 0);
        Ok(())
    }

    #[inline(always)]
    fn put(&mut self, bytes: [u8; WIDE]) {
        put_sixteen(&mut self.bytes, self.at, bytes);
    }

    /// Append `length` bytes copied from `from`, or `literal`.
    #[inline(always)]
    fn copy(&mut self, from: usize, length: usize, literal: Option<u8>) {
        let head = self.bytes.get(from..).and_then(|b| b.first_chunk::<WIDE>());
        let head = head.map_or(0, |&head| u128::from_le_bytes(head));
        // A choice of values, not a branch, which would be hard to predict.
        let head = literal.map_or(head, u128::from);
        self.put(head.to_le_bytes());
        if length > WIDE {
            // They overlap by a byte at most, which `repeat_first` sees to.
            if self.at + length <= self.bytes.len() {
                self.bytes.copy_within(from..from + length, self.at);
            }
        }
    }

    /// Set the last of the next `length` bytes to the first.
    #[inline(always)]
    fn repeat_first(&mut self, length: usize) {
        if let Some([first, .., last]) = self.bytes.get_mut(self.at..self.at + length) {
            *last = *first;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.bytes.truncate(self.at);
        self.bytes
    }
}

/// Compresses to an LZW stream.
#[derive(Debug)]
pub struct LzwEncoder {
    order: BitOrder,
    minimum_width: u32,
    early_change: bool,
}

impl LzwEncoder {
    /// An encoder for `order`, with `minimum_width` bits per initial code.
    ///
    /// # Errors
    ///
    /// As [`LzwDecoder::new`].
    pub fn new(order: BitOrder, minimum_width: u32) -> Result<Self> {
        if !(2..=11).contains(&minimum_width) {
            return Err(Error::argument(
                "lzw",
                format!("minimum code width {minimum_width} is outside 2..=11"),
            ));
        }
        Ok(Self {
            order,
            minimum_width,
            early_change: order.early_change(),
        })
    }

    /// An encoder for GIF's dialect at `minimum_width`.
    ///
    /// # Errors
    ///
    /// As [`LzwDecoder::new`].
    pub fn gif(minimum_width: u32) -> Result<Self> {
        Self::new(BitOrder::LsbFirst, minimum_width)
    }

    /// An encoder for TIFF's dialect.
    #[must_use]
    pub const fn tiff() -> Self {
        Self {
            order: BitOrder::MsbFirst,
            minimum_width: 8,
            early_change: true,
        }
    }

    /// Set whether the code width grows one entry early, as
    /// [`LzwDecoder::with_early_change`]; the decoder must use the same
    /// setting. Without early change the encoder fills all 4096 entries
    /// before it clears, as GIF's does.
    #[must_use]
    pub const fn with_early_change(mut self, early_change: bool) -> Self {
        self.early_change = early_change;
        self
    }

    /// Compress `data`.
    ///
    /// The output always begins with a clear code and ends with an end code,
    /// which every conforming decoder accepts and some require.
    #[must_use]
    pub fn encode(&self, data: &[u8]) -> Vec<u8> {
        let clear = 1_u16 << self.minimum_width;
        let end = clear + 1;
        let mut writer = CodeWriter::new(self.order);
        let mut width = self.minimum_width + 1;

        // The dictionary maps (prefix code, next byte) to a code. A flat map
        // over `prefix * 256 + byte` would be 1 MB; a small hash table of the
        // pairs actually used is far smaller and no slower at these sizes.
        let mut table = Dictionary::new();
        let mut next = end + 1;

        writer.push(clear, width);

        let mut current: Option<u16> = None;
        for &byte in data {
            let combined = match current {
                None => {
                    current = Some(u16::from(byte));
                    continue;
                }
                Some(code) => (code, byte),
            };

            if let Some(found) = table.get(combined) {
                current = Some(found);
                continue;
            }

            // Emit what we had, then define the extended string.
            if let Some(code) = current {
                writer.push(code, width);
            }
            if (next as usize) < MAX_CODES {
                table.insert(combined, next);
                next += 1;
                // Strictly greater, where the decoder uses "at least". The
                // asymmetry is not a choice: a decoder cannot define an entry
                // until it has read the *following* code and knows its first
                // byte, so its table is one behind the encoder's at the moment
                // the width is decided. Using the same comparison on both
                // sides makes an encoder and decoder agree with each other and
                // disagree with the rest of the world — which passes every
                // round-trip test and fails on the first real image.
                if next > widen_at(width, self.early_change) && width < MAX_WIDTH {
                    width += 1;
                }
                // TIFF 6.0 §13: "As soon as we use entry 4094, we write out a
                // (12-bit) ClearCode. (If we wait any longer to write the
                // ClearCode, the decompressor might try to interpret the
                // ClearCode as a 13-bit code.)" With early change, a decoder
                // holding 4095 entries wants a 13th bit. So in that dialect
                // the clear follows the entry that brings `next` to 4094, and
                // the pending byte goes out as a 9-bit code after it — the
                // spec's second option, and what libtiff does. GIF has no
                // early change and lets the encoder fill all 4096 entries.
                if self.early_change && usize::from(next) == EARLY_CHANGE_LIMIT {
                    writer.push(clear, width);
                    table.clear();
                    width = self.minimum_width + 1;
                    next = end + 1;
                }
            } else {
                // The table is full: reset, exactly as the decoder will when
                // it sees the clear code.
                writer.push(clear, width);
                table.clear();
                width = self.minimum_width + 1;
                next = end + 1;
            }
            current = Some(u16::from(byte));
        }

        if let Some(code) = current {
            writer.push(code, width);
            // The decoder defines an entry on reading this last code, as on
            // every code but the first after a clear, and so catches up with
            // the encoder: the one-behind asymmetry above no longer holds for
            // the end code. Widen as the decoder will, with its "at least",
            // as libtiff's `LZWPostEncode` does. The first code after a clear
            // needs no special case: there `next` is far below the boundary.
            if next >= widen_at(width, self.early_change) && width < MAX_WIDTH {
                width += 1;
            }
        }
        writer.push(end, width);
        writer.finish()
    }
}

/// Slots in [`Dictionary`]: a power of two at least twice [`MAX_CODES`], so
/// the table is never more than half full and probes stay short.
const DICTIONARY_SLOTS: usize = 2 * MAX_CODES;

/// A slot no entry occupies. Real keys are at most `0x0FFF_FF`.
const EMPTY: u32 = u32::MAX;

/// The encoder's string table: (prefix code, next byte) → code.
///
/// An open-addressing hash table with linear probing over a fixed array.
/// `HashMap` would need `std`; this needs only `alloc`, and its size is
/// bounded by the code space rather than by the input.
struct Dictionary {
    /// `(key, code)`, with `key == EMPTY` for a free slot.
    slots: Vec<(u32, u16)>,
}

impl Dictionary {
    fn new() -> Self {
        Self {
            slots: vec![(EMPTY, 0); DICTIONARY_SLOTS],
        }
    }

    const fn key((prefix, byte): (u16, u8)) -> u32 {
        ((prefix as u32) << 8) | byte as u32
    }

    /// The first slot to probe for `key`: Fibonacci hashing onto the table.
    const fn home(key: u32) -> usize {
        (key.wrapping_mul(0x9E37_79B1) >> (32 - DICTIONARY_SLOTS.trailing_zeros())) as usize
    }

    fn get(&self, pair: (u16, u8)) -> Option<u16> {
        let key = Self::key(pair);
        let mut index = Self::home(key);
        // Never more than half full, so a free slot ends every probe; the
        // bound only makes that termination evident.
        for _ in 0..DICTIONARY_SLOTS {
            let &(found, code) = self.slots.get(index)?;
            if found == key {
                return Some(code);
            }
            if found == EMPTY {
                return None;
            }
            index = (index + 1) & (DICTIONARY_SLOTS - 1);
        }
        None
    }

    fn insert(&mut self, pair: (u16, u8), code: u16) {
        let key = Self::key(pair);
        let mut index = Self::home(key);
        for _ in 0..DICTIONARY_SLOTS {
            let Some(slot) = self.slots.get_mut(index) else {
                return;
            };
            if slot.0 == EMPTY || slot.0 == key {
                *slot = (key, code);
                return;
            }
            index = (index + 1) & (DICTIONARY_SLOTS - 1);
        }
    }

    fn clear(&mut self) {
        self.slots.fill((EMPTY, 0));
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "tests operate on known-good values and assert shapes directly"
)]
mod tests {
    use super::*;

    fn round_trip(order: BitOrder, width: u32, data: &[u8]) {
        let encoder = LzwEncoder::new(order, width).unwrap();
        let decoder = LzwDecoder::new(order, width).unwrap();
        let compressed = encoder.encode(data);
        let back = decoder
            .decode(&compressed, data.len() * 4 + 1024)
            .unwrap_or_else(|e| panic!("{order:?} width {width}: {e}"));
        assert_eq!(back, data, "{order:?} width {width} did not round-trip");
    }

    /// Strings longer than one wide copy, KwKwK of every length, and output
    /// that outgrows the room first made for it, with the limit just there
    /// and just not.
    #[test]
    fn long_runs_decode_and_stop_at_the_limit() {
        for decoder in [LzwDecoder::tiff(), LzwDecoder::gif(8).unwrap()] {
            let encoder = LzwEncoder::new(decoder.order, 8).unwrap();
            for size in (1..300).chain([4096, 100_000, 3_000_000]) {
                for period in [1, 2, 17] {
                    let data: Vec<u8> = (0..size).map(|i| (i % period) as u8 * 3).collect();
                    let packed = encoder.encode(&data);
                    assert!(decoder.decode(&packed, size).unwrap() == data, "{size}");
                    let error = decoder.decode(&packed, size - 1).unwrap_err();
                    assert_eq!(error.kind(), crate::ErrorKind::LimitExceeded, "{size}");
                }
            }
        }
    }

    /// A full table that is never cleared stays as it is: codes are 12 bits
    /// from there on and no more entries are made.
    #[test]
    fn a_full_table_goes_on_decoding_without_a_clear() {
        let mut writer = CodeWriter::new(BitOrder::LsbFirst);
        let mut plain = Vec::new();
        let (mut width, mut next) = (9, 257_usize);
        for i in 0..6000_usize {
            // No two pairs alike, so no KwKwK either.
            let byte = (i * 7 + i / 256) as u8;
            writer.push(u16::from(byte), width);
            plain.push(byte);
            if next < MAX_CODES {
                next += 1;
                if next >= 1 << width && width < MAX_WIDTH {
                    width += 1;
                }
            }
        }
        // The last entry made: what the code before it gave, and one more.
        writer.push(MAX_CODES as u16 - 1, width);
        // Entry 258 is the first, and begins with code 0.
        let begun = MAX_CODES - 1 - 258;
        plain.extend_from_within(begun..begun + 2);
        let decoder = LzwDecoder::gif(8).unwrap();
        assert!(decoder.decode(&writer.finish(), 1 << 20).unwrap() == plain);
    }

    #[test]
    fn both_dialects_round_trip_everything() {
        let cases: Vec<Vec<u8>> = vec![
            Vec::new(),
            vec![0],
            vec![1, 2, 3],
            vec![7; 1000],
            b"the quick brown fox jumps over the lazy dog. ".repeat(60),
            (0..=255_u8).cycle().take(5000).collect(),
            (0..4000).map(|i| ((i * 37) % 251) as u8).collect(),
        ];
        for order in [BitOrder::LsbFirst, BitOrder::MsbFirst] {
            for data in &cases {
                round_trip(order, 8, data);
            }
        }
    }

    #[test]
    fn every_gif_minimum_width_round_trips() {
        // GIF carries the minimum width per image, derived from the palette
        // size, so every legal width has to work.
        for width in 2..=8_u32 {
            // The alphabet is 2^width, which is 256 at width 8 and therefore
            // does not fit a u8 — compute it wider and narrow the result.
            let alphabet = 1_u16 << width;
            let data: Vec<u8> = (0..3000).map(|i| ((i * 7) % alphabet) as u8).collect();
            round_trip(BitOrder::LsbFirst, width, &data);
        }
    }

    #[test]
    fn the_kwkwk_case_decodes_correctly() {
        // The one genuinely subtle case in LZW: a code referring to the entry
        // this very step defines. It needs input whose second occurrence of a
        // run begins before the first finished being added — a long run of one
        // byte is the shortest way to force it.
        for order in [BitOrder::LsbFirst, BitOrder::MsbFirst] {
            for length in [3_usize, 4, 5, 10, 100, 4000] {
                let data = vec![0xAB_u8; length];
                round_trip(order, 8, &data);
            }
            // The classic textbook case, spelled out.
            round_trip(order, 8, b"ababababab");
            round_trip(order, 8, b"aaaaaaaaaaaaaaaa");
        }
    }

    #[test]
    fn a_stream_longer_than_the_table_resets_cleanly() {
        // Past 4096 entries the encoder must emit a clear and start again, and
        // the decoder must follow it. Random-ish data fills the table fastest.
        for order in [BitOrder::LsbFirst, BitOrder::MsbFirst] {
            let data: Vec<u8> = (0..200_000_u32)
                .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
                .collect();
            round_trip(order, 8, &data);
        }
    }

    #[test]
    fn a_forward_reference_is_an_error_not_a_panic() {
        // A code beyond the table is the classic corrupt-LZW case, and the
        // one that reads uninitialized memory in a careless implementation.
        let decoder = LzwDecoder::gif(8).unwrap();
        // 0x100 is clear at width 9; 0x1FF is far beyond anything defined.
        let mut writer = CodeWriter::new(BitOrder::LsbFirst);
        writer.push(0x100, 9);
        writer.push(0x1FF, 9);
        let stream = writer.finish();
        let error = decoder.decode(&stream, 1 << 20).unwrap_err();
        assert!(error.detail().contains("beyond"), "{error}");
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        // Every LZW stream a codec sees is attacker-controlled.
        let mut seed = 0x1234_5678_u32;
        for order in [BitOrder::LsbFirst, BitOrder::MsbFirst] {
            for width in [2_u32, 8, 11] {
                let decoder = LzwDecoder::new(order, width).unwrap();
                for _ in 0..500 {
                    let len = (seed % 200) as usize + 1;
                    let data: Vec<u8> = (0..len)
                        .map(|_| {
                            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                            (seed >> 16) as u8
                        })
                        .collect();
                    let _ = decoder.decode(&data, 1 << 16);
                }
            }
        }
    }

    #[test]
    fn every_truncation_of_a_valid_stream_is_an_error_or_a_short_read() {
        // Truncation must never panic. It may legitimately produce a partial
        // decode, because a missing end code is tolerated.
        let data = b"the quick brown fox. ".repeat(40);
        let stream = LzwEncoder::gif(8).unwrap().encode(&data);
        let decoder = LzwDecoder::gif(8).unwrap();
        for cut in 0..stream.len() {
            let _ = decoder.decode(&stream[..cut], 1 << 20);
        }
    }

    #[test]
    fn the_output_limit_is_enforced() {
        // LZW expands by up to 4096:1, so the bound is what stands between a
        // 2 KB file and a gigabyte of memory.
        let data = vec![0_u8; 1_000_000];
        let stream = LzwEncoder::gif(8).unwrap().encode(&data);
        assert!(stream.len() < 100_000, "the bomb should be small");
        let error = LzwDecoder::gif(8)
            .unwrap()
            .decode(&stream, 4096)
            .unwrap_err();
        assert!(error.detail().contains("limit"), "{error}");
    }

    #[test]
    fn an_out_of_range_minimum_width_is_rejected() {
        for width in [0_u32, 1, 12, 99] {
            assert!(
                LzwDecoder::new(BitOrder::LsbFirst, width).is_err(),
                "{width}"
            );
            assert!(
                LzwEncoder::new(BitOrder::LsbFirst, width).is_err(),
                "{width}"
            );
        }
    }

    #[test]
    fn a_clear_code_resets_the_table_mid_stream() {
        // Decoders must follow an encoder that clears early, which some do to
        // bound their own memory.
        let mut writer = CodeWriter::new(BitOrder::LsbFirst);
        writer.push(0x100, 9); // clear
        writer.push(b'A'.into(), 9);
        writer.push(b'B'.into(), 9);
        writer.push(0x100, 9); // clear again
        writer.push(b'C'.into(), 9);
        writer.push(0x101, 9); // end
        let stream = writer.finish();
        let out = LzwDecoder::gif(8).unwrap().decode(&stream, 1024).unwrap();
        assert_eq!(out, b"ABC");
    }

    #[test]
    fn the_two_dialects_pack_bits_differently() {
        // If both dialects produced the same bytes, one of them would be
        // wrong, and every round-trip test above would still pass.
        let data = b"hello world, this is a test of bit ordering".repeat(4);
        let lsb = LzwEncoder::new(BitOrder::LsbFirst, 8)
            .unwrap()
            .encode(&data);
        let msb = LzwEncoder::new(BitOrder::MsbFirst, 8)
            .unwrap()
            .encode(&data);
        assert_ne!(lsb, msb, "the two bit orders produced identical streams");
    }

    /// The encoder's table against `BTreeMap` as a model, through the
    /// operations the encoder uses: a full table of 4096 codes, lookups of
    /// pairs present and absent, and a reset.
    #[test]
    fn dictionary_matches_a_map() {
        use alloc::collections::BTreeMap;

        let mut table = Dictionary::new();
        let mut model = BTreeMap::new();
        let mut seed = 0x9E37_79B9_u32;
        for round in 0..3 {
            for code in 0..MAX_CODES as u16 {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let pair = ((seed % MAX_CODES as u32) as u16, (seed >> 12) as u8);
                if model.contains_key(&pair) {
                    continue;
                }
                assert_eq!(table.get(pair), None, "round {round}: absent pair found");
                table.insert(pair, code);
                model.insert(pair, code);
            }
            for (&pair, &code) in &model {
                assert_eq!(table.get(pair), Some(code), "round {round}: {pair:?}");
            }
            // The extreme keys, which must not collide with the empty marker.
            assert_eq!(
                table.get((MAX_CODES as u16 - 1, 0xFF)),
                model.get(&(MAX_CODES as u16 - 1, 0xFF)).copied()
            );
            table.clear();
            model.clear();
            assert_eq!(
                table.get((0, 0)),
                None,
                "round {round}: clear left an entry"
            );
        }
    }

    /// The end code is written at the width the decoder will read it at.
    ///
    /// The decoder defines an entry on the last data code too, so when the
    /// table lands exactly on a width boundary it widens before the end code.
    /// In MSB-first order the extra bit comes first, so an encoder that did
    /// not widen wrote an end code no decoder could read. Found by fuzzing.
    #[test]
    fn end_code_follows_the_last_widening() {
        // Width 2, TIFF order: two codes take the table to 7 entries, where
        // early change widens to 4 bits.
        let encoded = LzwEncoder::new(BitOrder::MsbFirst, 2)
            .unwrap()
            .encode(&[3, 3]);
        assert_eq!(encoded, [0x8D, 0xA8]);
        round_trip(BitOrder::MsbFirst, 2, &[3, 3]);
        round_trip(BitOrder::MsbFirst, 2, &[0, 1]);
    }

    /// Every input up to six symbols at width 2, in both dialects: small
    /// enough to be exhaustive, long enough to cross the first two widenings.
    #[test]
    fn every_short_input_round_trips() {
        for order in [BitOrder::LsbFirst, BitOrder::MsbFirst] {
            for len in 0..=6_u32 {
                for value in 0..4_u32.pow(len) {
                    let data: Vec<u8> = (0..len).map(|i| ((value >> (2 * i)) & 3) as u8).collect();
                    round_trip(order, 2, &data);
                }
            }
        }
    }

    /// Every length to 3000 in TIFF's 8-bit dialect, so the end code lands on
    /// each of the 9-, 10- and 11-bit boundaries for some input.
    #[test]
    fn every_length_round_trips_at_eight_bits() {
        let mut seed = 0x2468_ACE1_u32;
        for len in 0..3000 {
            for alphabet in [2_u32, 256] {
                let data: Vec<u8> = (0..len)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 17;
                        seed ^= seed << 5;
                        (seed % alphabet) as u8
                    })
                    .collect();
                round_trip(BitOrder::MsbFirst, 8, &data);
                round_trip(BitOrder::LsbFirst, 8, &data);
            }
        }
    }

    /// TIFF 6.0 §13: in the early-change dialect the encoder clears as soon
    /// as the table reaches entry 4094, so no code needs a 13th bit.
    #[test]
    fn early_change_clears_at_entry_4094() {
        // Every pair of distinct bytes is new, so each code adds an entry and
        // the table fills after a known number of codes.
        let data: Vec<u8> = (0..20_000_u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        let encoded = LzwEncoder::tiff().encode(&data);
        // Walk the codes as a decoder would and record the table size at
        // every clear after the first.
        let mut reader = CodeReader::<true>::new(&encoded);
        let (mut width, mut next, mut first) = (9_u32, 258_u16, true);
        let mut clears_at = Vec::new();
        while let Some(code) = reader.next(width) {
            match code {
                256 => {
                    if !first || next != 258 {
                        clears_at.push(next);
                    }
                    (width, next, first) = (9, 258, true);
                }
                257 => break,
                _ => {
                    if !first {
                        next += 1;
                    }
                    first = false;
                    if next >= widen_at(width, true) && width < MAX_WIDTH {
                        width += 1;
                    }
                }
            }
        }
        assert!(!clears_at.is_empty(), "the input never filled the table");
        // The decoder has defined one fewer entry than the encoder when the
        // clear arrives, so it sees 4093.
        assert!(
            clears_at.iter().all(|&n| n == 4093),
            "clears at {clears_at:?}"
        );
        round_trip(BitOrder::MsbFirst, 8, &data);
    }

    /// PDF's `EarlyChange` 0: MSB-first codes that widen as late as GIF's.
    /// Every order and setting round-trips, including tables that fill.
    #[test]
    fn early_change_is_independent_of_bit_order() {
        let data: Vec<u8> = (0..20_000_u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        for order in [BitOrder::LsbFirst, BitOrder::MsbFirst] {
            for early in [false, true] {
                for input in [&data[..], b"abababababab", &[]] {
                    let encoded = LzwEncoder::new(order, 8)
                        .unwrap()
                        .with_early_change(early)
                        .encode(input);
                    let decoded = LzwDecoder::new(order, 8)
                        .unwrap()
                        .with_early_change(early)
                        .decode(&encoded, input.len())
                        .unwrap();
                    assert_eq!(decoded, input, "{order:?}, early change {early}");
                }
            }
        }
    }

    /// The setting changes the stream once the table reaches 511 entries,
    /// and a decoder with the other setting cannot read it.
    #[test]
    fn early_change_settings_disagree_past_the_first_widening() {
        let data: Vec<u8> = (0..2_000_u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        let late = LzwEncoder::tiff().with_early_change(false).encode(&data);
        let early = LzwEncoder::tiff().encode(&data);
        assert_ne!(late, early);
        let misread = LzwDecoder::tiff().decode(&late, data.len());
        assert!(misread.map_or(true, |out| out != data));
        let right = LzwDecoder::tiff()
            .with_early_change(false)
            .decode(&late, data.len())
            .unwrap();
        assert_eq!(right, data);
    }

    /// Without early change, nothing clears at entry 4094: the table fills.
    #[test]
    fn late_change_fills_the_table() {
        let data: Vec<u8> = (0..20_000_u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        let encoded = LzwEncoder::tiff().with_early_change(false).encode(&data);
        let mut reader = CodeReader::<true>::new(&encoded);
        let (mut width, mut next, mut first) = (9_u32, 258_u16, true);
        let mut clears_at = Vec::new();
        while let Some(code) = reader.next(width) {
            match code {
                256 => {
                    if !first || next != 258 {
                        clears_at.push(next);
                    }
                    (width, next, first) = (9, 258, true);
                }
                257 => break,
                _ => {
                    if !first && usize::from(next) < MAX_CODES {
                        next += 1;
                    }
                    first = false;
                    if next >= widen_at(width, false) && width < MAX_WIDTH {
                        width += 1;
                    }
                }
            }
        }
        assert!(!clears_at.is_empty(), "the input never filled the table");
        assert!(
            clears_at.iter().all(|&n| usize::from(n) == MAX_CODES),
            "clears at {clears_at:?}"
        );
    }
}
