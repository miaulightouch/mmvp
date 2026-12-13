//! The rebuilt `audio` against the old one ([`super::oracle_v0`], mmvp commit 5d4a4d7, docs/spec/audio.md): on bundles built
//! field by field (several SerializedFile nodes, several resource streams, clips with and without a container entry, repeated
//! paths, clips whose offset or size lie, AssetBundles with an empty name) and on random replacement maps (right and wrong
//! kinds, unknown fields and paths), the same name, hashes, voices, the same bytes and count from `replace`, and the same error
//! text. Fixed seed in a pull request's run; the daily run explores (testkit::explore).

use super::{oracle_v0 as old, *};
use crate::testkit::{self, explore, ClipSpec, N};
use proptest::prelude::*;
use proptest::test_runner::RngSeed;
use std::panic::{catch_unwind, AssertUnwindSafe};

fn config() -> ProptestConfig {
    let (cases, seed) = explore(1500, 0x6175_6469, 40_000);
    ProptestConfig {
        cases,
        max_shrink_iters: 2000,
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(seed),
        ..ProptestConfig::default()
    }
}

// ---- the case: what a bundle holds ---------------------------------------------------------------------------------

const PATHS: &[&str] = &[
    "assets/x/voice/a_vo_01.wav",
    "assets/x/voice/b_vo_02.wav",
    "assets/x/sfx/c.wav",
    "assets/y/d_vo_x.wav",
    "",
    "assets/x/voice/E_VO_3.ogg",
];
const SOURCES: &[&str] = &[
    "archive:/CAB-t/a.resource",
    "b.resource",
    "archive:/CAB-t/ghost.resource",
    "",
    "x/y/a.resource",
];
const AB_NAMES: &[&str] = &["x/a.bundle", "", "é bundle", "n"];

#[derive(Clone, Debug)]
enum Entry {
    /// No container entry for this clip.
    None,
    /// An entry with this path (index into PATHS), m_FileID 0.
    Path(usize),
    /// An entry of another file (m_FileID 1).
    Other(usize),
}

#[derive(Clone, Debug)]
struct ClipG {
    node: usize,
    entry: Entry,
    source: usize,
    /// Added to the true offset and size of the clip in its stream (the clip "lies"); clamped at 0.
    lie: (i64, i64),
    data: Vec<u8>,
    ints: [i32; 5], // load type, channels, frequency, bits, subsound
    length: f32,
    bools: [u8; 2],
    compression: i32,
    gap: usize,
}

#[derive(Clone, Debug)]
struct Case {
    clips: Vec<ClipG>,
    two_nodes: bool,
    path_ids: u8,
    ab_names: [usize; 2],
    two_assetbundles: bool,
    ab_last: bool,
    /// Extra container entries (path, m_FileID, a clip index or a stray path id).
    extras: Vec<(usize, i32, usize)>,
    extras_first: bool,
    junk_node: bool,
    /// Resource streams in the bundle (a, b).
    streams: [bool; 2],
}

fn clip() -> impl Strategy<Value = ClipG> {
    (
        0usize..2,
        prop_oneof![
            4 => Just(Entry::None),
            8 => (0..PATHS.len()).prop_map(Entry::Path),
            2 => (0..PATHS.len()).prop_map(Entry::Other),
        ],
        prop_oneof![8 => Just(0usize), 3 => Just(1), 1 => 0..SOURCES.len()],
        prop_oneof![
            12 => Just((0i64, 0i64)),
            1 => (-40i64..40, -40i64..40),
            1 => (Just(0i64), 0i64..400),
        ],
        proptest::collection::vec(any::<u8>(), 0..70),
        (
            any::<i32>(),
            prop_oneof![Just(1), Just(2), any::<i32>()],
            prop_oneof![Just(44100), Just(0), any::<i32>()],
            prop_oneof![Just(16), any::<i32>()],
            any::<i32>(),
        )
            .prop_map(|(a, b, c, d, e)| [a, b, c, d, e]),
        prop_oneof![
            Just(0.0f32),
            Just(1.5),
            Just(-2.25),
            Just(f32::NAN),
            Just(f32::INFINITY),
            any::<f32>()
        ],
        [
            prop_oneof![Just(0u8), Just(1), any::<u8>()],
            prop_oneof![Just(0u8), Just(1), any::<u8>()],
        ],
        any::<i32>(),
        prop_oneof![Just(0usize), Just(1), 0usize..70],
    )
        .prop_map(
            |(node, entry, source, lie, data, ints, length, bools, compression, gap)| ClipG {
                node,
                entry,
                source,
                lie,
                data,
                ints,
                length,
                bools,
                compression,
                gap,
            },
        )
}

fn case() -> impl Strategy<Value = Case> {
    (
        proptest::collection::vec(clip(), 0..7),
        any::<bool>(),
        0u8..4,
        [0..AB_NAMES.len(), 0..AB_NAMES.len()],
        any::<bool>(),
        any::<bool>(),
        proptest::collection::vec((0..PATHS.len(), prop_oneof![Just(0i32), Just(0), Just(1), 2..5], 0usize..9), 0..4),
        any::<bool>(),
        any::<bool>(),
        prop_oneof![9 => Just([true, true]), 1 => Just([true, false]), 1 => Just([false, true]), 1 => Just([false, false])],
    )
        .prop_map(
            |(clips, two_nodes, path_ids, ab_names, two_assetbundles, ab_last, extras, extras_first, junk_node, streams)| {
                Case {
                    clips,
                    two_nodes,
                    path_ids,
                    ab_names,
                    two_assetbundles,
                    ab_last,
                    extras,
                    extras_first,
                    junk_node,
                    streams,
                }
            },
        )
}

// ---- building the bundle -------------------------------------------------------------------------------------------

/// Object bytes, aligned relative to the object start like the reader.
#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn i32(&mut self, v: i32) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn i64(&mut self, v: i64) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn f32(&mut self, v: f32) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn align(&mut self) -> &mut Self {
        self.0.resize(self.0.len().next_multiple_of(4), 0);
        self
    }
    fn str(&mut self, s: &str) -> &mut Self {
        self.i32(s.len() as i32);
        self.0.extend(s.as_bytes());
        self.align()
    }
}

fn path_id(c: &Case, i: usize) -> i64 {
    let base = [1i64, -5, i64::MAX - 100, 1 << 40][c.path_ids as usize];
    base.wrapping_add(i as i64 * 3)
}

fn asset_bundle(c: &Case, name: &str, entries: &[(String, i32, i64)]) -> Vec<u8> {
    let _ = c;
    let mut w = W::default();
    w.str(name).i32(0).i32(entries.len() as i32);
    for (path, file, pid) in entries {
        w.str(path).i32(0).i32(0).i32(*file).i64(*pid);
    }
    w.i32(0)
        .i32(0)
        .i32(0)
        .i64(0)
        .i32(1)
        .str(name)
        .i32(0)
        .u8(0)
        .align()
        .i32(0)
        .i32(0)
        .i32(0);
    w.0
}

fn audio_clip(g: &ClipG, i: usize, offset: i64, size: i64) -> Vec<u8> {
    let mut w = W::default();
    w.str(&format!("clip{i}"))
        .i32(g.ints[0])
        .i32(g.ints[1])
        .i32(g.ints[2])
        .i32(g.ints[3])
        .f32(g.length)
        .u8(g.bools[0])
        .u8(g.bools[1])
        .align()
        .i32(g.ints[4]);
    w.u8(1).u8(0).u8(0).align();
    w.str(SOURCES[g.source])
        .i64(offset)
        .i64(size)
        .i32(g.compression);
    w.0
}

/// The bundle of a case, in the layout `unityfs::write` produces.
fn build(c: &Case) -> Vec<u8> {
    let nodes = if c.two_nodes { 2 } else { 1 };
    // resource streams: clips laid out one after another per source, in a rotated order, with gaps
    let mut streams: Vec<Vec<u8>> = vec![Vec::new(); SOURCES.len()];
    let mut at = vec![(0i64, 0i64); c.clips.len()];
    let order: Vec<usize> = {
        let mut o: Vec<usize> = (0..c.clips.len()).collect();
        if let Some(k) = c.clips.first().map(|g| g.gap % (o.len().max(1))) {
            o.rotate_left(k);
        }
        o
    };
    for &i in &order {
        let g = &c.clips[i];
        let s = &mut streams[g.source];
        s.resize(s.len() + g.gap, 0);
        let off = s.len() as i64;
        s.extend(&g.data);
        at[i] = (off, g.data.len() as i64);
    }
    let mut sfs = Vec::new();
    for n in 0..nodes {
        let mine: Vec<usize> = (0..c.clips.len())
            .filter(|&i| c.clips[i].node % nodes == n)
            .collect();
        let mut entries: Vec<(String, i32, i64)> = Vec::new();
        let mut extra: Vec<(String, i32, i64)> = Vec::new();
        for &i in &mine {
            match c.clips[i].entry {
                Entry::None => {}
                Entry::Path(p) => entries.push((PATHS[p].to_string(), 0, path_id(c, i))),
                Entry::Other(p) => entries.push((PATHS[p].to_string(), 1, path_id(c, i))),
            }
        }
        for &(p, file, k) in &c.extras {
            let pid = if k < c.clips.len() {
                path_id(c, k)
            } else {
                777 + k as i64
            };
            extra.push((PATHS[p].to_string(), file, pid));
        }
        if c.extras_first {
            extra.extend(entries);
            entries = extra;
        } else {
            entries.extend(extra);
        }
        let mut types: Vec<(i32, Vec<N>)> = vec![(142, testkit::asset_bundle_tree())];
        if !mine.is_empty() {
            types.push((83, testkit::audio_clip_tree()));
        }
        let mut objs: Vec<(i64, i32, Vec<u8>)> = Vec::new();
        let mut abs = vec![(
            1i64,
            0i32,
            asset_bundle(c, AB_NAMES[c.ab_names[0]], &entries),
        )];
        if c.two_assetbundles {
            abs.push((2, 0, asset_bundle(c, AB_NAMES[c.ab_names[1]], &entries)));
        }
        let clips: Vec<(i64, i32, Vec<u8>)> = mine
            .iter()
            .map(|&i| {
                let (off, size) = at[i];
                let (lo, ls) = c.clips[i].lie;
                (
                    path_id(c, i),
                    1,
                    audio_clip(&c.clips[i], i, (off + lo).max(0), (size + ls).max(0)),
                )
            })
            .collect();
        if c.ab_last {
            objs.extend(clips);
            objs.extend(abs);
            // type indexes follow the order of `types`: the AudioClip objects are type 1
        } else {
            objs.extend(abs);
            objs.extend(clips);
        }
        sfs.push(testkit::serialized(&types, &objs));
    }
    let like_raw = testkit::bundle(&[]);
    let like = Bundle::parse(&like_raw).unwrap();
    let mut nodes_out: Vec<(u32, String, Vec<u8>)> = Vec::new();
    for (n, sf) in sfs.into_iter().enumerate() {
        nodes_out.push((4, format!("CAB-t{n}"), sf));
    }
    if c.junk_node {
        nodes_out.push((0, "junk".to_string(), vec![1, 2, 3]));
    }
    if c.streams[0] {
        nodes_out.push((0, "a.resource".to_string(), streams[0].clone()));
    }
    if c.streams[1] {
        nodes_out.push((0, "b.resource".to_string(), streams[1].clone()));
    }
    let view: Vec<(u32, &str, &[u8])> = nodes_out
        .iter()
        .map(|(f, n, d)| (*f, n.as_str(), d.as_slice()))
        .collect();
    unityfs::write(&like, &view)
}

// ---- what is observed ----------------------------------------------------------------------------------------------

fn e(err: anyhow::Error) -> String {
    format!("{err:#}")
}

fn seen_new(raw: &[u8]) -> String {
    match Audio::parse(raw) {
        Err(x) => format!("ERR {}", e(x)),
        Ok(None) => "NONE".into(),
        Ok(Some(mut a)) => {
            let (h, v) = (a.hashes().map_err(e), a.voices().map_err(e));
            format!("{:?} | {:?} | {:?}", a.name, h, v)
        }
    }
}

fn seen_old(raw: &[u8]) -> String {
    match old::Audio::parse(raw) {
        Err(x) => format!("ERR {}", e(x)),
        Ok(None) => "NONE".into(),
        Ok(Some(mut a)) => {
            let (h, v) = (a.hashes().map_err(e), a.voices().map_err(e));
            format!("{:?} | {:?} | {:?}", a.name, h, v)
        }
    }
}

// ---- replacements --------------------------------------------------------------------------------------------------

const KEYS: &[&str] = &[
    "m_LoadType",
    "m_Channels",
    "m_Frequency",
    "m_BitsPerSample",
    "m_Length",
    "m_IsTrackerFormat",
    "m_Ambisonic",
    "m_SubsoundIndex",
    "m_CompressionFormat",
    "m_Name",
    "m_Resource",
    "m_PreloadAudioData",
    "m_NoSuchField",
];

fn value() -> impl Strategy<Value = Value> {
    prop_oneof![
        6 => any::<i32>().prop_map(Value::from),
        2 => Just(Value::from(0)),
        1 => Just(Value::from(-1)),
        1 => Just(Value::from(255)),
        1 => Just(Value::from(256)),
        1 => Just(Value::from(i64::MIN)),
        1 => Just(Value::from(u64::MAX)),
        1 => Just(Value::from(1u64 << 63)),
        3 => prop_oneof![Just(1.5f64), Just(3.0), Just(-0.0), Just(1e300), Just(1e-300), Just(2.5e9)].prop_map(Value::from),
        2 => any::<bool>().prop_map(Value::from),
        1 => Just(Value::from("fast")),
        1 => Just(Value::Null),
        1 => Just(serde_json::json!([1])),
        1 => Just(serde_json::json!({})),
    ]
}

type Jp = Vec<(usize, Vec<(usize, Value)>, Vec<u8>)>;

fn jp() -> impl Strategy<Value = Jp> {
    proptest::collection::vec(
        (
            0..PATHS.len() + 1,
            proptest::collection::vec((0..KEYS.len(), value()), 0..5),
            proptest::collection::vec(any::<u8>(), 0..90),
        ),
        0..5,
    )
}

fn path_of(p: usize) -> String {
    PATHS
        .get(p)
        .map(|s| s.to_string())
        .unwrap_or_else(|| "assets/none/never.wav".to_string())
}

fn fields(f: &[(usize, Value)]) -> Map<String, Value> {
    f.iter()
        .map(|(k, v)| (KEYS[*k].to_string(), v.clone()))
        .collect()
}

fn replaced_new(raw: &[u8], jp: &Jp) -> Result<(Vec<u8>, usize), String> {
    let maps: Vec<Map<String, Value>> = jp.iter().map(|(_, f, _)| fields(f)).collect();
    let mut m: HashMap<String, Replacement> = HashMap::new();
    for ((p, _, d), f) in jp.iter().zip(&maps) {
        m.insert(
            path_of(*p),
            Replacement {
                fields: f,
                data: d.clone(),
            },
        );
    }
    let a = Audio::parse(raw).map_err(e)?.ok_or("NONE")?;
    a.replace(&m).map_err(e)
}

fn replaced_old(raw: &[u8], jp: &Jp) -> Result<(Vec<u8>, usize), String> {
    let maps: Vec<Map<String, Value>> = jp.iter().map(|(_, f, _)| fields(f)).collect();
    let mut m: HashMap<String, old::Replacement> = HashMap::new();
    for ((p, _, d), f) in jp.iter().zip(&maps) {
        m.insert(
            path_of(*p),
            old::Replacement {
                fields: f,
                data: d.clone(),
            },
        );
    }
    let a = old::Audio::parse(raw).map_err(e)?.ok_or("NONE")?;
    a.replace(&m).map_err(e)
}

proptest! {
    #![proptest_config(config())]

    /// Name, hashes and voices of generated bundles.
    #[test]
    fn parse_says_what_the_old_one_said(c in case()) {
        let raw = build(&c);
        let Ok(old_seen) = catch_unwind(AssertUnwindSafe(|| seen_old(&raw))) else { return Err(TestCaseError::reject("the old code panics")) };
        prop_assert_eq!(seen_new(&raw), old_seen, "{:?}", c);
    }

    /// Replacing: the same bytes and count, or the same error.
    #[test]
    fn replace_says_what_the_old_one_said(c in case(), jp in jp()) {
        let raw = build(&c);
        let Ok(old_r) = catch_unwind(AssertUnwindSafe(|| replaced_old(&raw, &jp))) else { return Err(TestCaseError::reject("the old code panics")) };
        let new_r = replaced_new(&raw, &jp);
        prop_assert_eq!(new_r, old_r, "{:?} {:?}", c, jp);
    }

    /// Replacements aimed at the paths the bundle really has (most generated ones miss them).
    #[test]
    fn replace_of_present_paths_says_what_the_old_one_said(c in case(), vals in proptest::collection::vec(value(), 9), data in proptest::collection::vec(any::<u8>(), 0..100), pick in 0usize..4) {
        let raw = build(&c);
        let present: Vec<usize> = c.clips.iter().filter_map(|g| match g.entry { Entry::Path(p) => Some(p), _ => None }).collect();
        prop_assume!(!present.is_empty());
        let jp: Jp = (0..=pick.min(present.len() - 1))
            .map(|k| (present[k], (0..9).map(|i| (i, vals[(i + k) % vals.len()].clone())).collect(), data.clone()))
            .collect();
        let Ok(old_r) = catch_unwind(AssertUnwindSafe(|| replaced_old(&raw, &jp))) else { return Err(TestCaseError::reject("the old code panics")) };
        prop_assert_eq!(replaced_new(&raw, &jp), old_r, "{:?} {:?}", c, jp);
    }

    /// Replacing with right-kinded values: the count of replaced clips and the whole result agree, and the result is a valid bundle in both.
    #[test]
    fn replace_with_good_values_says_what_the_old_one_said(c in case(), freq in any::<i32>(), len in -1e6f64..1e6, data in proptest::collection::vec(any::<u8>(), 0..100)) {
        let raw = build(&c);
        let jp: Jp = (0..PATHS.len())
            .map(|p| (p, vec![(2, Value::from(freq)), (4, Value::from(len)), (5, Value::from(true)), (8, Value::from(7))], data.clone()))
            .collect();
        let Ok(old_r) = catch_unwind(AssertUnwindSafe(|| replaced_old(&raw, &jp))) else { return Err(TestCaseError::reject("the old code panics")) };
        let new_r = replaced_new(&raw, &jp);
        if let Ok((out, _)) = &new_r {
            prop_assert_eq!(seen_new(out), seen_old(out));
        }
        prop_assert_eq!(new_r, old_r, "{:?}", c);
    }

    /// One byte of a SerializedFile's object data damaged: the same answer (errors included).
    #[test]
    fn damaged_object_data_is_read_the_same(c in case(), at in any::<u32>(), v in any::<u8>(), cut in prop_oneof![3 => Just(0usize), 1 => 1usize..40]) {
        let raw = build(&c);
        let Some(raw) = damage(&raw, at as usize, v, cut) else { return Ok(()) };
        let Ok(old_seen) = catch_unwind(AssertUnwindSafe(|| seen_old(&raw))) else { return Err(TestCaseError::reject("the old code panics")) };
        prop_assert_eq!(seen_new(&raw), old_seen, "{:?}", c);
        let jp: Jp = vec![(0, vec![(2, Value::from(1))], vec![9; 40]), (1, vec![], vec![]), (3, vec![(5, Value::from(true))], vec![1])];
        if let Ok(old_r) = catch_unwind(AssertUnwindSafe(|| replaced_old(&raw, &jp))) {
            prop_assert_eq!(replaced_new(&raw, &jp), old_r, "{:?}", c);
        }
    }
}

/// Rebuilds the bundle with one byte of the first SerializedFile's object data changed (`cut > 0`: the last `cut` bytes of that
/// file's objects are missing instead).
fn damage(raw: &[u8], at: usize, v: u8, cut: usize) -> Option<Vec<u8>> {
    let mut b = Bundle::parse(raw).ok()?;
    let mut nodes: Vec<(u32, String, Vec<u8>)> = Vec::new();
    for i in 0..b.nodes.len() {
        let (f, n) = (b.nodes[i].flags, b.nodes[i].name.clone());
        nodes.push((f, n, b.node_data(i).ok()?.to_vec()));
    }
    let sf_idx = nodes.iter().position(|n| n.0 & 4 != 0)?;
    let (lo, hi) = {
        let sf = crate::serialized::SerializedFile::parse(&nodes[sf_idx].2).ok()?;
        (
            sf.objects.iter().map(|o| o.start).min()?,
            sf.objects.iter().map(|o| o.start + o.size).max()?,
        )
    };
    if hi <= lo {
        return None;
    }
    let d = &mut nodes[sf_idx].2;
    if cut > 0 {
        let at = (hi.saturating_sub(cut)).max(lo);
        d[at..hi].fill(0xFF);
    } else {
        let i = lo + at % (hi - lo);
        d[i] = v;
    }
    let view: Vec<(u32, &str, &[u8])> = nodes
        .iter()
        .map(|(f, n, d)| (*f, n.as_str(), d.as_slice()))
        .collect();
    Some(unityfs::write(&b, &view))
}

// ---- fixed cases ---------------------------------------------------------------------------------------------------

fn spec(n: usize) -> Vec<ClipSpec> {
    (0..n)
        .map(|i| ClipSpec {
            path_id: 10 + i as i64,
            path: [
                Some("assets/x/voice/a_vo_01.wav"),
                Some("assets/x/sfx/b.wav"),
                None,
            ][i % 3],
            frequency: 44100 + i as i32,
            length: 1.5 + i as f32,
            data: (0..100 + i * 7)
                .map(|k| (k as u8).wrapping_mul(31).wrapping_add(i as u8))
                .collect(),
        })
        .collect()
}

/// The clients' own layout (flags 0x243) and what `replace` makes of it.
#[test]
fn the_clients_layout_is_read_and_replaced_the_same() {
    for n in 0..5 {
        let raw = testkit::bundle(&spec(n));
        assert_eq!(seen_new(&raw), seen_old(&raw), "{n}");
        let f = Map::from_iter([
            ("m_Frequency".to_string(), Value::from(24000)),
            ("m_Length".to_string(), Value::from(3.25)),
        ]);
        let jp: HashMap<String, Replacement> = HashMap::from([(
            "assets/x/voice/a_vo_01.wav".to_string(),
            Replacement {
                fields: &f,
                data: vec![7; 250],
            },
        )]);
        let jo: HashMap<String, old::Replacement> = HashMap::from([(
            "assets/x/voice/a_vo_01.wav".to_string(),
            old::Replacement {
                fields: &f,
                data: vec![7; 250],
            },
        )]);
        let a = Audio::parse(&raw).unwrap().map(|a| a.replace(&jp).unwrap());
        let b = old::Audio::parse(&raw)
            .unwrap()
            .map(|a| a.replace(&jo).unwrap());
        assert_eq!(a, b, "{n}");
        // the replaced bundle reads the same again
        if let Some((out, _)) = &a {
            assert_eq!(seen_new(out), seen_old(out), "{n} again");
        }
    }
}

#[test]
fn no_bundle_and_no_audio_are_none_in_both() {
    for raw in [
        &b"not a bundle"[..],
        b"",
        b"UnityFS\0",
        &testkit::bundle_without_audio(),
    ] {
        assert_eq!(seen_new(raw), seen_old(raw));
    }
    // an encrypted bundle
    let mut raw = testkit::bundle(&spec(2));
    let at = b"UnityFS\0".len() + 4 + b"5.x.x\0".len() + b"2021.3.51f1\0".len() + 8 + 4 + 4;
    raw[at + 2] |= 0x04;
    assert_eq!(seen_new(&raw), seen_old(&raw));
    assert!(seen_new(&raw).contains("encrypted"));
}

/// An AudioClip type without `m_Resource`: the same error.
#[test]
fn a_clip_without_m_resource_is_the_same_error() {
    let tree: Vec<N> = vec![
        (0, "AudioClip", "Base", -1, 0),
        (1, "int", "m_LoadType", 4, 0),
    ];
    let mut ab = W::default();
    ab.str("n")
        .i32(0)
        .i32(0)
        .i32(0)
        .i32(0)
        .i32(0)
        .i64(0)
        .i32(1)
        .str("n")
        .i32(0)
        .u8(0)
        .align()
        .i32(0)
        .i32(0)
        .i32(0);
    let sf = testkit::serialized(
        &[(142, testkit::asset_bundle_tree()), (83, tree)],
        &[(1, 0, ab.0), (2, 1, vec![1, 0, 0, 0])],
    );
    let like_raw = testkit::bundle(&[]);
    let like = Bundle::parse(&like_raw).unwrap();
    let raw = unityfs::write(&like, &[(4, "CAB-t", &sf)]);
    assert_eq!(seen_new(&raw), seen_old(&raw));
    assert!(seen_new(&raw).contains("AudioClip without m_Resource"));
}

/// The generator reaches the interesting outcomes (a guard against one that only makes errors or only empty bundles).
#[test]
fn the_generator_reaches_what_it_should() {
    use proptest::strategy::ValueTree;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let (mut ok_voice, mut err, mut none, mut replaced, mut replace_err) = (0, 0, 0, 0, 0);
    for _ in 0..400 {
        let c = case().new_tree(&mut runner).unwrap().current();
        let raw = build(&c);
        let s = seen_new(&raw);
        if s == "NONE" {
            none += 1;
        } else if s.contains("Err(") || s.starts_with("ERR") {
            err += 1;
        }
        if let Ok(Some(mut a)) = Audio::parse(&raw) {
            if a.voices().map(|v| !v.is_empty()).unwrap_or(false) {
                ok_voice += 1;
            }
        }
        let jp: Jp = (0..PATHS.len()).map(|p| (p, vec![], vec![1; 5])).collect();
        match replaced_new(&raw, &jp) {
            Ok((_, n)) if n > 0 => replaced += 1,
            Err(m) if m != "NONE" => replace_err += 1,
            _ => {}
        }
    }
    assert!(ok_voice > 40, "voices in {ok_voice}/400");
    assert!(err > 10 && err < 250, "errors in {err}/400");
    assert!(none > 5, "no audio in {none}/400");
    assert!(replaced > 40, "replacements in {replaced}/400");
    assert!(replace_err > 5, "replace errors in {replace_err}/400");
}
