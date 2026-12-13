//! The rebuilt `index` against the old one ([`super::oracle_v0`], mmvp commit 5d4a4d7, docs/spec/package.md): every
//! function on generated indexes (entries, dependency groups, redirected blobs, the Starter flag) and on damaged ones
//! (cut, a count changed, a byte changed, a trailer wrong), including the error text; `patch` with generated redirect
//! tables. Fixed seed in a pull request's run; the daily run explores (testkit::explore).
//!
//! The old reader allocates what a count says before it looks at the length (suspicion #29), and a damaged index can
//! read some other field as a count (a changed `n` shifts everything after it). `tame` walks the index the way the reader
//! does and leaves out the inputs where a count is above 4096; those are not compared.

use super::{oracle_v0 as old, *};
use crate::testkit::explore;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;

fn config() -> ProptestConfig {
    let (cases, seed) = explore(2500, 0x696e_6478, 60_000);
    ProptestConfig {
        cases,
        max_shrink_iters: 2000,
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(seed),
        ..ProptestConfig::default()
    }
}

type Loc = (u16, u16);

#[derive(Debug, Clone)]
struct Idx {
    entries: Vec<Loc>,
    groups: Vec<(Loc, Vec<Loc>)>,
    /// the count written after the groups: None = `n`
    again: Option<u32>,
    trailer: usize,
}

fn loc() -> impl Strategy<Value = Loc> {
    (
        prop_oneof![
            4 => 0u16..12,
            2 => Just(9876u16), 2 => Just(9877u16),
            2 => Just(0x8000u16 | 9876), 1 => Just(0x8000u16 | 9877),
            2 => (0u16..12).prop_map(|b| b | 0x8000),
            1 => any::<u16>()
        ],
        prop_oneof![3 => 0u16..6, 1 => any::<u16>()],
    )
}

fn idx() -> impl Strategy<Value = Idx> {
    (
        proptest::collection::vec(loc(), 0..9),
        proptest::collection::vec((loc(), proptest::collection::vec(loc(), 0..5)), 0..5),
        prop_oneof![8 => Just(None), 1 => (0u32..12).prop_map(Some)],
        0usize..12,
    )
        .prop_map(|(entries, groups, again, trailer)| Idx {
            entries,
            groups,
            again,
            trailer,
        })
}

/// The bytes of an index, and where its count fields are (the offsets of `n`, `m`, every `c`, and the second `n`).
fn build(i: &Idx) -> (Vec<u8>, Vec<usize>) {
    let mut b = Vec::new();
    let mut counts = Vec::new();
    let put = |b: &mut Vec<u8>, (x, y): Loc| {
        b.extend(x.to_le_bytes());
        b.extend(y.to_le_bytes());
    };
    b.extend(INDEX_MAGIC.to_le_bytes());
    counts.push(b.len());
    b.extend((i.entries.len() as u32).to_le_bytes());
    i.entries.iter().for_each(|&l| put(&mut b, l));
    counts.push(b.len());
    b.extend((i.groups.len() as u32).to_le_bytes());
    for (l, on) in &i.groups {
        put(&mut b, *l);
        counts.push(b.len());
        b.extend((on.len() as u32).to_le_bytes());
        on.iter().for_each(|&d| put(&mut b, d));
    }
    counts.push(b.len());
    b.extend(i.again.unwrap_or(i.entries.len() as u32).to_le_bytes());
    b.extend(vec![0u8; i.trailer]);
    (b, counts)
}

#[derive(Debug, Clone)]
enum Damage {
    None,
    Truncate(usize),
    Count(usize, u32),
    Magic(u32),
    Flip(usize, u8),
}

fn damage() -> impl Strategy<Value = Damage> {
    prop_oneof![
        4 => Just(Damage::None),
        3 => any::<usize>().prop_map(Damage::Truncate),
        3 => (any::<usize>(), prop_oneof![0u32..8, Just(100), Just(1000)]).prop_map(|(a, v)| Damage::Count(a, v)),
        1 => any::<u32>().prop_map(Damage::Magic),
        2 => (any::<usize>(), any::<u8>()).prop_map(|(a, v)| Damage::Flip(a, v)),
    ]
}

/// The damaged bytes. A byte flip never lands in a count field, so no count can become large.
fn damaged(i: &Idx, d: &Damage) -> Vec<u8> {
    let (mut b, counts) = build(i);
    match d {
        Damage::None => {}
        Damage::Truncate(at) => b.truncate(at % (b.len() + 1)),
        Damage::Count(which, v) => {
            let at = counts[which % counts.len()];
            b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        Damage::Magic(v) => b[..4].copy_from_slice(&v.to_le_bytes()),
        Damage::Flip(at, v) => {
            let free: Vec<usize> = (4..b.len())
                .filter(|p| !counts.iter().any(|c| (*c..*c + 4).contains(p)))
                .collect();
            if !free.is_empty() {
                b[free[at % free.len()]] = *v;
            }
        }
    }
    b
}

/// False if reading `b` meets a count above 4096 (see the header).
fn tame(b: &[u8]) -> bool {
    let u = |p: usize| {
        b.get(p..p + 4)
            .map(|x| u32::from_le_bytes(x.try_into().unwrap()))
    };
    let (Some(INDEX_MAGIC), Some(n)) = (u(0), u(4)) else {
        return true;
    };
    if n > 4096 {
        return false;
    }
    let p = 8 + 4 * n as usize;
    let Some(m) = u(p) else {
        return true;
    };
    let mut p = p + 4;
    for _ in 0..m {
        let Some(c) = u(p + 4) else {
            return true;
        };
        if c > 4096 {
            return false;
        }
        p += 8 + 4 * c as usize;
        if p > b.len() {
            return true;
        }
    }
    true
}

fn show<T: std::fmt::Debug, E: std::fmt::Display>(
    r: Result<T, E>,
    _sorted: bool,
) -> Result<String, String> {
    r.map(|v| format!("{v:?}")).map_err(|e| e.to_string())
}

fn sorted<T: Ord + std::fmt::Debug>(v: impl IntoIterator<Item = T>) -> String {
    let mut v: Vec<T> = v.into_iter().collect();
    v.sort();
    format!("{v:?}")
}

fn tables(
    i: &Idx,
    picks: &[(usize, bool, Loc)],
    extra: &[(bool, Loc, Loc)],
) -> [std::collections::HashMap<Key, Key>; 2] {
    let mut t: [std::collections::HashMap<Key, Key>; 2] = Default::default();
    let all: Vec<Loc> = i
        .entries
        .iter()
        .copied()
        .chain(
            i.groups
                .iter()
                .flat_map(|(l, on)| std::iter::once(*l).chain(on.iter().copied())),
        )
        .collect();
    for (at, starter, to) in picks {
        if let Some(&(b, s)) = all.get(at % all.len().max(1)) {
            t[*starter as usize].insert((b & MASK, s), *to);
        }
    }
    for (starter, from, to) in extra {
        t[*starter as usize].insert(*from, *to);
    }
    t
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn every_function_says_what_the_old_one_said(i in idx(), d in damage()) {
        let b = damaged(&i, &d);
        prop_assume!(tame(&b));
        prop_assert_eq!(
            show(slots(&b).map(sorted), true),
            show(old::slots(&b).map(sorted), true), "slots {:?}", b);
        prop_assert_eq!(
            show(redirect_blobs(&b).map(sorted), true),
            show(old::redirect_blobs(&b).map(sorted), true), "redirect_blobs {:?}", b);
        prop_assert_eq!(show(is_patched(&b), false), show(old::is_patched(&b), false), "is_patched {:?}", b);
        prop_assert_eq!(show(redirected_entries(&b), false), show(old::redirected_entries(&b), false), "redirected_entries {:?}", b);
    }

    #[test]
    fn patch_says_what_the_old_one_said(
        i in idx(),
        d in damage(),
        picks in proptest::collection::vec((any::<usize>(), any::<bool>(), loc()), 0..6),
        extra in proptest::collection::vec((any::<bool>(), (0u16..12, 0u16..6), loc()), 0..4),
    ) {
        let b = damaged(&i, &d);
        prop_assume!(tame(&b));
        let t = tables(&i, &picks, &extra);
        let new = patch(&b, &t).map_err(|e| e.to_string());
        let old = old::patch(&b, &t).map_err(|e| e.to_string());
        prop_assert_eq!(new, old, "{:?}", b);
    }

    /// What `patch` writes is read back the way the table said (the reading functions, new and old, on its output).
    #[test]
    fn a_patched_index_reads_the_same_in_both(mut i in idx(), picks in proptest::collection::vec((any::<usize>(), any::<bool>(), loc()), 0..6)) {
        i.again = None;
        let (b, _) = build(&i);
        let t = tables(&i, &picks, &[]);
        let (out, _) = patch(&b, &t).unwrap();
        prop_assert_eq!(sorted(slots(&out).unwrap()), sorted(old::slots(&out).unwrap()));
        prop_assert_eq!(redirected_entries(&out).unwrap(), old::redirected_entries(&out).unwrap());
        prop_assert_eq!(is_patched(&out).unwrap(), old::is_patched(&out).unwrap());
    }
}

#[test]
fn the_constants_and_is_ours_are_the_old_ones() {
    assert_eq!(INDEX_MAGIC, old::INDEX_MAGIC);
    assert_eq!((FLAG, MASK, BLOBS), (old::FLAG, old::MASK, old::BLOBS));
    assert_eq!(FAMILIES, old::FAMILIES);
    for b in 0..=u16::MAX {
        assert_eq!(is_ours(b), old::is_ours(b), "{b}");
    }
}
