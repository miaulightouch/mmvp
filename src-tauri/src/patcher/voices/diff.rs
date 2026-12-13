//! The rebuilt `patcher::voices` against the old one ([`super::oracle_v0`], mmvp commit 5d4a4d7, docs/spec/voices.md): on generated voice
//! sites (a local directory and, for some, a loopback HTTP server) with faults injected into `latest.json`, `manifest.json`,
//! `packs.json` and the packs, the same `open` result or error text in both languages, the same lookups and fields; and a state
//! machine over a cache directory (fetch, clip, prune, damage, delete, stray files) that runs both implementations side by side
//! on separate copies and compares every result and the whole cache directory after every step. Where the spec leaves a choice open
//! (which of several failures is reported, how many packs are still written after one failed) only what is specified is compared.

use super::{oracle_v0 as old, *};
use crate::net::tests::serve_dir;
use mmvp_shared::site::{Clip, Latest, Manifest, Pack, Packs, LATEST, MANIFEST, PACKS, VERSION};
use mmvp_shared::testkit::explore;
use proptest::prelude::*;
use proptest::test_runner::RngSeed;
use std::collections::BTreeMap;
use std::sync::Mutex;

fn config(cases: u32, tag: u64) -> ProptestConfig {
    let (cases, seed) = explore(cases, 0x766f_6963 ^ tag, cases * 30);
    ProptestConfig {
        cases,
        max_shrink_iters: 500,
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(seed),
        ..ProptestConfig::default()
    }
}

// ---- the site --------------------------------------------------------------------------------------------------------

const PATHS: &[&str] = &["p/a_vo_1", "p/b_vo_2", "p/c"];
const BUNDLES: &[&str] = &["b0", "b1"];

#[derive(Clone, Debug)]
struct SiteG {
    clips: Vec<Vec<u8>>,
    /// Clip indexes per pack.
    packs: Vec<Vec<usize>>,
    /// Clips left out of the manifest (their size is then 0 for the client).
    unlisted: Vec<usize>,
    /// (bundle index; `BUNDLES.len()` = the default, path index, clip index)
    lookups: Vec<(usize, usize, usize)>,
    /// Added to the size of a clip in the manifest.
    size_lie: Vec<(usize, i64)>,
}

fn site() -> impl Strategy<Value = SiteG> {
    proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..50), 1..6).prop_flat_map(
        |clips| {
            let n = clips.len();
            (
                Just(clips),
                proptest::collection::vec(proptest::collection::vec(0..n, 0..4), 0..4),
                proptest::collection::vec(0..n, 0..2),
                proptest::collection::vec((0..BUNDLES.len() + 1, 0..PATHS.len(), 0..n), 0..6),
                proptest::collection::vec((0..n, prop_oneof![Just(1i64), Just(-1), Just(5)]), 0..2),
            )
                .prop_map(|(clips, packs, unlisted, lookups, size_lie)| {
                    // a clip (by content) is in one pack only: a clip in two packs makes the old code race on its `.part` file
                    // (see `a_clip_in_two_packs_is_fetched_by_the_new_code`)
                    let mut seen: HashSet<Vec<u8>> = HashSet::new();
                    let packs = packs
                        .into_iter()
                        .map(|p| {
                            let mine: HashSet<Vec<u8>> =
                                p.iter().map(|&i| clips[i].clone()).collect();
                            let p: Vec<usize> = p
                                .into_iter()
                                .filter(|&i| !seen.contains(&clips[i]))
                                .collect();
                            seen.extend(mine);
                            p
                        })
                        .collect();
                    SiteG {
                        clips,
                        packs,
                        unlisted,
                        lookups,
                        size_lie,
                    }
                })
        },
    )
}

#[derive(Clone, Debug)]
enum Fault {
    None,
    /// `latest.json` with another `version` value (JSON text).
    LatestVersion(&'static str),
    LatestJunk(&'static str),
    LatestMissing,
    /// `manifest.json` differs from what `latest.json` says (a space appended).
    ManifestTampered,
    /// `manifest.json` is junk but `latest.json` and `packs.json` agree with it.
    ManifestJunk(&'static str),
    ManifestMissing,
    PacksOfAnotherManifest,
    PacksJunk(&'static str),
    PacksMissing,
    PackMissing(usize),
    PackFlipped(usize),
    /// A byte of the pack flipped and the file renamed (and `packs.json` changed) to the new SHA1.
    PackReshaped(usize),
    /// The offset of the first clip of the pack is moved.
    PackOffset(usize, u64),
}

fn fault() -> impl Strategy<Value = Fault> {
    prop_oneof![
        10 => Just(Fault::None),
        1 => prop_oneof![Just("3"), Just("5"), Just("\"4\""), Just("4.0"), Just("null"), Just("[4]"), Just("0")].prop_map(Fault::LatestVersion),
        1 => prop_oneof![Just("{"), Just("[]"), Just("{\"version\":4}"), Just("{\"version\":4,\"date\":1,\"manifest_sha1\":\"x\",\"clips\":0,\"bytes\":0}"), Just("")].prop_map(Fault::LatestJunk),
        1 => Just(Fault::LatestMissing),
        1 => Just(Fault::ManifestTampered),
        1 => prop_oneof![Just("{"), Just("{}"), Just("[]"), Just("{\"version\":4}")].prop_map(Fault::ManifestJunk),
        1 => Just(Fault::ManifestMissing),
        1 => Just(Fault::PacksOfAnotherManifest),
        1 => prop_oneof![Just("{"), Just("{}"), Just("[]")].prop_map(Fault::PacksJunk),
        1 => Just(Fault::PacksMissing),
        1 => (0usize..4).prop_map(Fault::PackMissing),
        2 => (0usize..4).prop_map(Fault::PackFlipped),
        2 => (0usize..4).prop_map(Fault::PackReshaped),
        2 => ((0usize..4), prop_oneof![Just(1u64), Just(1 << 40), Just(u64::MAX / 2)]).prop_map(|(k, d)| Fault::PackOffset(k, d)),
    ]
}

fn sha(b: &[u8]) -> String {
    sha1_hex(b)
}

/// Writes the site of `g` with `fault` into `dir`; returns the SHA1s of the clips (index order).
fn write_site(dir: &Path, g: &SiteG, fault: &Fault) -> Vec<String> {
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir.join("packs")).unwrap();
    let hashes: Vec<String> = g.clips.iter().map(|c| sha(c)).collect();
    let mut manifest = Manifest {
        version: VERSION,
        clips: BTreeMap::new(),
        default: BTreeMap::new(),
        bundles: BTreeMap::new(),
    };
    for (i, c) in g.clips.iter().enumerate() {
        if g.unlisted.contains(&i) {
            continue;
        }
        let lie: i64 = g
            .size_lie
            .iter()
            .filter(|(k, _)| *k == i)
            .map(|(_, d)| d)
            .sum();
        let mut fields = Map::new();
        fields.insert("m_Length".into(), Value::from(i as i64));
        manifest.clips.insert(
            hashes[i].clone(),
            Clip {
                size: (c.len() as i64 + lie).max(0) as u64,
                fields,
            },
        );
    }
    for &(b, p, i) in &g.lookups {
        if b == BUNDLES.len() {
            manifest.default.insert(PATHS[p].into(), hashes[i].clone());
        } else {
            manifest
                .bundles
                .entry(BUNDLES[b].into())
                .or_default()
                .insert(PATHS[p].into(), hashes[i].clone());
        }
    }
    let mut packs: Vec<(String, Vec<u8>, Pack)> = Vec::new();
    for (k, members) in g.packs.iter().enumerate() {
        let mut data = Vec::new();
        let mut list = Vec::new();
        for &i in members {
            list.push((hashes[i].clone(), data.len() as u64));
            data.extend(&g.clips[i]);
        }
        let pack = Pack {
            bundle: format!("bundle{k}"),
            size: data.len() as u64,
            clips: list,
        };
        packs.push((sha(&data), data, pack));
    }
    let mut manifest_raw = serde_json::to_vec(&manifest).unwrap();
    let mut manifest_sha_in_packs = None;
    let mut latest_override: Option<String> = None;
    let mut packs_raw_override: Option<Vec<u8>> = None;
    match fault {
        Fault::ManifestJunk(j) => manifest_raw = j.as_bytes().to_vec(),
        Fault::PacksOfAnotherManifest => manifest_sha_in_packs = Some("0".repeat(40)),
        Fault::PacksJunk(j) => packs_raw_override = Some(j.as_bytes().to_vec()),
        _ => {}
    }
    let msha = sha(&manifest_raw);
    if let Fault::ManifestTampered = fault {
        // latest.json holds the SHA1 of the untampered bytes
        let good = msha.clone();
        manifest_raw.push(b' ');
        latest_override = Some(good);
    }
    // damage to the packs
    let mut pack_files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut by_key: BTreeMap<String, Pack> = BTreeMap::new();
    for (k, (psha, data, pack)) in packs.into_iter().enumerate() {
        let (mut name, mut data, mut pack) = (psha, data, pack);
        match fault {
            Fault::PackFlipped(f) if *f == k && !data.is_empty() => data[0] ^= 0xFF,
            Fault::PackReshaped(f) if *f == k && !data.is_empty() => {
                data[0] ^= 0xFF;
                name = sha(&data);
            }
            Fault::PackOffset(f, d) if *f == k => {
                if let Some(c) = pack.clips.first_mut() {
                    c.1 = c.1.wrapping_add(*d);
                }
            }
            _ => {}
        }
        if !matches!(fault, Fault::PackMissing(f) if *f == k) {
            pack_files.push((name.clone(), data));
        }
        by_key.insert(name, pack);
    }
    let packs_json = if let Some(raw) = packs_raw_override {
        raw
    } else {
        serde_json::to_vec(&Packs {
            manifest_sha1: manifest_sha_in_packs.unwrap_or_else(|| msha.clone()),
            packs: by_key,
        })
        .unwrap()
    };
    let latest_sha = latest_override.unwrap_or_else(|| msha.clone());
    let latest = Latest {
        version: VERSION,
        date: "2026-01-01".into(),
        manifest_sha1: latest_sha,
        clips: g.clips.len(),
        bytes: 0,
    };
    let mut latest_raw = serde_json::to_vec(&latest).unwrap();
    match fault {
        Fault::LatestVersion(v) => {
            let mut j: Value = serde_json::from_slice(&latest_raw).unwrap();
            j["version"] = serde_json::from_str(v).unwrap();
            latest_raw = serde_json::to_vec(&j).unwrap();
        }
        Fault::LatestJunk(j) => latest_raw = j.as_bytes().to_vec(),
        _ => {}
    }
    if !matches!(fault, Fault::LatestMissing) {
        fs::write(dir.join(LATEST), latest_raw).unwrap();
    }
    if !matches!(fault, Fault::ManifestMissing) {
        fs::write(dir.join(MANIFEST), manifest_raw).unwrap();
    }
    if !matches!(fault, Fault::PacksMissing) {
        fs::write(dir.join(PACKS), packs_json).unwrap();
    }
    for (name, data) in pack_files {
        fs::write(dir.join("packs").join(name), data).unwrap();
    }
    hashes
}

// ---- observing -----------------------------------------------------------------------------------------------------------

struct World {
    site: PathBuf,
    /// The two cache roots (the clips are in `<root>/clips`).
    new_root: PathBuf,
    old_root: PathBuf,
    lang: Lang,
    /// `Some(base)` if the site is read over HTTP.
    url_new: Option<String>,
    url_old: Option<String>,
}

fn tmp(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let d = std::env::temp_dir().join(format!(
        "mmvp-voices-diff-{}-{tag}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

impl World {
    fn new(lang: Lang) -> World {
        let root = tmp("w");
        World {
            site: root.join("site"),
            new_root: root.join("cache-new"),
            old_root: root.join("cache-old"),
            lang,
            url_new: None,
            url_old: None,
        }
    }
    fn norm(&self, s: String) -> String {
        let mut s = s
            .replace(&self.new_root.display().to_string(), "<C>")
            .replace(&self.old_root.display().to_string(), "<C>")
            .replace(&self.site.display().to_string(), "<S>");
        for u in [&self.url_new, &self.url_old].into_iter().flatten() {
            s = s.replace(u.as_str(), "<S>");
        }
        s
    }
    fn err(&self, e: anyhow::Error) -> String {
        self.norm(format!("{e:#}"))
    }
    fn open_new(&self) -> Result<Voices> {
        let src = self
            .url_new
            .clone()
            .unwrap_or_else(|| self.site.display().to_string());
        Voices::open(Source::new(&src), &self.new_root, self.lang)
    }
    fn open_old(&self) -> Result<old::Voices> {
        let src = self
            .url_old
            .clone()
            .unwrap_or_else(|| self.site.display().to_string());
        old::Voices::open(old::Source::new(&src), &self.old_root, self.lang)
    }
}

/// What `open` gave: the error text, or the version, the lookups and the fields.
fn seen_new(w: &World, v: &Result<Voices>, hashes: &[String]) -> String {
    match v {
        Err(e) => format!("ERR {}", w.norm(format!("{e:#}"))),
        Ok(v) => {
            let mut out = format!("{:?}\n", v.latest);
            for b in BUNDLES.iter().chain(["nope"].iter()) {
                for p in PATHS.iter().chain(["zz"].iter()) {
                    out += &format!("{b} {p} {:?}\n", v.lookup(b, p));
                }
            }
            for h in hashes.iter().map(String::as_str).chain(["unknown"]) {
                out += &format!("{h} {:?}\n", v.fields(h));
            }
            out
        }
    }
}

fn seen_old(w: &World, v: &Result<old::Voices>, hashes: &[String]) -> String {
    match v {
        Err(e) => format!("ERR {}", w.norm(format!("{e:#}"))),
        Ok(v) => {
            let mut out = format!("{:?}\n", v.latest);
            for b in BUNDLES.iter().chain(["nope"].iter()) {
                for p in PATHS.iter().chain(["zz"].iter()) {
                    out += &format!("{b} {p} {:?}\n", v.lookup(b, p));
                }
            }
            for h in hashes.iter().map(String::as_str).chain(["unknown"]) {
                out += &format!("{h} {:?}\n", v.fields(h));
            }
            out
        }
    }
}

/// The cache directory: file name to its bytes (`None` for a directory); `None` if the directory does not exist.
fn snapshot(root: &Path) -> Option<BTreeMap<String, Option<Vec<u8>>>> {
    let dir = root.join("clips");
    let list = fs::read_dir(&dir).ok()?;
    Some(
        list.map(|e| {
            let e = e.unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                fs::read(e.path()).ok(),
            )
        })
        .collect(),
    )
}

type Progress = Mutex<Vec<(u64, u64)>>;

fn progress_summary(p: &Progress) -> (usize, u64, Vec<u64>) {
    let p = p.lock().unwrap();
    (p.len(), p.iter().map(|x| x.0).max().unwrap_or(0), {
        let mut t: Vec<u64> = p.iter().map(|x| x.1).collect();
        t.dedup();
        t
    })
}

// ---- open ------------------------------------------------------------------------------------------------------------------

proptest! {
    #![proptest_config(config(250, 1))]

    /// `open` and everything read from it, over a local directory, in both languages, with and without a fault.
    #[test]
    fn open_says_what_the_old_one_said(g in site(), f in fault(), zh in any::<bool>()) {
        let w = World::new(Lang { zh });
        let hashes = write_site(&w.site, &g, &f);
        let (n, o) = (w.open_new(), w.open_old());
        prop_assert_eq!(seen_new(&w, &n, &hashes), seen_old(&w, &o, &hashes), "{:?} {:?}", g, f);
        // `open` creates nothing
        prop_assert!(snapshot(&w.new_root).is_none() && snapshot(&w.old_root).is_none());
        let _ = fs::remove_dir_all(w.site.parent().unwrap());
    }
}

// ---- the state machine -------------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Op {
    /// Fetch these clips (indexes; `usize::MAX` = a hash no pack holds).
    Fetch(Vec<usize>),
    Clip(usize),
    Prune,
    /// Replace the cached file of a clip by junk of this kind (0: one byte flipped, 1: empty, 2: a directory).
    Damage(usize, u8),
    Delete(usize),
    /// A stray file (`x.part`, an unknown hash, ...) in the cache.
    Stray(u8),
    /// A directory in the cache.
    StrayDir,
    /// A file where the cache directory should be.
    BlockCacheDir,
}

fn op(n: usize) -> impl Strategy<Value = Op> {
    prop_oneof![
        6 => proptest::collection::vec(prop_oneof![8 => 0..n, 1 => Just(usize::MAX)], 0..6).prop_map(Op::Fetch),
        4 => (0..n + 1).prop_map(Op::Clip),
        2 => Just(Op::Prune),
        2 => ((0..n), 0u8..3).prop_map(|(i, k)| Op::Damage(i, k)),
        1 => (0..n).prop_map(Op::Delete),
        2 => (0u8..4).prop_map(Op::Stray),
        1 => Just(Op::StrayDir),
        1 => Just(Op::BlockCacheDir),
    ]
}

fn hash_of(hashes: &[String], i: usize) -> String {
    hashes.get(i).cloned().unwrap_or_else(|| "f".repeat(40))
}

fn both_dirs(w: &World, rel: &str, f: impl Fn(&Path)) {
    f(&w.new_root.join("clips").join(rel));
    f(&w.old_root.join("clips").join(rel));
}

proptest! {
    #![proptest_config(config(120, 2))]

    #[test]
    fn a_cache_lives_through_the_same_operations(g in site(), ops in proptest::collection::vec(op(5), 1..9), zh in any::<bool>()) {
        let w = World::new(Lang { zh });
        let hashes = write_site(&w.site, &g, &Fault::None);
        let (n, o) = (w.open_new().unwrap(), w.open_old().unwrap());
        for (step, op) in ops.iter().enumerate() {
            let ctx = format!("{g:?}\nstep {step}: {op:?}\nof {ops:?}");
            match op {
                Op::Fetch(ids) => {
                    let need: HashSet<String> = ids.iter().map(|&i| hash_of(&hashes, i)).collect();
                    // what the spec leaves open: how many packs are in play and how many hashes no pack holds
                    let (chosen, unpackable) = plan(&w, &n, &need);
                    let (pn, po) = (Progress::default(), Progress::default());
                    let rn = n.fetch(&need, &|a, b| pn.lock().unwrap().push((a, b)));
                    let ro = o.fetch(&need, &|a, b| po.lock().unwrap().push((a, b)));
                    match (&rn, &ro) {
                        (Ok(()), Ok(())) => {
                            prop_assert_eq!(snapshot(&w.new_root), snapshot(&w.old_root), "{}", ctx);
                            prop_assert_eq!(progress_summary(&pn), progress_summary(&po), "{}", ctx);
                        }
                        (Err(a), Err(b)) => {
                            let (a, b) = (w.err(anyhow::anyhow!("{a:#}")), w.err(anyhow::anyhow!("{b:#}")));
                            if chosen <= 1 && unpackable <= 1 {
                                prop_assert_eq!(a, b, "{}", ctx);
                                prop_assert_eq!(snapshot(&w.new_root), snapshot(&w.old_root), "{}", ctx);
                            }
                        }
                        _ => prop_assert!(false, "one failed and the other did not: {:?} / {:?}\n{}", rn.as_ref().err(), ro.as_ref().err(), ctx),
                    }
                }
                Op::Clip(i) => {
                    let h = hash_of(&hashes, *i);
                    let (a, b) = (n.clip(&h), o.clip(&h));
                    match (a, b) {
                        (Ok(a), Ok(b)) => prop_assert_eq!(a, b, "{}", ctx),
                        (Err(a), Err(b)) => prop_assert_eq!(w.err(a), w.err(b), "{}", ctx),
                        (a, b) => prop_assert!(false, "{:?} / {:?}\n{}", a.err(), b.err(), ctx),
                    }
                    prop_assert_eq!(snapshot(&w.new_root), snapshot(&w.old_root), "{}", ctx);
                }
                Op::Prune => {
                    let (a, b) = (n.prune_cache(), o.prune_cache());
                    let has_dir = snapshot(&w.new_root).is_some_and(|s| s.values().any(Option::is_none));
                    match (a, b) {
                        (Ok(()), Ok(())) => prop_assert_eq!(snapshot(&w.new_root), snapshot(&w.old_root), "{}", ctx),
                        (Err(a), Err(b)) => {
                            // which entries are gone after an error is the file system's order: unspecified
                            let _ = has_dir;
                            prop_assert_eq!(w.err(a), w.err(b), "{}", ctx);
                            // bring both caches to the same state again
                            for root in [&w.new_root, &w.old_root] {
                                let _ = fs::remove_dir_all(root.join("clips"));
                            }
                        }
                        (a, b) => prop_assert!(false, "{:?} / {:?}\n{}", a.err(), b.err(), ctx),
                    }
                }
                Op::Damage(i, kind) => {
                    let name = hash_of(&hashes, *i);
                    both_dirs(&w, &name, |p| {
                        if fs::create_dir_all(p.parent().unwrap()).is_err() {
                            return;
                        }
                        let cur = fs::read(p).unwrap_or_default();
                        match kind {
                            0 => {
                                let mut d = cur;
                                if d.is_empty() { d.push(1) } else { d[0] ^= 0xFF }
                                let _ = fs::write(p, d);
                            }
                            1 => { let _ = fs::write(p, b""); }
                            _ => {
                                let _ = fs::remove_file(p);
                                let _ = fs::create_dir_all(p);
                            }
                        }
                    });
                }
                Op::Delete(i) => {
                    let name = hash_of(&hashes, *i);
                    both_dirs(&w, &name, |p| { let _ = fs::remove_file(p); });
                }
                Op::Stray(k) => {
                    let name = ["x.part", "not-a-hash", "0123", &format!("{}.part", hash_of(&hashes, 0))][*k as usize].to_string();
                    both_dirs(&w, &name, |p| {
                        if fs::create_dir_all(p.parent().unwrap()).is_ok() { let _ = fs::write(p, b"stray"); }
                    });
                }
                Op::StrayDir => both_dirs(&w, "adir", |p| { let _ = fs::create_dir_all(p); }),
                Op::BlockCacheDir => {
                    for root in [&w.new_root, &w.old_root] {
                        let _ = fs::remove_dir_all(root.join("clips"));
                        let _ = fs::create_dir_all(root);
                        let _ = fs::write(root.join("clips"), b"a file");
                    }
                }
            }
            // a blocked cache directory (a file) is cleared after the step so later steps can go on
            for root in [&w.new_root, &w.old_root] {
                if root.join("clips").is_file() && !matches!(op, Op::BlockCacheDir) {
                    let _ = fs::remove_file(root.join("clips"));
                }
            }
        }
        let _ = fs::remove_dir_all(w.site.parent().unwrap());
    }
}

/// How many packs a fetch of `need` would choose, and how many of the missing hashes none of them holds (read from the site and the
/// cache as they are now).
fn plan(w: &World, v: &Voices, need: &HashSet<String>) -> (usize, usize) {
    let missing: HashSet<&str> = need
        .iter()
        .filter(|h| !w.new_root.join("clips").join(h.as_str()).exists())
        .map(String::as_str)
        .collect();
    let chosen: Vec<&Pack> = v
        .packs
        .packs
        .values()
        .filter(|p| p.clips.iter().any(|(h, _)| missing.contains(h.as_str())))
        .collect();
    let packed: HashSet<&str> = chosen
        .iter()
        .flat_map(|p| p.clips.iter().map(|(h, _)| h.as_str()))
        .collect();
    (
        chosen.len(),
        missing.iter().filter(|h| !packed.contains(*h)).count(),
    )
}

// ---- over HTTP --------------------------------------------------------------------------------------------------------------

proptest! {
    #![proptest_config(config(30, 3))]

    /// The same site read over HTTP: the same results, and the same requests (path for path).
    #[test]
    fn the_same_over_http(g in site(), f in prop_oneof![8 => Just(Fault::None), 1 => Just(Fault::PackMissing(0)), 1 => Just(Fault::PacksMissing), 1 => Just(Fault::LatestMissing), 1 => Just(Fault::PackFlipped(0))], zh in any::<bool>(), pick in proptest::collection::vec(0usize..5, 0..5)) {
        let mut w = World::new(Lang { zh });
        let hashes = write_site(&w.site, &g, &f);
        let (sn, so) = (serve_dir(w.site.clone()), serve_dir(w.site.clone()));
        w.url_new = Some(sn.base.clone());
        w.url_old = Some(so.base.clone());
        let (n, o) = (w.open_new(), w.open_old());
        prop_assert_eq!(seen_new(&w, &n, &hashes), seen_old(&w, &o, &hashes), "{:?} {:?}", g, f);
        let mut fetched_all = true;
        if let (Ok(n), Ok(o)) = (&n, &o) {
            let need: HashSet<String> = pick.iter().map(|&i| hash_of(&hashes, i)).collect();
            let (chosen, unpackable) = plan(&w, n, &need);
            let (rn, ro) = (n.fetch(&need, &|_, _| {}), o.fetch(&need, &|_, _| {}));
            match (&rn, &ro) {
                (Ok(()), Ok(())) => prop_assert_eq!(snapshot(&w.new_root), snapshot(&w.old_root)),
                (Err(a), Err(b)) if chosen <= 1 && unpackable <= 1 => {
                    prop_assert_eq!(w.err(anyhow::anyhow!("{a:#}")), w.err(anyhow::anyhow!("{b:#}")));
                    prop_assert_eq!(snapshot(&w.new_root), snapshot(&w.old_root));
                }
                (Err(_), Err(_)) => fetched_all = false,
                _ => prop_assert!(false, "{:?} / {:?}", rn.err(), ro.err()),
            }
        }
        // the same requests, unless a pack failed among several (then which others were reached is the pool's timing); a 4xx is asked
        // once, 5xx cases are not generated (they sleep)
        if fetched_all {
            let mut a = sn.requests();
            let mut b = so.requests();
            a.sort();
            b.sort();
            prop_assert_eq!(a, b);
        }
        let _ = fs::remove_dir_all(w.site.parent().unwrap());
    }
}

// ---- fixed cases ------------------------------------------------------------------------------------------------------------

fn clean() -> (World, SiteG, Vec<String>) {
    let g = SiteG {
        clips: vec![
            b"one".to_vec(),
            b"two two".to_vec(),
            vec![],
            b"three".to_vec(),
        ],
        packs: vec![vec![0, 1], vec![2, 3]],
        unlisted: vec![],
        lookups: vec![(0, 0, 0), (1, 1, 1), (2, 2, 3)],
        size_lie: vec![],
    };
    let w = World::new(Lang::default());
    let hashes = write_site(&w.site, &g, &Fault::None);
    (w, g, hashes)
}

/// The base cases: a clean site fetched in full, then each clip, then a prune of what the version does not use.
#[test]
fn a_clean_site_is_fetched_read_and_pruned_the_same() {
    let (w, _, hashes) = clean();
    let (n, o) = (w.open_new().unwrap(), w.open_old().unwrap());
    let need: HashSet<String> = hashes.iter().cloned().collect();
    let (pn, po) = (Progress::default(), Progress::default());
    n.fetch(&need, &|a, b| pn.lock().unwrap().push((a, b)))
        .unwrap();
    o.fetch(&need, &|a, b| po.lock().unwrap().push((a, b)))
        .unwrap();
    assert_eq!(snapshot(&w.new_root), snapshot(&w.old_root));
    assert_eq!(progress_summary(&pn), progress_summary(&po));
    assert_eq!(progress_summary(&pn).0, 2);
    for h in &hashes {
        assert_eq!(n.clip(h).unwrap(), o.clip(h).unwrap());
    }
    for root in [&w.new_root, &w.old_root] {
        fs::write(root.join("clips").join("stray.part"), b"x").unwrap();
        fs::write(root.join("clips").join("0".repeat(40)), b"x").unwrap();
    }
    n.prune_cache().unwrap();
    o.prune_cache().unwrap();
    assert_eq!(snapshot(&w.new_root), snapshot(&w.old_root));
    // the same fetch again asks for nothing
    let pn = Progress::default();
    n.fetch(&need, &|a, b| pn.lock().unwrap().push((a, b)))
        .unwrap();
    assert_eq!(progress_summary(&pn).0, 0);
    // no cache at all: prune is fine
    let _ = fs::remove_dir_all(w.new_root.join("clips"));
    let _ = fs::remove_dir_all(w.old_root.join("clips"));
    n.prune_cache().unwrap();
    o.prune_cache().unwrap();
}

/// The error texts in both languages, one by one (the faults of `open` and `fetch`).
#[test]
fn the_messages_are_the_same_in_both_languages() {
    let g = clean().1;
    for zh in [false, true] {
        for f in [
            Fault::LatestVersion("3"),
            Fault::LatestVersion("\"4\""),
            Fault::LatestVersion("null"),
            Fault::ManifestTampered,
            Fault::PacksOfAnotherManifest,
            Fault::PackFlipped(0),
            Fault::PackReshaped(1),
            Fault::PackOffset(0, 1),
            Fault::PackMissing(0),
        ] {
            let w = World::new(Lang { zh });
            let hashes = write_site(&w.site, &g, &f);
            let (n, o) = (w.open_new(), w.open_old());
            assert_eq!(
                seen_new(&w, &n, &hashes),
                seen_old(&w, &o, &hashes),
                "{f:?}"
            );
            if let (Ok(n), Ok(o)) = (n, o) {
                let need: HashSet<String> = hashes[..2].iter().cloned().collect(); // pack 0 only
                let (a, b) = (n.fetch(&need, &|_, _| {}), o.fetch(&need, &|_, _| {}));
                assert_eq!(a.is_ok(), b.is_ok(), "{f:?}");
                if let (Err(a), Err(b)) = (a, b) {
                    assert_eq!(w.err(a), w.err(b), "{f:?}");
                }
                assert_eq!(snapshot(&w.new_root), snapshot(&w.old_root), "{f:?}");
                // damage one cached clip: the clip says so, once, and removes it
                for (i, h) in hashes.iter().enumerate().take(2) {
                    let _ = i;
                    for root in [&w.new_root, &w.old_root] {
                        let p = root.join("clips").join(h);
                        if p.exists() {
                            fs::write(&p, b"damaged").unwrap();
                        }
                    }
                    let (a, b) = (n.clip(h), o.clip(h));
                    assert_eq!(a.map_err(|e| w.err(e)), b.map_err(|e| w.err(e)), "{f:?}");
                    assert_eq!(snapshot(&w.new_root), snapshot(&w.old_root), "{f:?}");
                }
            }
            let _ = fs::remove_dir_all(w.site.parent().unwrap());
        }
    }
}

/// A clip in no pack, and a hash the manifest does not know (size 0).
#[test]
fn a_voice_in_no_pack_is_the_same_error() {
    let mut g = clean().1;
    g.packs = vec![vec![0]];
    for zh in [false, true] {
        let w = World::new(Lang { zh });
        let hashes = write_site(&w.site, &g, &Fault::None);
        let (n, o) = (w.open_new().unwrap(), w.open_old().unwrap());
        let need: HashSet<String> = [hashes[1].clone()].into();
        let (a, b) = (
            n.fetch(&need, &|_, _| {}).unwrap_err(),
            o.fetch(&need, &|_, _| {}).unwrap_err(),
        );
        assert!(w.err(anyhow::anyhow!("{a:#}")).contains(&hashes[1]));
        assert_eq!(
            w.err(anyhow::anyhow!("{a:#}")),
            w.err(anyhow::anyhow!("{b:#}"))
        );
        // the cache directory is made before the check
        assert_eq!(snapshot(&w.new_root), snapshot(&w.old_root));
    }
}

/// An unlisted clip: its size is 0 for the client, so the pack no longer "matches the manifest".
#[test]
fn an_unlisted_clip_does_not_match_the_manifest() {
    let mut g = clean().1;
    g.unlisted = vec![0];
    let w = World::new(Lang::default());
    let hashes = write_site(&w.site, &g, &Fault::None);
    let (n, o) = (w.open_new().unwrap(), w.open_old().unwrap());
    let need: HashSet<String> = [hashes[0].clone()].into();
    let (a, b) = (
        n.fetch(&need, &|_, _| {}).unwrap_err(),
        o.fetch(&need, &|_, _| {}).unwrap_err(),
    );
    assert!(format!("{a}").contains("does not match the manifest"));
    assert_eq!(w.err(a), w.err(b));
    assert_eq!(snapshot(&w.new_root), snapshot(&w.old_root));
}

/// The cache directory cannot be made: the same plain error from both.
#[test]
fn a_blocked_cache_directory_is_the_same_error() {
    let (w, _, hashes) = clean();
    let (n, o) = (w.open_new().unwrap(), w.open_old().unwrap());
    for root in [&w.new_root, &w.old_root] {
        fs::create_dir_all(root).unwrap();
        fs::write(root.join("clips"), b"a file").unwrap();
    }
    let need: HashSet<String> = hashes.iter().cloned().collect();
    let (a, b) = (
        n.fetch(&need, &|_, _| {}).unwrap_err(),
        o.fetch(&need, &|_, _| {}).unwrap_err(),
    );
    assert_eq!(w.err(a), w.err(b));
    let (a, b) = (n.prune_cache().unwrap_err(), o.prune_cache().unwrap_err());
    assert_eq!(w.err(a), w.err(b));
    let (a, b) = (
        n.clip(&hashes[0]).unwrap_err(),
        o.clip(&hashes[0]).unwrap_err(),
    );
    assert_eq!(w.err(a), w.err(b));
}

/// A site with an HTTP error on a pack: the 404 is final and reported the same.
#[test]
fn a_pack_missing_over_http_is_the_same_error() {
    let (mut w, _, hashes) = clean();
    let pack0 = {
        let mut names: Vec<_> = fs::read_dir(w.site.join("packs"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names.remove(0)
    };
    let (sn, so) = (serve_dir(w.site.clone()), serve_dir(w.site.clone()));
    fs::remove_file(w.site.join("packs").join(&pack0)).unwrap();
    w.url_new = Some(sn.base.clone());
    w.url_old = Some(so.base.clone());
    let (n, o) = (w.open_new().unwrap(), w.open_old().unwrap());
    let need: HashSet<String> = hashes.iter().cloned().collect();
    let (a, b) = (
        n.fetch(&need, &|_, _| {}).unwrap_err(),
        o.fetch(&need, &|_, _| {}).unwrap_err(),
    );
    assert!(format!("{a}").contains("HTTP 404"));
    assert_eq!(w.err(a), w.err(b), "same text");
    // the failed pack was asked for once by each; whether the other pack was reached before the run stopped is the pool's timing
    let gone = format!("packs/{}", pack0.to_string_lossy());
    for s in [&sn, &so] {
        assert_eq!(s.count(&gone), 1);
        assert_eq!(
            &s.requests()[..3],
            ["latest.json", "manifest.json", "packs.json"]
        );
    }
}

/// A clip held by two packs (the same voice in two bundles): the new code fetches both packs and writes the clip once, whatever the
/// timing. The old code writes `<sha1>.part` from both packs at once, and the second rename can find the file gone (the failure
/// seen by the generated cases before they were limited to disjoint packs); its result is therefore not compared.
#[test]
fn a_clip_in_two_packs_is_fetched_by_the_new_code() {
    let mut g = clean().1;
    // five packs of different content that all hold clip 0, four of them also clip 3
    g.packs = vec![
        vec![0],
        vec![0, 1],
        vec![0, 2],
        vec![0, 3],
        vec![3, 0, 1, 2],
    ];
    let w = World::new(Lang::default());
    let hashes = write_site(&w.site, &g, &Fault::None);
    let n = w.open_new().unwrap();
    let need: HashSet<String> = hashes.iter().cloned().collect();
    for _ in 0..30 {
        let _ = fs::remove_dir_all(w.new_root.join("clips"));
        n.fetch(&need, &|_, _| {}).unwrap();
        let snap = snapshot(&w.new_root).unwrap();
        assert_eq!(snap.len(), 4);
        for (i, h) in hashes.iter().enumerate() {
            assert_eq!(snap[h].as_deref(), Some(g.clips[i].as_slice()));
        }
    }
}
