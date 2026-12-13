//! Reader for Unity SerializedFile (format 22): the header, the types with their type trees, and the
//! object table. Object data is not interpreted here; `start` and `size` locate it in the file.

use crate::common_strings::COMMON_STRINGS;
use crate::rd::Rd;
use anyhow::{anyhow, Result};

/// One node of a type tree, in tree order.
#[derive(Clone, Debug)]
pub struct TNode {
    /// Type name, e.g. `int` or `string`.
    pub ty: String,
    /// Field name.
    pub name: String,
    /// Depth in the tree (the root is 0).
    pub level: u8,
    /// Size in bytes of the value, or -1 for variable size.
    pub byte_size: i32,
    /// Meta flags; `0x4000` means the value is followed by 4-byte alignment.
    pub meta: u32,
}

/// A type of the file: its class id and its type tree.
pub struct SType {
    /// Unity class id (negative for script types).
    pub class_id: i32,
    /// The type tree nodes.
    pub tree: Vec<TNode>,
}

/// An object of the file.
#[derive(Clone, Copy, Debug)]
pub struct Obj {
    /// Path id of the object.
    pub path_id: i64,
    /// Absolute offset of the object's data in the file.
    pub start: usize,
    /// Size of the object's data in bytes.
    pub size: usize,
    /// Index into `SerializedFile::types`.
    pub type_idx: usize,
}

/// A parsed SerializedFile.
pub struct SerializedFile {
    /// The types.
    pub types: Vec<SType>,
    /// The objects.
    pub objects: Vec<Obj>,
}

impl SerializedFile {
    /// Parses a format 22 SerializedFile with type trees; bytes after the last object are not examined.
    pub fn parse(buf: &[u8]) -> Result<Self> {
        let mut r = Rd::new(buf, true);
        r.take(8)?;
        let version = r.u32()?;
        if version != 22 {
            return Err(anyhow!("unsupported SerializedFile version {version}"));
        }
        r.take(4)?;
        if r.u8()? != 0 {
            return Err(anyhow!("big-endian SerializedFile not supported"));
        }
        r.take(3)?;
        r.u32()?;
        r.i64()?;
        let data_offset = r.i64()? as usize;
        r.i64()?;

        r.be = false;
        r.cstr()?;
        r.i32()?;
        if r.u8()? == 0 {
            return Err(anyhow!("SerializedFile without type trees"));
        }

        let tc = r.i32()? as usize;
        let mut types = Vec::new();
        for _ in 0..tc {
            let class_id = r.i32()?;
            r.u8()?;
            let script_idx = r.i16()?;
            if class_id == 114 || (class_id < 0 && script_idx >= 0) {
                r.take(16)?;
            }
            r.take(16)?;
            let tree = read_tree(&mut r)?;
            let deps = r.i32()? as usize;
            r.take(deps.saturating_mul(4))?;
            types.push(SType { class_id, tree });
        }

        let oc = r.i32()? as usize;
        let mut objects = Vec::new();
        for _ in 0..oc {
            r.align(4);
            let path_id = r.i64()?;
            let start = r.i64()? as usize;
            let size = r.u32()? as usize;
            let type_idx = r.i32()? as usize;
            if type_idx >= types.len() {
                return Err(anyhow!("object type index out of range"));
            }
            let abs = data_offset.saturating_add(start);
            if abs.saturating_add(size) > buf.len() {
                return Err(anyhow!("object data past end of file"));
            }
            objects.push(Obj {
                path_id,
                start: abs,
                size,
                type_idx,
            });
        }
        Ok(SerializedFile { types, objects })
    }
}

/// Reads one type tree (node table and string buffer) in the reader's current endianness.
fn read_tree(r: &mut Rd) -> Result<Vec<TNode>> {
    let n = r.i32()? as usize;
    let sbuf_len = r.i32()? as usize;
    let raw = r.take(n.saturating_mul(32))?;
    let sbuf = r.take(sbuf_len)?;
    let mut nr = Rd::new(raw, r.be);
    let mut nodes = Vec::new();
    for _ in 0..n {
        nr.u16()?;
        let level = nr.u8()?;
        nr.u8()?;
        let type_off = nr.u32()?;
        let name_off = nr.u32()?;
        let byte_size = nr.i32()?;
        nr.i32()?;
        let meta = nr.u32()?;
        nr.take(8)?;
        nodes.push(TNode {
            ty: str_at(sbuf, type_off),
            name: str_at(sbuf, name_off),
            level,
            byte_size,
            meta,
        });
    }
    Ok(nodes)
}

/// The string for a type-tree string offset: common-string table when the top bit is set, else
/// a zero-terminated string inside the node string buffer.
fn str_at(sbuf: &[u8], v: u32) -> String {
    if v & 0x8000_0000 != 0 {
        return common(v & 0x7FFF_FFFF);
    }
    let start = (v as usize).min(sbuf.len());
    let rest = &sbuf[start..];
    let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    String::from_utf8_lossy(&rest[..end]).into_owned()
}

/// The text for a common-string offset, or the offset in decimal when the table has none.
fn common(off: u32) -> String {
    match COMMON_STRINGS.binary_search_by_key(&off, |&(k, _)| k) {
        Ok(i) => COMMON_STRINGS[i].1.to_string(),
        Err(_) => off.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A node description for the test builder: (type, name, level, byte_size, meta).
    pub(crate) type N<'a> = (&'a str, &'a str, u8, i32, u32);

    /// Encodes a type tree (little-endian node table plus string buffer). Strings are written
    /// into the buffer; a string starting with `#` is a common-string reference (`#5` = 0x80000005).
    pub(crate) fn tree_bytes(nodes: &[N]) -> Vec<u8> {
        let mut sbuf: Vec<u8> = Vec::new();
        let mut raw: Vec<u8> = Vec::new();
        fn off(s: &str, sbuf: &mut Vec<u8>) -> u32 {
            if let Some(num) = s.strip_prefix('#') {
                return 0x8000_0000 | num.parse::<u32>().unwrap();
            }
            let o = sbuf.len() as u32;
            sbuf.extend_from_slice(s.as_bytes());
            sbuf.push(0);
            o
        }
        for &(ty, name, level, bs, meta) in nodes {
            let t = off(ty, &mut sbuf);
            let n = off(name, &mut sbuf);
            raw.extend_from_slice(&1u16.to_le_bytes());
            raw.push(level);
            raw.push(0);
            raw.extend_from_slice(&t.to_le_bytes());
            raw.extend_from_slice(&n.to_le_bytes());
            raw.extend_from_slice(&bs.to_le_bytes());
            raw.extend_from_slice(&0i32.to_le_bytes());
            raw.extend_from_slice(&meta.to_le_bytes());
            raw.extend_from_slice(&[0u8; 8]);
        }
        let mut out = Vec::new();
        out.extend_from_slice(&(nodes.len() as i32).to_le_bytes());
        out.extend_from_slice(&(sbuf.len() as i32).to_le_bytes());
        out.extend_from_slice(&raw);
        out.extend_from_slice(&sbuf);
        out
    }

    pub(crate) struct TypeSpec<'a> {
        pub class_id: i32,
        pub script_idx: i16,
        pub nodes: Vec<N<'a>>,
        pub deps: usize,
    }

    pub(crate) fn plain_type<'a>(class_id: i32, nodes: Vec<N<'a>>) -> TypeSpec<'a> {
        TypeSpec {
            class_id,
            script_idx: -1,
            nodes,
            deps: 0,
        }
    }

    /// (path_id, start relative to data_offset, size, type_idx)
    pub(crate) type O = (i64, i64, u32, i32);

    /// Header up to and including the type-tree flag.
    fn header(version: u32, endian: u8, data_offset: i64, tree_flag: u8) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&[0u8; 8]);
        b.extend_from_slice(&version.to_be_bytes());
        b.extend_from_slice(&[0u8; 4]);
        b.push(endian);
        b.extend_from_slice(&[0u8; 3]);
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&0i64.to_be_bytes());
        b.extend_from_slice(&data_offset.to_be_bytes());
        b.extend_from_slice(&0i64.to_be_bytes());
        b.extend_from_slice(b"2022.3.0f1\0");
        b.extend_from_slice(&13i32.to_le_bytes());
        b.push(tree_flag);
        b
    }

    pub(crate) fn build(types: &[TypeSpec], objs: &[O], data_offset: i64, tail: usize) -> Vec<u8> {
        let mut b = header(22, 0, data_offset, 1);
        b.extend_from_slice(&(types.len() as i32).to_le_bytes());
        for t in types {
            b.extend_from_slice(&t.class_id.to_le_bytes());
            b.push(0);
            b.extend_from_slice(&t.script_idx.to_le_bytes());
            if t.class_id == 114 || (t.class_id < 0 && t.script_idx >= 0) {
                b.extend_from_slice(&[0xAA; 16]);
            }
            b.extend_from_slice(&[0xBB; 16]);
            b.extend_from_slice(&tree_bytes(&t.nodes));
            b.extend_from_slice(&(t.deps as i32).to_le_bytes());
            b.extend_from_slice(&vec![0u8; 4 * t.deps]);
        }
        b.extend_from_slice(&(objs.len() as i32).to_le_bytes());
        for &(pid, start, size, ti) in objs {
            while !b.len().is_multiple_of(4) {
                b.push(0);
            }
            b.extend_from_slice(&pid.to_le_bytes());
            b.extend_from_slice(&start.to_le_bytes());
            b.extend_from_slice(&size.to_le_bytes());
            b.extend_from_slice(&ti.to_le_bytes());
        }
        b.extend_from_slice(&vec![0u8; tail]);
        b
    }

    fn int_type() -> TypeSpec<'static> {
        plain_type(
            1,
            vec![("GameObject", "Base", 0, -1, 0), ("int", "m_X", 1, 4, 0)],
        )
    }

    #[test]
    fn parses_types_and_objects() {
        let types = [
            int_type(),
            plain_type(5, vec![("#5", "#49", 0, -1, 0x4000)]),
        ];
        // The data region starts right after the metadata: measure it with a probe build.
        let probe = build(&types, &[(7, 0, 4, 0), (9, 4, 8, 1)], 0, 0);
        let data_offset = probe.len() as i64;
        let mut f = build(&types, &[(7, 0, 4, 0), (9, 4, 8, 1)], data_offset, 12);
        f[data_offset as usize..].fill(0);
        assert_eq!(f.len() as i64, data_offset + 12);
        let sf = SerializedFile::parse(&f).unwrap();
        assert_eq!(sf.types.len(), 2);
        assert_eq!(sf.types[0].class_id, 1);
        assert_eq!(sf.types[0].tree.len(), 2);
        let t = &sf.types[0].tree[1];
        assert_eq!((t.ty.as_str(), t.name.as_str()), ("int", "m_X"));
        assert_eq!((t.level, t.byte_size, t.meta), (1, 4, 0));
        let root = &sf.types[1].tree[0];
        assert_eq!(root.ty, "AnimationClip");
        assert_eq!(root.name, "Array");
        assert_eq!(root.meta, 0x4000);
        assert_eq!(sf.objects.len(), 2);
        assert_eq!(sf.objects[0].path_id, 7);
        assert_eq!(sf.objects[0].start, data_offset as usize);
        assert_eq!(sf.objects[0].size, 4);
        assert_eq!(sf.objects[0].type_idx, 0);
        assert_eq!(sf.objects[1].path_id, 9);
        assert_eq!(sf.objects[1].start, data_offset as usize + 4);
        assert_eq!(sf.objects[1].type_idx, 1);
        let o = sf.objects[1];
        let copy = o;
        assert_eq!(format!("{o:?}"), format!("{copy:?}"));
    }

    #[test]
    fn wrong_version() {
        let mut f = build(&[int_type()], &[], 0, 0);
        f[11] = 21; // version is bytes 8..12 big-endian
        let e = SerializedFile::parse(&f).err().unwrap();
        assert_eq!(e.to_string(), "unsupported SerializedFile version 21");
    }

    #[test]
    fn big_endian_flag_rejected() {
        let mut f = build(&[int_type()], &[], 0, 0);
        f[16] = 1;
        let e = SerializedFile::parse(&f).err().unwrap();
        assert_eq!(e.to_string(), "big-endian SerializedFile not supported");
    }

    #[test]
    fn version_checked_before_endianness() {
        let mut b = header(20, 1, 0, 1);
        b.extend_from_slice(&0i32.to_le_bytes());
        let e = SerializedFile::parse(&b).err().unwrap();
        assert_eq!(e.to_string(), "unsupported SerializedFile version 20");
    }

    #[test]
    fn without_type_trees() {
        let mut b = header(22, 0, 0, 0);
        b.extend_from_slice(&0i32.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes());
        let e = SerializedFile::parse(&b).err().unwrap();
        assert_eq!(e.to_string(), "SerializedFile without type trees");
    }

    #[test]
    fn truncated_inputs_report_rd_errors() {
        let e = SerializedFile::parse(&[0u8; 5]).err().unwrap();
        assert_eq!(e.to_string(), "read past end (0 + 8 > 5)");
        // Unity version string without terminator.
        let mut b = header(22, 0, 0, 1);
        b.truncate(48);
        b.extend_from_slice(b"2022");
        let e = SerializedFile::parse(&b).err().unwrap();
        assert_eq!(e.to_string(), "unterminated string");
        // Truncated in the middle of the type list.
        let f = build(&[int_type()], &[], 0, 0);
        let cut = &f[..f.len() - 10];
        let e = SerializedFile::parse(cut).err().unwrap();
        assert!(e.to_string().starts_with("read past end ("), "{e}");
    }

    #[test]
    fn type_index_out_of_range() {
        let f = build(&[int_type()], &[(1, 0, 0, 1)], 0, 0);
        let e = SerializedFile::parse(&f).err().unwrap();
        assert_eq!(e.to_string(), "object type index out of range");
        let f = build(&[int_type()], &[(1, 0, 0, -1)], 0, 0);
        let e = SerializedFile::parse(&f).err().unwrap();
        assert_eq!(e.to_string(), "object type index out of range");
    }

    #[test]
    fn type_index_checked_before_data_range() {
        let f = build(&[int_type()], &[(1, 1 << 20, 99, 5)], 0, 0);
        let e = SerializedFile::parse(&f).err().unwrap();
        assert_eq!(e.to_string(), "object type index out of range");
    }

    #[test]
    fn object_data_past_end() {
        let f = build(&[int_type()], &[(1, 0, 100_000, 0)], 0, 0);
        let e = SerializedFile::parse(&f).err().unwrap();
        assert_eq!(e.to_string(), "object data past end of file");
    }

    #[test]
    fn object_data_exactly_at_end_is_ok() {
        let probe = build(&[int_type()], &[(1, 0, 6, 0)], 0, 0);
        let off = probe.len() as i64 - 6;
        // Data region starts at `off` and takes the last 6 bytes of the file.
        let f = build(&[int_type()], &[(1, 0, 6, 0)], off, 0);
        let sf = SerializedFile::parse(&f).unwrap();
        assert_eq!(sf.objects[0].start, off as usize);
        let f = build(&[int_type()], &[(1, 0, 7, 0)], off, 0);
        assert!(SerializedFile::parse(&f).is_err());
    }

    #[test]
    fn bytes_after_last_object_ignored() {
        let f = build(&[int_type()], &[], 0, 100);
        let sf = SerializedFile::parse(&f).unwrap();
        assert!(sf.objects.is_empty());
        assert_eq!(sf.types.len(), 1);
    }

    #[test]
    fn script_types_carry_a_script_id() {
        let mut t114 = plain_type(114, vec![("MonoBehaviour", "Base", 0, -1, 0)]);
        t114.script_idx = 3;
        let mut neg = plain_type(-1, vec![("X", "Base", 0, -1, 0)]);
        neg.script_idx = 0;
        let mut neg_noscript = plain_type(-2, vec![("Y", "Base", 0, -1, 0)]);
        neg_noscript.script_idx = -1;
        neg_noscript.deps = 2;
        let mut zero = plain_type(0, vec![("W", "Base", 0, -1, 0)]);
        zero.script_idx = 0;
        let after = plain_type(1, vec![("Z", "Base", 0, -1, 0)]);
        let f = build(&[t114, neg, neg_noscript, zero, after], &[], 0, 0);
        let sf = SerializedFile::parse(&f).unwrap();
        assert_eq!(sf.types.len(), 5);
        assert_eq!(sf.types[0].class_id, 114);
        assert_eq!(sf.types[1].class_id, -1);
        assert_eq!(sf.types[2].class_id, -2);
        assert_eq!(sf.types[3].class_id, 0, "class 0 carries no script id");
        assert_eq!(sf.types[4].tree[0].ty, "Z");
    }

    #[test]
    fn objects_are_aligned_to_four_from_file_start() {
        // `build` pads before each object; check that two objects parse with misaligned type end.
        let mut ty = int_type();
        ty.nodes[0].0 = "GameObjectX"; // shifts the length so alignment is exercised
        let f = build(&[ty], &[(1, 0, 0, 0), (2, 0, 0, 0), (3, 0, 0, 0)], 0, 0);
        let sf = SerializedFile::parse(&f).unwrap();
        let ids: Vec<i64> = sf.objects.iter().map(|o| o.path_id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
    }

    #[test]
    fn string_resolution() {
        let sbuf = b"abc\0def\0tail";
        assert_eq!(str_at(sbuf, 0), "abc");
        assert_eq!(str_at(sbuf, 2), "c");
        assert_eq!(str_at(sbuf, 4), "def");
        assert_eq!(str_at(sbuf, 8), "tail");
        assert_eq!(str_at(sbuf, 12), "");
        assert_eq!(str_at(sbuf, 1000), "");
        assert_eq!(str_at(sbuf, 0x8000_0000), "AABB");
        assert_eq!(str_at(sbuf, 0x8000_0005), "AnimationClip");
        assert_eq!(str_at(sbuf, 0x8000_004C), "bool");
        assert_eq!(str_at(sbuf, 0x8000_00DE), "int");
        assert_eq!(str_at(sbuf, 0x8000_0001), "1");
        assert_eq!(str_at(sbuf, 0xFFFF_FFFF), "2147483647");
        assert_eq!(str_at(&[0xFF, 0x41, 0], 0), "\u{FFFD}A");
    }

    #[test]
    fn tree_node_fields_and_common_names() {
        let f = build(
            &[plain_type(
                1,
                vec![("#222", "#49", 0, -1, 0), ("int", "#76", 3, 4, 0x4000)],
            )],
            &[],
            0,
            0,
        );
        let sf = SerializedFile::parse(&f).unwrap();
        let t = &sf.types[0].tree;
        assert_eq!((t[0].ty.as_str(), t[0].name.as_str()), ("int", "Array"));
        assert_eq!(t[0].level, 0);
        assert_eq!(t[0].byte_size, -1);
        assert_eq!(t[1].name, "bool");
        assert_eq!((t[1].level, t[1].byte_size, t[1].meta), (3, 4, 0x4000));
    }
}

#[cfg(test)]
mod diff;
