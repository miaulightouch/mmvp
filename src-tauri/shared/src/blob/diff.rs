//! The rebuilt `blob` against the old one ([`super::oracle_v0`], mmvp commit 5d4a4d7, docs/spec/package.md): `table` on
//! valid, damaged and short-read inputs (same result or same error text, same bytes consumed), `Writer` on plans of
//! create / append / finish / drop over the file system (same results, same file or none), and `blob_no`.
//! Fixed seed in a pull request's run; the daily run explores (testkit::explore).

use super::{oracle_v0 as old, *};
use crate::testkit::{self, explore};
use proptest::prelude::*;
use proptest::test_runner::RngSeed;
use std::io::{self, Cursor};
use std::path::Path;

fn config() -> ProptestConfig {
    let (cases, seed) = explore(1500, 0x626c_6f62, 40_000);
    ProptestConfig {
        cases,
        max_shrink_iters: 2000,
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(seed),
        ..ProptestConfig::default()
    }
}

// ---- table ------------------------------------------------------------------------------------------------------------

/// Gives at most `step` bytes per read: `table` must not depend on how the reader chops its input.
struct Chunked<'a> {
    data: &'a [u8],
    pos: usize,
    step: usize,
}

impl io::Read for Chunked<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.step.min(buf.len()).min(self.data.len() - self.pos);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// What `table` gives for `bytes` read in pieces of `step` (0: all at once), and where the reader stopped.
macro_rules! table_of {
    ($f:path, $bytes:expr, $step:expr) => {{
        let (bytes, step): (&[u8], usize) = ($bytes, $step);
        if step == 0 {
            let mut c = Cursor::new(bytes);
            let r = $f(&mut c);
            (r.map_err(|e| format!("{e} | {e:#}")), c.position() as usize)
        } else {
            let mut c = Chunked {
                data: bytes,
                pos: 0,
                step,
            };
            let r = $f(&mut c);
            (r.map_err(|e| format!("{e} | {e:#}")), c.pos)
        }
    }};
}

#[derive(Debug, Clone)]
enum Damage {
    None,
    Truncate(usize),
    HdrEnd(u32),
    Magic(u32),
    Flip(usize, u8),
    Junk(Vec<u8>),
}

fn damaged(mut b: Vec<u8>, d: &Damage) -> Vec<u8> {
    match d {
        Damage::None => {}
        Damage::Truncate(at) => b.truncate(at % (b.len() + 1)),
        Damage::HdrEnd(v) => {
            if b.len() >= 8 {
                b[4..8].copy_from_slice(&v.to_le_bytes());
            }
        }
        Damage::Magic(v) => {
            if b.len() >= 4 {
                b[..4].copy_from_slice(&v.to_le_bytes());
            }
        }
        Damage::Flip(at, v) => {
            if !b.is_empty() {
                let i = at % b.len();
                b[i] = *v;
            }
        }
        Damage::Junk(j) => b.extend(j),
    }
    b
}

fn damage() -> impl Strategy<Value = Damage> {
    prop_oneof![
        3 => Just(Damage::None),
        2 => any::<usize>().prop_map(Damage::Truncate),
        2 => prop_oneof![0u32..80, Just(7), Just(8), Just(9), Just(11), Just(12), Just(16)].prop_map(Damage::HdrEnd),
        1 => any::<u32>().prop_map(Damage::Magic),
        2 => (any::<usize>(), any::<u8>()).prop_map(|(a, v)| Damage::Flip(a, v)),
        1 => proptest::collection::vec(any::<u8>(), 0..8).prop_map(Damage::Junk),
    ]
}

/// A blob of up to 6 bundles, or garbage.
fn blob_bytes() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        4 => proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..30), 0..6).prop_map(|bs| {
            let refs: Vec<&[u8]> = bs.iter().map(|b| b.as_slice()).collect();
            testkit::blob(&refs)
        }),
        1 => proptest::collection::vec(any::<u8>(), 0..40),
    ]
}

/// A header that claims more than a megabyte is left out: the old code would allocate it (suspicion #29).
fn small_header(b: &[u8]) -> bool {
    b.len() < 8 || u32::from_le_bytes(b[4..8].try_into().unwrap()) <= 1 << 20
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn table_says_what_the_old_one_said(b in blob_bytes(), d in damage(), step in 0usize..6) {
        let b = damaged(b, &d);
        prop_assume!(small_header(&b));
        let new = table_of!(table, &b, step);
        let old = table_of!(old::table, &b, step);
        prop_assert_eq!(new, old, "{:?}", b);
    }

    #[test]
    fn blob_no_says_what_the_old_one_said(
        parts in proptest::collection::vec(
            proptest::sample::select(&["0003", ".blob", "+", "-", "", "9876", "65535", "65536", "00000", "a", " ", "_", ".BLOB", "blob", "1_0", "٣", "99999999999999999999"][..]),
            0..5
        ),
        any_text in ".{0,10}",
    ) {
        let name = parts.concat();
        prop_assert_eq!(blob_no(&name), old::blob_no(&name), "{:?}", name);
        prop_assert_eq!(blob_no(&any_text), old::blob_no(&any_text));
        let with_suffix = format!("{any_text}.blob");
        prop_assert_eq!(blob_no(&with_suffix), old::blob_no(&with_suffix));
    }
}

#[test]
fn the_constant_is_the_old_one() {
    assert_eq!(MAGIC, old::MAGIC);
}

// ---- Writer -----------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Target {
    NewFile,
    OverExisting,
    OverDirectory,
    MissingParent,
}

#[derive(Debug, Clone, Copy)]
enum End {
    Finish,
    Drop,
}

#[derive(Debug, Clone)]
struct Plan {
    count: usize,
    appends: Vec<usize>,
    end: End,
    target: Target,
}

fn plan() -> impl Strategy<Value = Plan> {
    (
        prop_oneof![8 => 0usize..6, 1 => Just(65535usize), 1 => Just(65536), 1 => Just(65537)],
        proptest::collection::vec(0usize..40, 0..9),
        prop_oneof![Just(End::Finish), Just(End::Drop)],
        prop_oneof![5 => Just(Target::NewFile), 1 => Just(Target::OverExisting), 1 => Just(Target::OverDirectory), 1 => Just(Target::MissingParent)],
    )
        .prop_map(|(count, appends, end, target)| Plan { count, appends, end, target })
}

fn arena(name: &str) -> std::path::PathBuf {
    let d = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../target/package-tests")
        .join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The place the writer is given: freshly set up the way `target` says.
fn set_up(dir: &Path, t: Target) -> std::path::PathBuf {
    let path = match t {
        Target::MissingParent => dir.join("missing").join("1.blob"),
        _ => dir.join("1.blob"),
    };
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_dir_all(&path);
    match t {
        Target::OverExisting => std::fs::write(&path, b"was here").unwrap(),
        Target::OverDirectory => std::fs::create_dir(&path).unwrap(),
        _ => {}
    }
    path
}

/// What a plan does to a writer, step by step, and what is on disk after it.
macro_rules! run_plan {
    ($w:ty, $dir:expr, $plan:expr) => {{
        let (dir, plan): (&Path, &Plan) = ($dir, $plan);
        let path = set_up(dir, plan.target);
        let mut obs: Vec<String> = Vec::new();
        match <$w>::create(path.clone(), plan.count) {
            Err(e) => obs.push(
                format!("create err {e} | {e:#}").replace(&path.display().to_string(), "<path>"),
            ),
            Ok(mut w) => {
                obs.push("create ok".into());
                for len in &plan.appends {
                    let data = vec![(*len % 251) as u8; *len];
                    obs.push(match w.append(&data) {
                        Ok(slot) => format!("slot {slot}"),
                        Err(e) => format!("append err {e:#}")
                            .replace(&path.display().to_string(), "<path>"),
                    });
                }
                match plan.end {
                    End::Finish => obs.push(match w.finish() {
                        Ok(()) => "finish ok".into(),
                        Err(e) => format!("finish err {e:#}")
                            .replace(&path.display().to_string(), "<path>"),
                    }),
                    End::Drop => drop(w),
                }
            }
        }
        obs.push(match std::fs::metadata(&path) {
            Ok(m) if m.is_file() => {
                format!("file {}", crate::sha1_hex(&std::fs::read(&path).unwrap()))
            }
            Ok(_) => "a directory".into(),
            Err(e) => format!("nothing: {:?}", e.kind()),
        });
        obs
    }};
}

proptest! {
    #![proptest_config(ProptestConfig { cases: config().cases.min(400), ..config() })]

    /// The new writer and the old one given the same plan on the same path, one after the other.
    #[test]
    fn writer_says_what_the_old_one_said(p in plan()) {
        let dir = arena("blob-diff");
        let old_obs = run_plan!(old::Writer, &dir, &p);
        let new_obs = run_plan!(Writer, &dir, &p);
        prop_assert_eq!(new_obs, old_obs, "{:?}", p);
    }
}

/// A finished blob of the new writer, read by the old `table`, and the other way round.
#[test]
fn each_reads_the_other_ones_file() {
    let dir = arena("blob-cross");
    let bundles: [&[u8]; 3] = [b"abc", b"", b"defgh"];
    for (name, make) in [("new.blob", 0), ("old.blob", 1)] {
        let path = dir.join(name);
        if make == 0 {
            let mut w = Writer::create(path.clone(), 3).unwrap();
            bundles.iter().for_each(|b| {
                w.append(b).unwrap();
            });
            w.finish().unwrap();
        } else {
            let mut w = old::Writer::create(path.clone(), 3).unwrap();
            bundles.iter().for_each(|b| {
                w.append(b).unwrap();
            });
            w.finish().unwrap();
        }
    }
    let (a, b) = (
        std::fs::read(dir.join("new.blob")).unwrap(),
        std::fs::read(dir.join("old.blob")).unwrap(),
    );
    assert_eq!(a, b);
    assert_eq!(a, testkit::blob(&bundles));
    assert_eq!(
        table(&mut &a[..]).unwrap(),
        old::table(&mut &a[..]).unwrap()
    );
}
