//! gzip (RFC 1952): one or more members, each a header, a deflate stream, and
//! a CRC-32 and length trailer.
//!
//! Decoding reads every member and verifies every trailer; the output is the
//! members' contents concatenated, as `gzip -d` produces. Bytes after the
//! last member that do not begin another member are an error, not ignored:
//! a gzip file is a series of members and nothing else (§2.2).
//!
//! ```
//! use otf_compress::{deflate::Level, gzip};
//!
//! let packed = gzip::compress(b"hello hello hello", Level::DEFAULT)?;
//! assert_eq!(gzip::decompress(&packed, 1024)?, b"hello hello hello");
//! # Ok::<(), otf_compress::Error>(())
//! ```

use alloc::{format, vec::Vec};

use crate::checksum::Crc32;
pub use crate::deflate::Flush;
use crate::deflate::{Inflater, Level};
use crate::{Error, Result};

const ID1: u8 = 0x1F;
const ID2: u8 = 0x8B;
/// CM 8, the only compression method defined.
const DEFLATE: u8 = 8;

const FTEXT: u8 = 0x01;
const FHCRC: u8 = 0x02;
const FEXTRA: u8 = 0x04;
const FNAME: u8 = 0x08;
const FCOMMENT: u8 = 0x10;
/// §2.3.1.2: "A compliant decompressor must give an error indication if any
/// reserved bit is non-zero".
const RESERVED: u8 = 0xE0;

/// The longest file name or comment accepted, so that a header cannot make a
/// streaming decoder buffer without bound. The format sets no limit; no
/// real file comes near this one.
pub const MAX_FIELD: usize = 64 * 1024;

/// The first piece of a member's body fed to the inflater, and the most.
const FIRST_FEED: usize = 64;
const MAX_FEED: usize = 64 * 1024;

/// OS value 255, "unknown" (§2.3.1).
pub const OS_UNKNOWN: u8 = 255;

/// A member header (§2.3.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    /// FTEXT: the content is probably text. Advisory only.
    pub text: bool,
    /// Modification time, in seconds since the Unix epoch; 0 for none.
    pub mtime: u32,
    /// Extra flags: 2 for maximum compression, 4 for fastest.
    pub xfl: u8,
    /// The operating system the file was made on; [`OS_UNKNOWN`] for none.
    pub os: u8,
    /// FEXTRA: the extra field's bytes (at most 65,535).
    pub extra: Option<Vec<u8>>,
    /// FNAME: the original file name, ISO 8859-1, without its terminator.
    pub name: Option<Vec<u8>>,
    /// FCOMMENT: a comment, ISO 8859-1, without its terminator.
    pub comment: Option<Vec<u8>>,
    /// FHCRC: whether the header carries (or should carry) a CRC-16.
    pub header_crc: bool,
}

impl Default for Header {
    fn default() -> Self {
        Self {
            text: false,
            mtime: 0,
            xfl: 0,
            os: OS_UNKNOWN,
            extra: None,
            name: None,
            comment: None,
            header_crc: false,
        }
    }
}

/// Compress `data` as a single member with a default header.
///
/// # Errors
///
/// Returns [`Error`] only if `data` is too large to describe.
pub fn compress(data: &[u8], level: Level) -> Result<Vec<u8>> {
    compress_with(data, level, &default_header(level))
}

/// The header [`compress`] writes: the default, with XFL set from `level`.
fn default_header(level: Level) -> Header {
    let xfl = match level.get() {
        9 => 2,
        0 | 1 => 4,
        _ => 0,
    };
    Header {
        xfl,
        ..Header::default()
    }
}

/// Compress `data` as a single member with `header`.
///
/// # Errors
///
/// Returns [`Error`] if the name or comment contains a zero byte or is longer
/// than [`MAX_FIELD`], or the extra field is longer than 65,535 bytes.
pub fn compress_with(data: &[u8], level: Level, header: &Header) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() / 2 + 64);
    write_header(header, &mut out)?;
    out.extend_from_slice(&crate::deflate::compress(data, level)?);
    out.extend_from_slice(&Crc32::of(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    Ok(out)
}

/// Append `header`'s bytes (§2.3) to `out`.
fn write_header(header: &Header, out: &mut Vec<u8>) -> Result<()> {
    let flag = |set: bool, bit: u8| if set { bit } else { 0 };
    let flags = flag(header.text, FTEXT)
        | flag(header.header_crc, FHCRC)
        | flag(header.extra.is_some(), FEXTRA)
        | flag(header.name.is_some(), FNAME)
        | flag(header.comment.is_some(), FCOMMENT);
    out.extend_from_slice(&[ID1, ID2, DEFLATE, flags]);
    out.extend_from_slice(&header.mtime.to_le_bytes());
    out.extend_from_slice(&[header.xfl, header.os]);
    if let Some(extra) = &header.extra {
        let len = u16::try_from(extra.len())
            .map_err(|_| Error::argument("gzip", "the extra field is longer than 65,535 bytes"))?;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(extra);
    }
    for (field, what) in [(&header.name, "file name"), (&header.comment, "comment")] {
        if let Some(text) = field {
            if text.contains(&0) {
                return Err(Error::argument(
                    "gzip",
                    format!("the {what} contains a zero byte"),
                ));
            }
            if text.len() > MAX_FIELD {
                return Err(Error::argument(
                    "gzip",
                    format!("the {what} is longer than {MAX_FIELD} bytes"),
                ));
            }
            out.extend_from_slice(text);
            out.push(0);
        }
    }
    if header.header_crc {
        let crc = Crc32::of(out);
        out.extend_from_slice(&(crc as u16).to_le_bytes());
    }
    Ok(())
}

/// An incremental gzip compressor, writing one member: the header, a
/// streaming deflate body, then the CRC-32 and length.
///
/// With no flushes its output is byte for byte what [`compress`] (or
/// [`compress_with`], given the same header) produces for all the input at
/// once.
///
/// ```
/// use otf_compress::{deflate::Level, gzip};
///
/// let mut encoder = gzip::Encoder::new(Level::DEFAULT);
/// let mut packed = encoder.push(b"one, ")?;
/// packed.extend(encoder.push(b"two")?);
/// packed.extend(encoder.finish()?);
/// assert_eq!(gzip::decompress(&packed, 1024)?, b"one, two");
/// # Ok::<(), otf_compress::Error>(())
/// ```
#[derive(Debug)]
pub struct Encoder {
    deflate: crate::deflate::Encoder,
    /// The header, until the first output takes it.
    header: Option<Vec<u8>>,
    crc: Crc32,
    /// The input's length modulo 2^32, as ISIZE records it.
    size: u32,
    finished: bool,
}

impl Encoder {
    /// An encoder at `level` with the header [`compress`] writes.
    #[must_use]
    pub fn new(level: Level) -> Self {
        let mut header = Vec::new();
        // The default header has no field that can be refused.
        let _ = write_header(&default_header(level), &mut header);
        Self::build(level, header)
    }

    /// An encoder at `level` writing `header`.
    ///
    /// # Errors
    ///
    /// As [`compress_with`].
    pub fn with_header(level: Level, header: &Header) -> Result<Self> {
        let mut bytes = Vec::new();
        write_header(header, &mut bytes)?;
        Ok(Self::build(level, bytes))
    }

    fn build(level: Level, header: Vec<u8>) -> Self {
        Self {
            deflate: crate::deflate::Encoder::new(level),
            header: Some(header),
            crc: Crc32::new(),
            size: 0,
            finished: false,
        }
    }

    /// Compress `data`, returning whatever output is ready.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after [`Encoder::finish`].
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        let mut out = self.start()?;
        self.crc.update(data);
        self.size = self.size.wrapping_add(data.len() as u32);
        out.extend(self.deflate.push(data)?);
        Ok(out)
    }

    /// Make everything pushed so far decodable; see [`Flush`].
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after [`Encoder::finish`].
    pub fn flush(&mut self, mode: Flush) -> Result<Vec<u8>> {
        let mut out = self.start()?;
        out.extend(self.deflate.flush(mode)?);
        Ok(out)
    }

    /// End the member and return the rest of the output.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the member has already been finished.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        let mut out = self.start()?;
        out.extend(self.deflate.finish()?);
        out.extend_from_slice(&self.crc.finish().to_le_bytes());
        out.extend_from_slice(&self.size.to_le_bytes());
        self.finished = true;
        Ok(out)
    }

    /// The header, the first time any output is asked for.
    fn start(&mut self) -> Result<Vec<u8>> {
        if self.finished {
            return Err(Error::usage("gzip", "the member has already been finished"));
        }
        Ok(self.header.take().unwrap_or_default())
    }
}

/// Decompress every member of `data`, producing at most `limit` bytes.
///
/// # Errors
///
/// Returns [`Error`] for a malformed header, a reserved flag, a CRC or length
/// mismatch, a truncated member, trailing bytes that are not a member, or
/// output beyond `limit`.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut decoder = Decoder::new(limit);
    let mut out = decoder.push(data)?;
    out.extend_from_slice(&decoder.finish()?);
    Ok(out)
}

/// Where the decoder is within a member.
#[derive(Debug)]
enum Stage {
    /// The ten fixed header bytes.
    Fixed,
    /// The two-byte extra-field length.
    ExtraLength,
    /// The extra field itself.
    Extra(usize),
    /// The zero-terminated file name.
    Name,
    /// The zero-terminated comment.
    Comment,
    /// The two-byte header CRC.
    HeaderCrc,
    /// The deflate stream.
    Body,
    /// The eight-byte CRC-32 and length.
    Trailer,
}

/// An incremental gzip decompressor.
///
/// Memory is bounded: the deflate window, the input not yet decoded, and at
/// most [`MAX_FIELD`] bytes of each header field.
#[derive(Debug)]
pub struct Decoder {
    life: crate::lifecycle::Lifecycle,
    stage: Stage,
    /// Bytes of the current fixed-size item: header, lengths, CRCs, trailer.
    scratch: Vec<u8>,
    header: Header,
    /// The first member's header, once complete.
    first: Option<Header>,
    flags: u8,
    header_crc: Crc32,
    inflater: Option<Inflater>,
    crc: Crc32,
    member_size: u32,
    produced: usize,
    limit: usize,
    members: usize,
    /// Input not yet consumed, from `position`, plus what the inflater
    /// holds unconsumed before it. Owned here rather than by the inflater,
    /// so that when a member ends only that tail needs rewinding, not the
    /// rest of the input.
    pending: Vec<u8>,
    position: usize,
    /// How much to feed the inflater next: small at the start of a member,
    /// doubling while it lasts, so a member costs work in proportion to its
    /// own size however much input follows it.
    feed: usize,
    /// Whether the current member has begun: between members this is false,
    /// and the input may end there.
    in_member: bool,
    /// One member only: see [`Decoder::exact`].
    exact: bool,
}

impl Decoder {
    /// A decompressor that will produce at most `limit` bytes in total.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            life: crate::lifecycle::Lifecycle::default(),
            pending: Vec::new(),
            position: 0,
            feed: FIRST_FEED,
            stage: Stage::Fixed,
            scratch: Vec::with_capacity(10),
            header: Header::default(),
            first: None,
            flags: 0,
            header_crc: Crc32::new(),
            inflater: None,
            crc: Crc32::new(),
            member_size: 0,
            produced: 0,
            limit,
            members: 0,
            in_member: false,
            exact: false,
        }
    }

    /// Hold the input to exactly one member: a byte after its trailer is an
    /// error, where by default it begins another member (RFC 1952 §2.2).
    ///
    /// The default is what `gzip -d` does with a concatenated file; this
    /// suits a transport whose input *is* one stream, such as HTTP's
    /// `Content-Encoding` or the web's `DecompressionStream`.
    #[must_use]
    pub const fn exact(mut self) -> Self {
        self.exact = true;
        self
    }

    /// The first member's header, once it has been read.
    #[must_use]
    pub const fn header(&self) -> Option<&Header> {
        self.first.as_ref()
    }

    /// How many members have been completed and verified.
    #[must_use]
    pub const fn members(&self) -> usize {
        self.members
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
        if let Some(answer) = self.life.before_push(data, "gzip") {
            return answer;
        }
        let result = self.push_inner(data);
        self.life.record(result, false)
    }

    /// Declare the input over and return the last of the output. Calling it
    /// again returns nothing.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error`] if the input ended early or was invalid, or
    /// for an earlier error.
    pub fn finish(&mut self) -> Result<Vec<u8>> {
        if let Some(answer) = self.life.before_finish() {
            return answer;
        }
        let result = self.finish_inner();
        self.life.record(result, true)
    }

    /// Supply more compressed bytes and return whatever they decoded to.
    ///
    /// # Errors
    ///
    /// As [`decompress`], except that truncation is reported by
    /// [`Decoder::finish`].
    fn push_inner(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        self.pending.extend_from_slice(data);
        let mut out = Vec::new();
        self.run(&mut out, false)?;
        Ok(out)
    }

    /// Declare the input over.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if no member was found or the last one is truncated.
    fn finish_inner(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.run(&mut out, true)?;
        if self.in_member {
            return Err(Error::truncated("gzip", "the last member is truncated"));
        }
        if self.members == 0 {
            return Err(Error::truncated("gzip", "the input holds no gzip member"));
        }
        Ok(out)
    }

    /// Consume as much pending input as possible; with `ending`, the input
    /// is complete, so a member body may be finished off.
    fn run(&mut self, out: &mut Vec<u8>, ending: bool) -> Result<()> {
        loop {
            if let Stage::Body = self.stage {
                if !self.body(out, ending)? {
                    break;
                }
                continue;
            }
            let Some(&byte) = self.pending.get(self.position) else {
                break;
            };
            if self.exact && self.members > 0 && !self.in_member {
                return Err(Error::malformed(
                    "gzip",
                    "input continues after the end of the member",
                ));
            }
            self.position += 1;
            self.in_member = true;
            self.header_byte(byte)?;
        }
        // Keep what the inflater holds unconsumed: when its stream ends, that
        // is handed back and the position rewinds over it.
        let keep = self
            .inflater
            .as_ref()
            .map_or(0, Inflater::unconsumed_input)
            .min(self.position);
        self.pending.drain(..self.position - keep);
        self.position = keep;
        Ok(())
    }

    /// Take one byte of a header or trailer.
    fn header_byte(&mut self, byte: u8) -> Result<()> {
        if !matches!(self.stage, Stage::Trailer | Stage::HeaderCrc) {
            self.header_crc.update(&[byte]);
        }
        match self.stage {
            Stage::Fixed => {
                self.scratch.push(byte);
                match self.scratch.len() {
                    1 | 2 if byte != if self.scratch.len() == 1 { ID1 } else { ID2 } => {
                        let what = if self.members == 0 {
                            "the input"
                        } else {
                            "data after the last member"
                        };
                        return Err(Error::malformed(
                            "gzip",
                            format!("{what} is not a gzip member"),
                        ));
                    }
                    3 if byte != DEFLATE => {
                        return Err(Error::unsupported(
                            "gzip",
                            format!("compression method {byte} is not deflate"),
                        ));
                    }
                    4 if byte & RESERVED != 0 => {
                        return Err(Error::malformed(
                            "gzip",
                            format!("reserved flag bits are set ({byte:#04x})"),
                        ));
                    }
                    10 => self.fixed_done(),
                    _ => {}
                }
            }
            Stage::ExtraLength => {
                self.scratch.push(byte);
                if let [lo, hi] = self.scratch[..] {
                    let len = usize::from(u16::from_le_bytes([lo, hi]));
                    self.scratch.clear();
                    self.header.extra = Some(Vec::with_capacity(len));
                    self.stage = Stage::Extra(len);
                    if len == 0 {
                        self.after_extra();
                    }
                }
            }
            Stage::Extra(len) => {
                if let Some(extra) = &mut self.header.extra {
                    extra.push(byte);
                    if extra.len() == len {
                        self.after_extra();
                    }
                }
            }
            Stage::Name | Stage::Comment => {
                let is_name = matches!(self.stage, Stage::Name);
                let field = if is_name {
                    &mut self.header.name
                } else {
                    &mut self.header.comment
                };
                let text = field.get_or_insert_with(Vec::new);
                if byte == 0 {
                    if is_name {
                        self.after_name();
                    } else {
                        self.after_comment();
                    }
                } else if text.len() == MAX_FIELD {
                    let what = if is_name { "file name" } else { "comment" };
                    return Err(Error::limit(
                        "gzip",
                        format!("the {what} is longer than {MAX_FIELD} bytes"),
                    ));
                } else {
                    text.push(byte);
                }
            }
            Stage::HeaderCrc => {
                self.scratch.push(byte);
                if let [lo, hi] = self.scratch[..] {
                    let declared = u16::from_le_bytes([lo, hi]);
                    let actual = self.header_crc.finish() as u16;
                    if declared != actual {
                        return Err(Error::check(
                            "gzip",
                            format!(
                                "header CRC mismatch: header declares {declared:#06x}, header is {actual:#06x}"
                            ),
                        ));
                    }
                    self.scratch.clear();
                    self.start_body();
                }
            }
            Stage::Trailer => {
                self.scratch.push(byte);
                if let [a, b, c, d, e, f, g, h] = self.scratch[..] {
                    let declared_crc = u32::from_le_bytes([a, b, c, d]);
                    let declared_size = u32::from_le_bytes([e, f, g, h]);
                    let actual_crc = self.crc.finish();
                    if declared_crc != actual_crc {
                        return Err(Error::check(
                            "gzip",
                            format!(
                                "CRC-32 mismatch: member declares {declared_crc:#010x}, data is {actual_crc:#010x}"
                            ),
                        ));
                    }
                    if declared_size != self.member_size {
                        return Err(Error::check(
                            "gzip",
                            format!(
                                "length mismatch: member declares {declared_size} (mod 2^32), data is {}",
                                self.member_size
                            ),
                        ));
                    }
                    self.end_member();
                }
            }
            Stage::Body => {}
        }
        Ok(())
    }

    fn fixed_done(&mut self) {
        let [_, _, _, flags, m0, m1, m2, m3, xfl, os] = self.scratch[..] else {
            return;
        };
        self.flags = flags;
        self.header.text = self.flags & FTEXT != 0;
        self.header.mtime = u32::from_le_bytes([m0, m1, m2, m3]);
        self.header.xfl = xfl;
        self.header.os = os;
        self.header.header_crc = self.flags & FHCRC != 0;
        self.scratch.clear();
        if self.flags & FEXTRA != 0 {
            self.stage = Stage::ExtraLength;
        } else {
            self.after_extra();
        }
    }

    fn after_extra(&mut self) {
        if self.flags & FNAME != 0 {
            self.stage = Stage::Name;
        } else {
            self.after_name();
        }
    }

    fn after_name(&mut self) {
        if self.flags & FCOMMENT != 0 {
            self.stage = Stage::Comment;
        } else {
            self.after_comment();
        }
    }

    fn after_comment(&mut self) {
        if self.flags & FHCRC != 0 {
            self.stage = Stage::HeaderCrc;
        } else {
            self.start_body();
        }
    }

    fn start_body(&mut self) {
        if self.first.is_none() {
            self.first = Some(self.header.clone());
        }
        self.stage = Stage::Body;
        self.inflater = Some(Inflater::new(self.limit.saturating_sub(self.produced)));
        self.crc = Crc32::new();
        self.member_size = 0;
    }

    fn end_member(&mut self) {
        self.members += 1;
        self.in_member = false;
        self.stage = Stage::Fixed;
        self.scratch.clear();
        self.header = Header::default();
        self.header_crc = Crc32::new();
    }

    /// Count `bytes` of this member's output toward the trailer and limit.
    fn account(&mut self, bytes: &[u8]) {
        self.crc.update(bytes);
        self.member_size = self.member_size.wrapping_add(bytes.len() as u32);
        self.produced += bytes.len();
    }

    /// Advance the deflate stream by one piece of input. Returns whether
    /// there may be more to do now.
    fn body(&mut self, out: &mut Vec<u8>, ending: bool) -> Result<bool> {
        let Some(inflater) = &mut self.inflater else {
            return Ok(false);
        };
        let available = self.pending.len() - self.position;
        if available > 0 {
            let take = available.min(self.feed);
            inflater.feed(
                self.pending
                    .get(self.position..self.position + take)
                    .unwrap_or(&[]),
            );
            self.position += take;
            self.feed = (self.feed * 2).min(MAX_FEED);
        } else if ending {
            inflater.end_of_input();
        }
        let start = out.len();
        inflater.decode_into(out)?;
        let finished = inflater.is_finished();
        // The stream's end leaves the rest of the last piece unconsumed: it
        // is the trailer and what follows, still in `pending`, so rewind.
        let unused = if finished {
            inflater.drain_unconsumed_input().len()
        } else {
            0
        };
        self.account(out.get(start..).unwrap_or(&[]));
        if finished {
            self.position = self.position.checked_sub(unused).ok_or_else(|| {
                Error::malformed(
                    "gzip",
                    "internal: the deflate stream returned more input than it was given",
                )
            })?;
            self.inflater = None;
            self.stage = Stage::Trailer;
            self.feed = FIRST_FEED;
            return Ok(true);
        }
        Ok(available > 0)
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
    use alloc::string::ToString;
    use alloc::vec;

    fn sample() -> Vec<u8> {
        b"It was the best of times, it was the worst of times. ".repeat(500)
    }

    fn every_header() -> Vec<Header> {
        let mut headers = Vec::new();
        for flags in 0..32_u8 {
            headers.push(Header {
                text: flags & 1 != 0,
                header_crc: flags & 2 != 0,
                extra: (flags & 4 != 0).then(|| b"AB\x04\x00data".to_vec()),
                name: (flags & 8 != 0).then(|| b"file.txt".to_vec()),
                comment: (flags & 16 != 0).then(|| b"a comment".to_vec()),
                mtime: 1_700_000_000,
                xfl: 2,
                os: 3,
            });
        }
        headers
    }

    /// Decode with `push` in pieces of `chunk` bytes.
    fn chunked(data: &[u8], chunk: usize, limit: usize) -> Result<(Vec<u8>, Decoder)> {
        let mut decoder = Decoder::new(limit);
        let mut out = Vec::new();
        for piece in data.chunks(chunk.max(1)) {
            out.extend(decoder.push(piece)?);
        }
        out.extend(decoder.finish()?);
        Ok((out, decoder))
    }

    #[test]
    fn every_level_round_trips() {
        let data = sample();
        for level in 0..=9 {
            let packed = compress(&data, Level::new(level).unwrap()).unwrap();
            assert_eq!(
                decompress(&packed, data.len()).unwrap(),
                data,
                "level {level}"
            );
        }
        assert_eq!(
            decompress(&compress(&[], Level::DEFAULT).unwrap(), 0).unwrap(),
            b""
        );
    }

    #[test]
    fn every_header_flag_round_trips_in_any_chunking() {
        let data = sample();
        for header in every_header() {
            let packed = compress_with(&data, Level::FAST, &header).unwrap();
            for chunk in [1, 2, 3, 7, 64, 100_000] {
                let (out, decoder) = chunked(&packed, chunk, data.len()).unwrap();
                assert_eq!(out, data);
                assert_eq!(decoder.header(), Some(&header), "chunk {chunk}");
                assert_eq!(decoder.members(), 1);
            }
        }
    }

    #[test]
    fn members_concatenate() {
        let mut packed = Vec::new();
        let mut expected = Vec::new();
        for (i, header) in every_header().iter().enumerate() {
            let data = vec![i as u8; i * 37];
            packed
                .extend(compress_with(&data, Level::new((i % 10) as u8).unwrap(), header).unwrap());
            expected.extend(data);
        }
        for chunk in [1, 5, 1000, 1 << 20] {
            let (out, decoder) = chunked(&packed, chunk, expected.len()).unwrap();
            assert_eq!(out, expected);
            assert_eq!(decoder.members(), 32);
            assert_eq!(decoder.header(), Some(&every_header()[0]));
        }
    }

    #[test]
    fn the_limit_spans_members() {
        let one = compress(&[1; 100], Level::DEFAULT).unwrap();
        let two = [one.clone(), one].concat();
        assert!(decompress(&two, 199).is_err());
        assert_eq!(decompress(&two, 200).unwrap(), vec![1; 200]);
    }

    #[test]
    fn every_truncation_is_an_error() {
        let header = &every_header()[31];
        let packed = compress_with(&sample()[..300], Level::DEFAULT, header).unwrap();
        for len in 0..packed.len() {
            assert!(
                decompress(&packed[..len], 1 << 20).is_err(),
                "truncated to {len}"
            );
            assert!(
                chunked(&packed[..len], 3, 1 << 20).is_err(),
                "truncated to {len}, chunked"
            );
        }
    }

    #[test]
    fn corruption_is_detected() {
        let data = sample();
        let header = Header {
            header_crc: true,
            name: Some(b"x".to_vec()),
            ..Header::default()
        };
        let packed = compress_with(&data, Level::DEFAULT, &header).unwrap();
        let n = packed.len();
        let flip = |at: usize, bit: u8| {
            let mut bad = packed.clone();
            bad[at] ^= bit;
            decompress(&bad, 1 << 20).unwrap_err().detail().to_string()
        };
        assert!(flip(0, 1).contains("not a gzip member"));
        assert!(flip(2, 1).contains("compression method"));
        assert!(flip(3, 0x20).contains("reserved flag"));
        assert!(flip(4, 1).contains("header CRC"));
        assert!(flip(n - 8, 1).contains("CRC-32 mismatch"));
        assert!(flip(n - 4, 1).contains("length mismatch"));
    }

    #[test]
    fn trailing_bytes_are_an_error() {
        let mut packed = compress(b"abc", Level::DEFAULT).unwrap();
        packed.push(0);
        assert!(
            decompress(&packed, 10)
                .unwrap_err()
                .detail()
                .contains("after the last member")
        );
        assert!(
            decompress(&[], 10)
                .unwrap_err()
                .detail()
                .contains("no gzip member")
        );
    }

    #[test]
    fn field_limits_hold() {
        let long = Header {
            name: Some(vec![b'a'; MAX_FIELD + 1]),
            ..Header::default()
        };
        assert!(compress_with(b"", Level::DEFAULT, &long).is_err());
        let zero = Header {
            comment: Some(b"a\0b".to_vec()),
            ..Header::default()
        };
        assert!(compress_with(b"", Level::DEFAULT, &zero).is_err());
        let fits = Header {
            name: Some(vec![b'a'; MAX_FIELD]),
            ..Header::default()
        };
        let packed = compress_with(b"x", Level::DEFAULT, &fits).unwrap();
        assert_eq!(decompress(&packed, 1).unwrap(), b"x");
        // Built by hand, since the encoder refuses it: a name one byte over.
        let mut over = vec![ID1, ID2, DEFLATE, FNAME, 0, 0, 0, 0, 0, 255];
        over.extend(vec![b'a'; MAX_FIELD + 1]);
        assert!(
            decompress(&over, 1)
                .unwrap_err()
                .detail()
                .contains("longer than")
        );
    }

    #[test]
    fn gnu_gzip_output_decodes() {
        // `printf 'hello\n' | gzip -n` from GNU gzip.
        let packed = [
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xcb, 0x48, 0xcd, 0xc9,
            0xc9, 0xe7, 0x02, 0x00, 0x20, 0x30, 0x3a, 0x36, 0x06, 0x00, 0x00, 0x00,
        ];
        assert_eq!(decompress(&packed, 6).unwrap(), b"hello\n");
    }

    /// Every way of splitting two members across two pushes, so a push ends
    /// at every byte of the first member's end and the second's start.
    #[test]
    fn every_two_push_split_of_two_members() {
        let one = compress(b"first member, first member", Level::BEST).unwrap();
        let two = compress_with(
            b"second",
            Level::NONE,
            &Header {
                name: Some(b"n".to_vec()),
                ..Header::default()
            },
        )
        .unwrap();
        let both = [one, two].concat();
        let expected = b"first member, first membersecond".to_vec();
        for split in 0..=both.len() {
            let mut decoder = Decoder::new(100);
            let mut out = decoder.push(&both[..split]).unwrap();
            out.extend(decoder.push(&both[split..]).unwrap());
            out.extend(decoder.finish().unwrap());
            assert_eq!(out, expected, "split at {split}");
            assert_eq!(decoder.members(), 2);
        }
    }

    /// Streaming memory: between pushes the decoder keeps only what its
    /// inflater has not consumed, never the rest of the input.
    #[test]
    fn streaming_memory_is_bounded() {
        let data: Vec<u8> = (0..2_000_000_u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 26) as u8)
            .collect();
        let packed = [
            compress(&data, Level::FAST).unwrap(),
            compress(&data, Level::NONE).unwrap(),
        ]
        .concat();
        for chunk in [997, 65_536, 1 << 20] {
            let mut decoder = Decoder::new(2 * data.len());
            let mut total = 0;
            for piece in packed.chunks(chunk) {
                total += decoder.push(piece).unwrap().len();
                assert!(
                    decoder.pending.len() <= MAX_FEED,
                    "{} pending with {chunk}-byte pushes",
                    decoder.pending.len()
                );
            }
            total += decoder.finish().unwrap().len();
            assert_eq!(total, 2 * data.len());
        }
    }

    /// Pushes of 0, 1, 7 and 1000 bytes in turn, then `finish`.
    fn stream(encoder: &mut Encoder, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut rest = data;
        for size in [0, 1, 7, 1000].into_iter().cycle() {
            if rest.is_empty() {
                break;
            }
            let (piece, tail) = rest.split_at(size.min(rest.len()));
            out.extend(encoder.push(piece).unwrap());
            rest = tail;
        }
        out.extend(encoder.finish().unwrap());
        out
    }

    #[test]
    fn the_streaming_encoder_matches_one_shot() {
        let data = sample();
        for level in [Level::NONE, Level::FAST, Level::DEFAULT, Level::BEST] {
            assert_eq!(
                stream(&mut Encoder::new(level), &data),
                compress(&data, level).unwrap()
            );
            assert_eq!(
                stream(&mut Encoder::new(level), &[]),
                compress(&[], level).unwrap()
            );
            for header in every_header() {
                assert_eq!(
                    stream(&mut Encoder::with_header(level, &header).unwrap(), &data),
                    compress_with(&data, level, &header).unwrap()
                );
            }
        }
    }

    #[test]
    fn a_flushed_member_decodes_up_to_the_flush() {
        let data = sample();
        let (head, tail) = data.split_at(10_000);
        let mut encoder = Encoder::new(Level::DEFAULT);
        let mut out = encoder.push(head).unwrap();
        out.extend(encoder.flush(Flush::Sync).unwrap());
        let mut decoder = Decoder::new(data.len());
        assert_eq!(decoder.push(&out).unwrap(), head);
        let mut rest = encoder.push(tail).unwrap();
        rest.extend(encoder.flush(Flush::Full).unwrap());
        rest.extend(encoder.finish().unwrap());
        assert_eq!(decoder.push(&rest).unwrap(), tail);
        assert!(decoder.finish().unwrap().is_empty());
    }

    #[test]
    fn the_encoder_refuses_a_bad_header_and_calls_after_finish() {
        let bad = Header {
            name: Some(b"a\0b".to_vec()),
            ..Header::default()
        };
        assert!(Encoder::with_header(Level::DEFAULT, &bad).is_err());
        let mut encoder = Encoder::new(Level::DEFAULT);
        encoder.finish().unwrap();
        assert_eq!(
            encoder.push(b"x").unwrap_err().kind(),
            crate::ErrorKind::Usage
        );
        assert!(encoder.flush(Flush::Sync).is_err());
        assert!(encoder.finish().is_err());
    }
}
