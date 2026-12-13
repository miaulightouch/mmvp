//! The old `serialized` (mmvp commit 5d4a4d79ed78c683b9f940c007b0aeefbac52f42), frozen as part of the oracle of the rebuilt Unity container
//! (docs/spec/unity.md, mmvp#19): copied unchanged except that its unit tests are left out, its imports name the sibling
//! oracle modules, and `write_raw` is `pub`. Test-only; never edited.
#![allow(dead_code)]
use super::rd::Rd;
use crate::common_strings::COMMON_STRINGS;
use anyhow::{bail, Result};

const VERSION: u32 = 22;

#[derive(Clone, Debug)]
pub struct TNode {
    pub ty: String,
    pub name: String,
    pub level: u8,
    pub byte_size: i32,
    pub meta: u32,
}

pub struct SType {
    pub class_id: i32,
    pub tree: Vec<TNode>,
}

#[derive(Clone, Copy, Debug)]
pub struct Obj {
    pub path_id: i64,
    /// absolute offset of the object data inside the SerializedFile
    pub start: usize,
    pub size: usize,
    pub type_idx: usize,
}

pub struct SerializedFile {
    pub types: Vec<SType>,
    pub objects: Vec<Obj>,
}

fn common(off: u32) -> String {
    match COMMON_STRINGS.binary_search_by_key(&off, |x| x.0) {
        Ok(i) => COMMON_STRINGS[i].1.to_string(),
        Err(_) => off.to_string(),
    }
}

fn str_at(buf: &[u8], v: u32) -> String {
    if v & 0x8000_0000 != 0 {
        return common(v & 0x7FFF_FFFF);
    }
    let s = &buf[(v as usize).min(buf.len())..];
    let e = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf8_lossy(&s[..e]).into_owned()
}

fn read_tree(r: &mut Rd) -> Result<Vec<TNode>> {
    const NODE: usize = 32;
    let n = r.i32()? as usize;
    let sbuf_len = r.i32()? as usize;
    let raw = r.take(n * NODE)?;
    let sbuf = r.take(sbuf_len)?;
    let mut out = Vec::with_capacity(n);
    for c in raw.as_chunks::<NODE>().0 {
        let mut q = Rd::new(c, r.be);
        let _ver = q.u16()?;
        let level = q.u8()?;
        let _flags = q.u8()?;
        let ty_off = q.u32()?;
        let name_off = q.u32()?;
        let byte_size = q.i32()?;
        let _index = q.i32()?;
        let meta = q.u32()?;
        out.push(TNode {
            ty: str_at(sbuf, ty_off),
            name: str_at(sbuf, name_off),
            level,
            byte_size,
            meta,
        });
    }
    Ok(out)
}

impl SerializedFile {
    pub fn parse(buf: &[u8]) -> Result<Self> {
        let mut r = Rd::new(buf, true);
        r.take(8)?; // metadata size, file size: unused since format 22
        let version = r.u32()?;
        if version != VERSION {
            bail!("unsupported SerializedFile version {version}");
        }
        r.take(4)?; // data offset: unused since format 22
        if r.u8()? != 0 {
            bail!("big-endian SerializedFile not supported");
        }
        r.take(3)?;
        let _meta_size = r.u32()?;
        let _file_size = r.i64()?;
        let data_offset = r.i64()? as usize;
        let _unknown = r.i64()?;
        r.be = false; // the header is big-endian, everything after it little-endian
        let _unity = r.cstr()?;
        let _platform = r.i32()?;
        let type_tree = r.u8()? != 0;
        if !type_tree {
            bail!("SerializedFile without type trees");
        }
        let tc = r.i32()? as usize;
        let mut types = Vec::with_capacity(tc);
        for _ in 0..tc {
            let class_id = r.i32()?;
            let _stripped = r.u8()?;
            let script_idx = r.i16()?;
            if class_id == 114 || (class_id < 0 && script_idx >= 0) {
                r.take(16)?; // script id
            }
            r.take(16)?; // old type hash
            let tree = read_tree(&mut r)?;
            let deps = r.i32()? as usize;
            r.take(4 * deps)?;
            types.push(SType { class_id, tree });
        }
        let oc = r.i32()? as usize;
        let mut objects = Vec::with_capacity(oc);
        for _ in 0..oc {
            r.align(4);
            let path_id = r.i64()?;
            let start = r.i64()? as usize;
            let size = r.u32()? as usize;
            let type_idx = r.i32()? as usize;
            if type_idx >= types.len() {
                bail!("object type index out of range");
            }
            if data_offset + start + size > buf.len() {
                bail!("object data past end of file");
            }
            objects.push(Obj {
                path_id,
                start: data_offset + start,
                size,
                type_idx,
            });
        }
        Ok(SerializedFile { types, objects })
    }
}
