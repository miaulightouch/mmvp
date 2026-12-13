//! The rebuilt `Bundle` and `write` against the old ones (`unity_oracle_v0::unityfs`, mmvp commit 5d4a4d7, docs/spec/unity.md):
//! on bundles put together field by field (versions 6 to 8, every header flag, info packed with LZ4, raw or an unsupported
//! type, info at the start or the end, padding, blocks packed or raw or corrupt, nodes inside, at and past the data, sizes
//! that lie by a few bytes), cut short or not; `node_data` called in generated orders (the blocks are read lazily, so what a
//! call sees depends on the calls before it); `node_index`; and `write` / `write_raw` byte for byte. Counts are never
//! changed in the info: the old reader allocates what a count says before it checks it (#31).
//! Fixed seed in a pull request's run; the daily run explores.
use super::{write, write_raw, Bundle};
use crate::testkit::{self, explore};
use crate::unity_oracle_v0::unityfs as old;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;
use std::panic::{catch_unwind, AssertUnwindSafe};

fn config() -> ProptestConfig {
    let (cases, seed) = explore(2500, 0x756e_6974, 60_000);
    ProptestConfig {
        cases,
        max_shrink_iters: 2000,
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(seed),
        max_global_rejects: 100_000,
        ..ProptestConfig::default()
    }
}

#[derive(Debug, Clone)]
struct BlockSpec {
    data: Vec<u8>,
    comp: u8,
    extra_flags: u16,
    corrupt_at: Option<usize>,
    lie_usize: i64,
    lie_csize: i64,
}

#[derive(Debug, Clone)]
struct Spec {
    version: u32,
    player: String,
    engine: String,
    info_comp: u8,
    combined: bool,
    at_end: bool,
    pad: bool,
    enc: bool,
    size_field: i64,
    hash: [u8; 16],
    blocks: Vec<BlockSpec>,
    nodes: Vec<(u64, u64, u32, String)>,
    lie_ui: i64,
    lie_ci: i64,
    info_tail: Vec<u8>,
    /// the file is cut to this many bytes (a share of the length)
    cut: Option<usize>,
}

fn pad16(v: &mut Vec<u8>) {
    v.resize(v.len().next_multiple_of(16), 0);
}

fn assemble(s: &Spec) -> Vec<u8> {
    let (mut data_part, mut infos) = (Vec::new(), Vec::new());
    for b in &s.blocks {
        let mut stored = match b.comp {
            2 | 3 => lz4_flex::block::compress(&b.data),
            _ => b.data.clone(),
        };
        if let Some(at) = b.corrupt_at {
            if !stored.is_empty() {
                let i = at % stored.len();
                stored[i] = !stored[i];
            }
        }
        infos.push((
            (b.data.len() as i64 + b.lie_usize).max(0) as u32,
            (stored.len() as i64 + b.lie_csize).max(0) as u32,
            b.comp as u16 | b.extra_flags,
        ));
        data_part.extend(stored);
    }
    let mut info = s.hash.to_vec();
    info.extend((infos.len() as i32).to_be_bytes());
    for (u, c, f) in &infos {
        info.extend(u.to_be_bytes());
        info.extend(c.to_be_bytes());
        info.extend(f.to_be_bytes());
    }
    info.extend((s.nodes.len() as i32).to_be_bytes());
    for (o, z, f, n) in &s.nodes {
        info.extend(o.to_be_bytes());
        info.extend(z.to_be_bytes());
        info.extend(f.to_be_bytes());
        info.extend(n.as_bytes());
        info.push(0);
    }
    info.extend(&s.info_tail);
    let info_c = match s.info_comp {
        2 | 3 => lz4_flex::block::compress(&info),
        _ => info.clone(),
    };
    let flags = s.info_comp as u32
        | (s.combined as u32) << 6
        | (s.at_end as u32) << 7
        | (s.pad as u32) << 9
        | (s.enc as u32) << 10;
    let mut out = b"UnityFS\0".to_vec();
    out.extend(s.version.to_be_bytes());
    out.extend(s.player.as_bytes());
    out.push(0);
    out.extend(s.engine.as_bytes());
    out.push(0);
    out.extend(s.size_field.to_be_bytes());
    out.extend(((info_c.len() as i64 + s.lie_ci).max(0) as u32).to_be_bytes());
    out.extend(((info.len() as i64 + s.lie_ui).max(0) as u32).to_be_bytes());
    out.extend(flags.to_be_bytes());
    if s.version >= 7 {
        pad16(&mut out);
    }
    if s.at_end {
        out.extend(data_part);
        out.extend(info_c);
    } else {
        out.extend(info_c);
        if s.pad {
            pad16(&mut out);
        }
        out.extend(data_part);
    }
    if let Some(c) = s.cut {
        out.truncate(c % (out.len() + 1));
    }
    out
}

fn lie() -> impl Strategy<Value = i64> {
    prop_oneof![20 => Just(0i64), 1 => -3i64..4]
}

fn block() -> impl Strategy<Value = BlockSpec> {
    (
        prop_oneof![
            proptest::collection::vec(any::<u8>(), 0..150),
            (any::<u8>(), 0usize..300).prop_map(|(b, n)| vec![b; n]),
            proptest::collection::vec(prop_oneof![Just(b'a'), Just(b'b'), Just(0u8)], 0..300),
        ],
        prop_oneof![8 => Just(2u8), 3 => Just(3), 3 => Just(0), 1 => Just(1), 1 => Just(5)],
        prop_oneof![8 => Just(0u16), 1 => Just(0x40), 1 => Just(0x100)],
        prop_oneof![8 => Just(None), 1 => any::<usize>().prop_map(Some)],
        lie(),
        lie(),
    )
        .prop_map(
            |(data, comp, extra_flags, corrupt_at, lie_usize, lie_csize)| BlockSpec {
                data,
                comp,
                extra_flags,
                corrupt_at,
                lie_usize,
                lie_csize,
            },
        )
}

fn spec() -> impl Strategy<Value = Spec> {
    (
        (
            prop_oneof![Just(6u32), Just(7), Just(8), Just(5), Just(9)],
            prop_oneof![Just("5.x.x".to_string()), "[ -~]{0,8}"],
            prop_oneof![Just("2021.3.51f1".to_string()), "[ -~]{0,8}"],
            prop_oneof![8 => Just(2u8), 3 => Just(3), 3 => Just(0), 1 => Just(1), 1 => Just(5)],
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
            prop_oneof![30 => Just(false), 1 => Just(true)],
            any::<i64>(),
            any::<[u8; 16]>(),
        ),
        proptest::collection::vec(block(), 0..4),
        lie(),
        lie(),
        proptest::collection::vec(any::<u8>(), 0..6),
        prop_oneof![6 => Just(None), 2 => any::<usize>().prop_map(Some)],
    )
        .prop_flat_map(|(h, blocks, lie_ui, lie_ci, info_tail, cut)| {
            let total: u64 = blocks.iter().map(|b| b.data.len() as u64).sum();
            let node = (
                prop_oneof![4 => 0..total + 1, 1 => 0..total + 6],
                prop_oneof![4 => 0..total + 1, 1 => 0..total + 6],
                prop_oneof![Just(0u32), Just(4), Just(1), any::<u32>()],
                prop_oneof![
                    Just(String::new()),
                    Just("a".to_string()),
                    Just("CAB-x".to_string()),
                    Just("CAB-x.resource".to_string()),
                    Just("é".to_string())
                ],
            );
            proptest::collection::vec(node, 0..5).prop_map(move |nodes| Spec {
                version: h.0,
                player: h.1.clone(),
                engine: h.2.clone(),
                info_comp: h.3,
                combined: h.4,
                at_end: h.5,
                pad: h.6,
                enc: h.7,
                size_field: h.8,
                hash: h.9,
                blocks: blocks.clone(),
                nodes,
                lie_ui,
                lie_ci,
                info_tail: info_tail.clone(),
                cut,
            })
        })
}

fn short(b: &[u8]) -> String {
    format!("{}:{}", b.len(), crate::sha1_hex(b))
}

/// parse, then `node_data` for each of `calls`, then `node_index` of some names: every result as text.
macro_rules! session {
    ($m:ident, $raw:expr, $calls:expr, $names:expr) => {{
        let mut out: Vec<String> = Vec::new();
        match $m::Bundle::parse($raw) {
            Err(e) => out.push(format!("parse err {e} | {e:#}")),
            Ok(mut b) => {
                out.push(format!(
                    "parse ok {} {:?} {:?} {:?}",
                    b.version, b.player_ver, b.engine_ver, b.nodes
                ));
                if !b.nodes.is_empty() {
                    for c in $calls {
                        let i = *c % b.nodes.len();
                        out.push(match b.node_data(i) {
                            Ok(d) => format!("data {i} {}", short(d)),
                            Err(e) => format!("data {i} err {e} | {e:#}"),
                        });
                    }
                }
                for n in $names {
                    out.push(format!("index {n:?} {:?}", b.node_index(n)));
                }
            }
        }
        out
    }};
}

fn compare(raw: &[u8], calls: &[usize]) -> Result<(), TestCaseError> {
    if !tame(raw) {
        return Err(TestCaseError::reject("a count the old code would allocate"));
    }
    let names = ["", "a", "CAB-x", "CAB-x.resource", "é", "none"];
    // the old code panics when a node's offset and size overflow, or the info is said to be longer than the file: not compared (#31)
    let Ok(o) = catch_unwind(AssertUnwindSafe(|| session!(old, raw, calls, names))) else {
        return Err(TestCaseError::reject("the old code panics"));
    };
    let n = session!(super, raw, calls, names);
    prop_assert_eq!(n, o, "{:?}", raw);
    Ok(())
}

/// Walks `raw` the way `Bundle::parse` does as far as the counts and sizes it would allocate for, and says false if one is
/// large (a packed info over 1 MiB, more than 4096 blocks or nodes, blocks of more than 64 MiB together). The old reader
/// allocates those before it checks them (#31), and an info read from shifted bytes (a lying size, a cut file) holds anything.
fn tame(raw: &[u8]) -> bool {
    use crate::unity_oracle_v0::rd::Rd;
    let go = || -> anyhow::Result<bool> {
        let mut r = Rd::new(raw, true);
        if r.cstr()? != "UnityFS" {
            return Ok(true);
        }
        let version = r.u32()?;
        r.cstr()?;
        r.cstr()?;
        r.i64()?;
        let (ci, ui, flags) = (r.u32()? as usize, r.u32()? as usize, r.u32()?);
        if flags & 0x400 != 0 {
            return Ok(true);
        }
        if version >= 7 {
            r.align(16);
        }
        let info_c: &[u8] = if flags & 0x80 != 0 {
            if ci > raw.len() {
                return Ok(true);
            }
            &raw[raw.len() - ci..]
        } else {
            r.take(ci)?
        };
        let info = match flags & 0x3F {
            0 => info_c.to_vec(),
            2 | 3 => {
                if ui > 1 << 20 {
                    return Ok(false);
                }
                match lz4_flex::block::decompress(info_c, ui) {
                    Ok(v) => v,
                    Err(_) => return Ok(true),
                }
            }
            _ => return Ok(true),
        };
        let mut b = Rd::new(&info, true);
        b.take(16)?;
        let nb = b.i32()? as usize;
        if nb > 4096 {
            return Ok(false);
        }
        let mut total = 0usize;
        for _ in 0..nb {
            total += b.u32()? as usize;
            b.u32()?;
            b.u16()?;
        }
        Ok(total <= 1 << 26 && b.i32()? as usize <= 4096)
    };
    go().unwrap_or(true)
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn a_bundle_reads_the_same(s in spec(), calls in proptest::collection::vec(any::<usize>(), 0..8)) {
        compare(&assemble(&s), &calls)?;
    }

    /// Bytes that are not a bundle at all.
    #[test]
    fn garbage_reads_the_same(b in proptest::collection::vec(any::<u8>(), 0..40), tail in any::<bool>()) {
        let mut raw = if tail { b"UnityFS\0".to_vec() } else { Vec::new() };
        raw.extend(b);
        compare(&raw, &[0, 1])?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: config().cases.min(300), ..config() })]

    /// `write` and `write_raw`: the same bytes for the same nodes (flags, names, data of several chunks), and the result is read the same.
    #[test]
    fn write_says_what_the_old_one_said(
        version in prop_oneof![Just(6u32), Just(7), Just(8), any::<u32>()],
        player in "[ -~]{0,8}",
        engine in "[ -~]{0,12}",
        nodes in proptest::collection::vec(
            (any::<u32>(), "[a-zA-Z0-9._-]{0,8}", prop_oneof![
                proptest::collection::vec(any::<u8>(), 0..80),
                (any::<u8>(), prop_oneof![0usize..200, Just(0x20000), Just(0x20001), Just(140_000), Just(300_000)]).prop_map(|(b, n)| vec![b; n]),
                (0usize..70_000).prop_map(|n| (0..n).map(|i| (i.wrapping_mul(2654435761) >> 7) as u8).collect::<Vec<u8>>()),
            ]),
            0..4
        ),
        calls in proptest::collection::vec(any::<usize>(), 0..4),
    ) {
        let refs: Vec<(u32, &str, &[u8])> = nodes.iter().map(|(f, n, d)| (*f, n.as_str(), d.as_slice())).collect();
        let (new, oldb) = (write_raw(version, &player, &engine, &refs), old::write_raw(version, &player, &engine, &refs));
        prop_assert_eq!(&new, &oldb);
        // `write` takes the version and strings of a bundle read from bytes
        let like = assemble(&Spec {
            version: 8, player: player.clone(), engine: engine.clone(), info_comp: 2, combined: true, at_end: false, pad: false, enc: false,
            size_field: 0, hash: [0; 16], blocks: vec![], nodes: vec![], lie_ui: 0, lie_ci: 0, info_tail: vec![], cut: None,
        });
        let (nb, ob) = (Bundle::parse(&like).unwrap(), old::Bundle::parse(&like).unwrap());
        prop_assert_eq!(write(&nb, &refs), old::write(&ob, &refs));
        compare(&new, &calls)?;
    }
}

/// The clients' own layout (what `testkit` builds: flags 0x243, info after the header, padded) and what `write_raw` makes of it.
#[test]
fn the_clients_layout_reads_the_same() {
    for clips in [
        vec![],
        vec![testkit::ClipSpec {
            path_id: 2,
            path: Some("assets/x/voice/a_vo_01"),
            frequency: 44100,
            length: 1.0,
            data: vec![9; 3000],
        }],
    ] {
        let raw = if clips.is_empty() {
            testkit::bundle_without_audio()
        } else {
            testkit::bundle(&clips)
        };
        let calls: Vec<usize> = (0..8).collect();
        let (n, o) = (
            session!(super, &raw, &calls, ["x/a.bundle", "CAB-fixture", "none"]),
            session!(old, &raw, &calls, ["x/a.bundle", "CAB-fixture", "none"]),
        );
        assert_eq!(n, o);
        assert!(n[0].starts_with("parse ok"), "{n:?}");
        let mut b = Bundle::parse(&raw).unwrap();
        let nodes: Vec<(u32, String, Vec<u8>)> = (0..b.nodes.len())
            .map(|i| {
                (
                    b.nodes[i].flags,
                    b.nodes[i].name.clone(),
                    b.node_data(i).unwrap().to_vec(),
                )
            })
            .collect();
        let refs: Vec<(u32, &str, &[u8])> = nodes
            .iter()
            .map(|(f, n, d)| (*f, n.as_str(), d.as_slice()))
            .collect();
        let ob = old::Bundle::parse(&raw).unwrap();
        assert_eq!(write(&b, &refs), old::write(&ob, &refs));
    }
}

/// A block that cannot be read (an unsupported type) is only noticed by a call that reaches it, and a call before it still works.
#[test]
fn a_corrupt_late_block_is_noticed_late() {
    let big: Vec<u8> = (0..20_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let s = Spec {
        version: 8,
        player: "5.x.x".into(),
        engine: "2021.3.51f1".into(),
        info_comp: 2,
        combined: true,
        at_end: false,
        pad: true,
        enc: false,
        size_field: 0,
        hash: [1; 16],
        blocks: vec![
            BlockSpec {
                data: big.clone(),
                comp: 2,
                extra_flags: 0,
                corrupt_at: None,
                lie_usize: 0,
                lie_csize: 0,
            },
            BlockSpec {
                data: big.clone(),
                comp: 5,
                extra_flags: 0,
                corrupt_at: None,
                lie_usize: 0,
                lie_csize: 0,
            },
        ],
        nodes: vec![(0, 100, 0, "early".into()), (20_000, 100, 0, "late".into())],
        lie_ui: 0,
        lie_ci: 0,
        info_tail: vec![],
        cut: None,
    };
    let raw = assemble(&s);
    let r = session!(super, &raw, &[0usize, 1, 0], ["early", "late"]);
    assert_eq!(r, session!(old, &raw, &[0usize, 1, 0], ["early", "late"]));
    assert!(
        r[1].starts_with("data 0 100:") && r[2].starts_with("data 1 err"),
        "{r:?}"
    );
}

/// How much of the generated input gets through (a guard against a generator that only makes errors or rejects).
#[test]
fn many_generated_bundles_read() {
    use proptest::strategy::ValueTree;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let (mut tame_n, mut parsed, mut all_data) = (0, 0, 0);
    for _ in 0..400 {
        let raw = assemble(&spec().new_tree(&mut runner).unwrap().current());
        if !tame(&raw) {
            continue;
        }
        tame_n += 1;
        if let Ok(mut b) = Bundle::parse(&raw) {
            parsed += 1;
            if (0..b.nodes.len()).all(|i| b.node_data(i).is_ok()) {
                all_data += 1;
            }
        }
    }
    assert!(
        tame_n > 300 && parsed > 100 && all_data > 40,
        "{tame_n} tame, {parsed} parsed, {all_data} fully readable of 400"
    );
}
