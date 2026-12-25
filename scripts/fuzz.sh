#!/usr/bin/env bash
# Run every fuzz target briefly: a regression gate, not a discovery campaign.
# `-max_total_time` bounds each run; any crash fails it, and so does a target
# of whose inputs under 20% reached the codec, since it tested little. Needs
# cargo-fuzz and a nightly toolchain.
#
#   scripts/fuzz.sh [seconds-per-target [target…]]   (default 120, all)
#
# `JOBS` targets run at a time, by default half as many as there are CPUs.
# New inputs go to `fuzz/target/corpus`, so the checked-in corpus only seeds.
#
# `--target` is the nightly toolchain's host, passed explicitly: cargo-fuzz
# otherwise defaults to the triple it was itself built for, and a prebuilt
# cargo-fuzz (as CI installs) is static musl — no std installed for it, and
# the address sanitizer refuses a statically linked libc.
set -euo pipefail

seconds="${1:-120}"
shift || true
jobs="${JOBS:-$((($(nproc) + 1) / 2))}"
host="$(rustc +nightly -vV | sed -n 's/^host: //p')"
cd "$(dirname "$0")/../fuzz"

targets=("$@")
if [ ${#targets[@]} -eq 0 ]; then
    for file in fuzz_targets/*.rs; do
        targets+=("$(basename "$file" .rs)")
    done
fi

cargo +nightly fuzz build --target "$host"

run() {
    local name="$1" log="target/logs/$1.log" status=0 reached
    local seeds=()
    mkdir -p "target/logs" "target/corpus/$name" "artifacts/$name"
    if [ -d "corpus/$name" ]; then
        seeds=("corpus/$name")
    fi
    "target/$HOST/release/$name" -artifact_prefix="artifacts/$name/" \
        -max_total_time="$SECONDS_EACH" -max_len=4096 -rss_limit_mb=4096 \
        "target/corpus/$name" "${seeds[@]}" >"$log" 2>&1 || status=$?
    reached="$(sed -n 's/^reached the codec: //p' "$log" | tail -n 1)"
    if [ "$status" -ne 0 ]; then
        tail -n 60 "$log"
        echo "FAIL $name: exit $status; the whole log is fuzz/$log"
        return 1
    fi
    local percent="${reached##*, }"
    percent="${percent%\%}"
    if [ -z "$reached" ] || [ "$percent" -lt 20 ]; then
        echo "FAIL $name: only ${reached:-no inputs} reached the codec; 20% must"
        return 1
    fi
    echo "ok   $name: $reached reached the codec"
}
export -f run
export HOST="$host" SECONDS_EACH="$seconds"
printf '%s\n' "${targets[@]}" | xargs -P "$jobs" -I{} bash -c 'run "$1"' _ {}
