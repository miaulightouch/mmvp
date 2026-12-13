//! The old `blob` (mmvp commit 5d4a4d79ed78c683b9f940c007b0aeefbac52f42), frozen as the oracle of the rebuilt one
//! (docs/spec/package.md, mmvp#18): copied unchanged except that its unit tests are left out and the items that sat in
//! lib.rs (blob_no) are appended. Test-only; never edited.
#![allow(dead_code)]
use anyhow::{bail, Context, Result};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

pub const MAGIC: u32 = 0xE5A9_C3BA;

/// (start, end) of every slot; `r` is at the start of a blob (a file, or its bytes).
pub fn table(r: &mut impl Read) -> Result<Vec<(u64, u64)>> {
    let mut h = [0u8; 8];
    r.read_exact(&mut h)?;
    let (magic, hdr_end) = (
        u32::from_le_bytes(h[..4].try_into()?),
        u32::from_le_bytes(h[4..].try_into()?) as u64,
    );
    if magic != MAGIC || hdr_end < 8 {
        bail!("not a blob");
    }
    let mut raw = vec![0u8; (hdr_end - 8) as usize];
    r.read_exact(&mut raw)?;
    let (ends, rest) = raw.as_chunks::<4>();
    if !rest.is_empty() {
        bail!("blob header of {} bytes is malformed", hdr_end);
    }
    let mut prev = hdr_end;
    Ok(ends
        .iter()
        .map(|&c| {
            let end = u32::from_le_bytes(c) as u64;
            (std::mem::replace(&mut prev, end), end)
        })
        .collect())
}

/// Append-only blob writer: bundles go in as they arrive (slot = arrival order), `finish` writes the
/// header. Dropping an unfinished writer deletes the file.
pub struct Writer {
    path: PathBuf,
    f: Option<File>, // None once finished
    count: usize,
    ends: Vec<u32>,
    pos: u64,
}

impl Writer {
    /// A blob of exactly `count` bundles at `path` (replaced if it exists).
    pub fn create(path: PathBuf, count: usize) -> Result<Self> {
        if count > u16::MAX as usize + 1 {
            bail!("{}: {count} bundles do not fit a blob", path.display());
        }
        let mut f = File::create(&path).with_context(|| format!("create {}", path.display()))?;
        let hdr_end = 8 + 4 * count as u64;
        f.seek(SeekFrom::Start(hdr_end))?;
        Ok(Writer {
            path,
            f: Some(f),
            count,
            ends: Vec::with_capacity(count),
            pos: hdr_end,
        })
    }

    /// -> slot of the appended bundle
    pub fn append(&mut self, data: &[u8]) -> Result<u16> {
        self.f.as_mut().unwrap().write_all(data)?;
        self.pos += data.len() as u64;
        if self.pos > u32::MAX as u64 {
            bail!("{}: over 4 GiB", self.path.display());
        }
        self.ends.push(self.pos as u32);
        Ok((self.ends.len() - 1) as u16)
    }

    pub fn finish(mut self) -> Result<()> {
        if self.ends.len() != self.count {
            bail!(
                "{}: {} of {} bundles written",
                self.path.display(),
                self.ends.len(),
                self.count
            );
        }
        let mut hdr = Vec::with_capacity(8 + 4 * self.count);
        hdr.extend(MAGIC.to_le_bytes());
        hdr.extend((8 + 4 * self.count as u32).to_le_bytes());
        self.ends.iter().for_each(|e| hdr.extend(e.to_le_bytes()));
        let f = self.f.as_mut().unwrap();
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&hdr)?;
        f.sync_all()?;
        self.f = None;
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if let Some(f) = self.f.take() {
            drop(f); // close before deleting
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Blob number of a file name `NNNN.blob`.
pub fn blob_no(name: &str) -> Option<u16> {
    name.strip_suffix(".blob")?.parse().ok()
}
