#!/usr/bin/env bash
# Fetch the reference test vectors the conformance tests read, pinned to a
# release tag and checked against the SHA-256 manifests beside this script,
# so a changed upstream file fails loudly instead of quietly moving the target.
#
#   conformance/fetch-vectors.sh
#
# The files are data only (compressed streams and their originals) and land
# in conformance/vectors/<format>/, which git ignores.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"

fetch() { # format base-url
    local format="$1" base="$2" manifest="$here/vectors/$1.sha256"
    local dir="$here/vectors/$format"
    mkdir -p "$dir"
    while read -r sum name; do
        [ -z "$name" ] && continue
        if [ ! -f "$dir/$name" ] || ! echo "$sum  $dir/$name" | sha256sum -c --status; then
            mkdir -p "$(dirname "$dir/$name")"
            curl -sSfL "$base/$name" -o "$dir/$name.part"
            mv "$dir/$name.part" "$dir/$name"
        fi
    done < "$manifest"
    (cd "$dir" && sha256sum -c --quiet "$manifest")
    echo "$format: $(wc -l < "$manifest") files verified"
}

# Google's Brotli test vectors (MIT): each X.compressed[.NN] decodes to X.
fetch brotli "https://raw.githubusercontent.com/google/brotli/v1.2.0/tests/testdata"

# Zstandard's golden files (BSD): golden-decompression must decode,
# golden-decompression-errors must be rejected, golden-dictionaries must load.
fetch zstd "https://raw.githubusercontent.com/facebook/zstd/v1.5.7/tests"
