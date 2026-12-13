//! `.blob` files: a header, then the bundles, one per slot.
//!
//! ```text
//! offset 0   u32  MAGIC            (0xE5A9C3BA)
//! offset 4   u32  hdr_end          end of the header = 8 + 4 * slot count
//! offset 8   u32* ends             one per slot: the end offset of that slot, in file order
//! hdr_end    ...  the bundles' bytes, one after the other
//! ```
//!
//! Integers in files are little-endian. [`table`] reads the header of a blob, [`Writer`] writes a blob
//! append-only, and [`blob_no`] gives the blob number of a file name `NNNN.blob`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use anyhow::{bail, Context, Result};

/// The first four bytes of a blob (little-endian `u32`).
pub const MAGIC: u32 = 0xE5A9_C3BA;

/// Blob number of a file name `NNNN.blob`: `name` must end with `.blob` (exactly, case-sensitive); the rest is
/// parsed as a decimal `u16` with Rust's `str::parse::<u16>()` rules (digits only, leading zeros allowed, one
/// leading `+` allowed, no sign `-`, no spaces, no `_`, no empty string, at most 65535). Otherwise `None`.
pub fn blob_no(name: &str) -> Option<u16> {
    name.strip_suffix(".blob")?.parse::<u16>().ok()
}

/// Reads the table of a blob: one `(start, end)` per slot.
///
/// `r` is at the start of a blob (a file, or a slice of its bytes). Reads exactly 8 bytes, then (if the magic and
/// `hdr_end` are valid) exactly `hdr_end - 8` more; a shorter input is the io error of `read_exact`. Errors:
/// `not a blob` (wrong magic, or `hdr_end < 8`) and `blob header of {hdr_end} bytes is malformed` (the bytes after
/// the first 8 are not a multiple of 4). `start` of the first slot is `hdr_end`, of each later one the previous
/// `end`. Ends are not checked for order or against the file size. Only the header is read; `r` is left right
/// after it (at `hdr_end`).
pub fn table(r: &mut impl Read) -> Result<Vec<(u64, u64)>> {
    let mut head = [0u8; 8];
    r.read_exact(&mut head)?;
    let magic = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    let hdr_end = u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
    if magic != MAGIC || hdr_end < 8 {
        bail!("not a blob");
    }
    let mut rest = vec![0u8; (hdr_end - 8) as usize];
    r.read_exact(&mut rest)?;
    if rest.len() & 3 != 0 {
        bail!("blob header of {hdr_end} bytes is malformed");
    }
    let mut start = hdr_end;
    let mut out = Vec::with_capacity(rest.len() / 4);
    for group in rest.chunks_exact(4) {
        let end = u64::from(u32::from_le_bytes([group[0], group[1], group[2], group[3]]));
        out.push((start, end));
        start = end;
    }
    Ok(out)
}

/// An append-only blob writer: bundles go in as they arrive (slot = arrival order); [`Writer::finish`] writes the
/// header.
///
/// A writer dropped without having finished (including one whose `finish` returned an error, and one whose
/// `create` succeeded but was never finished) closes the file and removes it from disk, ignoring any error of the
/// removal. A finished writer leaves the file.
pub struct Writer {
    path: PathBuf,
    /// The open file; `None` once finished.
    file: Option<File>,
    count: usize,
    ends: Vec<u32>,
    pos: u64,
}

impl Writer {
    /// Creates the file at `path` (replacing an existing one) for a blob of `count` bundles and seeks past the
    /// header to `8 + 4 * count`.
    ///
    /// Errors: `{path}: {count} bundles do not fit a blob` if `count > 65536` (before touching the file
    /// system); context `create {path}` if the file cannot be created; the io error if the seek fails.
    pub fn create(path: PathBuf, count: usize) -> Result<Self> {
        if count > u16::MAX as usize + 1 {
            bail!("{}: {count} bundles do not fit a blob", path.display());
        }
        let mut file = File::create(&path).with_context(|| format!("create {}", path.display()))?;
        let pos = 8 + 4 * count as u64;
        file.seek(SeekFrom::Start(pos))?;
        Ok(Self {
            path,
            file: Some(file),
            count,
            ends: Vec::new(),
            pos,
        })
    }

    /// Appends one bundle: writes all of `data` at the position and returns its slot number.
    ///
    /// If the position is then greater than `u32::MAX`: error `{path}: over 4 GiB` (the data is already written
    /// and the position advanced, and no end is recorded). Otherwise the position is recorded as the next end
    /// and the slot number returned is (number of recorded ends - 1) `as u16` (truncating). More appends than
    /// `count` are not refused here.
    pub fn append(&mut self, data: &[u8]) -> Result<u16> {
        let file = self.file.as_mut().expect("writer is not finished");
        file.write_all(data)?;
        self.pos += data.len() as u64;
        if self.pos > u64::from(u32::MAX) {
            bail!("{}: over 4 GiB", self.path.display());
        }
        self.ends.push(self.pos as u32);
        Ok((self.ends.len() - 1) as u16)
    }

    /// Writes the header and closes the blob.
    ///
    /// Error `{path}: {recorded} of {count} bundles written` if the number of recorded ends differs from
    /// `count`. Otherwise the header (`MAGIC`, `8 + 4 * count` as `u32`, then every end as `u32`) is written at
    /// offset 0 and synced (io errors). On any error the writer is dropped unfinished and the file removed.
    pub fn finish(mut self) -> Result<()> {
        if self.ends.len() != self.count {
            bail!(
                "{}: {} of {} bundles written",
                self.path.display(),
                self.ends.len(),
                self.count
            );
        }
        let mut header = Vec::with_capacity(8 + 4 * self.count);
        header.extend_from_slice(&MAGIC.to_le_bytes());
        header.extend_from_slice(&((8 + 4 * self.count) as u32).to_le_bytes());
        for end in &self.ends {
            header.extend_from_slice(&end.to_le_bytes());
        }
        let file = self.file.as_mut().expect("writer is not finished");
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&header)?;
        file.sync_all()?;
        // Finished: the file is closed here and is left on disk.
        self.file = None;
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            drop(file);
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;
    use std::path::Path;

    /// A fresh, empty directory of its own for one test.
    fn test_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../target/package-tests")
            .join(format!("blob-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn header(magic: u32, hdr_end: u32, ends: &[u32]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&magic.to_le_bytes());
        v.extend_from_slice(&hdr_end.to_le_bytes());
        for e in ends {
            v.extend_from_slice(&e.to_le_bytes());
        }
        v
    }

    fn table_of(bytes: &[u8]) -> Result<Vec<(u64, u64)>> {
        table(&mut &bytes[..])
    }

    // blob_no

    #[test]
    fn blob_no_examples() {
        assert_eq!(blob_no("0003.blob"), Some(3));
        assert_eq!(blob_no("9876.blob"), Some(9876));
        assert_eq!(blob_no("+3.blob"), Some(3));
        assert_eq!(blob_no("65535.blob"), Some(65535));
        assert_eq!(blob_no("0.blob"), Some(0));
        assert_eq!(blob_no("000000000012.blob"), Some(12));
    }

    #[test]
    fn blob_no_rejects() {
        for name in [
            "65536.blob",
            ".blob",
            "a.blob",
            "3.BLOB",
            "3.blob ",
            "3",
            "",
            "-3.blob",
            "-0.blob",
            " 3.blob",
            "3 .blob",
            "1_0.blob",
            "+.blob",
            "++3.blob",
            "3.blob.blob",
            "3.bl",
            "blob",
        ] {
            assert_eq!(blob_no(name), None, "{name:?}");
        }
    }

    // table

    #[test]
    fn table_reads_slots_in_order() {
        let mut bytes = header(MAGIC, 20, &[25, 25, 40]);
        bytes.extend_from_slice(&[0; 20]);
        assert_eq!(
            table_of(&bytes).unwrap(),
            vec![(20, 25), (25, 25), (25, 40)]
        );
    }

    #[test]
    fn table_empty() {
        assert_eq!(table_of(&header(MAGIC, 8, &[])).unwrap(), vec![]);
    }

    #[test]
    fn table_leaves_reader_at_hdr_end() {
        let mut bytes = header(MAGIC, 12, &[99]);
        bytes.extend_from_slice(b"rest");
        let mut r = &bytes[..];
        assert_eq!(table(&mut r).unwrap(), vec![(12, 99)]);
        assert_eq!(r, b"rest");
    }

    #[test]
    fn table_does_not_check_ends() {
        // Ends out of order and beyond any file size are accepted.
        let bytes = header(MAGIC, 16, &[0xFFFF_FFFF, 3]);
        assert_eq!(
            table_of(&bytes).unwrap(),
            vec![(16, 0xFFFF_FFFF), (0xFFFF_FFFF, 3)]
        );
    }

    #[test]
    fn table_short_first_read_is_io_error() {
        for len in 0..8 {
            let err = table_of(&header(MAGIC, 8, &[])[..len]).unwrap_err();
            assert_eq!(err.to_string(), "failed to fill whole buffer", "len {len}");
            let io = err.downcast_ref::<std::io::Error>().unwrap();
            assert_eq!(io.kind(), ErrorKind::UnexpectedEof);
        }
    }

    #[test]
    fn table_not_a_blob() {
        let err = table_of(&header(MAGIC ^ 1, 8, &[])).unwrap_err();
        assert_eq!(err.to_string(), "not a blob");
        let err = table_of(&header(MAGIC, 7, &[])).unwrap_err();
        assert_eq!(err.to_string(), "not a blob");
        let err = table_of(&header(MAGIC, 0, &[])).unwrap_err();
        assert_eq!(err.to_string(), "not a blob");
    }

    #[test]
    fn table_magic_is_checked_before_header_is_read() {
        // hdr_end claims more bytes than there are, but the magic is wrong: `not a blob`, not an io error.
        let err = table_of(&header(0, 1000, &[])).unwrap_err();
        assert_eq!(err.to_string(), "not a blob");
    }

    #[test]
    fn table_short_header_is_io_error() {
        let bytes = header(MAGIC, 16, &[20]); // 4 of 8 bytes after the first 8
        let err = table_of(&bytes).unwrap_err();
        assert_eq!(err.to_string(), "failed to fill whole buffer");
    }

    #[test]
    fn table_malformed_header() {
        let mut bytes = header(MAGIC, 10, &[]);
        bytes.extend_from_slice(&[1, 2]);
        let err = table_of(&bytes).unwrap_err();
        assert_eq!(err.to_string(), "blob header of 10 bytes is malformed");
        let mut bytes = header(MAGIC, 13, &[7]);
        bytes.extend_from_slice(&[1]);
        let err = table_of(&bytes).unwrap_err();
        assert_eq!(err.to_string(), "blob header of 13 bytes is malformed");
    }

    #[test]
    fn table_read_comes_before_malformed_check() {
        // hdr_end = 10 needs 2 more bytes; with none given the io error wins over the malformed error.
        let err = table_of(&header(MAGIC, 10, &[])).unwrap_err();
        assert_eq!(err.to_string(), "failed to fill whole buffer");
    }

    // Writer

    #[test]
    fn writer_round_trip() {
        let dir = test_dir("round-trip");
        let path = dir.join("0001.blob");
        let bundles: [&[u8]; 4] = [b"hello", b"", b"world!!", b"x"];
        let mut w = Writer::create(path.clone(), bundles.len()).unwrap();
        for (i, b) in bundles.iter().enumerate() {
            assert_eq!(w.append(b).unwrap(), i as u16);
        }
        w.finish().unwrap();

        let bytes = std::fs::read(&path).unwrap();
        let mut f = File::open(&path).unwrap();
        let t = table(&mut f).unwrap();
        assert_eq!(t.len(), bundles.len());
        assert_eq!(t[0].0, 8 + 4 * 4);
        for (i, ((s, e), b)) in t.iter().zip(bundles).enumerate() {
            assert_eq!(&bytes[*s as usize..*e as usize], b, "slot {i}");
        }
        assert_eq!(t.last().unwrap().1 as usize, bytes.len());
        // Header bytes themselves.
        assert_eq!(&bytes[0..4], &MAGIC.to_le_bytes());
        assert_eq!(&bytes[4..8], &24u32.to_le_bytes());
    }

    #[test]
    fn writer_zero_count() {
        let dir = test_dir("zero");
        let path = dir.join("a.blob");
        Writer::create(path.clone(), 0).unwrap().finish().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), header(MAGIC, 8, &[]));
        assert_eq!(table(&mut File::open(&path).unwrap()).unwrap(), vec![]);
    }

    #[test]
    fn writer_replaces_existing_file() {
        let dir = test_dir("replace");
        let path = dir.join("a.blob");
        std::fs::write(&path, vec![7u8; 1000]).unwrap();
        let mut w = Writer::create(path.clone(), 1).unwrap();
        w.append(b"ab").unwrap();
        w.finish().unwrap();
        assert_eq!(std::fs::read(&path).unwrap().len(), 12 + 2);
    }

    #[test]
    fn writer_create_too_many_before_touching_fs() {
        let dir = test_dir("too-many");
        let path = dir.join("missing-dir").join("a.blob");
        let err = Writer::create(path.clone(), 65537).err().unwrap();
        assert_eq!(
            err.to_string(),
            format!("{}: 65537 bundles do not fit a blob", path.display())
        );
        assert!(!dir.join("missing-dir").exists());
        // Exactly 65536 fits.
        let ok = dir.join("ok.blob");
        let w = Writer::create(ok.clone(), 65536).unwrap();
        assert!(ok.exists());
        drop(w);
    }

    #[test]
    fn writer_create_failure_has_context() {
        let dir = test_dir("create-fail");
        let path = dir.join("missing-dir").join("a.blob");
        let err = Writer::create(path.clone(), 1).err().unwrap();
        assert_eq!(err.to_string(), format!("create {}", path.display()));
        let alt = format!("{err:#}");
        assert!(alt.starts_with(&format!("create {}: ", path.display())));
        assert!(alt.len() > format!("create {}: ", path.display()).len());
        assert!(err.source().is_some());
    }

    #[test]
    fn writer_finish_count_mismatch_removes_file() {
        let dir = test_dir("mismatch");
        let path = dir.join("a.blob");
        let mut w = Writer::create(path.clone(), 3).unwrap();
        w.append(b"a").unwrap();
        w.append(b"b").unwrap();
        let err = w.finish().unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("{}: 2 of 3 bundles written", path.display())
        );
        assert!(!path.exists());
    }

    #[test]
    fn writer_too_many_appends_refused_at_finish() {
        let dir = test_dir("too-many-appends");
        let path = dir.join("a.blob");
        let mut w = Writer::create(path.clone(), 1).unwrap();
        w.append(b"a").unwrap();
        assert_eq!(w.append(b"b").unwrap(), 1);
        let err = w.finish().unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("{}: 2 of 1 bundles written", path.display())
        );
        assert!(!path.exists());
    }

    #[test]
    fn writer_drop_unfinished_removes_file() {
        let dir = test_dir("drop");
        let path = dir.join("a.blob");
        let w = Writer::create(path.clone(), 2).unwrap();
        assert!(path.exists());
        drop(w);
        assert!(!path.exists());

        let mut w = Writer::create(path.clone(), 1).unwrap();
        w.append(b"data").unwrap();
        assert!(path.exists());
        drop(w);
        assert!(!path.exists());
    }

    #[test]
    fn writer_drop_ignores_removal_error() {
        let dir = test_dir("drop-gone");
        let path = dir.join("a.blob");
        let w = Writer::create(path.clone(), 1).unwrap();
        std::fs::remove_file(&path).unwrap();
        drop(w); // must not panic
        assert!(!path.exists());
    }

    #[test]
    fn writer_finished_leaves_file() {
        let dir = test_dir("finished");
        let path = dir.join("a.blob");
        let mut w = Writer::create(path.clone(), 1).unwrap();
        w.append(b"keep").unwrap();
        w.finish().unwrap();
        assert!(path.exists());
    }

    #[test]
    fn writer_over_4_gib() {
        let dir = test_dir("over-4gib");
        let path = dir.join("a.blob");
        let mut w = Writer::create(path.clone(), 2).unwrap();
        w.pos = u64::from(u32::MAX) - 1;
        // Landing exactly on u32::MAX is allowed.
        assert_eq!(w.append(b"a").unwrap(), 0);
        assert_eq!(w.ends, vec![u32::MAX]);
        // One more byte crosses it: error, data written, position advanced, no end recorded.
        let err = w.append(b"b").unwrap_err();
        assert_eq!(err.to_string(), format!("{}: over 4 GiB", path.display()));
        assert_eq!(w.ends.len(), 1);
        assert_eq!(w.pos, u64::from(u32::MAX) + 1);
        let written = std::fs::metadata(&path).unwrap().len();
        assert_eq!(written, 8 + 4 * 2 + 2);
        drop(w);
        assert!(!path.exists());
    }

    #[test]
    fn writer_slot_number_truncates_to_u16() {
        let dir = test_dir("slot-trunc");
        let path = dir.join("a.blob");
        let mut w = Writer::create(path, 65536).unwrap();
        for i in 0..65537usize {
            assert_eq!(w.append(b"").unwrap(), i as u16);
        }
        assert_eq!(w.ends.len(), 65537);
    }
}

#[cfg(test)]
mod diff;
#[cfg(test)]
mod oracle_v0;
