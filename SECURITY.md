# Security

## Reporting a vulnerability

Please report security issues privately, **not** in a public issue: use
GitHub's [private vulnerability reporting][advisory] on this repository
(Security → Report a vulnerability), or email
[security@opentechf.org](mailto:security@opentechf.org). Include the crate
version, the format, and an input that reproduces the problem if you have one.

[advisory]: https://github.com/Open-Tech-Foundation/Compress/security/advisories/new

We aim to acknowledge a report within a week and to have a fix or a decision
within 30 days. Fixes land on the latest release; there are no long-term
support branches.

## The security model

Compress is built to **decode compressed data you do not trust**: an HTTP body,
an upload, a font, a PDF stream, an image. This section says what that means
precisely: what is bounded, what is left to you, and what the testing
establishes. Where a guarantee is checked by a test, the test is named.

Encoders are for data you chose to compress. They are memory-safe and do not
panic, but they take no limits: their time follows their input and level, and
so does the memory of the one-shot `compress` functions. The streaming
deflate, zlib and gzip encoders hold a fixed amount whatever the input:
under 1 MiB besides the output each call returns (`memory_is_bounded` in
`src/deflate/stream.rs`). The streaming LZ4 frame encoder holds one block
of input (the frame's block size, 4 MiB by default), up to 128 KiB of
history for linked blocks, and 256 KiB of tables at levels 3–12. A Zstandard
encoder given a dictionary holds a copy of its content as history.

### What every decoder guarantees

| Guarantee | How it holds | Checked by |
| --- | --- | --- |
| **No memory unsafety in our code** | `#![forbid(unsafe_code)]`. Brotli's encoder is Dropbox's crate, whose only `unsafe` is in its C bindings and command-line tool, which we do not build. | The compiler |
| **Malformed input is an error, never a panic** | Every parse is fallible; lints deny `unwrap`, `expect` and `panic!`, and warn on indexing that can fail, which CI treats as an error. | One fuzz target per decoder (`fuzz/`), plus `streaming_state` for call sequences |
| **Output never exceeds the limit you pass** | Checked before output is produced; one byte over is an error, not a short read. | Unit tests at the exact boundary; `tests/streaming_contract.rs` under random chunking |
| **A call to `decode_into` produces no more than its buffer holds** | Decoding pauses once the buffer is full, with at most one block or chunk decoded and waiting. The output, and any error after it, are the same however input and output are cut. | `tests/streaming_contract.rs`; `conformance/tests/memory.rs`, which counts what each decoder allocates while a 64 MiB bomb comes out 4 KiB at a time; the fuzz targets, with random buffer sizes |
| **Work grows linearly with input plus output** | No step's cost depends on how much input or output came before. | `tests/resource_bounds.rs`, on inputs built to make per-unit overhead dominate |
| **Streaming calls follow one contract** | Empty pushes are no-ops; after an error every call returns that error; after `finish`, more input is an error. | `tests/streaming_contract.rs`, the `streaming_state` fuzz target |

### What is bounded, per format

The output limit caps what a decoder produces. Separately, a streaming decoder
holds some state of its own between calls. That state is bounded as below,
whatever the input says, and whatever one call expands to. It is in addition to
the output `push` returns, which is yours, and is everything the input of that
call expands to, up to the limit. `decode_into` returns none: for hostile input
arriving in large pieces, use it.

| Decoder | Held between calls | Checked by |
| --- | --- | --- |
| Deflate, zlib | 32 KiB window, at most 64 KiB of output not yet returned, at most 128 KiB of input, Huffman tables | `streaming_memory_is_bounded`, `bounded_decoding_holds_one_drain` in `src/deflate/inflate.rs` |
| gzip | The deflate state above, and the header: file name and comment up to 64 KiB each, extra field up to 64 KiB | `streaming_memory_is_bounded` in `src/gzip.rs` |
| Zstandard | The frame's window, **capped by your output limit**, plus three blocks (384 KiB) of history; one block (128 KiB) of input; Huffman and FSE tables (a few KiB); the dictionary you supplied | `streaming_memory_is_bounded` in `src/zstd/mod.rs` |
| Brotli | The stream's window, at most 16 MiB and **capped by your output limit**, plus 65 KiB, allocated as output comes (while it grows, up to a sixteenth more); prefix codes and context maps, typically under 160 KiB, and at most about 10 MiB for a header with 256 codes of each kind; at most 128 KiB of input. The non-standard large-window extension, which could demand 1 GiB, is refused. | `conformance/tests/memory.rs`; `large_window_streams_are_refused` in `conformance/tests/brotli.rs` |
| Snappy, framed | One chunk: at most 384 KiB of compressed input, refused before it is buffered if longer; the 64 KiB the last one decoded to; padding and skippable chunks are skipped, not held | Unit tests in `src/snappy/frame.rs` |
| LZ4, framed | One block as stored, at most the frame's block size (4 MiB at most; a legacy block, just over 8 MiB) and refused before it is buffered if larger; that block decoded, beside 64 KiB of history; skippable frames are skipped, not held | Unit tests in `src/lz4/frame.rs` |
| LZW, PackBits, RunLength, raw Snappy, snappy-java's framing, LZ4 blocks | No streaming decoder: one call takes the whole input and returns the whole output (at most the limit). LZW's string table is fixed at 4096 entries. | Unit tests in each module |

The one-shot functions (`decompress`) hold the whole input you pass and return
the whole output, at most the limit.

### What is left to you

- **How much input you accept.** No decoder limits its input: a 10 GB input
  that decodes to nothing is valid, and decoding it takes time. Limit the
  input before it reaches the decoder.
- **How much time you allow.** Work is linear, but not free. The slowest
  hostile input we have found, a stream of thousands of empty gzip members,
  decodes at about 6 MB/s (release build, one core of an i7-8700K); ordinary
  data decodes far faster ([benchmarks](docs/BENCHMARKS.md)). If that matters
  to you, decode under a deadline or limit the input.
- **The output limit itself.** It is the main lever, and for Zstandard and
  Brotli it also caps the window held. Choose the smallest your application allows.
- **What you do with the output.** Data that decodes successfully is still
  untrusted.
- **How many decoders you run.** A Brotli stream may use a 16 MiB window, if
  your output limit is that high, so many at once cost that much each.

### Integrity

A decoder verifies every check its format carries: zlib's Adler-32; gzip's
CRC-32, length and optional header CRC; Zstandard's optional content checksum
and declared content size; framed Snappy's CRC-32C per chunk; LZ4 frames'
header checksum, optional block and content checksums (XXH32) and declared
content size. **Raw deflate, Brotli, LZW, PackBits, RunLength, raw Snappy,
snappy-java's framing, LZ4 blocks and LZ4's legacy format carry no checksum**, so a corrupted stream can decode, without error, to the
wrong bytes. If you need integrity for those, check it at another layer.

### What testing establishes, and what it does not

- **Conformance** (`tests/`, `conformance/`) checks each format against its
  reference implementation in both directions: zlib, GNU gzip, libtiff,
  Ghostscript, Google's Brotli test vectors and tool, libzstd and its golden
  files, libsnappy, liblz4 and the `lz4` tool. Passing means we read and write what they do on those inputs.
- **Fuzzing** (`fuzz/`, run in CI) has found no panic, limit breach or
  streaming disagreement in the time it has run. `cargo fuzz` builds with
  overflow checks and debug assertions on, so arithmetic overflow counts as a
  failure there. Decoders are given each input as it is, and also a valid
  stream made from it and then damaged; every target reports what share of its
  inputs got past the headers to the codec, and fails under 20%. It is
  evidence, not proof.
- **Forbidding `unsafe`** rules out memory corruption in our code. It does not
  rule out logic errors, wrong output, or excessive resource use, which is why
  the limits and tests above exist.
- **Brotli's encoder is Dropbox's code.** We fuzz it through our wrapper, but a
  panic inside it cannot be caught in `no_std`; we would treat one as a
  vulnerability and report it upstream. The decoder is ours, and is checked
  against Dropbox's on damaged streams and in its fuzz target.

## Out of scope

These describe the library working as designed:

- Decoding taking time in proportion to a large input.
- A corrupted stream in a format without a checksum decoding to wrong bytes.
- Encoders using memory and time in proportion to their input and level.
- Resource use by the caller's own buffers: the input you pass and the output
  you keep.
