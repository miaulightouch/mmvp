# Spec: AudioClips of one UnityFS bundle (`mmvp-shared`: `audio`)

Module of mmvp#20 (list: mmvp#9). Written from the old code at commit `5d4a4d79ed78c683b9f940c007b0aeefbac52f42`
(`src-tauri/shared/src/audio.rs`). Every rule is **[source]** (read from that code) or **「推論」** (inferred).

The module `shared/src/audio.rs` (public: `pub mod audio;` in `lib.rs`) finds the AudioClips of a bundle (name, container path,
raw bytes) and replaces chosen clips. It builds on modules that already exist and are given: `crate::unityfs::{self, Bundle}`
(`Bundle::parse(&[u8]) -> Result<Bundle>`, `bundle.nodes: Vec<Node>` with `Node { flags: u32, name: String, .. }`,
`node_data(&mut self, i) -> Result<&[u8]>`, `node_index(&self, &str) -> Option<usize>`,
`unityfs::write(like: &Bundle, nodes: &[(u32, &str, &[u8])]) -> Vec<u8>`), `crate::serialized::{SerializedFile, Obj}`
(`SerializedFile::parse(&[u8])`, `.types[i].class_id/.tree`, `.objects[i]: Obj { path_id: i64, start: usize, size: usize, type_idx: usize }`,
`start` absolute in the node's data), `crate::typetree::{read_object, Val}`
(`read_object(&[TNode], &[u8]) -> Result<Val>`; `Val::{get, str, int, arr, loc, json}`: `get(k)` is the first field named `k` of an
`Obj`; `loc()` is `(offset, size)` of an `Int`/`Float`/`Bool`; `Val::Float` vs `Val::Int`/`Val::Bool` is the node's type),
`crate::sha1_hex(&[u8]) -> String` and `crate::site::is_voice(&str) -> bool`. Read their signatures in the repository; do not
re-implement them. Dependencies: `anyhow`, `serde_json` (`Map`, `Value`, feature `preserve_order` is on: a `Map` keeps insertion order).

Notation: "error `X`" = an `anyhow::Error` whose `{}` Display is exactly `X`; "with context `C`" = the outer message is `C` and the
cause follows under `{:#}`; "propagates" = the error of the callee is returned unchanged.

## Out of scope: damaged input that makes the old code panic [source; suspicion #31]

The old code does `offset + size` and `buf[base + off .. base + off + size]` on numbers read from the bundle without checks, and
the clip's `m_Offset`/`m_Size` are `i64 as usize` (a negative number becomes huge). On such inputs it may panic. **Behaviour there
is not specified and not compared**; the new code may return an error instead (preferred) but must not hang or allocate memory
proportional to an unchecked number. A clip whose stream node is the same node as a SerializedFile node is also unspecified.
Everything else below is exact, error texts included.

## Public items [source]

```
pub struct Audio<'a> { pub name: String, /* private: the bundle, the clips */ }
pub type Voice = (String, Map<String, Value>, Vec<u8>);          // (container path, format fields, raw audio)
pub struct Replacement<'a> { pub fields: &'a Map<String, Value>, pub data: Vec<u8> }
impl<'a> Audio<'a> {
    pub fn parse(raw: &'a [u8]) -> Result<Option<Audio<'a>>>;
    pub fn hashes(&mut self) -> Result<Vec<(String, String)>>;
    pub fn voices(&mut self) -> Result<Vec<Voice>>;
    pub fn replace(self, jp: &HashMap<String, Replacement>) -> Result<(Vec<u8>, usize)>;
}
```
Constants: class ids `AUDIO_CLIP = 83`, `ASSET_BUNDLE = 142`; node flag `NODE_SERIALIZED = 4` (a node is a SerializedFile if
`flags & 4 != 0`); `ALIGN = 32`. `FIELDS` (the AudioClip format fields, in this order):
`m_LoadType, m_Channels, m_Frequency, m_BitsPerSample, m_Length, m_IsTrackerFormat, m_Ambisonic, m_SubsoundIndex, m_CompressionFormat`.

A *clip* (internal) holds: the index `node` of the SerializedFile node it lives in, `obj` = the object's `start` in that node,
`path: Option<String>` (container path), `stream: String` (resource file name), `offset: usize`, `size: usize`, and its `Val`.

## A1. `Audio::parse` [source]

1. If `raw` does not start with the 8 bytes `UnityFS\0`: `Ok(None)` (no bundle parsing at all).
2. `Bundle::parse(raw)?` (errors propagate, e.g. the encrypted-bundle error).
3. `name = ""`, `clips = []`. For each node index `ni` in node order:
   - skip nodes with `flags & 4 == 0`;
   - `data = bundle.node_data(ni)?` (propagates);
   - `sf = SerializedFile::parse(data)` — on error: with context `node {ni}`;
   - skip the node if no type has `class_id == 83`;
   - "read object o" = `read_object(&sf.types[o.type_idx].tree, &data[o.start .. o.start + o.size])` (errors propagate);
   - `paths: HashMap<i64, String>` (new for every node). For each object `o` of class 142, in object order: `v = read o`; if `name`
     is empty (also if an earlier AssetBundle left it empty), `name = v.m_Name` as text, or `""` if missing / not a string. Then for each
     element `pair` of `v.m_Container` (an array; none if missing / not an array): `asset = pair.second.asset`;
     `path = pair.first` as text; if `path` or `asset` is missing, skip the pair; if `asset.m_FileID` is the integer `0` **and**
     `asset.m_PathID` is an integer `id`, then `paths[id] = path` unless `id` already has an entry (the first one wins);
   - for each object `o` of class 83, in object order: `val = read o` (propagates); `res = val.m_Resource`, or error
     `AudioClip without m_Resource`; `m_Source` = `res.m_Source` as text or `""`; `stream` = the part after the last `/`
     (the whole text if none); `num(k)` = `res.k` as integer or `0`, then `as usize`; push the clip with
     `path = paths.get(o.path_id).cloned()`, `offset = num("m_Offset")`, `size = num("m_Size")`.
4. No clips: `Ok(None)`. Else `Ok(Some(Audio { bundle, name, clips }))`.

`name` therefore comes only from nodes that hold an AudioClip type; the container paths of one node only apply to clips of that node.

## A2. Clip bytes (internal helper) [source]

`bytes(i)` of clip `i`: `ri = bundle.node_index(stream)` or error `stream {stream} not in bundle`; `d = bundle.node_data(ri)?`
(propagates); `d[offset .. offset + size]` or error `clip past end of stream`. (Checked in this order.)

## A3. `hashes` [source]

For each clip in order: skip clips whose `path` is `None`; skip a clip whose path is already in the output (this check happens
**before** its bytes are read, so a repeated path with a bad stream raises no error); else push `(path, sha1_hex(bytes(i)?))`
(propagates). Result: one entry per distinct path, in the order of the first clip with it.

## A4. `voices` [source]

For each clip in order (duplicates of a path are **not** merged): skip clips without a path or whose path is not `site::is_voice`.
`fields` = for each name in `FIELDS` in order, the entry `(name, val.name.json())` if the field exists and has a JSON form
(`Val::json`: numbers and booleans; a NaN/infinite float, a string, an object etc. leave the entry out). The output element is
`(path, fields, bytes(i)?.to_vec())`. Result: in clip order.

## A5. `replace` [source]

`jp` maps container paths to replacements. A clip is *hit* if it has a path and `jp` has it.

1. `nodes` = the data of **every** node (`node_data(i)?` for `i` in order, copied; propagates).
2. `streams` = the `stream` names of the hit clips, sorted (byte order of the text) and deduplicated.
3. `replaced = 0`. For each stream name in that order:
   - `ri = node_index(stream)` or error `stream {stream} not in bundle`; `old` = the data of node `ri` (the node's slot in `nodes` is emptied);
   - `list` = **all** clips (hit or not) with that stream, stable-sorted by `offset`;
   - `buf` = empty. For each clip `c` of `list`:
     - `rep` = the replacement for `c.path` if `c` is hit, else none;
     - `data` = `rep.data`, or else `old[c.offset .. c.offset + c.size]` or error `clip past end of {stream}`;
     - pad `buf` with zero bytes to the next multiple of 32 (a multiple already: no padding; the first clip starts at 0);
     - `res = c.val.m_Resource`; in node `c.node`'s data (`sf`), with `base = c.obj`: `set(sf, base, res.m_Offset, buf.len())?` then
       `set(sf, base, res.m_Size, data.len())?`; if `rep`: for each `(k, v)` of `rep.fields` in the map's order:
       `set(sf, base, c.val.k, v)?` (`c.val.k` is the clip's top-level field `k`, which may be missing: then `set` fails), and `replaced += 1`;
     - append `data` to `buf`;
   - node `ri` becomes `buf` (no trailing padding). Streams with no hit clip are left as they were.
4. Result: `(unityfs::write(&bundle, &[(node.flags, node.name, data)…] in node order), replaced)`. `replaced` counts clips
   (two clips with the same replaced path count twice).

Every error is the first one met in the order above; the function returns the error and no bundle.

### `set(buf, base, field, v)` [source]

- `field` is `None`: error `AudioClip field missing`.
- `field.loc()` is `None`: error `AudioClip field is not a primitive`; else `(off, size)`.
- If `field` is a `Val::Float`: `x = v.as_f64()` or error `expected number, got {v}` (`{v}` = the JSON text of `v`, a string
  is shown with its quotes); the bytes are `x as f32` little-endian if `size == 4`, else `x` as `f64` little-endian.
- Otherwise (`Int`, `Bool`): `x = v.as_i64()`, else `v.as_u64() as i64`, else `v.as_bool()` as 0/1; none of them: error
  `expected integer, got {v}` (so a JSON number with a fraction, e.g. `3.0`, is an error here). The bytes are the first `size` bytes of
  `x` little-endian (truncation).
- The bytes are written at `buf[base + off .. base + off + size]`.

## Properties worth testing [推論]

- A bundle without a hit clip comes out with every node's data unchanged (only the container layout is rewritten by `unityfs::write`).
- After `replace`, every rewritten clip's `m_Offset` is a multiple of 32 and its `m_Size` is the new length; only `m_Offset`,
  `m_Size` and the replacement's fields differ inside the SerializedFile (fixed-size fields, nothing moves).
