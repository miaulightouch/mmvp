# Module specs and the oracle

How a module of mmvp is rebuilt from a spec (ADR 0002 and ADR 0007 of mmk-core; the module list and their order are in mmvp#9).

## The oracle

- The old implementation is the tag `oracle-v0` = commit `5d4a4d79ed78c683b9f940c007b0aeefbac52f42` (main when the rebuild began). The baseline is fixed (RULE-0014) and never moved. The `oracle_v0` files name the commit in their header.
- mmvp does not go through `mmk.v1` (nothing in the repository refers to it), so a module's boundary is its own input and output: bytes in / bytes out, or files in / files out.

## A module's work

1. **Spec**: `docs/spec/<module>.md`, written from the old code. Every rule is marked from-source or 「推論」 (RULE-0046).
2. **New code**, written blind from the spec only.
3. **`oracle_v0`**: the module's old code copied from the baseline commit into a test-only module (`#[cfg(test)] mod oracle_v0;`), unchanged, with the baseline commit named in its header comment. The diff tests run the new and the old code on the same input and compare everything observable: results, bytes written, files left behind, and error messages in both languages.
4. **Diff tests**: fixed inputs (below) and proptest; a state-aware proptest state machine where the module keeps state. They run in `cargo test --workspace`, which `ci-ok` gates. The old tests that the new ones replace are deleted in the same pull request.
5. **Mutation testing**: the `Mutants` workflow (Actions, run by hand, not a gate), once per module when its spec is complete: package, file (`src-tauri/shared/src/audio.rs`) and the `cargo test` arguments naming the module's tests (`--lib audio::`). Post the caught and missed numbers on the module's issue. For the crate `mmvp` the workflow mutates in place (the crate embeds the front end from outside `src-tauri`, which cargo-mutants' copy lacks), so it runs one mutant at a time.

## Inputs

The repository is public and holds no game data. Inputs are built by `mmvp_shared::testkit` (`cfg(test)` in `mmvp-shared`; the `testkit` feature for the tests of `mmvp` and `mmvp-dumper`, set in their `[dev-dependencies]`):

- `bundle`, `bundle_without_audio`: a UnityFS bundle with AudioClips, in the clients' layout.
- `blob`, `index`: the package files around bundles (the self-tests check them against `blob::Writer`, `blob::table` and `index::slots`; the trailer of `index` is 「推論」).
- `write_client`: a whole client folder (package folders with `NNNN.blob` and `index`).
- `explore(cases, seed, explore_cases)`: the seed and case count of a proptest. A pull request's run uses the fixed ones, so a run is the same every time. The daily run of `ci.yml` sets `MMVP_EXPLORE_SEED` (the run id) and uses `explore_cases`; the seed is printed, and `MMVP_EXPLORE_SEED=<n> cargo test` repeats a failure. A failing case becomes a regression test of the module, then the fix.

Real game files are a local check only: the ignored `src-tauri/tests/install.rs` on a copied install. It is not part of the gate (RULE-0011).

## Building on Linux

`cargo test --workspace` also builds the Tauri crate, which needs GTK and WebKit development packages (`libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libsoup-3.0-dev`, `libjavascriptcoregtk-4.1-dev`, `librsvg2-dev`, `libxdo-dev`) and `src-tauri/icons/icon.png`, which is not committed (only `icon.ico`); any 32x32 RGBA PNG does, and it must stay uncommitted. Fact: this was what a cloud session needed to build; CI builds on Windows.
