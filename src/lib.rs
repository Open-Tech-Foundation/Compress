//! Compression in pure Rust, with no dependencies by default, built for untrusted input.
//!
//! The crate is `no_std` + `alloc` and never does I/O: the caller reads and
//! writes, and hands over bytes or chunks. The optional `std` feature adds
//! conveniences only; no format needs it.
//!
//! # Formats
//!
//! Each format is a module and a Cargo feature, all on by default except
//! Brotli, whose built-in dictionary is large and whose encoder is the one
//! part with dependencies (see P1 in the plan). Each module has the same
//! shape: `decompress(data, limit)`, a streaming `Decoder` where the format
//! allows one, `compress`, and a streaming `Encoder` for every format but
//! LZW, PackBits and RunLength.
//!
//! | Feature | Module | Format |
//! | --- | --- | --- |
//! | `brotli`, `brotli-encode` *(not default)* | [`brotli`] | Brotli (RFC 7932); encoding via Dropbox's crate |
//! | `deflate` | [`deflate`](mod@deflate), [`zlib`] | Deflate (RFC 1951) and zlib (RFC 1950) |
//! | `gzip` | [`gzip`] | gzip (RFC 1952), multi-member |
//! | `lz4` | [`lz4`] | LZ4: blocks, and frames as the `lz4` tool writes |
//! | `lzw` | [`lzw`] | LZW in the GIF, TIFF and PDF dialects |
//! | `packbits` | [`packbits`] | PackBits (TIFF, Apple) |
//! | `runlength` | [`runlength`] | PDF `RunLengthDecode` |
//! | `snappy` | [`snappy`] | Snappy: raw, framed, and snappy-java's framing |
//! | `zstd` | [`zstd`] | Zstandard (RFC 8878), with dictionaries |
//! | *(always)* | | [`Crc32`], [`Crc32c`], [`Adler32`], [`Xxh32`], [`Xxh64`], [`Xxh3`] |
//!
//! The names the crate had when it was `otf-pixels-compress`
//! ([`zlib_compress`], [`Inflater`], [`LzwDecoder`], …) remain at the root.
//!
//! # Example
//!
//! ```
//! # #[cfg(feature = "deflate")]
//! # fn main() -> Result<(), otf_compress::Error> {
//! use otf_compress::{Level, zlib_compress, zlib_decompress};
//!
//! let data = b"hello hello hello hello";
//! let packed = zlib_compress(data, Level::new(6)?)?;
//! let unpacked = zlib_decompress(&packed, 1 << 20)?; // refuses more than 1 MiB
//! assert_eq!(unpacked, data);
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "deflate"))]
//! # fn main() {}
//! ```
//!
//! # Safety
//!
//! Every parser here reads attacker-controlled bytes and returns errors rather
//! than panicking. Every decoder takes an output limit, so a decompression
//! bomb is an error rather than unbounded memory. `unsafe_code = "forbid"`
//! means the classic decompressor failure — an out-of-bounds write through a
//! back-reference — is unrepresentable rather than merely avoided.
//!
//! What is and is not bounded (input size, CPU, each decoder's memory between
//! calls) is set out in the repository's `SECURITY.md`.

#![no_std]

extern crate alloc;
#[cfg(any(feature = "std", test))]
extern crate std;

#[cfg(any(feature = "brotli", feature = "deflate"))]
mod bits;
#[cfg(feature = "brotli")]
pub mod brotli;
mod checksum;
#[cfg(any(
    feature = "brotli",
    feature = "deflate",
    feature = "lz4",
    feature = "lzw",
    feature = "snappy",
    feature = "zstd"
))]
#[allow(dead_code, reason = "LZW on its own needs only some of it")]
mod copies;
#[cfg(feature = "deflate")]
pub mod deflate;
#[cfg(feature = "gzip")]
pub mod gzip;
#[cfg(any(feature = "deflate", feature = "zstd"))]
mod huffman_lengths;
#[cfg(any(
    feature = "deflate",
    feature = "brotli",
    feature = "lz4",
    feature = "snappy",
    feature = "zstd"
))]
mod lifecycle;
#[cfg(feature = "lz4")]
pub mod lz4;
#[cfg(feature = "lzw")]
pub mod lzw;
#[cfg(feature = "packbits")]
pub mod packbits;
#[cfg(any(feature = "packbits", feature = "runlength"))]
mod rle;
#[cfg(feature = "runlength")]
pub mod runlength;
#[cfg(feature = "snappy")]
pub mod snappy;
#[cfg(feature = "deflate")]
pub mod zlib;
#[cfg(feature = "zstd")]
pub mod zstd;

pub use checksum::{Adler32, Crc32, Crc32c, Xxh3, Xxh32, Xxh64};
// The names `otf-pixels-compress` used, kept working (C0).
#[cfg(feature = "deflate")]
pub use deflate::Level;
#[cfg(feature = "deflate")]
pub use deflate::encode::{deflate, zlib_compress};
#[cfg(feature = "deflate")]
pub use deflate::inflate::{Inflater, ZlibStream, inflate_to, zlib_decompress};
#[cfg(feature = "lzw")]
pub use lzw::{BitOrder, LzwDecoder, LzwEncoder};

use alloc::string::String;
use core::fmt;

/// What kind of failure an [`Error`] is, so a caller can act on it without
/// reading its message.
///
/// New kinds may be added, so a `match` needs a wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The data is not valid for its format.
    Malformed,
    /// The input ended before the data did: more input might complete it.
    Truncated,
    /// Decoding would pass the output limit, or a fixed limit of the format
    /// or of this crate (such as gzip's 64 KiB header fields).
    LimitExceeded,
    /// A checksum, or a declared length, does not match the data: the data
    /// was corrupted.
    CheckMismatch,
    /// The data is valid but uses a feature this crate does not support,
    /// such as a zlib preset dictionary.
    Unsupported,
    /// A dictionary is missing, is not the one a Zstandard frame names, or
    /// is itself malformed.
    Dictionary,
    /// A setting passed in is out of range: a level, a window, a header field.
    InvalidArgument,
    /// A call made out of order, such as input after `finish`.
    Usage,
}

/// A compression or decompression failure: its [`ErrorKind`], the format,
/// and what went wrong in words.
///
/// Always caused by the input, by a limit, or by the caller's settings or
/// calls — never by an internal invariant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    kind: ErrorKind,
    /// Which format the bytes claimed to be, for the caller's message.
    format: &'static str,
    detail: String,
}

impl Error {
    /// An error of `kind` for `format`.
    #[must_use]
    pub fn new(kind: ErrorKind, format: &'static str, detail: impl Into<String>) -> Self {
        Self {
            kind,
            format,
            detail: detail.into(),
        }
    }

    /// Report bytes that are invalid for `format`: [`ErrorKind::Malformed`].
    #[must_use]
    pub fn malformed(format: &'static str, detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Malformed, format, detail)
    }

    /// What kind of failure this is.
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The format tag, suitable for a caller's own error type.
    #[must_use]
    pub const fn format(&self) -> &'static str {
        self.format
    }

    /// What went wrong.
    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

/// One constructor per kind, for the crate's own use. Each kind arises only
/// in some formats, so a build without those formats leaves some unused.
#[allow(dead_code, reason = "which are used depends on the formats built")]
impl Error {
    pub(crate) fn truncated(format: &'static str, detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Truncated, format, detail)
    }

    pub(crate) fn limit(format: &'static str, detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::LimitExceeded, format, detail)
    }

    pub(crate) fn check(format: &'static str, detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::CheckMismatch, format, detail)
    }

    pub(crate) fn unsupported(format: &'static str, detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unsupported, format, detail)
    }

    pub(crate) fn dictionary(format: &'static str, detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Dictionary, format, detail)
    }

    pub(crate) fn argument(format: &'static str, detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::InvalidArgument, format, detail)
    }

    pub(crate) fn usage(format: &'static str, detail: impl Into<String>) -> Self {
        Self::new(ErrorKind::Usage, format, detail)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (format, detail) = (self.format, &self.detail);
        match self.kind {
            ErrorKind::Truncated => write!(f, "truncated {format} data: {detail}"),
            ErrorKind::LimitExceeded => write!(f, "{format} data over a limit: {detail}"),
            ErrorKind::CheckMismatch => write!(f, "corrupt {format} data: {detail}"),
            ErrorKind::Unsupported => write!(f, "unsupported {format} feature: {detail}"),
            ErrorKind::Dictionary => write!(f, "{format} dictionary problem: {detail}"),
            ErrorKind::InvalidArgument => write!(f, "invalid {format} setting: {detail}"),
            ErrorKind::Usage => write!(f, "{format} called out of order: {detail}"),
            ErrorKind::Malformed => write!(f, "malformed {format} data: {detail}"),
        }
    }
}

impl core::error::Error for Error {}

/// What one call to a streaming decoder's `decode_into` did.
///
/// Every streaming decoder has that call. It decodes into a buffer of the
/// caller's, so one call produces no more than the buffer holds, however far
/// the input expands; the decoder keeps its place for the next call.
///
/// ```
/// # #[cfg(feature = "gzip")]
/// # fn main() -> Result<(), otf_compress::Error> {
/// use otf_compress::{Level, Status, gzip};
///
/// let packed = gzip::compress(&[b'a'; 100_000], Level::DEFAULT)?;
/// let mut decoder = gzip::Decoder::new(1 << 20); // refuses more than 1 MiB in all
/// let mut buffer = [0; 4096];
/// let mut total = 0;
/// for mut piece in packed.chunks(50) {
///     loop {
///         let step = decoder.decode_into(piece, &mut buffer)?;
///         piece = &piece[step.consumed..];
///         total += step.produced; // the first `produced` bytes of `buffer`
///         if step.status != Status::NeedsOutput {
///             break;
///         }
///     }
/// }
/// decoder.finish()?; // an error if the input stopped short
/// assert_eq!(total, 100_000);
/// # Ok(())
/// # }
/// # #[cfg(not(feature = "gzip"))]
/// # fn main() {}
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Progress {
    /// How many bytes of the input were used. The rest are to be passed
    /// again, at the front of the next call's input.
    pub consumed: usize,
    /// How many bytes were written to the front of the output buffer.
    pub produced: usize,
    /// What the decoder needs next.
    pub status: Status,
}

/// What a streaming decoder needs next, after a call to `decode_into`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Status {
    /// More input. All of the input was used and everything it decodes to
    /// has been handed over. If there is no more, call `finish`, which
    /// checks that the data was complete; it has no output left to return.
    ///
    /// The formats that allow several members or frames in a row (gzip,
    /// Zstandard, LZ4 and Snappy frames) say this after the last one too, as
    /// another might follow.
    NeedsInput,
    /// Another call. There is more to hand over, whether or not there is
    /// more input: at least another byte of output, or the error that comes
    /// after what this call produced.
    NeedsOutput,
    /// Nothing. The stream is over, and any input from `consumed` on is not
    /// part of it. Said by the formats that hold one stream: deflate, zlib
    /// and Brotli, and gzip if `exact`.
    Finished,
}

/// The result of a compression operation.
pub type Result<T> = core::result::Result<T, Error>;
