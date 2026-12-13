# Spec: voice source (`mmvp` crate: `net`, `patcher::voices`)

Module of mmvp#21 (list: mmvp#9). Written from the old code at commit `5d4a4d79ed78c683b9f940c007b0aeefbac52f42`
(`src-tauri/src/net.rs`, `src-tauri/src/patcher/voices.rs`). Every rule is **[source]** (read from that code) or **「推論」**
(inferred).

Two files of the crate `mmvp` (`src-tauri/src`): `net.rs` (declared `mod net;` in `lib.rs`, private to the crate) and
`patcher/voices.rs` (`pub mod voices;` in `patcher/mod.rs`, which re-exports `Source` and `Voices`). They are given and **not part of
this module**: `crate::i18n::Lang` and the `tr!` macro (`tr!(lang, "English {x}", "中文 {x}", args…)` formats like `format!`; `lang.zh`
picks the Chinese text), `mmvp_shared::site::{Latest, Manifest, Pack, Packs, LATEST, MANIFEST, PACKS, VERSION}` (`Manifest::lookup`,
`Manifest.clips: BTreeMap<sha1, Clip { size: u64, fields: Map }>`, `Packs { manifest_sha1, packs: BTreeMap<pack sha1, Pack { bundle,
size: u64, clips: Vec<(clip sha1, offset u64)> }> }`, `Latest { version, date, manifest_sha1, clips, bytes }`),
`mmvp_shared::sha1_hex(&[u8]) -> String`, and `patcher::install::{exists, remove_if_exists}` (both `pub(crate)`; `exists(&Path) ->
Result<bool>` errors with context = the path; `remove_if_exists(&Path) -> Result<()>` ignores "not found", else errors with context =
the path). Read their definitions in the repository; do not re-implement them. Dependencies already in `Cargo.toml`: `anyhow`,
`rayon`, `serde_json`, `ureq = "2"`. Callers: `lib.rs`, `update.rs` (`net::get`), `patcher/install.rs` (`Voices` and its methods); keep
their signatures.

Notation: "error `X`" = an `anyhow::Error` whose `{}` Display is exactly `X`; "with context `C`" = the outer message (`{}`) is `C` and
the cause follows under `{:#}` as `C: cause`; "plain error" = an `io::Error` converted by `?` (no context).

## Out of scope: hostile or damaged input that makes the old code panic or allocate wildly [source; suspicion]

The old code does `Vec::with_capacity(Content-Length)` before reading a body, `o + size` on an offset taken from `packs.json`, and
reads whole files and bodies into memory. A server that lies about `Content-Length`, or a `packs.json` with an offset near
`usize::MAX`, can make it abort or panic. **Behaviour there is not specified and not compared**; the new code may return an error
instead (preferred) but must not allocate memory proportional to an unchecked number or panic.

## N1. `net` [source]

- `pub const PARALLEL: usize = 16;`
- One shared `ureq::Agent` for the whole process (built once, on first use): connect timeout 15 s, overall timeout 120 s,
  `max_idle_connections_per_host(PARALLEL * 2)`; other settings are `ureq`'s defaults (so redirects are followed as `ureq` does).
- `pub fn get(url: &str, progress: &dyn Fn(u64, u64)) -> Result<Vec<u8>>`: GET `url` into memory. Up to **3 attempts**; before attempt
  `n ≥ 1` it sleeps `500 << n` milliseconds (1 s, then 2 s). On one attempt:
  1. `agent.get(url).call()`:
     - `Err(ureq::Error::Status(code, _))` with `code` in `400..500`: **no retry**, return error `{url}: HTTP {code}` at once;
     - any other `Err(e)` (a 5xx status, a transport error): remember `last = e.to_string()` (the text of the `ureq` error) and go to
       the next attempt;
  2. `total` = the response's `Content-Length` header parsed as `u64`, or 0 if absent / not a number;
  3. read the body in chunks of up to 64 KiB, from a reader limited to **512 MiB** (a longer body is silently cut at 512 MiB and
     returned as success). After each non-empty chunk call `progress(received_so_far, total)`. End of body: return the bytes. A read
     error: `last = e.to_string()` and the next attempt (the body starts again from 0, `progress` restarts from the first chunk).
  After the third failed attempt: error `{url}: {last}`.
- `progress` is called on the calling thread. It is never called for an empty body or before the first chunk arrives.

## V1. `Source` [source]

`#[derive(Clone, Debug)] pub struct Source(String)`; private field.
- `pub fn new(s: &str) -> Source`: `s` with **all** trailing `/` removed.
- private `get(&self, rel: &str) -> Result<Vec<u8>>`: if the text starts with `http://` or `https://`: `net::get("{base}/{rel}", &|_, _| {})`
  (errors unchanged). Otherwise a local directory: `std::fs::read(base joined with rel)`, error with context `{base}/{rel}`.
- `pub fn latest(&self, lang: Lang) -> Result<Latest>`: read `LATEST` (`latest.json`) (error of `get` unchanged); parse it as a
  `serde_json::Value`, error with context `latest.json`; the field `version` of that value must be the unsigned integer `VERSION`
  (`as_u64() == Some(VERSION)`; a missing field, a string, `4.0`, an array root… all fail it); if not: error
  `tr!(lang, "Voice source format {} is not supported; update the program", "語音來源格式不符（{}），請更新程式", v)` where `v` is the
  `version` value shown with `Display` (`null` if the field is missing or the root is not an object). Then `serde_json::from_value::<Latest>`,
  error with context `latest.json`.

## V2. `Voices` [source]

`pub struct Voices { source, pub latest: Latest, manifest, packs, cache: PathBuf, pub(crate) lang: Lang }` (other fields private; `latest`
is the voice version: `latest.manifest_sha1`).

### `Voices::open(source: Source, cache: &Path, lang: Lang) -> Result<Voices>`
In this order, the first failure returns (nothing is created on disk):
1. `latest = source.latest(lang)?`.
2. `raw = source.get(MANIFEST)?` (`manifest.json`); if `sha1_hex(&raw) != latest.manifest_sha1`: error
   `tr!(lang, "manifest.json does not match latest.json (voices being updated? try again later)", "manifest.json 與 latest.json 不符（語音正在更新？請稍後再試）")`.
3. `manifest = serde_json::from_slice::<Manifest>(&raw)`, error with context `manifest.json`.
4. `packs = serde_json::from_slice::<Packs>(&source.get(PACKS)?)` (`packs.json`), error with context `packs.json`.
5. if `packs.manifest_sha1 != latest.manifest_sha1`: error `tr!(lang, "packs.json does not match latest.json (voices being updated? try again later)", "packs.json 與 latest.json 不符（語音正在更新？請稍後再試）")`.
6. The cache directory is `cache.join("clips")` (not created here).

### `lookup(&self, bundle: &str, path: &str) -> Option<&str>`
`manifest.lookup(bundle, path)`.

### `fields(&self, sha1: &str) -> Option<&Map<String, Value>>`
The `fields` of `manifest.clips[sha1]`, `None` if the clip is not in the manifest.

### `fetch(&self, need: &HashSet<String>, progress: &(dyn Fn(u64, u64) + Sync)) -> Result<()>`
Download the packs that hold clips of `need` that are not cached yet, check them, and put all their clips in the cache.
1. `create_dir_all(cache)` — a failure is a *plain error*.
2. `missing` = the hashes `h` of `need` for which `install::exists(cache/h)?` is false (a failed check returns its error).
3. `packs` = the entries of `packs.json` (in the key order of the map) that have at least one clip hash in `missing`. `packed` = every
   clip hash of those packs. If some hash of `missing` is not in `packed`: error
   `tr!(lang, "voice {h} is in no pack", "語音 {h} 不在任何 pack 裡")` for one such hash `h` (which one is unspecified if there are several).
4. `size(h)` = `manifest.clips[h].size as usize`, or 0 if `h` is not in the manifest. `total` = the sum of the `size` of the chosen packs
   (as declared in `packs.json`). A thread pool of `PARALLEL` threads (a failure to build it is an error, unchanged) works the packs in
   parallel; the first failure ends the run and is returned (with several failures, which one is unspecified, and so is how many other
   packs were still written). For one pack `ph`:
   a. `data = source.get("packs/{ph}")?`;
   b. if `sha1_hex(&data) != ph`: error `tr!(lang, "pack {ph}: incomplete download", "pack {ph} 下載不完整")`;
   c. for every `(h, off)` of the pack's clips in order — **all** of them, whether cached or not: the slice
      `data[off .. off + size(h)]` (none if `off` does not fit `usize` or the slice is out of range) must exist and have SHA1 `h`, else
      error `tr!(lang, "pack {ph} does not match the manifest", "pack {ph} 與 manifest 不符")` (clips before it are already written);
      write the slice to `cache/h` with the extension replaced by `part` (`<h>.part`; a plain error on failure), then rename it to `cache/h`
      (plain error), so an existing file is overwritten;
   d. then `progress(done, total)` once for the pack, where `done` is the running total of the lengths of the downloaded pack files of all
      packs finished so far, this one included (called from the pool's threads, in completion order).
5. Success: `Ok(())`. If `missing` is empty nothing is downloaded and `progress` is never called (the directory of step 1 still exists).

### `clip(&self, sha1: &str) -> Result<Vec<u8>>`
`std::fs::read(cache/sha1)`; failure: error with context `tr!(lang, "voice {sha1} is not in the cache", "語音 {sha1} 不在快取")` (cause: the
`io::Error`). If `sha1_hex(&data) != sha1`: delete the file with `install::remove_if_exists(..)?` (its error if that fails), then error
`tr!(lang, "cached voice {sha1} is damaged; apply again", "快取的語音 {sha1} 損壞，請重新套用")`. Else the bytes.

### `prune_cache(&self) -> Result<()>`
Delete the cached clips that the manifest does not list. A cache directory that does not exist (`NotFound` on listing): `Ok(())`. Any other
failure to list it: error with context = the cache path (`display()`); an unreadable entry: error with the same context. Every entry
whose file name (lossy UTF-8) is not a key of `manifest.clips` is removed with `install::remove_if_exists(entry path)?` — so leftover
`.part` files go too, and a directory inside the cache is an error (a file removal of a directory fails). The listing order is the
file system's, so after an error which entries are already gone is unspecified.

## Properties worth testing [推論]

- Over a local directory and over HTTP the same site gives the same results; the `latest.json` / `manifest.json` / `packs.json` reads
  happen once each, in that order, and each needed pack is requested once on success.
- On a 4xx a request is made once; on a 5xx or a body cut short it is made three times (3 s of sleeping in all).
