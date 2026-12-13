//! The rebuilt `SerializedFile::parse` against the old one (`unity_oracle_v0::serialized`, mmvp commit 5d4a4d7,
//! docs/spec/unity.md): on files built field by field (types with trees and string buffers, common-string offsets, scripts,
//! dependencies, objects before, at and past the end of the file, the header's version, endian and type-tree fields), and on
//! the same files cut short or with a header byte changed. Counts are always the built, small ones: the old reader allocates
//! what a count says before it checks it (#31). Fixed seed in a pull request's run; the daily run explores.
use super::SerializedFile;
use crate::testkit::explore;
use crate::unity_oracle_v0::serialized as old;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;
use std::panic::{catch_unwind, AssertUnwindSafe};

fn config() -> ProptestConfig {
    let (cases, seed) = explore(2500, 0x7365_7269, 60_000);
    ProptestConfig {
        cases,
        max_shrink_iters: 2000,
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(seed),
        ..ProptestConfig::default()
    }
}

#[derive(Debug, Clone)]
struct NodeSpec {
    level: u8,
    ty_off: u32,
    name_off: u32,
    byte_size: i32,
    meta: u32,
    extra: [u8; 8],
}

#[derive(Debug, Clone)]
struct TypeSpec {
    class_id: i32,
    script_idx: i16,
    stripped: u8,
    script: [u8; 16],
    hash: [u8; 16],
    nodes: Vec<NodeSpec>,
    sbuf: Vec<u8>,
    deps: Vec<i32>,
}

#[derive(Debug, Clone)]
struct ObjSpec {
    path_id: i64,
    start: i64,
    size: u32,
    type_idx: i32,
}

#[derive(Debug, Clone)]
struct Ser {
    version: u32,
    endian: u8,
    tree_flag: u8,
    data_offset: i64,
    unity: Vec<u8>,
    types: Vec<TypeSpec>,
    objs: Vec<ObjSpec>,
    tail: Vec<u8>,
}

fn build(s: &Ser) -> Vec<u8> {
    let mut b = vec![0u8; 8];
    b.extend(s.version.to_be_bytes());
    b.extend([0u8; 4]);
    b.push(s.endian);
    b.extend([0u8; 3]);
    b.extend(0u32.to_be_bytes());
    b.extend(0i64.to_be_bytes());
    b.extend(s.data_offset.to_be_bytes());
    b.extend(0i64.to_be_bytes());
    b.extend(&s.unity);
    b.push(0);
    b.extend(0i32.to_le_bytes());
    b.push(s.tree_flag);
    b.extend((s.types.len() as i32).to_le_bytes());
    for t in &s.types {
        b.extend(t.class_id.to_le_bytes());
        b.push(t.stripped);
        b.extend(t.script_idx.to_le_bytes());
        if t.class_id == 114 || (t.class_id < 0 && t.script_idx >= 0) {
            b.extend(t.script);
        }
        b.extend(t.hash);
        b.extend((t.nodes.len() as i32).to_le_bytes());
        b.extend((t.sbuf.len() as i32).to_le_bytes());
        for n in &t.nodes {
            b.extend(0u16.to_le_bytes());
            b.push(n.level);
            b.push(0);
            b.extend(n.ty_off.to_le_bytes());
            b.extend(n.name_off.to_le_bytes());
            b.extend(n.byte_size.to_le_bytes());
            b.extend(0i32.to_le_bytes());
            b.extend(n.meta.to_le_bytes());
            b.extend(n.extra);
        }
        b.extend(&t.sbuf);
        b.extend((t.deps.len() as i32).to_le_bytes());
        t.deps.iter().for_each(|d| b.extend(d.to_le_bytes()));
    }
    b.extend((s.objs.len() as i32).to_le_bytes());
    for o in &s.objs {
        b.resize(b.len().next_multiple_of(4), 0);
        b.extend(o.path_id.to_le_bytes());
        b.extend(o.start.to_le_bytes());
        b.extend(o.size.to_le_bytes());
        b.extend(o.type_idx.to_le_bytes());
    }
    b.extend(&s.tail);
    b
}

fn node() -> impl Strategy<Value = NodeSpec> {
    let off = prop_oneof![
        4 => 0u32..24,
        3 => prop_oneof![Just(0u32), Just(5), Just(19), Just(49), Just(76), Just(222), Just(7), Just(100_000)].prop_map(|c| 0x8000_0000 | c),
        1 => any::<u32>(),
    ];
    (
        0u8..5,
        off.clone(),
        off,
        prop_oneof![Just(-1i32), Just(1), Just(4), any::<i32>()],
        prop_oneof![Just(0u32), Just(0x4000), Just(1), any::<u32>()],
        any::<[u8; 8]>(),
    )
        .prop_map(
            |(level, ty_off, name_off, byte_size, meta, extra)| NodeSpec {
                level,
                ty_off,
                name_off,
                byte_size,
                meta,
                extra,
            },
        )
}

fn ty() -> impl Strategy<Value = TypeSpec> {
    (
        prop_oneof![
            Just(1i32),
            Just(83),
            Just(114),
            Just(-1),
            Just(-2),
            Just(0),
            0i32..300,
            any::<i32>()
        ],
        prop_oneof![Just(-1i16), Just(0), Just(5), any::<i16>()],
        any::<u8>(),
        any::<[u8; 16]>(),
        any::<[u8; 16]>(),
        proptest::collection::vec(node(), 0..5),
        proptest::collection::vec(
            prop_oneof![Just(0u8), Just(b'a'), Just(b'z'), Just(0xC3), any::<u8>()],
            0..24,
        ),
        proptest::collection::vec(any::<i32>(), 0..3),
    )
        .prop_map(
            |(class_id, script_idx, stripped, script, hash, nodes, sbuf, deps)| TypeSpec {
                class_id,
                script_idx,
                stripped,
                script,
                hash,
                nodes,
                sbuf,
                deps,
            },
        )
}

fn ser() -> impl Strategy<Value = Ser> {
    (
        prop_oneof![8 => Just(22u32), 1 => 0u32..40],
        prop_oneof![8 => Just(0u8), 1 => 1u8..],
        prop_oneof![8 => Just(1u8), 1 => Just(0u8), 1 => any::<u8>()],
        prop_oneof![4 => 0i64..30, 1 => Just(0)],
        proptest::collection::vec(prop_oneof![Just(b'2'), Just(b'.'), b'a'..=b'z'], 0..14),
        proptest::collection::vec(ty(), 0..4),
        proptest::collection::vec(any::<u8>(), 0..160),
    )
        .prop_flat_map(
            |(version, endian, tree_flag, data_offset, unity, types, tail)| {
                let nt = types.len() as i32;
                let obj = (
                    any::<i64>(),
                    prop_oneof![4 => 0i64..40, 1 => 0i64..400],
                    prop_oneof![4 => 0u32..40, 1 => 0u32..400],
                    prop_oneof![6 => 0..nt.max(1), 1 => 0..nt + 2, 1 => Just(-1)],
                )
                    .prop_map(|(path_id, start, size, type_idx)| ObjSpec {
                        path_id,
                        start,
                        size,
                        type_idx,
                    });
                proptest::collection::vec(obj, 0..5).prop_map(move |objs| Ser {
                    version,
                    endian,
                    tree_flag,
                    data_offset,
                    unity: unity.clone(),
                    types: types.clone(),
                    objs,
                    tail: tail.clone(),
                })
            },
        )
}

#[derive(Debug, Clone)]
enum Damage {
    None,
    Truncate(usize),
    /// a byte of the first 48 (the header's fixed part); the old code can panic when it makes `data_offset` large
    Header(usize, u8),
}

fn damage() -> impl Strategy<Value = Damage> {
    prop_oneof![
        5 => Just(Damage::None),
        3 => any::<usize>().prop_map(Damage::Truncate),
        2 => (0usize..48, any::<u8>()).prop_map(|(i, v)| Damage::Header(i, v)),
    ]
}

fn seen_new(b: &[u8]) -> Result<String, String> {
    SerializedFile::parse(b)
        .map(|f| {
            let types: Vec<_> = f
                .types
                .iter()
                .map(|t| (t.class_id, t.tree.clone()))
                .collect();
            format!("{types:?} {:?}", f.objects)
        })
        .map_err(|e| e.to_string())
}

fn seen_old(b: &[u8]) -> Result<String, String> {
    old::SerializedFile::parse(b)
        .map(|f| {
            let types: Vec<_> = f
                .types
                .iter()
                .map(|t| (t.class_id, t.tree.clone()))
                .collect();
            format!("{types:?} {:?}", f.objects)
        })
        .map_err(|e| e.to_string())
}

proptest! {
    #![proptest_config(ProptestConfig { max_global_rejects: 100_000, ..config() })]

    #[test]
    fn parse_says_what_the_old_one_said(s in ser(), d in damage()) {
        let mut b = build(&s);
        match d {
            Damage::None => {}
            Damage::Truncate(at) => b.truncate(at % (b.len() + 1)),
            Damage::Header(i, v) => if i < b.len() { b[i] = v },
        }
        // the old code panics on some damaged headers (a huge data offset, #31): not compared
        let Ok(old_seen) = catch_unwind(AssertUnwindSafe(|| seen_old(&b))) else { return Err(TestCaseError::reject("the old code panics")) };
        prop_assert_eq!(seen_new(&b), old_seen, "{:?}", b);
    }
}

/// How much of the generated input is accepted (a guard against a generator that only makes errors).
#[test]
fn some_generated_files_parse() {
    use proptest::strategy::ValueTree;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let ok = (0..300)
        .filter(|_| seen_new(&build(&ser().new_tree(&mut runner).unwrap().current())).is_ok())
        .count();
    assert!(ok > 40, "only {ok} of 300 generated files parse");
}
