//! Dropbox's Brotli decoder, the reference ours is compared with.

use brotli_decompressor::{BrotliDecompressStream, BrotliResult, BrotliState, StandardAlloc};

/// Decode a whole stream of at most `limit` bytes of output. An error says
/// how it failed: the stream is wrong, ends early, is followed by other
/// bytes, or holds more.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>, &'static str> {
    let alloc = StandardAlloc::default;
    // Strict: without the large-window extension, which RFC 7932 lacks.
    let mut state = BrotliState::new_strict(alloc(), alloc(), alloc());
    let mut buffer = vec![0; 1 << 16];
    let mut out = Vec::new();
    let (mut left, mut at, mut total) = (data.len(), 0, 0);
    loop {
        let (mut room, mut written) = (buffer.len(), 0);
        let result = BrotliDecompressStream(
            &mut left,
            &mut at,
            data,
            &mut room,
            &mut written,
            &mut buffer,
            &mut total,
            &mut state,
        );
        out.extend_from_slice(&buffer[..written]);
        if out.len() > limit {
            return Err("limit");
        }
        match result {
            BrotliResult::ResultSuccess if left > 0 => return Err("trailing"),
            BrotliResult::ResultSuccess => return Ok(out),
            BrotliResult::NeedsMoreInput => return Err("truncated"),
            BrotliResult::NeedsMoreOutput => {}
            BrotliResult::ResultFailure => return Err("malformed"),
        }
    }
}
