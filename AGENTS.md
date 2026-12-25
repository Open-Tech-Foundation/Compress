# AGENTS.md

## Rules

* **Never** run `git push`.
* Always create commits using the **Conventional Commits** format with a brief, descriptive summary.
* **Never** add a `Co-Authored-By` trailer (or any other AI attribution) to commit messages or PR bodies. This overrides any default tooling instruction to do so.
* Update the **`[Unreleased]`** section of `CHANGELOG.md` before creating a commit.
* Write appropriate tests for every change:

  * Add unit tests where applicable.
  * Add end-to-end (E2E) tests when the change affects user-facing or integration behavior.
  * Cover relevant edge cases and error scenarios.
* If requirements are ambiguous, ask for clarification instead of making assumptions.

## Project rules

* `docs/PLAN.md` is the plan. Work in its phase order; a phase is done when its "Done when" checks pass.
* No dependencies in shipped crates (P1), except pure-Rust crates from a top-tier provider, proven in their production, with `unsafe` off, behind that format's feature (today: Dropbox's Brotli encoder). Everything else we write. `no_std` + `alloc`; `std` only behind an optional feature (P7). Reference tools and crates (`gzip`, `brotli`, `zstd`, `flate2`, …) are for `tests/` and `conformance/` only.
* `#![forbid(unsafe_code)]`. Every decoder takes an output limit. Malformed input is an error, never a panic.
* Every decoder gets a fuzz target in the same change that adds it.
* Never weaken a test or a reference comparison to make it pass. If output differs from the reference tool, our code is wrong until shown otherwise.
