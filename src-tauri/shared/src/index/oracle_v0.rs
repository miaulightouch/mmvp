//! The old `index` (mmvp commit 5d4a4d79ed78c683b9f940c007b0aeefbac52f42), frozen as the oracle of the rebuilt one
//! (docs/spec/package.md, mmvp#18): copied unchanged except that its unit tests are left out and the items that sat in
//! lib.rs (FAMILIES) are appended. Test-only; never edited.
#![allow(dead_code)]
use anyhow::{bail, Result};
use std::collections::{HashMap, HashSet};

pub const INDEX_MAGIC: u32 = 0xE6A9_C3BA;
/// Set in the blob field of a location in the Starter sub-package.
pub const FLAG: u16 = 0x8000;
pub const MASK: u16 = 0x7FFF;
/// The blobs mmvp writes: one per package, alternating between the two so a re-apply never
/// overwrites the file the live index uses. Any other number is a game file.
pub const BLOBS: [u16; 2] = [9876, 9877];

pub fn is_ours(blob: u16) -> bool {
    BLOBS.contains(&(blob & MASK))
}

pub type Key = (u16, u16);

fn rd_u32(buf: &[u8], p: usize) -> Result<u32> {
    match buf.get(p..p + 4) {
        Some(b) => Ok(u32::from_le_bytes(b.try_into().unwrap())),
        None => bail!("index truncated"),
    }
}

/// Byte offsets of every location in the index.
/// -> (asset entry offsets, offsets of the locations the dependencies name)
fn locations(buf: &[u8]) -> Result<(Vec<usize>, Vec<usize>)> {
    if rd_u32(buf, 0)? != INDEX_MAGIC {
        bail!("bad index magic");
    }
    let n = rd_u32(buf, 4)? as usize;
    let main: Vec<usize> = (0..n).map(|k| 8 + 4 * k).collect();
    let mut p = 8 + 4 * n;
    let m = rd_u32(buf, p)? as usize;
    p += 4;
    let mut deps = Vec::new();
    for _ in 0..m {
        deps.push(p);
        let c = rd_u32(buf, p + 4)? as usize;
        p += 8;
        for _ in 0..c {
            deps.push(p);
            p += 4;
        }
        if p > buf.len() {
            bail!("index truncated");
        }
    }
    if rd_u32(buf, p)? as usize != n {
        bail!("unexpected index layout");
    }
    Ok((main, deps))
}

fn pair(buf: &[u8], o: usize) -> (u16, u16) {
    (
        u16::from_le_bytes([buf[o], buf[o + 1]]),
        u16::from_le_bytes([buf[o + 2], buf[o + 3]]),
    )
}

/// (blob, slot) locations the asset entries name, flag masked off.
pub fn slots(buf: &[u8]) -> Result<HashSet<Key>> {
    let (main, _) = locations(buf)?;
    Ok(main
        .iter()
        .map(|&o| {
            let (b, s) = pair(buf, o);
            (b & MASK, s)
        })
        .collect())
}

/// True if the index was written by mmvp (some location points at one of `BLOBS`).
pub fn is_patched(buf: &[u8]) -> Result<bool> {
    Ok(!redirect_blobs(buf)?.is_empty())
}

/// Redirect blob numbers in use anywhere in a (patched) index.
pub fn redirect_blobs(buf: &[u8]) -> Result<HashSet<u16>> {
    let (main, deps) = locations(buf)?;
    Ok(main
        .iter()
        .chain(&deps)
        .map(|&o| pair(buf, o).0 & MASK)
        .filter(|&b| is_ours(b))
        .collect())
}

/// Number of asset entries pointing at our blobs.
pub fn redirected_entries(buf: &[u8]) -> Result<usize> {
    let (main, _) = locations(buf)?;
    Ok(main.iter().filter(|&&o| is_ours(pair(buf, o).0)).count())
}

/// Rewrite every location found in `red[flag]`, the redirects of
/// the family's [base package, Starter sub-package]; the flag is kept.
/// -> (new index bytes, locations changed)
pub fn patch(buf: &[u8], red: &[HashMap<Key, Key>; 2]) -> Result<(Vec<u8>, usize)> {
    let (main, deps) = locations(buf)?;
    let mut out = buf.to_vec();
    let mut apply = |o: usize| -> bool {
        let (b, s) = pair(buf, o);
        let flag = b & FLAG;
        match red[(flag >> 15) as usize].get(&(b & MASK, s)) {
            Some(&(nb, ns)) => {
                out[o..o + 2].copy_from_slice(&(flag | nb).to_le_bytes());
                out[o + 2..o + 4].copy_from_slice(&ns.to_le_bytes());
                true
            }
            None => false,
        }
    };
    let changed = main.iter().chain(&deps).filter(|&&o| apply(o)).count();
    Ok((out, changed))
}

/// Package directories of a client install, relative to its root, as [base package, Starter
/// sub-package] per family; `index::FLAG` selects the member.
pub static FAMILIES: [[&str; 2]; 2] = [
    ["AssetPackages", "AssetPackages/Starter"],
    ["ResourcesPackage", "ResourcesPackage/Starter"],
];
