//! Type-tree driven reader: decodes the data of one object, as described by its type tree, into a
//! `Val` tree that records the byte offset of every fixed-size value, so it can be overwritten in place.

use crate::rd::Rd;
use crate::serialized::TNode;
use anyhow::{anyhow, Result};

/// A value read from an object.
#[derive(Clone, Debug)]
pub enum Val {
    /// An integer; `off` is its byte offset inside the object's data, `size` its width in bytes.
    Int { v: i64, off: usize, size: usize },
    /// A boolean stored in one byte.
    Bool { v: bool, off: usize },
    /// A floating-point number (`float` widened to `f64`); `size` is 4 or 8.
    Float { v: f64, off: usize, size: usize },
    /// A string.
    Str(String),
    /// A byte array (skipped, content not kept).
    Bytes,
    /// An array of values.
    Arr(Vec<Val>),
    /// A structure: fields in tree order.
    Obj(Vec<(String, Val)>),
}

impl Val {
    /// For an `Obj`, the value of the first field named `k`; otherwise `None`.
    pub fn get(&self, k: &str) -> Option<&Val> {
        match self {
            Val::Obj(fields) => fields.iter().find(|(n, _)| n == k).map(|(_, v)| v),
            _ => None,
        }
    }

    /// The text of a `Str`.
    pub fn str(&self) -> Option<&str> {
        match self {
            Val::Str(s) => Some(s),
            _ => None,
        }
    }

    /// The value of an `Int`.
    pub fn int(&self) -> Option<i64> {
        match self {
            Val::Int { v, .. } => Some(*v),
            _ => None,
        }
    }

    /// The elements of an `Arr`.
    pub fn arr(&self) -> Option<&[Val]> {
        match self {
            Val::Arr(a) => Some(a),
            _ => None,
        }
    }

    /// `(offset, size)` of a fixed-size value: `Int` and `Float` as stored, `Bool` as `(off, 1)`.
    pub fn loc(&self) -> Option<(usize, usize)> {
        match self {
            Val::Int { off, size, .. } | Val::Float { off, size, .. } => Some((*off, *size)),
            Val::Bool { off, .. } => Some((*off, 1)),
            _ => None,
        }
    }

    /// The value as JSON: `Int` and `Float` as numbers (`None` for NaN or infinity), `Bool` as a boolean.
    pub fn json(&self) -> Option<serde_json::Value> {
        match self {
            Val::Int { v, .. } => Some(serde_json::Value::from(*v)),
            Val::Bool { v, .. } => Some(serde_json::Value::Bool(*v)),
            Val::Float { v, .. } => serde_json::Number::from_f64(*v).map(serde_json::Value::Number),
            _ => None,
        }
    }
}

/// Reads one object's `data` as described by `tree` (little-endian). The whole of `data` must be consumed.
pub fn read_object(tree: &[TNode], data: &[u8]) -> Result<Val> {
    if tree.is_empty() {
        return Err(anyhow!("empty type tree"));
    }
    let mut r = Rd::new(data, false);
    let v = read_node(tree, &mut r, 0)?;
    if r.pos != data.len() {
        return Err(anyhow!("type tree read {} of {} bytes", r.pos, data.len()));
    }
    Ok(v)
}

/// The direct children of node `i`: the following nodes deeper than `i`, of which those exactly one level deeper are kept.
fn children(tree: &[TNode], i: usize) -> Vec<usize> {
    let lvl = u16::from(tree[i].level);
    tree[i + 1..]
        .iter()
        .enumerate()
        .take_while(|(_, c)| u16::from(c.level) > lvl)
        .filter(|(_, c)| u16::from(c.level) == lvl + 1)
        .map(|(k, _)| i + 1 + k)
        .collect()
}

/// `usize::try_from(v)`: a negative count is the conversion's own error.
fn to_usize(v: i32) -> Result<usize> {
    Ok(usize::try_from(v)?)
}

fn read_node(tree: &[TNode], r: &mut Rd, i: usize) -> Result<Val> {
    let off = r.pos;
    let n = &tree[i];
    let v = match n.ty.as_str() {
        "SInt8" => Val::Int {
            v: i64::from(r.u8()? as i8),
            off,
            size: 1,
        },
        "UInt8" | "char" => Val::Int {
            v: i64::from(r.u8()?),
            off,
            size: 1,
        },
        "bool" => Val::Bool {
            v: r.u8()? != 0,
            off,
        },
        "SInt16" | "short" => Val::Int {
            v: i64::from(r.i16()?),
            off,
            size: 2,
        },
        "UInt16" | "unsigned short" => Val::Int {
            v: i64::from(r.u16()?),
            off,
            size: 2,
        },
        "SInt32" | "int" | "Type*" => Val::Int {
            v: i64::from(r.i32()?),
            off,
            size: 4,
        },
        "UInt32" | "unsigned int" => Val::Int {
            v: i64::from(r.u32()?),
            off,
            size: 4,
        },
        "SInt64" | "long long" => Val::Int {
            v: r.i64()?,
            off,
            size: 8,
        },
        "UInt64" | "unsigned long long" | "FileSize" => Val::Int {
            v: r.u64()? as i64,
            off,
            size: 8,
        },
        "float" => Val::Float {
            v: f64::from(f32::from_bits(r.u32()?)),
            off,
            size: 4,
        },
        "double" => Val::Float {
            v: f64::from_bits(r.u64()?),
            off,
            size: 8,
        },
        _ => read_composite(tree, r, i)?,
    };
    if n.meta & 0x4000 != 0 {
        r.align(4);
    }
    Ok(v)
}

/// Strings, arrays, vectors/maps and structures: everything that is not a primitive.
fn read_composite(tree: &[TNode], r: &mut Rd, i: usize) -> Result<Val> {
    let n = &tree[i];
    let ch = children(tree, i);
    if n.ty == "string" {
        let len = to_usize(r.i32()?)?;
        let s = String::from_utf8_lossy(r.take(len)?).into_owned();
        if let Some(&c) = ch.first() {
            if tree[c].meta & 0x4000 != 0 {
                r.align(4);
            }
        }
        return Ok(Val::Str(s));
    }
    if ch.len() == 2
        && tree[ch[0]].name == "size"
        && (n.ty == "Array" || n.ty == "TypelessData" || n.name == "Array")
    {
        let count = to_usize(r.i32()?)?;
        let e = &tree[ch[1]];
        if e.byte_size == 1 && matches!(e.ty.as_str(), "UInt8" | "SInt8" | "char" | "bool") {
            r.take(count)?;
            return Ok(Val::Bytes);
        }
        let mut items = Vec::new();
        for k in 0..count {
            let before = r.pos;
            items.push(read_node(tree, r, ch[1])?);
            // Elements that consume nothing would let a damaged count allocate without bound.
            if k == 0 && r.pos == before && count > r.buf.len() {
                return Err(anyhow!("array count {count} exceeds data size"));
            }
        }
        return Ok(Val::Arr(items));
    }
    if ch.len() == 1 && tree[ch[0]].ty == "Array" {
        return read_node(tree, r, ch[0]);
    }
    let mut fields = Vec::with_capacity(ch.len());
    for &c in &ch {
        fields.push((tree[c].name.clone(), read_node(tree, r, c)?));
    }
    Ok(Val::Obj(fields))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(ty: &str, name: &str, level: u8, byte_size: i32, meta: u32) -> TNode {
        TNode {
            ty: ty.into(),
            name: name.into(),
            level,
            byte_size,
            meta,
        }
    }

    /// A tree with a single root node of type `ty`.
    fn single(ty: &str) -> Vec<TNode> {
        vec![node(ty, "Base", 0, -1, 0)]
    }

    fn root_with(fields: &[(&str, &str, i32, u32)]) -> Vec<TNode> {
        let mut t = vec![node("Root", "Base", 0, -1, 0)];
        for &(ty, name, bs, meta) in fields {
            t.push(node(ty, name, 1, bs, meta));
        }
        t
    }

    /// `ty name` array node at `level`, followed by `size` and the element node.
    fn array_nodes(ty: &str, name: &str, level: u8, elem: TNode) -> Vec<TNode> {
        vec![
            node(ty, name, level, -1, 0),
            node("int", "size", level + 1, 4, 0),
            elem,
        ]
    }

    #[test]
    fn integer_types() {
        let cases: &[(&str, &[u8], i64, usize)] = &[
            ("SInt8", &[0xFF], -1, 1),
            ("UInt8", &[0xFF], 255, 1),
            ("char", &[0x41], 65, 1),
            ("SInt16", &[0xFE, 0xFF], -2, 2),
            ("short", &[0xFE, 0xFF], -2, 2),
            ("UInt16", &[0xFE, 0xFF], 0xFFFE, 2),
            ("unsigned short", &[0x01, 0x02], 0x0201, 2),
            ("SInt32", &[0xFE, 0xFF, 0xFF, 0xFF], -2, 4),
            ("int", &[1, 0, 0, 0], 1, 4),
            ("Type*", &[2, 0, 0, 0], 2, 4),
            ("UInt32", &[0xFF, 0xFF, 0xFF, 0xFF], 0xFFFF_FFFF, 4),
            ("unsigned int", &[0, 0, 0, 0x80], 0x8000_0000, 4),
            ("SInt64", &[0xFF; 8], -1, 8),
            ("long long", &[1, 0, 0, 0, 0, 0, 0, 0], 1, 8),
            ("UInt64", &[0xFF; 8], -1, 8),
            (
                "unsigned long long",
                &[0, 0, 0, 0, 0, 0, 0, 0x80],
                i64::MIN,
                8,
            ),
            ("FileSize", &[5, 0, 0, 0, 0, 0, 0, 0], 5, 8),
        ];
        for &(ty, bytes, want, size) in cases {
            let v = read_object(&single(ty), bytes).unwrap();
            assert_eq!(v.int(), Some(want), "{ty}");
            assert_eq!(v.loc(), Some((0, size)), "{ty}");
            assert_eq!(v.json(), Some(serde_json::json!(want)), "{ty}");
        }
    }

    #[test]
    fn type_names_are_case_sensitive_and_exact() {
        // "uint8" is no primitive: it has no children, so it is an empty Obj reading nothing.
        let v = read_object(&single("uint8"), &[]).unwrap();
        assert!(matches!(&v, Val::Obj(f) if f.is_empty()));
        assert!(read_object(&single("uint8"), &[1]).is_err());
    }

    #[test]
    fn bool_and_floats() {
        let v = read_object(&single("bool"), &[2]).unwrap();
        assert!(matches!(v, Val::Bool { v: true, off: 0 }));
        assert_eq!(v.loc(), Some((0, 1)));
        assert_eq!(v.json(), Some(serde_json::json!(true)));
        let v = read_object(&single("bool"), &[0]).unwrap();
        assert_eq!(v.json(), Some(serde_json::json!(false)));

        let v = read_object(&single("float"), &1.5f32.to_le_bytes()).unwrap();
        assert!(matches!(v, Val::Float { v: x, off: 0, size: 4 } if x == 1.5));
        assert_eq!(v.loc(), Some((0, 4)));
        assert_eq!(v.json(), Some(serde_json::json!(1.5)));
        let v = read_object(&single("float"), &0.1f32.to_le_bytes()).unwrap();
        assert!(matches!(v, Val::Float { v: x, .. } if x == f64::from(0.1f32)));

        let v = read_object(&single("double"), &(-2.25f64).to_le_bytes()).unwrap();
        assert!(matches!(v, Val::Float { v: x, off: 0, size: 8 } if x == -2.25));
        assert_eq!(v.loc(), Some((0, 8)));
        assert_eq!(v.json(), Some(serde_json::json!(-2.25)));
    }

    #[test]
    fn non_finite_floats_have_no_json() {
        let v = read_object(&single("double"), &f64::NAN.to_le_bytes()).unwrap();
        assert_eq!(v.json(), None);
        let v = read_object(&single("float"), &f32::INFINITY.to_le_bytes()).unwrap();
        assert_eq!(v.json(), None);
        assert_eq!(Val::Str("x".into()).json(), None);
        assert_eq!(Val::Bytes.json(), None);
        assert_eq!(Val::Arr(vec![]).json(), None);
        assert_eq!(Val::Obj(vec![]).json(), None);
    }

    #[test]
    fn val_accessors() {
        let o = Val::Obj(vec![
            (
                "a".into(),
                Val::Int {
                    v: 1,
                    off: 0,
                    size: 4,
                },
            ),
            ("s".into(), Val::Str("hi".into())),
            (
                "a".into(),
                Val::Int {
                    v: 2,
                    off: 4,
                    size: 4,
                },
            ),
            (
                "l".into(),
                Val::Arr(vec![Val::Bool { v: true, off: 8 }, Val::Bytes]),
            ),
        ]);
        assert_eq!(o.get("a").and_then(Val::int), Some(1), "first field wins");
        assert_eq!(o.get("s").and_then(Val::str), Some("hi"));
        assert_eq!(o.get("l").and_then(Val::arr).map(<[Val]>::len), Some(2));
        assert!(o.get("zz").is_none());
        assert!(o.get("s").unwrap().int().is_none());
        assert!(o.get("a").unwrap().str().is_none());
        assert!(o.get("a").unwrap().arr().is_none());
        assert!(o.loc().is_none());
        assert!(o.str().is_none());
        assert!(o.int().is_none());
        assert!(o.arr().is_none());
        assert!(Val::Str("x".into()).get("x").is_none());
        assert!(Val::Str("x".into()).loc().is_none());
        assert!(Val::Bytes.loc().is_none());
        assert!(Val::Bool { v: true, off: 3 }.int().is_none());
    }

    #[test]
    fn empty_tree_and_trailing_bytes() {
        assert_eq!(
            read_object(&[], &[1, 2]).unwrap_err().to_string(),
            "empty type tree"
        );
        let e = read_object(&single("int"), &[1, 0, 0, 0, 9, 9]).unwrap_err();
        assert_eq!(e.to_string(), "type tree read 4 of 6 bytes");
        let e = read_object(&single("int"), &[1, 0]).unwrap_err();
        assert_eq!(e.to_string(), "read past end (0 + 4 > 2)");
    }

    #[test]
    fn struct_fields_and_offsets() {
        let t = root_with(&[
            ("int", "a", 4, 0),
            ("bool", "b", 1, 0),
            ("short", "c", 2, 0),
        ]);
        let data = [7, 0, 0, 0, 1, 0xFE, 0xFF];
        let v = read_object(&t, &data).unwrap();
        assert_eq!(v.get("a").unwrap().loc(), Some((0, 4)));
        assert_eq!(v.get("b").unwrap().loc(), Some((4, 1)));
        assert_eq!(v.get("c").unwrap().loc(), Some((5, 2)));
        assert_eq!(v.get("c").unwrap().int(), Some(-2));
        match &v {
            Val::Obj(f) => {
                let names: Vec<&str> = f.iter().map(|(n, _)| n.as_str()).collect();
                assert_eq!(names, ["a", "b", "c"]);
            }
            _ => panic!("not an object"),
        }
    }

    #[test]
    fn no_children_is_empty_obj() {
        let v = read_object(&single("Whatever"), &[]).unwrap();
        assert!(matches!(&v, Val::Obj(f) if f.is_empty()));
    }

    #[test]
    fn nested_structs_use_direct_children_only() {
        let t = vec![
            node("Root", "Base", 0, -1, 0),
            node("Inner", "in", 1, -1, 0),
            node("int", "x", 2, 4, 0),
            node("int", "y", 2, 4, 0),
            node("int", "z", 1, 4, 0),
        ];
        let data = [1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0];
        let v = read_object(&t, &data).unwrap();
        let inner = v.get("in").unwrap();
        assert_eq!(inner.get("x").unwrap().int(), Some(1));
        assert_eq!(inner.get("y").unwrap().loc(), Some((4, 4)));
        assert_eq!(v.get("z").unwrap().loc(), Some((8, 4)));
        assert!(v.get("x").is_none());
    }

    #[test]
    fn children_follow_levels() {
        let t = vec![
            node("A", "a", 0, -1, 0),
            node("B", "b", 1, -1, 0),
            node("C", "c", 2, -1, 0),
            node("D", "d", 1, -1, 0),
            node("E", "e", 0, -1, 0),
        ];
        assert_eq!(children(&t, 0), vec![1, 3]);
        assert_eq!(children(&t, 1), vec![2]);
        assert_eq!(children(&t, 2), Vec::<usize>::new());
        assert_eq!(children(&t, 3), Vec::<usize>::new());
        assert_eq!(children(&t, 4), Vec::<usize>::new());
        // A node that jumps two levels is not a direct child, but does not end the scan.
        let t = vec![
            node("A", "a", 0, -1, 0),
            node("B", "b", 2, -1, 0),
            node("C", "c", 1, -1, 0),
        ];
        assert_eq!(children(&t, 0), vec![2]);
        let t = vec![node("A", "a", 255, -1, 0), node("B", "b", 255, -1, 0)];
        assert_eq!(children(&t, 0), Vec::<usize>::new());
    }

    fn string_tree(child_meta: u32, own_meta: u32) -> Vec<TNode> {
        vec![
            node("Root", "Base", 0, -1, 0),
            node("string", "s", 1, -1, own_meta),
            node("Array", "Array", 2, -1, child_meta),
            node("int", "size", 3, 4, 0),
            node("char", "data", 3, 1, 0),
            node("int", "after", 1, 4, 0),
        ]
    }

    #[test]
    fn string_aligned_by_first_child_meta() {
        let t = string_tree(0x4000, 0);
        let mut d = Vec::new();
        d.extend_from_slice(&3i32.to_le_bytes());
        d.extend_from_slice(b"abc");
        d.push(0); // padding to 8
        d.extend_from_slice(&9i32.to_le_bytes());
        let v = read_object(&t, &d).unwrap();
        assert_eq!(v.get("s").unwrap().str(), Some("abc"));
        assert_eq!(v.get("after").unwrap().loc(), Some((8, 4)));
        assert_eq!(v.get("after").unwrap().int(), Some(9));
    }

    #[test]
    fn string_without_alignment_flags() {
        let t = string_tree(0, 0);
        let mut d = Vec::new();
        d.extend_from_slice(&3i32.to_le_bytes());
        d.extend_from_slice(b"abc");
        d.extend_from_slice(&9i32.to_le_bytes());
        let v = read_object(&t, &d).unwrap();
        assert_eq!(v.get("after").unwrap().loc(), Some((7, 4)));
    }

    #[test]
    fn string_aligned_by_own_meta() {
        let t = string_tree(0, 0x4000);
        let mut d = Vec::new();
        d.extend_from_slice(&2i32.to_le_bytes());
        d.extend_from_slice("é".as_bytes());
        d.extend_from_slice(&[0, 0]);
        d.extend_from_slice(&5i32.to_le_bytes());
        let v = read_object(&t, &d).unwrap();
        assert_eq!(v.get("s").unwrap().str(), Some("é"));
        assert_eq!(v.get("after").unwrap().loc(), Some((8, 4)));
    }

    #[test]
    fn string_lossy_and_empty_and_childless() {
        let t = vec![node("string", "s", 0, -1, 0)];
        let mut d = 2i32.to_le_bytes().to_vec();
        d.extend_from_slice(&[0xFF, b'a']);
        assert_eq!(read_object(&t, &d).unwrap().str(), Some("\u{FFFD}a"));
        let d = 0i32.to_le_bytes();
        assert_eq!(read_object(&t, &d).unwrap().str(), Some(""));
    }

    #[test]
    fn string_negative_length() {
        let t = vec![node("string", "s", 0, -1, 0)];
        let d = (-1i32).to_le_bytes();
        let e = read_object(&t, &d).unwrap_err();
        assert_eq!(
            e.to_string(),
            usize::try_from(-1i32).unwrap_err().to_string()
        );
    }

    #[test]
    fn string_length_past_end() {
        let t = vec![node("string", "s", 0, -1, 0)];
        let mut d = 10i32.to_le_bytes().to_vec();
        d.extend_from_slice(b"abc");
        let e = read_object(&t, &d).unwrap_err();
        assert_eq!(e.to_string(), "read past end (4 + 10 > 7)");
    }

    #[test]
    fn array_of_ints() {
        let t = array_nodes("Array", "Array", 0, node("int", "data", 1, 4, 0));
        let mut d = 3i32.to_le_bytes().to_vec();
        for x in [10i32, 20, 30] {
            d.extend_from_slice(&x.to_le_bytes());
        }
        let v = read_object(&t, &d).unwrap();
        let a = v.arr().unwrap();
        assert_eq!(a.len(), 3);
        assert_eq!(a[1].int(), Some(20));
        assert_eq!(a[2].loc(), Some((12, 4)));
    }

    #[test]
    fn array_by_field_name_or_typeless_data() {
        for (ty, name) in [
            ("vector", "Array"),
            ("TypelessData", "m_Data"),
            ("Array", "x"),
        ] {
            let t = array_nodes(ty, name, 0, node("short", "data", 1, 2, 0));
            let mut d = 2i32.to_le_bytes().to_vec();
            d.extend_from_slice(&[1, 0, 2, 0]);
            let v = read_object(&t, &d).unwrap();
            assert_eq!(v.arr().map(<[Val]>::len), Some(2), "{ty} {name}");
        }
        // Neither the type nor the name says array: it is an ordinary struct of `size` and `data`.
        let t = array_nodes("Foo", "bar", 0, node("short", "data", 1, 2, 0));
        let d = [2, 0, 0, 0, 1, 0];
        let v = read_object(&t, &d).unwrap();
        assert!(v.arr().is_none());
        assert_eq!(v.get("size").unwrap().int(), Some(2));
        assert_eq!(v.get("data").unwrap().int(), Some(1));
    }

    #[test]
    fn array_needs_size_first_child() {
        let t = vec![
            node("Array", "Array", 0, -1, 0),
            node("int", "count", 1, 4, 0),
            node("int", "data", 1, 4, 0),
        ];
        let d = [1, 0, 0, 0, 2, 0, 0, 0];
        let v = read_object(&t, &d).unwrap();
        assert!(v.arr().is_none());
        assert_eq!(v.get("count").unwrap().int(), Some(1));
    }

    #[test]
    fn byte_arrays_are_skipped() {
        for ty in ["UInt8", "SInt8", "char", "bool"] {
            let t = array_nodes("Array", "Array", 0, node(ty, "data", 1, 1, 0));
            let mut d = 4i32.to_le_bytes().to_vec();
            d.extend_from_slice(&[1, 2, 3, 4]);
            let v = read_object(&t, &d).unwrap();
            assert!(matches!(v, Val::Bytes), "{ty}");
        }
        // Element byte_size other than 1: read element by element.
        let t = array_nodes("Array", "Array", 0, node("UInt8", "data", 1, -1, 0));
        let mut d = 2i32.to_le_bytes().to_vec();
        d.extend_from_slice(&[1, 2]);
        let v = read_object(&t, &d).unwrap();
        assert_eq!(v.arr().unwrap().len(), 2);
        // byte_size 1 but another type: element by element.
        let t = array_nodes("Array", "Array", 0, node("SInt16", "data", 1, 1, 0));
        let mut d = 1i32.to_le_bytes().to_vec();
        d.extend_from_slice(&[1, 0]);
        let v = read_object(&t, &d).unwrap();
        assert_eq!(v.arr().unwrap().len(), 1);
    }

    #[test]
    fn byte_array_past_end() {
        let t = array_nodes("Array", "Array", 0, node("UInt8", "data", 1, 1, 0));
        let mut d = 9i32.to_le_bytes().to_vec();
        d.extend_from_slice(&[1, 2]);
        let e = read_object(&t, &d).unwrap_err();
        assert_eq!(e.to_string(), "read past end (4 + 9 > 6)");
    }

    #[test]
    fn negative_array_count() {
        let t = array_nodes("Array", "Array", 0, node("int", "data", 1, 4, 0));
        let d = (-3i32).to_le_bytes();
        let e = read_object(&t, &d).unwrap_err();
        assert_eq!(
            e.to_string(),
            usize::try_from(-1i32).unwrap_err().to_string()
        );
    }

    #[test]
    fn array_of_structs_stops_at_first_error() {
        let t = vec![
            node("Array", "Array", 0, -1, 0),
            node("int", "size", 1, 4, 0),
            node("Pair", "data", 1, -1, 0),
            node("int", "k", 2, 4, 0),
            node("short", "v", 2, 2, 0),
        ];
        let mut d = 2i32.to_le_bytes().to_vec();
        d.extend_from_slice(&[1, 0, 0, 0, 5, 0]);
        d.extend_from_slice(&[2, 0, 0, 0, 6, 0]);
        let v = read_object(&t, &d).unwrap();
        let a = v.arr().unwrap();
        assert_eq!(a[1].get("k").unwrap().loc(), Some((10, 4)));
        assert_eq!(a[1].get("v").unwrap().int(), Some(6));
        // Second element incomplete.
        d.truncate(d.len() - 1);
        let e = read_object(&t, &d).unwrap_err();
        assert_eq!(e.to_string(), "read past end (14 + 2 > 15)");
    }

    #[test]
    fn huge_count_of_empty_elements_is_an_error_not_an_allocation() {
        let t = vec![
            node("Array", "Array", 0, -1, 0),
            node("int", "size", 1, 4, 0),
            node("Empty", "data", 1, -1, 0),
        ];
        let d = i32::MAX.to_le_bytes();
        assert!(read_object(&t, &d).is_err());
        // A small count of empty elements is fine.
        let d = 3i32.to_le_bytes();
        let v = read_object(&t, &d).unwrap();
        assert_eq!(v.arr().unwrap().len(), 3);
        // The limit is the data size (4 bytes here): equal is fine, one more is not.
        let v = read_object(&t, &4i32.to_le_bytes()).unwrap();
        assert_eq!(v.arr().unwrap().len(), 4);
        assert!(read_object(&t, &5i32.to_le_bytes()).is_err());
    }

    #[test]
    fn vector_is_its_array_child() {
        let t = vec![
            node("Root", "Base", 0, -1, 0),
            node("vector", "list", 1, -1, 0),
            node("Array", "Array", 2, -1, 0),
            node("int", "size", 3, 4, 0),
            node("int", "data", 3, 4, 0),
        ];
        let mut d = 2i32.to_le_bytes().to_vec();
        d.extend_from_slice(&[1, 0, 0, 0, 2, 0, 0, 0]);
        let v = read_object(&t, &d).unwrap();
        let l = v.get("list").unwrap().arr().unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].int(), Some(1));
    }

    #[test]
    fn map_is_array_of_pairs() {
        let t = vec![
            node("map", "m", 0, -1, 0),
            node("Array", "Array", 1, -1, 0),
            node("int", "size", 2, 4, 0),
            node("pair", "data", 2, -1, 0),
            node("int", "first", 3, 4, 0),
            node("bool", "second", 3, 1, 0),
        ];
        let mut d = 2i32.to_le_bytes().to_vec();
        d.extend_from_slice(&[1, 0, 0, 0, 1, 2, 0, 0, 0, 0]);
        let v = read_object(&t, &d).unwrap();
        let a = v.arr().unwrap();
        assert_eq!(a.len(), 2);
        assert_eq!(a[1].get("first").unwrap().int(), Some(2));
        assert!(matches!(
            a[1].get("second"),
            Some(Val::Bool { v: false, off: 13 })
        ));
    }

    #[test]
    fn single_non_array_child_is_a_struct() {
        let t = vec![node("Wrap", "w", 0, -1, 0), node("int", "only", 1, 4, 0)];
        let v = read_object(&t, &[3, 0, 0, 0]).unwrap();
        assert_eq!(v.get("only").unwrap().int(), Some(3));
    }

    #[test]
    fn every_node_aligns_when_meta_flag_set() {
        let t = root_with(&[
            ("bool", "flag", 1, 0x4000),
            ("int", "x", 4, 0),
            ("UInt8", "b", 1, 0x4000),
            ("UInt8", "c", 1, 0),
            ("int", "y", 4, 0),
        ]);
        let mut d = vec![1, 0, 0, 0];
        d.extend_from_slice(&[7, 0, 0, 0]);
        d.extend_from_slice(&[9, 0, 0, 0]); // b + 3 padding
        d.push(4); // c, no padding
        d.extend_from_slice(&[8, 0, 0, 0]);
        let v = read_object(&t, &d).unwrap();
        assert_eq!(v.get("x").unwrap().loc(), Some((4, 4)));
        assert_eq!(v.get("c").unwrap().loc(), Some((12, 1)));
        assert_eq!(v.get("y").unwrap().loc(), Some((13, 4)));
        assert_eq!(v.get("y").unwrap().int(), Some(8));
    }

    #[test]
    fn alignment_of_root_applies_after_the_value() {
        let t = vec![node("int", "x", 0, 4, 0x4000)];
        assert!(read_object(&t, &[1, 0, 0, 0]).is_ok());
        let t = vec![node("short", "x", 0, 2, 0x4000)];
        // 2 bytes read, aligned to 4: the data must then have 4 bytes.
        assert_eq!(
            read_object(&t, &[1, 0]).unwrap_err().to_string(),
            "type tree read 4 of 2 bytes"
        );
        assert!(read_object(&t, &[1, 0, 0, 0]).is_ok());
    }

    #[test]
    fn alignment_is_relative_to_start_of_data() {
        // Nested array: element offsets are relative to the data, not to the element.
        let t = vec![
            node("Root", "Base", 0, -1, 0),
            node("UInt8", "pad", 1, 1, 0),
            node("short", "s", 1, 2, 0x4000),
            node("int", "t", 1, 4, 0),
        ];
        let d = [1, 2, 0, 0xAA, 0xBB, 0, 0, 0];
        // pad @0, s @1 (2 bytes) -> pos 3 -> aligned to 4; t @4.
        let v = read_object(&t, &d).unwrap();
        assert_eq!(v.get("s").unwrap().loc(), Some((1, 2)));
        assert_eq!(v.get("t").unwrap().loc(), Some((4, 4)));
    }

    #[test]
    fn deep_nesting_has_no_depth_limit() {
        let t: Vec<TNode> = (0..250u8).map(|l| node("Node", "n", l, -1, 0)).collect();
        let v = read_object(&t, &[]).unwrap();
        let mut cur = &v;
        let mut n = 0;
        while let Some(next) = cur.get("n") {
            cur = next;
            n += 1;
        }
        assert_eq!(n, 249);
    }
}

#[cfg(test)]
mod diff;
