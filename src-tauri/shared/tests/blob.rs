//! blob::Writer and blob::table against each other, in a directory of this build (not the system temp dir).
use mmvp_shared::blob::{table, Writer};
use std::fs::{self, File};
use std::path::PathBuf;

#[test]
fn roundtrip() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mmvp-shared-blob");
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("9876.blob");
    let mut w = Writer::create(path.clone(), 2).unwrap();
    assert_eq!(w.append(b"abc").unwrap(), 0);
    assert_eq!(w.append(b"defgh").unwrap(), 1);
    w.finish().unwrap();
    assert_eq!(
        table(&mut File::open(&path).unwrap()).unwrap(),
        vec![(16, 19), (19, 24)]
    );
    assert_eq!(table(&mut &fs::read(&path).unwrap()[..]).unwrap().len(), 2);
    let unfinished = dir.join("1.blob");
    drop(Writer::create(unfinished.clone(), 1).unwrap());
    assert!(!unfinished.exists());
}

#[test]
fn a_header_that_is_not_whole_slot_ends_is_an_error() {
    let mut b = Vec::new();
    b.extend(0xE5A9_C3BAu32.to_le_bytes());
    b.extend(14u32.to_le_bytes()); // header end 14: 6 bytes of slot ends, one and a half
    b.extend([0u8; 6]);
    assert!(table(&mut &b[..]).is_err());
}
