# Spec: voice-site schema and voice rules (`mmvp-shared::site`)

Module of mmvp#17 (list: mmvp#9). Written from the old code at commit `5d4a4d79ed78c683b9f940c007b0aeefbac52f42`.
Every rule is **[source]** (read from that code) or **「推論」** (inferred: the code marks it so, or the evidence is one sample).
The module is a leaf: it depends only on `serde` (derive), `serde_json` (`Map`, `Value`; the `preserve_order` feature is on in
this workspace, so a `Map` keeps insertion order) and `std::collections::BTreeMap`.

## S1. Constants [source]

| name | type | value |
|---|---|---|
| `VERSION` | `u32` | `4` |
| `LATEST` | `&str` | `"latest.json"` |
| `MANIFEST` | `&str` | `"manifest.json"` |
| `PACKS` | `&str` | `"packs.json"` |
| `MAX_FILE_SIZE` | `u64` | `25 << 20` (26 214 400) |
| `MIN_BYTES_PER_SEC` | `f64` | `1000.0` |

All `pub`, in module `site`. `MAX_FILE_SIZE` is the largest file Cloudflare Pages accepts in one deployment.

## S2. `is_voice(path: &str) -> bool` [source; the rule itself 「推論」]

True exactly when, after lower-casing the ASCII letters of `path` (every other character, including non-ASCII, unchanged),
either:

1. the text contains `/voice/`; or
2. the text contains `_vo` at some position `i` and the byte right after it (byte `i+3`) exists and is one of `_`, `x`, or
   an ASCII digit `0`–`9`.

Any other path is false, including the empty string, `…_vo` at the very end, and `_vo` followed by another letter, `-`, `.`
or a non-ASCII byte. Every occurrence of `_vo` is tried (a later occurrence can satisfy the rule when an earlier one does not).
「推論」: the rule was generalised from the asset paths of the JP and TW clients (`docs/research.md`); a voice named another
way is left out, a sound effect that happens to match is taken as a voice. Do not "improve" it.

## S3. `is_placeholder(bytes: usize, length: f64) -> bool` [source; threshold 「推論」]

True exactly when `length > 0.0` **and** `(bytes as f64) < MIN_BYTES_PER_SEC * length`. Both comparisons are the plain `f64`
ones: `length` NaN, zero or negative gives false; `length` +infinity gives true for every `bytes`; `bytes` is converted to `f64`
first (the usual `as` rounding for large values). 「推論」: the 1000 bytes/second threshold comes from one JP version.

## S4. `Latest` [source]

```
struct Latest { version: u32, date: String, manifest_sha1: String, clips: usize, bytes: u64 }
```

Derives: `Serialize`, `Deserialize`, `Clone`, `Debug`, and no others. All fields `pub`. JSON object, member names = field
names, in this order. `serde` derive defaults: unknown members are ignored when reading; a missing member is an error.

## S5. `Clip` [source]

```
struct Clip { size: u64, fields: Map<String, Value> }
```

Derives: `Serialize`, `Deserialize`, and no others. Fields `pub`. `fields` is the AudioClip format fields (`m_Length`,
`m_Channels`, …) in field order: a `serde_json::Map<String, Value>`, which keeps the order of its members.
JSON: `{"size":N,"fields":{…}}`; the format fields are a nested object, not flattened into the clip (added after the blind
implementation had to guess this; the diff tests confirm it).

## S6. `Manifest` [source]

```
struct Manifest {
    version: u32,
    clips:   BTreeMap<String, Clip>,                  // sha1 -> clip
    default: BTreeMap<String, String>,                // container path -> most common sha1
    bundles: BTreeMap<String, BTreeMap<String, String>>, // bundle name -> container path -> sha1
}
```

Derives: `Serialize`, `Deserialize`, and no others. Fields `pub`, in this order. Written as compact JSON by the dumper; the
member order is part of the format, because the SHA1 of the manifest's bytes is the voice version id. `BTreeMap` makes the keys
sorted.

### S6.1 `Manifest::lookup(&self, bundle: &str, path: &str) -> Option<&str>` [source]

If `bundles` has an entry for `bundle` **and** that entry has `path`: that sha1. Otherwise, if `default` has `path`: that sha1.
Otherwise `None`. A bundle that exists but lacks the path falls back to `default`; a bundle that does not exist falls back to
`default`. The result borrows from `self`.

## S7. `Packs` and `Pack` [source]

```
struct Packs { manifest_sha1: String, packs: BTreeMap<String, Pack> }   // pack sha1 -> pack
struct Pack  { bundle: String, size: u64, clips: Vec<(String, u64)> }   // (clip sha1, offset) in file order
```

Derives: `Serialize`, `Deserialize`, and no others, for both. Fields `pub`, in this order. A `Pack`'s `clips` is a JSON array of
two-element arrays `[sha1, offset]`. `manifest_sha1` is the manifest the packs belong to; a client ignores packs of another one.

## S8. Layout of the site (documentation, no code) [source]

`latest.json` = `Latest`; `manifest.json` = `Manifest` (content only); `packs.json` = `Packs`; `packs/<sha1>` = the JP clips of one
bundle concatenated, content-addressed; `clips/<sha1>` = raw FSB5 audio, only for clients up to v0.2. The module's doc comment
says this.

## S9. Visibility and path [source]

Every item above is `pub` in `mmvp_shared::site`; nothing else is exported from it. Other code imports
`mmvp_shared::site::{Latest, Manifest, Pack, Packs, Clip, LATEST, MANIFEST, PACKS, VERSION, MAX_FILE_SIZE, MIN_BYTES_PER_SEC,
is_voice, is_placeholder}`.
