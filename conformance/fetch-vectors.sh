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

# The URL of a file: its name under the base, unless `urls` names another.
declare -A urls=()

fetch() { # format base-url
    local format="$1" base="$2" manifest="$here/vectors/$1.sha256"
    local dir="$here/vectors/$format"
    mkdir -p "$dir"
    while read -r sum name; do
        [ -z "$name" ] && continue
        if [ ! -f "$dir/$name" ] || ! echo "$sum  $dir/$name" | sha256sum -c --status; then
            mkdir -p "$(dirname "$dir/$name")"
            curl -sSfL "${urls[$format/$name]:-$base/$name}" -o "$dir/$name.part"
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

# The RFC whose dictionary and tables our Brotli decoder carries, for
# scripts/gen-brotli-tables.py and the test that checks its output.
fetch rfc "https://www.rfc-editor.org/rfc"

# Images whose PNG-filtered rows the benchmarks compress: this organisation's
# own 1200x630 social card, a photograph (kodim23 of the Kodak set, released
# for unrestricted use), and the Helix editor's screenshot (MPL-2.0).
urls[images/card.png]="https://raw.githubusercontent.com/Open-Tech-Foundation/website/0d42cd31f5a52986eec640cc3bd8d80cc1281e8c/public/og.png"
urls[images/photo.png]="https://r0k.us/graphics/kodak/kodak/kodim23.png"
urls[images/screenshot.png]="https://raw.githubusercontent.com/helix-editor/helix/25.01/screenshot.png"
fetch images ""
