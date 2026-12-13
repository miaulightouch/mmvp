//! The rebuilt `read_object` and `Val` against the old ones (`unity_oracle_v0::typetree`, mmvp commit 5d4a4d7, docs/spec/unity.md):
//! on type trees made of every primitive name, strings (with and without the child's align flag), arrays, byte arrays,
//! vectors, maps, structs and the odd names the reader tests for, with data written from the tree and then cut, changed
//! or extended; on random flat trees with random bytes; and every accessor of the values read. The same value and the same
//! error text. No tree has a leaf that reads no bytes, so a changed count cannot make the old code build billions of values (#31).
//! Fixed seed in a pull request's run; the daily run explores.
use super::read_object;
use crate::serialized::TNode;
use crate::testkit::explore;
use crate::unity_oracle_v0::serialized::TNode as OTNode;
use crate::unity_oracle_v0::typetree as old;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;

fn config() -> ProptestConfig {
    let (cases, seed) = explore(3000, 0x7479_7065, 100_000);
    ProptestConfig {
        cases,
        max_shrink_iters: 2000,
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(seed),
        ..ProptestConfig::default()
    }
}

const PRIMS: &[(&str, i32)] = &[
    ("SInt8", 1),
    ("UInt8", 1),
    ("char", 1),
    ("bool", 1),
    ("SInt16", 2),
    ("short", 2),
    ("UInt16", 2),
    ("unsigned short", 2),
    ("SInt32", 4),
    ("int", 4),
    ("Type*", 4),
    ("UInt32", 4),
    ("unsigned int", 4),
    ("SInt64", 8),
    ("long long", 8),
    ("UInt64", 8),
    ("unsigned long long", 8),
    ("FileSize", 8),
    ("float", 4),
    ("double", 8),
];
const BYTE_TYPES: &[&str] = &["UInt8", "SInt8", "char", "bool"];

#[derive(Debug, Clone)]
enum Kind {
    Prim(usize),
    Str {
        child_align: bool,
    },
    Bytes(usize),
    Array(Box<Spec>),
    Vector(Box<Spec>),
    Map(Box<Spec>, Box<Spec>),
    Struct(Vec<Spec>),
    /// an Array node with another name or type: `TypelessData`, or any type named `x` whose own name is `Array`
    Typeless(Box<Spec>, u8),
}

#[derive(Debug, Clone)]
struct Spec {
    kind: Kind,
    align: bool,
}

fn spec() -> impl Strategy<Value = Spec> {
    let leaf = prop_oneof![
        (0..PRIMS.len(), any::<bool>()).prop_map(|(i, align)| Spec {
            kind: Kind::Prim(i),
            align
        }),
        (any::<bool>(), any::<bool>()).prop_map(|(child_align, align)| Spec {
            kind: Kind::Str { child_align },
            align
        }),
        (0..BYTE_TYPES.len(), any::<bool>()).prop_map(|(i, align)| Spec {
            kind: Kind::Bytes(i),
            align
        }),
    ];
    leaf.prop_recursive(3, 14, 3, |inner| {
        prop_oneof![
            (inner.clone(), any::<bool>()).prop_map(|(e, align)| Spec {
                kind: Kind::Array(Box::new(e)),
                align
            }),
            (inner.clone(), any::<bool>()).prop_map(|(e, align)| Spec {
                kind: Kind::Vector(Box::new(e)),
                align
            }),
            (inner.clone(), inner.clone(), any::<bool>()).prop_map(|(k, v, align)| Spec {
                kind: Kind::Map(Box::new(k), Box::new(v)),
                align
            }),
            (
                proptest::collection::vec(inner.clone(), 1..4),
                any::<bool>()
            )
                .prop_map(|(f, align)| Spec {
                    kind: Kind::Struct(f),
                    align
                }),
            (inner, 0u8..3, any::<bool>()).prop_map(|(e, how, align)| Spec {
                kind: Kind::Typeless(Box::new(e), how),
                align
            }),
        ]
    })
}

fn node(ty: &str, name: &str, level: u8, byte_size: i32, align: bool) -> TNode {
    TNode {
        ty: ty.into(),
        name: name.into(),
        level,
        byte_size,
        meta: if align { 0x4000 } else { 0 },
    }
}

fn array(e: &Spec, node_ty: &str, node_name: &str, level: u8, align: bool, out: &mut Vec<TNode>) {
    out.push(node(node_ty, node_name, level, -1, align));
    out.push(node("int", "size", level + 1, 4, false));
    flatten(e, "data", level + 1, out);
}

fn flatten(s: &Spec, name: &str, level: u8, out: &mut Vec<TNode>) {
    match &s.kind {
        Kind::Prim(i) => out.push(node(PRIMS[*i].0, name, level, PRIMS[*i].1, s.align)),
        Kind::Str { child_align } => {
            out.push(node("string", name, level, -1, s.align));
            out.push(node("Array", "Array", level + 1, -1, *child_align));
            out.push(node("int", "size", level + 2, 4, false));
            out.push(node("char", "data", level + 2, 1, false));
        }
        Kind::Bytes(i) => {
            let e = Spec {
                kind: Kind::Prim(PRIMS.iter().position(|p| p.0 == BYTE_TYPES[*i]).unwrap()),
                align: false,
            };
            array(&e, "Array", "Array", level, s.align, out);
            let last = out.len() - 1;
            out[last].name = "data".into();
            let first = out.len() - 3;
            out[first].name = name.into();
        }
        Kind::Array(e) => array(e, "Array", name, level, s.align, out),
        Kind::Typeless(e, how) => match how {
            0 => array(e, "TypelessData", name, level, s.align, out),
            1 => array(e, "Whatever", "Array", level, s.align, out),
            _ => array(e, "Whatever", name, level, s.align, out), // not an array by the reader's test: read as a struct
        },
        Kind::Vector(e) => {
            out.push(node("vector", name, level, -1, s.align));
            array(e, "Array", "Array", level + 1, false, out);
        }
        Kind::Map(k, v) => {
            out.push(node("map", name, level, -1, s.align));
            out.push(node("Array", "Array", level + 1, -1, false));
            out.push(node("int", "size", level + 2, 4, false));
            out.push(node("pair", "data", level + 2, -1, false));
            flatten(k, "first", level + 3, out);
            flatten(v, "second", level + 3, out);
        }
        Kind::Struct(fields) => {
            out.push(node("Thing", name, level, -1, s.align));
            for (i, f) in fields.iter().enumerate() {
                flatten(f, ["a", "b", "a"][i % 3], level + 1, out);
            }
        }
    }
}

/// A small deterministic number source for the data written from a tree.
struct Gen(u64);
impl Gen {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn count(&mut self) -> usize {
        (self.next() % 4) as usize
    }
}

fn pad(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}

/// The bytes of a value of `s`, as the reader wants them (counts 0 to 3).
fn emit(s: &Spec, out: &mut Vec<u8>, g: &mut Gen) {
    match &s.kind {
        Kind::Prim(i) => (0..PRIMS[*i].1).for_each(|_| out.push(g.next() as u8)),
        Kind::Str { child_align } => {
            let n = g.count();
            out.extend((n as i32).to_le_bytes());
            (0..n).for_each(|_| out.push(b'a' + (g.next() % 3) as u8));
            if *child_align {
                pad(out);
            }
        }
        Kind::Bytes(_) => {
            let n = g.count();
            out.extend((n as i32).to_le_bytes());
            (0..n).for_each(|_| out.push(g.next() as u8));
        }
        Kind::Array(e) => {
            let n = g.count();
            out.extend((n as i32).to_le_bytes());
            (0..n).for_each(|_| emit(e, out, g));
        }
        Kind::Typeless(e, how) => {
            if *how < 2 {
                let n = g.count();
                out.extend((n as i32).to_le_bytes());
                (0..n).for_each(|_| emit(e, out, g));
            } else {
                // read as a struct whose children are `size` and `data`: an int, then the element
                out.extend((g.count() as i32).to_le_bytes());
                emit(e, out, g);
            }
        }
        Kind::Vector(e) => {
            let n = g.count();
            out.extend((n as i32).to_le_bytes());
            (0..n).for_each(|_| emit(e, out, g));
        }
        Kind::Map(k, v) => {
            let n = g.count();
            out.extend((n as i32).to_le_bytes());
            for _ in 0..n {
                emit(k, out, g);
                emit(v, out, g);
            }
        }
        Kind::Struct(fields) => fields.iter().for_each(|f| emit(f, out, g)),
    }
    if s.align {
        pad(out);
    }
}

#[derive(Debug, Clone)]
enum Damage {
    None,
    Truncate(usize),
    Flip(usize, u8),
    Junk(Vec<u8>),
}

fn damage() -> impl Strategy<Value = Damage> {
    prop_oneof![
        4 => Just(Damage::None),
        2 => any::<usize>().prop_map(Damage::Truncate),
        3 => (any::<usize>(), any::<u8>()).prop_map(|(a, v)| Damage::Flip(a, v)),
        1 => proptest::collection::vec(any::<u8>(), 1..6).prop_map(Damage::Junk),
    ]
}

fn damaged(mut b: Vec<u8>, d: &Damage) -> Vec<u8> {
    match d {
        Damage::None => {}
        Damage::Truncate(a) => b.truncate(a % (b.len() + 1)),
        Damage::Flip(a, v) => {
            if !b.is_empty() {
                let i = a % b.len();
                b[i] = *v;
            }
        }
        Damage::Junk(j) => b.extend(j),
    }
    b
}

fn to_old(t: &[TNode]) -> Vec<OTNode> {
    t.iter()
        .map(|n| OTNode {
            ty: n.ty.clone(),
            name: n.name.clone(),
            level: n.level,
            byte_size: n.byte_size,
            meta: n.meta,
        })
        .collect()
}

macro_rules! probe {
    ($name:ident, $m:ident) => {
        /// Every accessor on every value, as text.
        fn $name(v: &$m::Val, out: &mut String) {
            use std::fmt::Write;
            write!(
                out,
                "[{:?} {:?} {:?} {:?} {:?}]",
                v.str(),
                v.int(),
                v.loc(),
                v.json(),
                v.arr().map(|a| a.len())
            )
            .unwrap();
            match v {
                $m::Val::Arr(a) => a.iter().for_each(|x| $name(x, out)),
                $m::Val::Obj(f) => {
                    for (k, x) in f {
                        write!(
                            out,
                            "<{k}={}>",
                            v.get(k)
                                .is_some_and(|y| format!("{y:?}") == format!("{x:?}"))
                        )
                        .unwrap();
                        $name(x, out);
                    }
                    write!(out, "{:?}", v.get("no such field").is_none()).unwrap();
                }
                _ => {}
            }
        }
    };
}
use super as newt;
use crate::unity_oracle_v0::typetree as oldt;
probe!(probe_new, newt);
probe!(probe_old, oldt);

fn new_seen(tree: &[TNode], data: &[u8]) -> Result<(String, String), String> {
    read_object(tree, data)
        .map(|v| {
            let mut p = String::new();
            probe_new(&v, &mut p);
            (format!("{v:?}"), p)
        })
        .map_err(|e| e.to_string())
}

fn old_seen(tree: &[TNode], data: &[u8]) -> Result<(String, String), String> {
    old::read_object(&to_old(tree), data)
        .map(|v| {
            let mut p = String::new();
            probe_old(&v, &mut p);
            (format!("{v:?}"), p)
        })
        .map_err(|e| e.to_string())
}

/// A flat tree of random levels and names. A node that is neither a primitive nor a string gets a child, or becomes an `int`: a
/// leaf of another type reads nothing, and a count read for it could be billions.
fn random_tree() -> impl Strategy<Value = Vec<TNode>> {
    let ty = proptest::sample::select(
        &[
            "int",
            "string",
            "Array",
            "vector",
            "map",
            "pair",
            "TypelessData",
            "x",
            "char",
            "UInt8",
            "bool",
            "float",
            "double",
            "SInt64",
        ][..],
    );
    let name = proptest::sample::select(&["size", "data", "Array", "a", "first", "second"][..]);
    proptest::collection::vec(
        (
            0u8..4,
            ty,
            name,
            prop_oneof![Just(-1i32), Just(1), Just(4)],
            prop_oneof![Just(0u32), Just(0x4000)],
        ),
        1..9,
    )
    .prop_map(|v| {
        let mut t: Vec<TNode> = v
            .into_iter()
            .enumerate()
            .map(|(i, (level, ty, name, byte_size, meta))| TNode {
                ty: ty.into(),
                name: name.into(),
                level: if i == 0 { 0 } else { level },
                byte_size,
                meta,
            })
            .collect();
        for i in 0..t.len() {
            let leaf = t.get(i + 1).is_none_or(|n| n.level <= t[i].level);
            let known = PRIMS.iter().any(|p| p.0 == t[i].ty) || t[i].ty == "string";
            if leaf && !known {
                t[i].ty = "int".into();
            }
        }
        t
    })
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn a_tree_and_its_data_read_the_same(s in spec(), seed in 1u64.., d in damage(), top_name in prop_oneof![Just("Base"), Just("Array")]) {
        let mut tree = Vec::new();
        flatten(&s, top_name, 0, &mut tree);
        let mut data = Vec::new();
        emit(&s, &mut data, &mut Gen(seed));
        let data = damaged(data, &d);
        prop_assert_eq!(new_seen(&tree, &data), old_seen(&tree, &data), "{:?} {:?}", tree, data);
    }

    #[test]
    fn a_random_tree_and_random_bytes_read_the_same(t in random_tree(), data in proptest::collection::vec(any::<u8>(), 0..48)) {
        prop_assert_eq!(new_seen(&t, &data), old_seen(&t, &data), "{:?} {:?}", t, data);
    }

    #[test]
    fn a_random_tree_and_small_counts_read_the_same(t in random_tree(), data in proptest::collection::vec(prop_oneof![Just(0u8), Just(1), Just(2), Just(3), any::<u8>()], 0..64)) {
        prop_assert_eq!(new_seen(&t, &data), old_seen(&t, &data), "{:?} {:?}", t, data);
    }
}

#[test]
fn an_empty_tree_and_some_known_values_agree() {
    assert_eq!(new_seen(&[], b"x"), old_seen(&[], b"x"));
    assert_eq!(new_seen(&[], b""), old_seen(&[], b""));
    let s = TNode {
        ty: "string".into(),
        name: "n".into(),
        level: 0,
        byte_size: -1,
        meta: 0,
    };
    for data in [&b"\xff\xff\xff\xff"[..], b"\x02\0\0\0ab", b"\x02\0\0\0a"] {
        assert_eq!(
            new_seen(std::slice::from_ref(&s), data),
            old_seen(std::slice::from_ref(&s), data)
        );
    }
}
