//! The rebuilt `site` against the old one ([`super::oracle_v0`], mmvp commit 5d4a4d7, docs/spec/site.md): the same answer to
//! every path, size and length, the same JSON text for the same data, the same result and the same error text for the same
//! (also damaged) JSON, and the same lookup. Fixed seed in a pull request's run; the daily run explores (testkit::explore).

use super::{oracle_v0 as old, *};
use crate::testkit::explore;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;

fn config() -> ProptestConfig {
    let (cases, seed) = explore(3000, 0x7369_7465, 100_000);
    ProptestConfig {
        cases,
        max_shrink_iters: 2000,
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(seed),
        ..ProptestConfig::default()
    }
}

// ---- is_voice -------------------------------------------------------------------------------------------------------

const PIECES: &[&str] = &[
    "/voice/", "/VOICE/", "/Voice", "voice/", "_vo", "_VO", "_Vo", "_vox", "_vo_", "_vo1", "_vo9",
    "_voa", "_vo-", "_vo.", "_v", "vo", "o", "x", "X", "1", "_", "/", "a", ".wav", "é", "ｖ",
    "_voé", "İ", "K", "\u{212A}",
];

fn path() -> impl Strategy<Value = String> {
    prop_oneof![
        proptest::collection::vec(proptest::sample::select(PIECES), 0..9).prop_map(|v| v.concat()),
        ".{0,24}",
        "[A-Za-z0-9_/.\\-]{0,20}",
    ]
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn is_voice_says_what_the_old_one_said(p in path()) {
        prop_assert_eq!(is_voice(&p), old::is_voice(&p), "{:?}", p);
    }

    #[test]
    fn is_placeholder_says_what_the_old_one_said(
        bytes in prop_oneof![
            Just(0usize), Just(1), Just(999), Just(1000), Just(1001), Just(usize::MAX), Just(1usize << 53), Just((1usize << 53) + 1),
            0usize..20_000, any::<usize>()
        ],
        length in prop_oneof![
            Just(f64::NAN), Just(f64::INFINITY), Just(f64::NEG_INFINITY), Just(0.0), Just(-0.0), Just(f64::MIN_POSITIVE),
            Just(5e-324), Just(f64::MAX), Just(1.0), Just(0.5), Just(2.0), any::<f64>(), 0.0f64..20.0
        ],
    ) {
        prop_assert_eq!(is_placeholder(bytes, length), old::is_placeholder(bytes, length), "{} {}", bytes, length);
    }

    /// Around the threshold: the byte count just under, at and just over `1000 * length`.
    #[test]
    fn is_placeholder_at_the_threshold(length in 0.0f64..10_000.0, delta in -2i64..=2) {
        let at = (old::MIN_BYTES_PER_SEC * length) as i64;
        let bytes = at.saturating_add(delta).max(0) as usize;
        prop_assert_eq!(is_placeholder(bytes, length), old::is_placeholder(bytes, length), "{} {}", bytes, length);
    }
}

#[test]
fn the_constants_are_the_old_ones() {
    assert_eq!(VERSION, old::VERSION);
    assert_eq!(LATEST, old::LATEST);
    assert_eq!(MANIFEST, old::MANIFEST);
    assert_eq!(PACKS, old::PACKS);
    assert_eq!(MAX_FILE_SIZE, old::MAX_FILE_SIZE);
    assert_eq!(MIN_BYTES_PER_SEC, old::MIN_BYTES_PER_SEC);
}

/// The paths and clips of the old unit tests and of docs/research.md, fixed.
#[test]
fn the_known_cases_agree() {
    for p in [
        "assets/a/voice/b/c.wav",
        "assets/a/VOICE/c.wav",
        "…/a/b_vo_01.wav",
        "…/a/sfx/b_vo1.wav",
        "…/a/sfx_b_vox.wav",
        "…/a/sfx_b_vox-01.wav",
        "…/sfx/sfx_volume_loop.wav",
        "…/bgm/bgm_a_voyage.wav",
        "…/a/b_vo.wav",
        "",
        "_vo",
        "_vo_",
        "x_vo",
    ] {
        assert_eq!(is_voice(p), old::is_voice(p), "{p}");
    }
}

// ---- the data types ---------------------------------------------------------------------------------------------------

fn word() -> impl Strategy<Value = String> {
    prop_oneof!["[a-c]{0,2}", "[a-f0-9]{0,6}", ".{0,4}"]
}

fn json_leaf() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<u64>().prop_map(Value::from),
        (-1.0e9f64..1.0e9).prop_map(Value::from),
        Just(Value::from(1.0)),
        Just(Value::from(0.1)),
        word().prop_map(Value::from),
        proptest::collection::vec(any::<i32>().prop_map(Value::from), 0..3).prop_map(Value::Array),
    ]
}

/// Members in insertion order, with repeated keys (the later one replaces the value, the first position stays).
fn fields() -> impl Strategy<Value = Vec<(String, Value)>> {
    proptest::collection::vec(("m_[A-D]{1,2}|[a-b]", json_leaf()), 0..5)
}

type Fields = Vec<(String, Value)>;
type Pairs = Vec<(String, String)>;
type PackData = (String, String, u64, Vec<(String, u64)>);

#[derive(Clone, Debug)]
struct Data {
    version: u32,
    date: String,
    sha: String,
    n: usize,
    bytes: u64,
    clips: Vec<(String, u64, Fields)>,
    default: Pairs,
    bundles: Vec<(String, Pairs)>,
    packs: Vec<PackData>,
}

fn data() -> impl Strategy<Value = Data> {
    (
        (any::<u32>(), word(), word(), any::<usize>(), any::<u64>()),
        proptest::collection::vec((word(), any::<u64>(), fields()), 0..4),
        proptest::collection::vec((word(), word()), 0..4),
        proptest::collection::vec(
            (word(), proptest::collection::vec((word(), word()), 0..3)),
            0..3,
        ),
        proptest::collection::vec(
            (
                word(),
                word(),
                any::<u64>(),
                proptest::collection::vec((word(), any::<u64>()), 0..3),
            ),
            0..3,
        ),
    )
        .prop_map(
            |((version, date, sha, n, bytes), clips, default, bundles, packs)| Data {
                version,
                date,
                sha,
                n,
                bytes,
                clips,
                default,
                bundles,
                packs,
            },
        )
}

fn map(f: &[(String, Value)]) -> Map<String, Value> {
    f.iter().cloned().collect()
}

/// All four documents of one `Data`, written by the new types and by the old ones.
fn texts(d: &Data) -> [(String, String); 4] {
    let new = (
        Latest {
            version: d.version,
            date: d.date.clone(),
            manifest_sha1: d.sha.clone(),
            clips: d.n,
            bytes: d.bytes,
        },
        Clip {
            size: d.bytes,
            fields: map(d.clips.first().map_or(&[][..], |c| &c.2)),
        },
        Manifest {
            version: d.version,
            clips: d
                .clips
                .iter()
                .map(|(k, s, f)| {
                    (
                        k.clone(),
                        Clip {
                            size: *s,
                            fields: map(f),
                        },
                    )
                })
                .collect(),
            default: d.default.iter().cloned().collect(),
            bundles: d
                .bundles
                .iter()
                .map(|(b, v)| (b.clone(), v.iter().cloned().collect()))
                .collect(),
        },
        Packs {
            manifest_sha1: d.sha.clone(),
            packs: d
                .packs
                .iter()
                .map(|(k, b, s, c)| {
                    (
                        k.clone(),
                        Pack {
                            bundle: b.clone(),
                            size: *s,
                            clips: c.clone(),
                        },
                    )
                })
                .collect(),
        },
    );
    let oldv = (
        old::Latest {
            version: d.version,
            date: d.date.clone(),
            manifest_sha1: d.sha.clone(),
            clips: d.n,
            bytes: d.bytes,
        },
        old::Clip {
            size: d.bytes,
            fields: map(d.clips.first().map_or(&[][..], |c| &c.2)),
        },
        old::Manifest {
            version: d.version,
            clips: d
                .clips
                .iter()
                .map(|(k, s, f)| {
                    (
                        k.clone(),
                        old::Clip {
                            size: *s,
                            fields: map(f),
                        },
                    )
                })
                .collect(),
            default: d.default.iter().cloned().collect(),
            bundles: d
                .bundles
                .iter()
                .map(|(b, v)| (b.clone(), v.iter().cloned().collect()))
                .collect(),
        },
        old::Packs {
            manifest_sha1: d.sha.clone(),
            packs: d
                .packs
                .iter()
                .map(|(k, b, s, c)| {
                    (
                        k.clone(),
                        old::Pack {
                            bundle: b.clone(),
                            size: *s,
                            clips: c.clone(),
                        },
                    )
                })
                .collect(),
        },
    );
    let j = |v: &dyn erased::Ser| v.to_string();
    [
        (j(&new.0), j(&oldv.0)),
        (j(&new.1), j(&oldv.1)),
        (j(&new.2), j(&oldv.2)),
        (j(&new.3), j(&oldv.3)),
    ]
}

/// `serde_json::to_string` of any of the types, behind one name.
mod erased {
    pub trait Ser {
        fn to_string(&self) -> String;
    }
    impl<T: serde::Serialize> Ser for T {
        fn to_string(&self) -> String {
            serde_json::to_string(self).unwrap()
        }
    }
}

/// Read `text` as each of the four types by the new code and by the old one; the result of each pair: Ok with the text
/// it writes back, or Err with its message.
fn read_both(text: &str) -> Vec<(Result<String, String>, Result<String, String>)> {
    fn one<T: serde::de::DeserializeOwned + serde::Serialize>(t: &str) -> Result<String, String> {
        serde_json::from_str::<T>(t)
            .map(|v| serde_json::to_string(&v).unwrap())
            .map_err(|e| e.to_string())
    }
    vec![
        (one::<Latest>(text), one::<old::Latest>(text)),
        (one::<Clip>(text), one::<old::Clip>(text)),
        (one::<Manifest>(text), one::<old::Manifest>(text)),
        (one::<Packs>(text), one::<old::Packs>(text)),
        (one::<Pack>(text), one::<old::Pack>(text)),
    ]
}

/// A damaged copy of `text`: a character cut, replaced or doubled, a member renamed, or the end cut off.
fn damage(text: &str, how: u8, at: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    let i = at % chars.len();
    let (head, tail): (String, String) =
        (chars[..i].iter().collect(), chars[i + 1..].iter().collect());
    match how % 6 {
        0 => format!("{head}{tail}"),
        1 => format!("{head}\"{tail}"),
        2 => format!("{head}{c}{c}{tail}", c = chars[i]),
        3 => format!("{head}0{tail}"),
        4 => chars[..i].iter().collect(),
        _ => text
            .replacen("\"version\"", "\"versio\"", 1)
            .replacen("\"size\"", "\"sizes\"", 1),
    }
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn the_same_data_gives_the_same_json(d in data()) {
        for (new, old) in texts(&d) {
            prop_assert_eq!(new, old);
        }
    }

    #[test]
    fn the_same_text_reads_the_same(d in data(), how in any::<u8>(), at in any::<usize>(), extra in "\\{\"[a-z]{1,3}\":[0-9]\\}|\\[\\]|null|[0-9]{1,3}|\"x\"") {
        for (text, _) in texts(&d) {
            for t in [text.clone(), damage(&text, how, at), text.replacen('}', ",\"unknown\":1}", 1), extra.clone()] {
                for (new, old) in read_both(&t) {
                    prop_assert_eq!(new, old, "{}", t);
                }
            }
        }
    }

    #[test]
    fn lookup_says_what_the_old_one_said(d in data(), bundle in word(), p in word(), pick in any::<(usize, usize)>()) {
        let m = Manifest {
            version: d.version,
            clips: Default::default(),
            default: d.default.iter().cloned().collect(),
            bundles: d.bundles.iter().map(|(b, v)| (b.clone(), v.iter().cloned().collect())).collect(),
        };
        let o = old::Manifest {
            version: d.version,
            clips: Default::default(),
            default: d.default.iter().cloned().collect(),
            bundles: d.bundles.iter().map(|(b, v)| (b.clone(), v.iter().cloned().collect())).collect(),
        };
        // the asked pair: random, and one that exists (so the hits are not rare)
        let mut asks = vec![(bundle, p)];
        if let Some((b, v)) = d.bundles.get(pick.0 % d.bundles.len().max(1)) {
            asks.push((b.clone(), v.get(pick.1 % v.len().max(1)).map_or(String::new(), |x| x.0.clone())));
        }
        if let Some((k, _)) = d.default.get(pick.1 % d.default.len().max(1)) {
            asks.push(("none".into(), k.clone()));
        }
        for (b, p) in asks {
            prop_assert_eq!(m.lookup(&b, &p), o.lookup(&b, &p), "{} {}", b, p);
        }
    }
}
