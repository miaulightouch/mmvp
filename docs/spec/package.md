# Spec: package formats (`mmvp-shared`: `blob`, `index`, `FAMILIES`, `blob_no`)

Module of mmvp#18 (list: mmvp#9). Written from the old code at commit `5d4a4d79ed78c683b9f940c007b0aeefbac52f42`.
Every rule is **[source]** (read from that code) or **「推論」** (inferred). The module is a leaf. It may use `anyhow`
(`Result`, `bail!`, `Context`) and `std` only. Paths are the contract: other crates import these exact paths.

Notation: "error `X`" = an `anyhow::Error` whose `Display` (`{}`) is exactly `X`; "io error" = the `std::io::Error` of the
operation, converted with `?` and not wrapped (its `Display` is the OS's or `std`'s text, e.g. `failed to fill whole buffer`).
Integers in files are little-endian unless said.

## P1. Package families [source]

`pub static mmvp_shared::FAMILIES: [[&str; 2]; 2]` =
`[["AssetPackages", "AssetPackages/Starter"], ["ResourcesPackage", "ResourcesPackage/Starter"]]`: per family, [base package,
Starter sub-package], as directory names under a client root, with `/` separators. The member is selected by `index::FLAG`.

## P2. `pub fn mmvp_shared::blob_no(name: &str) -> Option<u16>` [source]

Blob number of a file name `NNNN.blob`: `name` must end with `.blob` (exactly, case-sensitive); the rest is parsed as
a decimal `u16` with Rust's `str::parse::<u16>()` rules (digits only, leading zeros allowed, one leading `+` allowed, no sign
`-`, no spaces, no `_`, no empty string, at most 65535). Otherwise `None`. Examples: `"0003.blob"` → 3, `"9876.blob"` → 9876,
`"+3.blob"` → 3, `"65536.blob"`, `".blob"`, `"a.blob"`, `"3.BLOB"`, `"3.blob "`, `"3"` → `None`.

## P3. `blob` (module `mmvp_shared::blob`) [source]

A `.blob` file: a header, then the bundles, one per slot.

```
offset 0   u32  MAGIC            (0xE5A9C3BA)
offset 4   u32  hdr_end          end of the header = 8 + 4 * slot count
offset 8   u32* ends             one per slot: the end offset of that slot, in file order
hdr_end    ...  the bundles' bytes, one after the other
```

`pub const MAGIC: u32 = 0xE5A9_C3BA;`

### P3.1 `pub fn table(r: &mut impl Read) -> Result<Vec<(u64, u64)>>`

`r` is at the start of a blob (a file, or a slice of its bytes). Steps, in order, with the errors of each:
1. Read exactly 8 bytes (`read_exact`; a shorter input is the io error).
2. `magic` = first four bytes, `hdr_end` = next four, as `u64`. If `magic != MAGIC` or `hdr_end < 8`: error `not a blob`.
3. Read exactly `hdr_end - 8` more bytes (`read_exact`; short input is the io error). The size is taken as given, with no
   upper bound. 「推論」 hazard, not specified: a corrupt `hdr_end` near 4 GiB makes the old code allocate that much; tests
   never use one (suspicion for a separate issue, #29).
4. If that number of bytes is not a multiple of 4: error `blob header of {hdr_end} bytes is malformed` (`hdr_end` in decimal).
5. Result: one `(start, end)` per 4-byte group, `end` = the group as `u32` widened to `u64`; `start` of the first = `hdr_end`, of
   each later one = the previous `end`. Ends are not checked for order or against the file size.

Only the header is read; `r` is left right after it (at `hdr_end`).

### P3.2 `pub struct Writer`

An append-only blob writer: bundles go in as they arrive (slot = arrival order); `finish` writes the header. Private state: path,
the open file (absent once finished), the declared `count`, the end offsets so far, the position.

- `pub fn create(path: PathBuf, count: usize) -> Result<Self>`:
  1. If `count > 65536` (`u16::MAX as usize + 1`): error `{path}: {count} bundles do not fit a blob` (`path` as
     `path.display()`), before touching the file system.
  2. Create the file (`File::create`: replaces an existing one); failure: an error with context `create {path}` (the io error is
     its cause: `{}` prints only `create {path}`, `{:#}` prints `create {path}: <io error>`).
  3. Seek to `8 + 4 * count` (io error on failure); the position is that number.
- `pub fn append(&mut self, data: &[u8]) -> Result<u16>`: write all of `data` at the position (io error), add its length to the
  position; if the position is now greater than `u32::MAX`: error `{path}: over 4 GiB` (the data is already written and the
  position advanced, and no end is recorded); else record the position as the next end and return the slot number
  = (number of recorded ends − 1) `as u16` (truncating). More appends than `count` are not refused here.
- `pub fn finish(mut self) -> Result<()>`:
  1. If the number of recorded ends differs from `count`: error `{path}: {recorded} of {count} bundles written`.
  2. Header = `MAGIC`, `8 + 4 * count` as `u32`, then every end as `u32`. Seek to 0, write all of it, `sync_all` (io errors).
  3. Mark finished (the file is closed when the writer is dropped).
- Drop: a writer dropped **without** having finished (including one whose `finish` returned an error, and one whose `create`
  succeeded but was never finished) closes the file and removes it from disk, ignoring any error of the removal. A finished writer
  leaves the file.

The file a finished writer leaves, read by `table`, gives the slots of the appended bundles in order.

## P4. `index` (module `mmvp_shared::index`) [source]

The package `index`: which bundle each asset is in, and which bundles each bundle depends on. A **location** is 4 bytes: `u16`
blob field, `u16` slot. The blob field's top bit (`FLAG`) marks the Starter sub-package; the other 15 bits (`MASK`) are the blob
number.

Public items: `pub const INDEX_MAGIC: u32 = 0xE6A9_C3BA;` `pub const FLAG: u16 = 0x8000;` `pub const MASK: u16 = 0x7FFF;`
`pub const BLOBS: [u16; 2] = [9876, 9877];` (the blobs mmvp writes: any other number is a game file) `pub type Key = (u16, u16);`
(blob number with the flag cleared, slot) and the functions below. `Key` is a `(blob, slot)` pair.

### P4.1 Layout and its reading (private helper `locations`, used by every function below)

```
0        u32  INDEX_MAGIC
4        u32  n                       number of asset entries
8        n * location                 the asset entries ("main" locations)
8+4n     u32  m                       number of dependency groups
         m * group:  location, u32 c, c * location        (the group's own location, how many it depends on, those)
p        u32  n again                 must equal n
...      anything after (not read; the old writer puts 4 bytes per entry here: 「推論」, unknown)
```

Reading checks, in this order; any failure is the error shown, and nothing else is checked:
1. fewer than 4 bytes at offset 0: error `index truncated`; value ≠ `INDEX_MAGIC`: error `bad index magic`.
2. `n` at 4 (fewer than 4 bytes there: `index truncated`). The main offsets are `8 + 4k` for `k < n`.
3. `m` at `8 + 4n` (not enough bytes: `index truncated`). Then for each group in order: its location at `p`, `c` at `p + 4` (not
   enough bytes for `c`: `index truncated`), `p += 8`, then `c` dependency locations (`p += 4` each); after the `c` locations, if
   `p` is greater than the length: `index truncated`.
4. `u32` at `p` (not enough bytes: `index truncated`); if it is not equal to `n`: error `unexpected index layout`.

The result is the main offsets, and the offsets of every location of the groups in file order (each group's own location, then its
dependency locations). 「推論」 hazard, not specified, never tested (suspicion for a separate issue, #29): `n` or `c` near 2^32
make the old code allocate tens of GiB before it finds the file too short.

### P4.2 Functions (each fails with the reading's error)

- `pub fn is_ours(blob: u16) -> bool`: `BLOBS` contains `blob & MASK`. (No error.)
- `pub fn slots(buf: &[u8]) -> Result<HashSet<Key>>`: the set of `(blob & MASK, slot)` over the main locations.
- `pub fn redirect_blobs(buf: &[u8]) -> Result<HashSet<u16>>`: the set of `blob & MASK` over the main locations and every group
  location, keeping only those for which `is_ours` holds.
- `pub fn is_patched(buf: &[u8]) -> Result<bool>`: `redirect_blobs` is not empty.
- `pub fn redirected_entries(buf: &[u8]) -> Result<usize>`: how many **main** locations have a blob field for which `is_ours`
  holds (the flag is ignored).
- `pub fn patch(buf: &[u8], red: &[HashMap<Key, Key>; 2]) -> Result<(Vec<u8>, usize)>`: a copy of `buf` in which every location
  (main ones first, then the groups', in the reading's order) is rewritten if found in the redirect table: with `flag` = the
  location's blob field `& FLAG`, the table is `red[(flag >> 15) as usize]` (0 base package, 1 Starter), the key is
  `(blob field & MASK, slot)`. If the table has `(nb, ns)` for it, the blob field becomes `flag | nb` (`nb` is **not** masked) and the
  slot `ns`, both as little-endian `u16`, in place. Lookups use the original bytes, writes go to the copy, so one rewrite never
  affects another. Returns the copy (same length as `buf`) and the number of locations rewritten. A location not in the table is
  unchanged.

## P5. Visibility [source]

`mmvp_shared::{FAMILIES, blob_no}`; `mmvp_shared::blob::{MAGIC, table, Writer}`; `mmvp_shared::index::{INDEX_MAGIC, FLAG, MASK,
BLOBS, Key, is_ours, slots, is_patched, redirect_blobs, redirected_entries, patch}`. Nothing else public. `Writer` is not `Clone`
or `Debug`; it implements `Drop` as in P3.2.
