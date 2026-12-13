# Spec: Unity container reading and writing (`mmvp-shared`: `rd`, `serialized`, `typetree`, `unityfs`)

Module of mmvp#19 (list: mmvp#9). Written from the old code at commit `5d4a4d79ed78c683b9f940c007b0aeefbac52f42`.
Every rule is **[source]** (read from that code) or **「推論」** (inferred). Four private modules of the crate `mmvp-shared`
(`mod rd; mod serialized; mod typetree; mod unityfs;` in `lib.rs`; items are `pub` inside them and used by `audio.rs` and
the tests). `common_strings` (`crate::common_strings::COMMON_STRINGS: &[(u32, &str)]`, sorted by the number, generated from
UnityPy) is **given data, not part of this module**: use it, do not rewrite it. Dependencies: `anyhow`, `serde_json`
(`Value`, `Number`), `lz4_flex = "0.11"` (features `std`, `safe-decode`, `safe-encode`; use `lz4_flex::block::{compress, decompress}`).

Notation: "error `X`" = an `anyhow::Error` whose `{}` Display is exactly `X` (when a rule says "with context `C`", the outer message
is `C` and the cause follows under `{:#}`). Integers are read by the endianness the reader has at that moment.

## Out of scope: damaged input that makes the old code panic or abort [source; suspicion #31]

The old code reads counts and sizes from the input and uses them unchecked: `negative i32 as usize`, `n * 32`, `pos + n`,
`data_offset + start + size`, `Vec::with_capacity(count)`, `&raw[raw.len() - ci_size..]`, `self.nodes[i]`, `cstr` after `align`
moved the position past the end. On some inputs these panic (debug builds, which `cargo test` uses, panic on overflow) or try to
allocate gigabytes. **For such inputs the behaviour is not specified and not compared**: the new code may return an error instead
(preferred) but must not hang. It must not allocate memory proportional to a count it has not yet checked against the input.
Everything else below is exact, error texts included.

## U1. `rd::Rd` — byte reader [source]

```
pub struct Rd<'a> { pub buf: &'a [u8], pub pos: usize, pub be: bool }
```
- `pub fn new(buf, be) -> Rd` (position 0).
- `pub fn take(&mut self, n: usize) -> Result<&'a [u8]>`: if `pos + n > buf.len()`: error `read past end ({pos} + {n} > {len})` (decimal,
  `pos` before the call), position unchanged. Else the next `n` bytes, position advanced.
- `u8()`, `u16()`, `i16()`, `u32()`, `i32()`, `u64()`, `i64()`: `take` of the size, then the number from those bytes, big-endian if
  `self.be` else little-endian. Errors are `take`'s.
- `cstr(&mut self) -> Result<String>`: the bytes from `pos` up to the first `0`; none: error `unterminated string` (position
  unchanged); else the text with invalid UTF-8 replaced (`String::from_utf8_lossy(..).into_owned()`), position moved just past the `0`.
- `align(&mut self, n: usize)`: `pos` rounded up to a multiple of `n` (`usize::next_multiple_of`); no bounds check.

## U2. `serialized` — SerializedFile (format 22) [source]

Public items: `pub struct TNode { pub ty: String, pub name: String, pub level: u8, pub byte_size: i32, pub meta: u32 }` (derives `Clone`,
`Debug`); `pub struct SType { pub class_id: i32, pub tree: Vec<TNode> }` (no derives); `pub struct Obj { pub path_id: i64, pub start: usize,
pub size: usize, pub type_idx: usize }` (`Clone`, `Copy`, `Debug`; `start` is the absolute offset of the object's data in the file);
`pub struct SerializedFile { pub types: Vec<SType>, pub objects: Vec<Obj> }` (no derives); `impl SerializedFile { pub fn parse(buf: &[u8]) -> Result<Self> }`.

### U2.1 `parse(buf)` — steps in order; the first failing one decides
1. Reader on `buf`, **big-endian**. `take(8)` (metadata size and file size: unused). `version = u32`; if `version != 22`: error
   `unsupported SerializedFile version {version}`. `take(4)` (unused data offset).
2. `u8`: if non-zero: error `big-endian SerializedFile not supported`. `take(3)`. `u32` (unused), `i64` (unused), `data_offset = i64 as usize`,
   `i64` (unused).
3. Switch the reader to **little-endian** for everything after. `cstr` (Unity version, unused). `i32` (platform, unused). `u8` type-tree flag:
   if zero: error `SerializedFile without type trees`.
4. `tc = i32 as usize` types. For each: `class_id = i32`; `u8` (stripped, unused); `script_idx = i16`; if `class_id == 114` or
   (`class_id < 0` and `script_idx >= 0`): `take(16)` (script id). `take(16)` (old type hash). The type's tree = `read_tree` (U2.2).
   `deps = i32 as usize`; `take(4 * deps)`. Push `SType { class_id, tree }`.
5. `oc = i32 as usize` objects. For each: `align(4)` (absolute: the position counts from the start of `buf`); `path_id = i64`; `start = i64 as usize`;
   `size = u32 as usize`; `type_idx = i32 as usize`. If `type_idx >= types.len()`: error `object type index out of range`. If
   `data_offset + start + size > buf.len()`: error `object data past end of file`. Push `Obj { path_id, start: data_offset + start, size, type_idx }`.
6. `Ok(SerializedFile { types, objects })`. Bytes after the last object are not examined.
Errors of `Rd` (`read past end`, `unterminated string`) pass through unchanged when a read fails.

### U2.2 `read_tree` (private)
`n = i32 as usize` nodes; `sbuf_len = i32 as usize`; `raw = take(n * 32)`; `sbuf = take(sbuf_len)`. Each node is 32 bytes, in the
reader's current endianness (little): `u16` (version, unused), `level: u8`, `u8` (flags, unused), `type_off: u32`, `name_off: u32`,
`byte_size: i32`, `i32` (index, unused), `meta: u32`; the remaining 8 bytes are ignored. `ty = str_at(sbuf, type_off)`, `name = str_at(sbuf, name_off)`.
`str_at(sbuf, v)`: if `v & 0x8000_0000 != 0`: `common(v & 0x7FFF_FFFF)`. Else the bytes of `sbuf` from `min(v, sbuf.len())` up to the first `0` (or the end),
lossy UTF-8 as above. `common(off)`: the text for `off` in `COMMON_STRINGS` (binary search by number) if there is one, else `off` written in decimal.

## U3. `typetree` — type-tree driven object reader [source]

```
#[derive(Clone, Debug)]
pub enum Val {
    Int  { v: i64, off: usize, size: usize },
    Bool { v: bool, off: usize },
    Float{ v: f64, off: usize, size: usize },
    Str(String),
    Bytes,                       // byte arrays are skipped
    Arr(Vec<Val>),
    Obj(Vec<(String, Val)>),     // fields in tree order
}
```
`off` is the byte offset of the value inside the object's data (so a fixed-size field can be overwritten in place).

Methods on `Val` (all `pub`): `get(&self, k: &str) -> Option<&Val>`: for `Obj` the value of the **first** field named `k`, else `None`. `str() -> Option<&str>` (`Str`).
`int() -> Option<i64>` (`Int` only). `arr() -> Option<&[Val]>` (`Arr`). `loc() -> Option<(usize, usize)>`: `Int`/`Float` give `(off, size)`, `Bool` gives `(off, 1)`, others `None`.
`json() -> Option<serde_json::Value>`: `Int` → number, `Bool` → boolean, `Float` → `serde_json::Number::from_f64(v)` as a number (`None` for NaN or infinity), others `None`.

### U3.1 `pub fn read_object(tree: &[TNode], data: &[u8]) -> Result<Val>`
Empty `tree`: error `empty type tree`. Otherwise a **little-endian** reader on `data`, `read_node(tree, 0)`; if the position is not `data.len()`: error
`type tree read {pos} of {len} bytes`. Errors of `read_node` pass through.

### U3.2 `read_node(tree, i)` (private); `off` = the position at entry; node `n = tree[i]`
`children(i)`: the indices `j > i` of the nodes that follow `i` while their `level > n.level`, keeping those whose `level == n.level + 1`.
By `n.ty` (exact, case-sensitive):

| `ty` | read | value |
|---|---|---|
| `SInt8` | `u8` as `i8` | `Int{v, off, size 1}` |
| `UInt8`, `char` | `u8` | `Int` size 1 |
| `bool` | `u8` | `Bool{ v: byte != 0, off }` |
| `SInt16`, `short` | `i16` | `Int` size 2 |
| `UInt16`, `unsigned short` | `u16` | `Int` size 2 |
| `SInt32`, `int`, `Type*` | `i32` | `Int` size 4 |
| `UInt32`, `unsigned int` | `u32` | `Int` size 4 |
| `SInt64`, `long long` | `i64` | `Int` size 8 |
| `UInt64`, `unsigned long long`, `FileSize` | `u64` as `i64` | `Int` size 8 |
| `float` | `u32` bits as `f32`, widened to `f64` | `Float{ size 4 }` |
| `double` | `u64` bits as `f64` | `Float{ size 8 }` |
| anything else | see below | |

Anything else, with `ch = children(i)`:
1. `ty == "string"`: `len = i32`, converted with `usize::try_from` (negative: the conversion's own `TryFromIntError`, passed on with `?`; its text is the standard library's and depends on the toolchain: `number too small to fit in target type` on Rust 1.100);
   `take(len)`; `Str(lossy UTF-8)`; then if `ch` has a first child and its `meta & 0x4000 != 0`: `align(4)`.
2. else if `ch.len() == 2` and `tree[ch[0]].name == "size"` and (`ty == "Array"` or `ty == "TypelessData"` or `name == "Array"`): `count = i32` via `usize::try_from` (as above, the same error);
   `e = tree[ch[1]]`; if `e.byte_size == 1` and `e.ty` is one of `UInt8`, `SInt8`, `char`, `bool`: `take(count)`, value `Bytes`; else `Arr` of `count` values, each
   `read_node(ch[1])`, stopping at the first error.
3. else if `ch.len() == 1` and `tree[ch[0]].ty == "Array"`: the value of `read_node(ch[0])` itself (a vector or map has one `Array` child).
4. else `Obj` of `(tree[c].name, read_node(c))` for each `c` in `ch`, in order (no children: an empty `Obj`, nothing read).
Afterwards, for **every** node (primitive or not): if `n.meta & 0x4000 != 0`: `align(4)` (relative to the start of `data`).
Reads use `Rd`, so a short input gives `read past end (…)` errors. Do not limit recursion depth.

## U4. `unityfs` — UnityFS asset bundle (format 6–8) [source]

Public items: `pub struct Node { pub offset: u64, pub size: u64, pub flags: u32, pub name: String }` (`Clone`, `Debug`);
`pub struct Bundle<'a>` (no derives) with `pub version: u32`, `pub player_ver: String`, `pub engine_ver: String`, `pub nodes: Vec<Node>` and private state;
`impl<'a> Bundle<'a> { pub fn parse(raw: &'a [u8]) -> Result<Self>; pub fn node_data(&mut self, i: usize) -> Result<&[u8]>; pub fn node_index(&self, name: &str) -> Option<usize> }`;
`pub fn write(like: &Bundle, nodes: &[(u32, &str, &[u8])]) -> Vec<u8>`; and the private `fn write_raw(version: u32, player_ver: &str, engine_ver: &str,
nodes: &[(u32, &str, &[u8])]) -> Vec<u8>` which `write` calls with `like`'s version and strings (**keep this exact private signature**: the tests call it).
Constants: chunk 0x20000; flag masks: compression `0x3F`, directory combined `0x40`, info at end `0x80`, pad at start `0x200`, encrypted `0x400`.

### U4.1 `decompress(src, usize, comp)` (private)
`comp` 0: a copy of `src`. 2 or 3: `lz4_flex::block::decompress(src, usize)` with context `lz4 decompress` (outer message `lz4 decompress`, cause = the crate's error).
Any other: error `unsupported compression {comp}`.

### U4.2 `Bundle::parse(raw)` — steps in order
1. Reader on `raw`, **big-endian**. `cstr`: if not `UnityFS`: error `not UnityFS`. `version = u32`; `player_ver = cstr`; `engine_ver = cstr`; `i64` (size, unused);
   `ci_size = u32 as usize`; `ui_size = u32 as usize`; `flags = u32`.
2. If `flags & 0x400 != 0`: error `encrypted bundle`. If `version >= 7`: `align(16)` (position counted from the start of `raw`).
3. `info_c`: if `flags & 0x80 != 0`, the last `ci_size` bytes of `raw`; else `take(ci_size)`. Then if `flags & 0x200 != 0` and `flags & 0x80 == 0`: `align(16)`.
4. `info = decompress(info_c, ui_size, flags & 0x3F)` (U4.1; errors pass through).
5. Reader on `info`, big-endian: `take(16)` (hash, unused); `nb = i32 as usize` blocks; the position of the first block's compressed bytes `src` = the main reader's current position (after step 3);
   per block `usize: u32`, `csize: u32`, `flags: u16`, then `src += csize` for the next one. If the final `src > raw.len()`: error `block data past end of bundle`.
6. `nn = i32 as usize` nodes, each `offset: u64`, `size: u64`, `flags: u32`, `name = cstr`. (The data after the last node in `info` is ignored.)
7. The bundle holds the blocks and nodes; **no block is decompressed yet** (see U4.3).
All `Rd` errors (`read past end …`, `unterminated string`) pass through unchanged.

### U4.3 Lazy blocks: `node_data(i)` and `ensure(end)`
`node_data(i)`: node `i` (an index out of range panics: out of scope), `o = offset as usize`, `s = size as usize`, `ensure(o + s)`, then `data[o..o + s]` of the decompressed stream.
`ensure(end)`: while the decompressed stream so far is shorter than `end` and blocks remain: decompress the next block (`decompress(raw[src..src + csize], usize, flags as u32 & 0x3F)`;
errors pass through), append **the bytes it returned** (their number may differ from `usize`), advance. Afterwards, if the stream is still shorter than `end`: error
`bundle data shorter than node table says`. Observable: blocks are only decompressed as far as a call needs; a node that lies in the early blocks can be read when a later block is corrupt,
and the corrupt block's error comes only from a call that reaches it. Blocks already decompressed are kept.
`node_index(name)`: the index of the **first** node with that name.

### U4.4 `write` and `write_raw` — the LZ4 layout of `save(packer="lz4")` [source]
Given `nodes` (flags, name, data):
1. `file_data` = all node data concatenated. For each chunk of `file_data` of up to 0x20000 bytes: `c = lz4_flex::block::compress(chunk)`; if `c.len() >= chunk.len()` the chunk is stored raw
   (block `(chunk.len(), chunk.len(), flags 0)`), else `c` is stored (block `(chunk.len(), c.len(), flags 2)`). (No chunk when `file_data` is empty: zero blocks.)
2. `info` = 16 zero bytes; the block count as `i32`; per block `usize u32`, `csize u32`, `flags u16`; the node count as `i32`; per node the running offset `u64` (starting at 0, adding each data length),
   the data length `u64`, `flags u32`, the name bytes and a `0` — all **big-endian**. `info_c = lz4_flex::block::compress(&info)`.
3. Output: `UnityFS` and a `0`; `version` as `u32`; `player_ver` bytes and `0`; `engine_ver` bytes and `0`; the total file size as `i64` (written last, in place: the final length of the output); `info_c.len()` as `u32`;
   `info.len()` as `u32`; flags `2 | 0x40 | 0x80` (= `0xC2`) as `u32`; if `version >= 7`: zero bytes until the length is a multiple of 16; the packed chunks; `info_c`. All big-endian.
Byte-for-byte the same as the old output for the same input.

## U5. Visibility [source]
`rd::Rd`; `serialized::{TNode, SType, Obj, SerializedFile}`; `typetree::{Val, read_object}`; `unityfs::{Node, Bundle, write}` as above, plus the private `write_raw`. Nothing else is `pub`;
`audio.rs` and the tests use exactly these.
