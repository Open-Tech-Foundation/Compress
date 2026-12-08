#!/usr/bin/env bash
# Run every fuzz target briefly: a regression gate, not a discovery campaign.
# `-max_total_time` bounds each run; any crash fails it. Needs cargo-fuzz and a
# nightly toolchain.
#
#   scripts/fuzz.sh [seconds-per-target]   (default 120)
#
# `--target` is the nightly toolchain's host, passed explicitly: cargo-fuzz
# otherwise defaults to the triple it was itself built for, and a prebuilt
# cargo-fuzz (as CI installs) is static musl — no std installed for it, and
# the address sanitizer refuses a statically linked libc.
set -euo pipefail

seconds="${1:-120}"
target="$(rustc +nightly -vV | sed -n 's/^host: //p')"
cd "$(dirname "$0")/../fuzz"

for fuzz_target in inflate deflate_roundtrip deflate_stream lzw_decode gzip_decode rle_decode brotli_decode brotli_roundtrip zstd_decode zstd_roundtrip snappy_decode snappy_roundtrip lz4_decode lz4_roundtrip streaming_state exact_streams; do
    cargo +nightly fuzz run --target "$target" "$fuzz_target" -- -max_total_time="$seconds"
done
