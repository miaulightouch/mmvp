//! The package `index`: which bundle each asset is in, and which bundles each bundle depends on.
//!
//! A **location** is 4 bytes: `u16` blob field, `u16` slot (little-endian). The blob field's top bit ([`FLAG`])
//! marks the Starter sub-package; the other 15 bits ([`MASK`]) are the blob number.
//!
//! Layout of an index:
//!
//! ```text
//! 0        u32  INDEX_MAGIC
//! 4        u32  n                       number of asset entries
//! 8        n * location                 the asset entries ("main" locations)
//! 8+4n     u32  m                       number of dependency groups
//!          m * group:  location, u32 c, c * location
//! p        u32  n again                 must equal n
//! ...      anything after (not read)
//! ```
//!
//! Every function here first reads the layout (private helper `locations`) and fails with its error.

use std::collections::{HashMap, HashSet};

use anyhow::{bail, Result};

/// Package families: per family, `[base package, Starter sub-package]`, as directory names under a client root,
/// with `/` separators. The member is selected by [`FLAG`].
pub static FAMILIES: [[&str; 2]; 2] = [
    ["AssetPackages", "AssetPackages/Starter"],
    ["ResourcesPackage", "ResourcesPackage/Starter"],
];

/// The first four bytes of an index (little-endian `u32`).
pub const INDEX_MAGIC: u32 = 0xE6A9_C3BA;
/// The top bit of a location's blob field: marks the Starter sub-package.
pub const FLAG: u16 = 0x8000;
/// The other 15 bits of a location's blob field: the blob number.
pub const MASK: u16 = 0x7FFF;
/// The blobs mmvp writes: any other number is a game file.
pub const BLOBS: [u16; 2] = [9876, 9877];
/// `(blob, slot)`: the blob number with the flag cleared, and the slot.
pub type Key = (u16, u16);

/// The byte offsets of the locations of an index: the main ones, and those of the groups.
struct Locations {
    main: Vec<usize>,
    groups: Vec<usize>,
}

fn truncated() -> anyhow::Error {
    anyhow::anyhow!("index truncated")
}

/// `u32` at `off`, or `None` if fewer than 4 bytes are there.
fn u32_at(buf: &[u8], off: u64) -> Option<u32> {
    let start = usize::try_from(off).ok()?;
    let bytes = buf.get(start..start.checked_add(4)?)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Reads the layout, with the checks in their order (see the module documentation).
fn locations(buf: &[u8]) -> Result<Locations> {
    let len = buf.len() as u64;
    // 1. magic
    let magic = u32_at(buf, 0).ok_or_else(truncated)?;
    if magic != INDEX_MAGIC {
        bail!("bad index magic");
    }
    // 2. n
    let n = u64::from(u32_at(buf, 4).ok_or_else(truncated)?);
    // 3. m, then the groups. `m` is read before the main offsets are listed, so a huge `n` that does not fit
    // the buffer fails here without allocating.
    let m = u32_at(buf, 8 + 4 * n).ok_or_else(truncated)?;
    let main = (0..n).map(|k| (8 + 4 * k) as usize).collect();
    let mut groups = Vec::new();
    let mut p = 8 + 4 * n + 4;
    for _ in 0..m {
        let own = p;
        let c = u64::from(u32_at(buf, p + 4).ok_or_else(truncated)?);
        p += 8;
        let after = p + 4 * c;
        if after > len {
            return Err(truncated());
        }
        groups.push(own as usize);
        groups.extend((0..c).map(|k| (p + 4 * k) as usize));
        p = after;
    }
    // 4. n again
    let again = u32_at(buf, p).ok_or_else(truncated)?;
    if u64::from(again) != n {
        bail!("unexpected index layout");
    }
    Ok(Locations { main, groups })
}

/// The location at `off` (already known to lie inside `buf`): blob field and slot.
fn location(buf: &[u8], off: usize) -> (u16, u16) {
    (
        u16::from_le_bytes([buf[off], buf[off + 1]]),
        u16::from_le_bytes([buf[off + 2], buf[off + 3]]),
    )
}

/// Whether `blob & MASK` is one of [`BLOBS`] (the flag is ignored). No error.
pub fn is_ours(blob: u16) -> bool {
    BLOBS.contains(&(blob & MASK))
}

/// The set of `(blob & MASK, slot)` over the main locations.
pub fn slots(buf: &[u8]) -> Result<HashSet<Key>> {
    let locs = locations(buf)?;
    Ok(locs
        .main
        .iter()
        .map(|&off| {
            let (blob, slot) = location(buf, off);
            (blob & MASK, slot)
        })
        .collect())
}

/// The set of `blob & MASK` over the main locations and every group location, keeping only those for which
/// [`is_ours`] holds.
pub fn redirect_blobs(buf: &[u8]) -> Result<HashSet<u16>> {
    let locs = locations(buf)?;
    Ok(locs
        .main
        .iter()
        .chain(&locs.groups)
        .map(|&off| location(buf, off).0)
        .filter(|&blob| is_ours(blob))
        .map(|blob| blob & MASK)
        .collect())
}

/// Whether the index is patched: [`redirect_blobs`] is not empty.
pub fn is_patched(buf: &[u8]) -> Result<bool> {
    Ok(!redirect_blobs(buf)?.is_empty())
}

/// How many **main** locations have a blob field for which [`is_ours`] holds (the flag is ignored).
pub fn redirected_entries(buf: &[u8]) -> Result<usize> {
    let locs = locations(buf)?;
    Ok(locs
        .main
        .iter()
        .filter(|&&off| is_ours(location(buf, off).0))
        .count())
}

/// A copy of `buf` in which every location (main ones first, then the groups', in the reading's order) is
/// rewritten if found in the redirect table.
///
/// With `flag` = the location's blob field `& FLAG`, the table is `red[(flag >> 15) as usize]` (0 base package,
/// 1 Starter) and the key is `(blob field & MASK, slot)`. If the table has `(nb, ns)` for it, the blob field
/// becomes `flag | nb` (`nb` is **not** masked) and the slot `ns`, both as little-endian `u16`, in place.
/// Lookups use the original bytes, writes go to the copy, so one rewrite never affects another. Returns the copy
/// (same length as `buf`) and the number of locations rewritten. A location not in the table is unchanged.
pub fn patch(buf: &[u8], red: &[HashMap<Key, Key>; 2]) -> Result<(Vec<u8>, usize)> {
    let locs = locations(buf)?;
    let mut out = buf.to_vec();
    let mut rewritten = 0;
    for &off in locs.main.iter().chain(&locs.groups) {
        let (blob, slot) = location(buf, off);
        let flag = blob & FLAG;
        if let Some(&(nb, ns)) = red[(flag >> 15) as usize].get(&(blob & MASK, slot)) {
            out[off..off + 2].copy_from_slice(&(flag | nb).to_le_bytes());
            out[off + 2..off + 4].copy_from_slice(&ns.to_le_bytes());
            rewritten += 1;
        }
    }
    Ok((out, rewritten))
}

#[cfg(test)]
mod tests {
    use super::*;

    type Loc = (u16, u16);

    fn put_u32(v: &mut Vec<u8>, x: u32) {
        v.extend_from_slice(&x.to_le_bytes());
    }

    fn put_loc(v: &mut Vec<u8>, (blob, slot): Loc) {
        v.extend_from_slice(&blob.to_le_bytes());
        v.extend_from_slice(&slot.to_le_bytes());
    }

    /// A well-formed index with `trailer` bytes after the second `n`.
    fn build(main: &[Loc], groups: &[(Loc, Vec<Loc>)], trailer: usize) -> Vec<u8> {
        let mut v = Vec::new();
        put_u32(&mut v, INDEX_MAGIC);
        put_u32(&mut v, main.len() as u32);
        for &l in main {
            put_loc(&mut v, l);
        }
        put_u32(&mut v, groups.len() as u32);
        for (own, deps) in groups {
            put_loc(&mut v, *own);
            put_u32(&mut v, deps.len() as u32);
            for &d in deps {
                put_loc(&mut v, d);
            }
        }
        put_u32(&mut v, main.len() as u32);
        v.resize(v.len() + trailer, 0xAB);
        v
    }

    fn err_of<T>(r: Result<T>) -> String {
        match r {
            Ok(_) => panic!("expected an error"),
            Err(e) => e.to_string(),
        }
    }

    /// Every public function on `buf` fails with the same text `want`.
    fn all_fail_with(buf: &[u8], want: &str) {
        assert_eq!(err_of(slots(buf)), want);
        assert_eq!(err_of(redirect_blobs(buf)), want);
        assert_eq!(err_of(is_patched(buf)), want);
        assert_eq!(err_of(redirected_entries(buf)), want);
        assert_eq!(err_of(patch(buf, &Default::default())), want);
    }

    // P1, constants

    #[test]
    fn families_and_constants() {
        assert_eq!(
            FAMILIES,
            [
                ["AssetPackages", "AssetPackages/Starter"],
                ["ResourcesPackage", "ResourcesPackage/Starter"]
            ]
        );
        assert_eq!(INDEX_MAGIC, 0xE6A9_C3BA);
        assert_eq!(FLAG, 0x8000);
        assert_eq!(MASK, 0x7FFF);
        assert_eq!(BLOBS, [9876, 9877]);
        assert_eq!(FLAG | MASK, u16::MAX);
    }

    #[test]
    fn is_ours_ignores_flag() {
        assert!(is_ours(9876));
        assert!(is_ours(9877));
        assert!(is_ours(9876 | FLAG));
        assert!(is_ours(9877 | FLAG));
        assert!(!is_ours(9875));
        assert!(!is_ours(9878));
        assert!(!is_ours(0));
        assert!(!is_ours(FLAG));
        assert!(!is_ours(u16::MAX));
    }

    // Reading and its errors, in order

    #[test]
    fn truncated_before_magic() {
        for len in 0..4 {
            all_fail_with(&INDEX_MAGIC.to_le_bytes()[..len], "index truncated");
        }
    }

    #[test]
    fn bad_magic() {
        let mut v = Vec::new();
        put_u32(&mut v, INDEX_MAGIC ^ 1);
        all_fail_with(&v, "bad index magic");
        // Checked before anything else, whatever follows.
        put_u32(&mut v, 0xFFFF_FFFF);
        all_fail_with(&v, "bad index magic");
        // A valid index with a bad magic.
        let mut good = build(&[(1, 2)], &[], 0);
        good[0] ^= 0xFF;
        all_fail_with(&good, "bad index magic");
    }

    #[test]
    fn truncated_n() {
        let mut v = Vec::new();
        put_u32(&mut v, INDEX_MAGIC);
        all_fail_with(&v, "index truncated");
        v.extend_from_slice(&[1, 0, 0]);
        all_fail_with(&v, "index truncated");
    }

    #[test]
    fn truncated_m() {
        // n = 1 but the main location and m are not (fully) there.
        let mut v = Vec::new();
        put_u32(&mut v, INDEX_MAGIC);
        put_u32(&mut v, 1);
        all_fail_with(&v, "index truncated");
        put_loc(&mut v, (1, 1));
        all_fail_with(&v, "index truncated");
        v.extend_from_slice(&[0, 0, 0]);
        all_fail_with(&v, "index truncated");
    }

    #[test]
    fn truncated_group() {
        let full = build(&[(1, 1)], &[((2, 2), vec![(3, 3), (4, 4)])], 0);
        // Cut anywhere inside the groups (after m, before the final n): index truncated.
        let groups_at = 8 + 4 + 4;
        let final_n_at = full.len() - 4;
        for len in groups_at..=final_n_at {
            all_fail_with(&full[..len], "index truncated");
        }
        // And the final n itself, partially there.
        for len in final_n_at..full.len() {
            all_fail_with(&full[..len], "index truncated");
        }
        // The whole thing is fine.
        assert!(slots(&full).is_ok());
    }

    #[test]
    fn truncated_beats_layout_mismatch() {
        // Group dependencies run past the end, and the bytes where n "again" would be differ from n.
        let mut v = Vec::new();
        put_u32(&mut v, INDEX_MAGIC);
        put_u32(&mut v, 0);
        put_u32(&mut v, 1); // m
        put_loc(&mut v, (1, 1));
        put_u32(&mut v, 3); // c = 3, but only one location follows
        put_loc(&mut v, (2, 2));
        put_u32(&mut v, 7);
        all_fail_with(&v, "index truncated");
    }

    #[test]
    fn unexpected_layout() {
        let mut v = build(&[(1, 1), (2, 2)], &[((3, 3), vec![(4, 4)])], 0);
        let at = v.len() - 4;
        v[at] = 3;
        all_fail_with(&v, "unexpected index layout");
        v[at] = 0;
        all_fail_with(&v, "unexpected index layout");
    }

    #[test]
    fn huge_counts_do_not_allocate_or_panic() {
        // n = u32::MAX in a tiny buffer.
        let mut v = Vec::new();
        put_u32(&mut v, INDEX_MAGIC);
        put_u32(&mut v, u32::MAX);
        put_u32(&mut v, 0);
        all_fail_with(&v, "index truncated");
        // m = u32::MAX.
        let mut v = Vec::new();
        put_u32(&mut v, INDEX_MAGIC);
        put_u32(&mut v, 0);
        put_u32(&mut v, u32::MAX);
        put_u32(&mut v, 0);
        put_u32(&mut v, 0);
        all_fail_with(&v, "index truncated");
        // c = u32::MAX.
        let mut v = Vec::new();
        put_u32(&mut v, INDEX_MAGIC);
        put_u32(&mut v, 0);
        put_u32(&mut v, 1);
        put_loc(&mut v, (1, 1));
        put_u32(&mut v, u32::MAX);
        all_fail_with(&v, "index truncated");
    }

    #[test]
    fn trailing_bytes_are_not_read() {
        let main = [(9876, 1), (5, 6)];
        let plain = build(&main, &[], 0);
        let long = build(&main, &[], 8);
        assert_eq!(slots(&plain).unwrap(), slots(&long).unwrap());
        assert_eq!(patch(&long, &Default::default()).unwrap().0, long);
    }

    #[test]
    fn empty_index() {
        let v = build(&[], &[], 0);
        assert!(slots(&v).unwrap().is_empty());
        assert!(redirect_blobs(&v).unwrap().is_empty());
        assert!(!is_patched(&v).unwrap());
        assert_eq!(redirected_entries(&v).unwrap(), 0);
        let (out, n) = patch(&v, &Default::default()).unwrap();
        assert_eq!((out, n), (v, 0));
    }

    // Functions

    #[test]
    fn slots_masks_flag_and_reads_main_only() {
        let v = build(
            &[(5, 1), (5 | FLAG, 1), (9876 | FLAG, 7), (6, 2)],
            &[((100, 100), vec![(101, 101)])],
            4,
        );
        let got = slots(&v).unwrap();
        let want: HashSet<Key> = [(5, 1), (9876, 7), (6, 2)].into_iter().collect();
        assert_eq!(got, want);
    }

    #[test]
    fn redirect_blobs_main_and_groups() {
        let v = build(
            &[(1, 1), (9876 | FLAG, 7)],
            &[
                ((2, 2), vec![(9877, 3), (3, 3)]),
                ((9877 | FLAG, 4), vec![]),
                ((9876, 9), vec![(9876 | FLAG, 1)]),
            ],
            0,
        );
        let want: HashSet<u16> = [9876, 9877].into_iter().collect();
        assert_eq!(redirect_blobs(&v).unwrap(), want);
        assert!(is_patched(&v).unwrap());

        // Only in a group's dependency.
        let v = build(&[(1, 1)], &[((2, 2), vec![(9877, 3)])], 0);
        let want: HashSet<u16> = [9877].into_iter().collect();
        assert_eq!(redirect_blobs(&v).unwrap(), want);
        // Only as a group's own location.
        let v = build(&[(1, 1)], &[((9876, 2), vec![])], 0);
        let want: HashSet<u16> = [9876].into_iter().collect();
        assert_eq!(redirect_blobs(&v).unwrap(), want);
    }

    #[test]
    fn is_patched_false_without_ours() {
        let v = build(&[(1, 1), (2 | FLAG, 2)], &[((3, 3), vec![(4, 4)])], 0);
        assert!(redirect_blobs(&v).unwrap().is_empty());
        assert!(!is_patched(&v).unwrap());
    }

    #[test]
    fn redirected_entries_counts_main_only_ignoring_flag() {
        let v = build(
            &[(9876, 1), (9877 | FLAG, 2), (1, 3), (9876, 1)],
            &[((9876, 0), vec![(9877, 0)])],
            0,
        );
        assert_eq!(redirected_entries(&v).unwrap(), 3);
        // Group-only occurrences do not count.
        let v = build(&[(1, 1)], &[((9876, 0), vec![(9877, 0)])], 0);
        assert_eq!(redirected_entries(&v).unwrap(), 0);
    }

    // patch

    fn table(entries: &[(Key, Key)]) -> HashMap<Key, Key> {
        entries.iter().copied().collect()
    }

    #[test]
    fn patch_rewrites_main_and_groups_and_counts() {
        let v = build(
            &[(1, 10), (2, 20), (3, 30)],
            &[((1, 10), vec![(2, 20), (4, 40)]), ((5, 50), vec![])],
            4,
        );
        let red = [
            table(&[((1, 10), (9876, 0)), ((2, 20), (9876, 1))]),
            HashMap::new(),
        ];
        let (out, n) = patch(&v, &red).unwrap();
        // main (1,10) and (2,20), group own (1,10), dep (2,20): four rewrites.
        assert_eq!(n, 4);
        assert_eq!(out.len(), v.len());
        let want = build(
            &[(9876, 0), (9876, 1), (3, 30)],
            &[((9876, 0), vec![(9876, 1), (4, 40)]), ((5, 50), vec![])],
            4,
        );
        assert_eq!(out, want);
        // The input is untouched.
        assert_eq!(
            slots(&v).unwrap(),
            [(1, 10), (2, 20), (3, 30)].into_iter().collect()
        );
    }

    #[test]
    fn patch_selects_table_by_flag_and_keeps_flag() {
        let v = build(
            &[(7, 1), (7 | FLAG, 1)],
            &[((7 | FLAG, 1), vec![(7, 1)])],
            0,
        );
        let red = [table(&[((7, 1), (9876, 2))]), table(&[((7, 1), (9877, 3))])];
        let (out, n) = patch(&v, &red).unwrap();
        assert_eq!(n, 4);
        let want = build(
            &[(9876, 2), (9877 | FLAG, 3)],
            &[((9877 | FLAG, 3), vec![(9876, 2)])],
            0,
        );
        assert_eq!(out, want);

        // Only the Starter table has the key: base-package locations stay.
        let red = [HashMap::new(), table(&[((7, 1), (9877, 3))])];
        let (out, n) = patch(&v, &red).unwrap();
        assert_eq!(n, 2);
        let want = build(
            &[(7, 1), (9877 | FLAG, 3)],
            &[((9877 | FLAG, 3), vec![(7, 1)])],
            0,
        );
        assert_eq!(out, want);
    }

    #[test]
    fn patch_lookup_key_is_masked_blob_and_slot() {
        // A key for another slot, or with the flag bit set in the key, does not match.
        let v = build(&[(7 | FLAG, 1)], &[], 0);
        let red = [
            HashMap::new(),
            table(&[((7, 2), (1, 1)), ((7 | FLAG, 1), (1, 1))]),
        ];
        let (out, n) = patch(&v, &red).unwrap();
        assert_eq!((out, n), (v, 0));
    }

    #[test]
    fn patch_new_blob_is_not_masked() {
        // nb with its top bit set is or-ed in as is: flag | nb.
        let v = build(&[(7, 1), (7 | FLAG, 1)], &[], 0);
        let red = [
            table(&[((7, 1), (0x8005, 4))]),
            table(&[((7, 1), (0x0005, 4))]),
        ];
        let (out, n) = patch(&v, &red).unwrap();
        assert_eq!(n, 2);
        assert_eq!(out, build(&[(0x8005, 4), (0x8005, 4)], &[], 0));
        // flag 0 with nb having the top bit: the result has the top bit too.
        let red = [table(&[((7, 1), (0xFFFF, 0))]), HashMap::new()];
        let (out, _) = patch(&v, &red).unwrap();
        assert_eq!(out, build(&[(0xFFFF, 0), (7 | FLAG, 1)], &[], 0));
    }

    #[test]
    fn patch_lookups_use_original_bytes() {
        // A -> B and B -> A at once: a rewrite must not feed another lookup.
        let v = build(&[(1, 1), (2, 2)], &[((1, 1), vec![(2, 2)])], 0);
        let red = [table(&[((1, 1), (2, 2)), ((2, 2), (1, 1))]), HashMap::new()];
        let (out, n) = patch(&v, &red).unwrap();
        assert_eq!(n, 4);
        assert_eq!(out, build(&[(2, 2), (1, 1)], &[((2, 2), vec![(1, 1)])], 0));
    }

    #[test]
    fn patch_counts_identity_rewrites() {
        let v = build(&[(1, 1)], &[], 0);
        let red = [table(&[((1, 1), (1, 1))]), HashMap::new()];
        let (out, n) = patch(&v, &red).unwrap();
        assert_eq!((out, n), (v, 1));
    }

    #[test]
    fn patch_nothing_found_returns_same_bytes() {
        let v = build(&[(1, 1)], &[((2, 2), vec![(3, 3)])], 6);
        let (out, n) = patch(&v, &Default::default()).unwrap();
        assert_eq!((out, n), (v, 0));
    }

    #[test]
    fn patch_then_redirect_queries() {
        let v = build(&[(1, 1), (2, 2)], &[((1, 1), vec![(2, 2)])], 0);
        assert!(!is_patched(&v).unwrap());
        let red = [table(&[((1, 1), (9876, 0))]), HashMap::new()];
        let (out, _) = patch(&v, &red).unwrap();
        assert!(is_patched(&out).unwrap());
        assert_eq!(redirected_entries(&out).unwrap(), 1);
    }
}

#[cfg(test)]
mod diff;
#[cfg(test)]
mod oracle_v0;
