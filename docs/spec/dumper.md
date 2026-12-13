# Spec: dumper (`mmvp-dumper`: `dump`, `main`)

Module of mmvp#22 (list: mmvp#9). Written from the old code at commit `5d4a4d79ed78c683b9f940c007b0aeefbac52f42`
(`src-tauri/dumper/src/dump.rs`, `main.rs`). Every rule is **[source]** (read from that code) or **「推論」** (inferred).

The binary crate `mmvp-dumper` (`src-tauri/dumper`): `main.rs` (`mod dump;`) and `dump.rs`. It reads the JP client's package folders and
writes the voice site (the format of `mmvp_shared::site`). Given and **not part of this module**: `mmvp_shared::audio::{Audio, Voice}`
(`Audio::parse(&[u8]) -> Result<Option<Audio>>`, `.name`, `.voices() -> Result<Vec<(path, fields: Map, bytes)>>`),
`mmvp_shared::blob::table(&mut impl Read) -> Result<Vec<(u64, u64)>>` (slot start and end in the blob file),
`mmvp_shared::index::slots(&[u8]) -> Result<HashSet<(u16, u16)>>` (blob number, slot) and `mmvp_shared::FAMILIES`
(`[[&str; 2]; 2]`: `AssetPackages`, `AssetPackages/Starter`, `ResourcesPackage`, `ResourcesPackage/Starter`),
`mmvp_shared::site::{is_placeholder, Clip, Latest, Manifest, Pack, Packs, LATEST, MANIFEST, PACKS, MAX_FILE_SIZE, VERSION}`,
`mmvp_shared::sha1_hex`. Read their definitions in the repository; do not re-implement them. The three static files the old code
embeds stay as they are and are embedded the same way: `include_str!("../site/_headers")`, `include_str!("../site/index.html")`,
`include_str!("../../../src/lang.js")` (from `dump.rs`). Dependencies in `Cargo.toml`: `anyhow`, `rayon`, `serde_json`, `mmvp-shared`.

Notation: "error `X`" = an `anyhow::Error` whose `{}` Display is exactly `X`; "with context `C`" = the outer message is `C` and the
cause follows under `{:#}` as `C: cause`; "plain error" = an `io::Error` / `serde_json::Error` converted by `?` (no context).

## Out of scope: damaged input that makes the old code panic [source; suspicion #29, #31]

`dump_blob` slices the blob file with the start and end of a slot as `blob::table` returns them, which are not checked against the file
size or each other; a damaged blob can make the old code panic. **Behaviour there is not specified and not compared**; the new code may
return an error instead (preferred). When several blobs fail, which error is returned is unspecified.

## Structure given to the new code

```
// dump.rs
pub fn dump(jp_root: &Path, out: &Path, date: &str, repo: Option<&str>) -> Result<PathBuf>;
// main.rs
fn run(args: &[String]) -> Result<PathBuf>;     // everything main does except printing; args = the command line without the program name
fn main() -> Result<()>;                        // let site = run(&args)?; println!("{}", site.display());
```
(`main` returns the error unchanged, so the process prints Rust's `Error: …` and exits with 1.)

## D1. `dump_blob(path, slots) -> Result<(refs, clips)>` [source]

`refs: Vec<(bundle name, container path, sha1)>`, `clips: Vec<(sha1, fields, bytes)>` (the first payload of each sha1 in this blob).
1. `data = fs::read(path)`, error with context `{path}` (`path.display()`).
2. `table = blob::table(&mut &data[..])`, error with context `{path}`.
3. For each slot number `i` of `slots` (in the order given): `(s, e) = table[i]`, or error `{path}: index references missing slot {i}`;
   `Audio::parse(&data[s..e])` (error with context `{path}#{i}`); `None` (not a bundle, or no AudioClip): next slot.
4. For each `(p, fields, bytes)` of `audio.voices()?` (an error is returned unchanged), in order:
   - skip it if `is_placeholder(bytes.len(), fields["m_Length"] as f64 (0.0 if missing or not a number))` (no JP recording);
   - `h = sha1_hex(&bytes)`; if no clip of this blob has `h` yet, push `(h, fields, bytes)`;
   - push the reference `(audio.name, p, h)` — always, also for a repeated `h`.

## D2. `dump(jp_root, out, date, repo)` [source]

In this order (the first failure returns; nothing is written before step 6):
1. `index = jp_root/AssetPackages/index`; if `try_exists` fails: error with context `{index}`; if it does not exist: error
   `{jp_root}\AssetPackages\index missing: is the JP launcher updating?` (literal backslashes, `jp_root.display()`).
2. Blob list: for each `pkg` of `FAMILIES` flattened, in order: `dir = jp_root/pkg`; `try_exists` failing → error with context `{dir}`;
   not existing → skip the package. `idx = fs::read(dir/index)`, error with context `{pkg}/index missing: is the JP launcher updating?`;
   `index::slots(&idx)`, error with context `{pkg}/index`. Group the `(blob, slot)` pairs by blob number; each blob's slots sorted ascending;
   the blobs in ascending number: `(dir/"{blob:04}.blob", slots)`. The list is in package order, then blob number.
3. `dump_blob` of every entry of the list, in parallel (rayon), results in list order; a failure returns that error.
4. Manifest. Walk the blobs in list order. For each clip `(h, fields, bytes)` of a blob: if `h` is not in `manifest.clips` yet, insert
   `Clip { size: bytes.len(), fields }` and remember `(h, bytes)` as a payload (in first-seen order). For each reference `(name, path, h)`
   of the blob: count the votes of `path`: a list of `(sha1, count)` in first-seen order, where `h` is added with 1 or its count is
   increased by 1; and set `manifest.bundles[name][path] = h` (a later value for the same name and path replaces the earlier one).
   After all blobs: for each `path` with votes, `manifest.default[path]` = the sha1 with the highest count; on a tie the first seen.
   `manifest.version = VERSION`. `raw = serde_json::to_vec(&manifest)` (a failure is a plain error); `manifest_sha1 = sha1_hex(&raw)`.
5. Packs. `packed` = the set of hashes already placed. For each `(bundle, paths)` of `manifest.bundles` (ordered by bundle name, a
   `BTreeMap`) and each `h` of `paths` in path order (`BTreeMap` values): if `h` was not placed yet, place it in this bundle's pack at the
   current end (`(h, offset)`, the payload appended) — so a clip goes into the pack of the first bundle, by name, that uses it. A bundle
   that placed nothing has no pack. If a pack's data is longer than `MAX_FILE_SIZE`: error
   `pack of {bundle}: {len} bytes, Cloudflare Pages allows at most {MAX_FILE_SIZE} per file`. Else its key is `sha1_hex(data)` and
   `packs.packs[key] = Pack { bundle, size: len, clips }` (two packs of equal data share a key; later wins; the data is written once per
   entry anyway). `packs.manifest_sha1 = manifest_sha1`. Then `files = manifest.clips.len() + (number of packs placed) + 7`; if
   `files > 20_000`: error `{files} files: Cloudflare Pages allows at most 20000 files per deployment`.
6. Output directory `site = out/date`. `clear(site)`: remove it with everything in it; "not found" is fine, any other failure is an error
   with context `{site}`. Then `create_dir_all(site/clips)` and `create_dir_all(site/packs)` (plain errors). Then write, each a plain
   error on failure and in this order: `site/clips/<h>` for every payload (first-seen order); `site/packs/<key>` for every pack
   placed (in bundle order); `site/manifest.json` = `raw`; `site/packs.json` = `serde_json::to_vec(&packs)` (compact);
   `site/latest.json` = `serde_json::to_vec_pretty(&Latest { version: VERSION, date, manifest_sha1, clips: manifest.clips.len(),
   bytes: sum of the payload lengths })`; `site/_headers` = the embedded `_headers`.
7. If `repo` is given: `site/index.html` = the embedded landing page with, applied in this order, `{{REPO_URL}}` →
   `https://github.com/` + `repo` with leading and trailing `/` trimmed, `{{DATE}}` → `latest.date`, `{{CLIPS}}` → `latest.clips`,
   `{{MB}}` → `bytes / 1048576.0` formatted `{:.0}`, `{{ID}}` → `latest.manifest_sha1`; and `site/lang.js` = the embedded `lang.js`.
   Without `repo` neither file is written.
8. Report on stderr (not stdout), one `eprintln!`:
   `{blobs} blobs, {paths} paths, {clips} clips ({MB:.1} MB), {bundles} bundles, {packs} packs in {secs:.0}s -> {site}\nvoice version {manifest_sha1}`
   (`blobs` = the list of step 2, `paths` = `manifest.default.len()`, `clips` = `manifest.clips.len()`, `MB` = bytes / 1048576.0,
   `bundles` = `manifest.bundles.len()`, `packs` = `packs.packs.len()`, `secs` = seconds since the start of the call).
   Return `Ok(site)`.

The output depends only on the input and `date` / `repo` (the parallel step is merged in list order).

## M1. The command line `run(args)` [source]

Usage: `mmvp-dumper <jp_root> --date YYYY-MM-DD [--out DIR] [--repo OWNER/REPO]`.
- `opt(k)` = the argument right after the **first** occurrence of `k` in `args` (whatever it looks like), or none if `k` is absent or last.
- `jp_root` = `args[0]`, but only if it does not start with `--`. If there is no such first argument or `opt("--date")` is none: error
  `usage: mmvp-dumper <jp_root> --date YYYY-MM-DD [--out DIR] [--repo OWNER/REPO]`. The date is not checked.
- `out` = `opt("--out")` or `work/pages`; `repo` = `opt("--repo")`.
- `dump(Path(jp_root), Path(out), date, repo)`; its result, or its error unchanged, is `run`'s.

## Properties worth testing [推論]

- Two runs on the same client give byte-identical output directories; the output does not depend on thread timing.
- Every pack's clips lie in its data at the offsets of `packs.json`, and every `bundles` entry's sha1 is in some pack.
