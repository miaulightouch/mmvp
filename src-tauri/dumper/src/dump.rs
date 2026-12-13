//! JP client -> voice site directory (see mmvp_shared::site).
use anyhow::{Context, Result};
use mmvp_shared::audio::{Audio, Voice};
use mmvp_shared::site::{
    is_placeholder, Clip, Latest, Manifest, Pack, Packs, LATEST, MANIFEST, MAX_FILE_SIZE, PACKS,
    VERSION,
};
use mmvp_shared::{blob, index, sha1_hex, FAMILIES};
use rayon::prelude::*;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

const HEADERS: &str = include_str!("../site/_headers");
const LANDING: &str = include_str!("../site/index.html");
/// The landing page's language rule, shared with the app.
const LANG_JS: &str = include_str!("../../../src/lang.js");
/// Cloudflare Pages: files per deployment.
const MAX_FILES: usize = 20_000;

/// Voices of one blob: references (bundle name, path, sha1) and the first payload per sha1.
type BlobVoices = (Vec<(String, String, String)>, Vec<Voice>);

/// `slots`: the slots the package index references, sorted; the others are leftovers of older
/// versions of a bundle and must not be dumped.
fn dump_blob(path: &Path, slots: &[u16]) -> Result<BlobVoices> {
    let data = fs::read(path).with_context(|| path.display().to_string())?;
    let (mut refs, mut clips): BlobVoices = Default::default();
    let table = blob::table(&mut &data[..]).with_context(|| path.display().to_string())?;
    for &i in slots {
        let Some(&(s, e)) = table.get(i as usize) else {
            anyhow::bail!("{}: index references missing slot {i}", path.display())
        };
        let Some(mut audio) = Audio::parse(&data[s as usize..e as usize])
            .with_context(|| format!("{}#{i}", path.display()))?
        else {
            continue;
        };
        for (p, fields, bytes) in audio.voices()? {
            // no JP recording: leave the TW clip alone
            if is_placeholder(
                bytes.len(),
                fields
                    .get("m_Length")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
            ) {
                continue;
            }
            let h = sha1_hex(&bytes);
            if !clips.iter().any(|c| c.0 == h) {
                clips.push((h.clone(), fields, bytes));
            }
            refs.push((audio.name.clone(), p, h));
        }
    }
    Ok((refs, clips))
}

/// Dump `jp_root` into `out/<date>` (`date` = YYYY-MM-DD, shown to users as the voice version);
/// -> that directory.
pub fn dump(jp_root: &Path, out: &Path, date: &str, repo: Option<&str>) -> Result<PathBuf> {
    // the JP launcher deletes index files while it updates: never dump a half-written install
    let index = jp_root.join("AssetPackages").join("index");
    if !index
        .try_exists()
        .with_context(|| index.display().to_string())?
    {
        anyhow::bail!(
            "{}\\AssetPackages\\index missing: is the JP launcher updating?",
            jp_root.display()
        );
    }
    let t0 = Instant::now();
    // only the slots each package index references, like the patcher (blob -> sorted slots)
    let mut blobs: Vec<(PathBuf, Vec<u16>)> = Vec::new();
    for pkg in FAMILIES.iter().flatten() {
        let dir = jp_root.join(pkg);
        if !dir
            .try_exists()
            .with_context(|| dir.display().to_string())?
        {
            continue;
        }
        let idx = fs::read(dir.join("index"))
            .with_context(|| format!("{pkg}/index missing: is the JP launcher updating?"))?;
        let mut by_blob: BTreeMap<u16, Vec<u16>> = BTreeMap::new();
        for (b, s) in index::slots(&idx).with_context(|| format!("{pkg}/index"))? {
            by_blob.entry(b).or_default().push(s);
        }
        for (b, mut slots) in by_blob {
            slots.sort();
            blobs.push((dir.join(format!("{b:04}.blob")), slots));
        }
    }
    // parallel, then merged in blob order: the output only depends on the input
    let per_blob: Vec<BlobVoices> = blobs
        .par_iter()
        .map(|(p, slots)| dump_blob(p, slots))
        .collect::<Result<_>>()?;

    let mut m = Manifest {
        version: VERSION,
        clips: BTreeMap::new(),
        default: BTreeMap::new(),
        bundles: BTreeMap::new(),
    };
    let mut votes: HashMap<String, Vec<(String, usize)>> = HashMap::new(); // path -> (sha1, count) in first-seen order
    let mut payloads: Vec<(String, Vec<u8>)> = Vec::new();
    for (refs, clips) in per_blob {
        for (h, fields, bytes) in clips {
            if !m.clips.contains_key(&h) {
                m.clips.insert(
                    h.clone(),
                    Clip {
                        size: bytes.len() as u64,
                        fields,
                    },
                );
                payloads.push((h, bytes));
            }
        }
        for (name, path, h) in refs {
            let v = votes.entry(path.clone()).or_default();
            match v.iter_mut().find(|(x, _)| *x == h) {
                Some(e) => e.1 += 1,
                None => v.push((h.clone(), 1)),
            }
            m.bundles.entry(name).or_default().insert(path, h);
        }
    }
    for (path, v) in votes {
        // the most used variant; ties go to the first seen
        let best = v.iter().fold(&v[0], |b, x| if x.1 > b.1 { x } else { b });
        m.default.insert(path, best.0.clone());
    }
    let raw = serde_json::to_vec(&m)?;
    let manifest_sha1 = sha1_hex(&raw);

    // packs: each clip goes into the pack of the first bundle (by name) that uses it
    let by_sha1: HashMap<&str, &[u8]> = payloads
        .iter()
        .map(|(h, d)| (h.as_str(), d.as_slice()))
        .collect();
    let mut packed: HashSet<&str> = HashSet::new();
    let mut packs = Packs {
        manifest_sha1: manifest_sha1.clone(),
        packs: BTreeMap::new(),
    };
    let mut pack_data: Vec<(String, Vec<u8>)> = Vec::new();
    for (bundle, paths) in &m.bundles {
        let (mut data, mut clips) = (Vec::new(), Vec::new());
        for h in paths.values() {
            if packed.insert(h) {
                clips.push((h.clone(), data.len() as u64));
                data.extend_from_slice(by_sha1[h.as_str()]);
            }
        }
        if clips.is_empty() {
            continue;
        }
        if data.len() as u64 > MAX_FILE_SIZE {
            anyhow::bail!("pack of {bundle}: {} bytes, Cloudflare Pages allows at most {MAX_FILE_SIZE} per file", data.len());
        }
        let h = sha1_hex(&data);
        packs.packs.insert(
            h.clone(),
            Pack {
                bundle: bundle.clone(),
                size: data.len() as u64,
                clips,
            },
        );
        pack_data.push((h, data));
    }
    let files = m.clips.len() + pack_data.len() + 7;
    if files > MAX_FILES {
        anyhow::bail!(
            "{files} files: Cloudflare Pages allows at most {MAX_FILES} files per deployment"
        );
    }

    let site = out.join(date);
    clear(&site)?;
    fs::create_dir_all(site.join("clips"))?;
    fs::create_dir_all(site.join("packs"))?;
    let bytes: u64 = payloads.iter().map(|p| p.1.len() as u64).sum();
    for (h, data) in &payloads {
        fs::write(site.join("clips").join(h), data)?;
    }
    for (h, data) in &pack_data {
        fs::write(site.join("packs").join(h), data)?;
    }
    fs::write(site.join(MANIFEST), &raw)?;
    fs::write(site.join(PACKS), serde_json::to_vec(&packs)?)?;
    let latest = Latest {
        version: VERSION,
        date: date.into(),
        manifest_sha1,
        clips: m.clips.len(),
        bytes,
    };
    fs::write(site.join(LATEST), serde_json::to_vec_pretty(&latest)?)?;
    fs::write(site.join("_headers"), HEADERS)?;
    if let Some(repo) = repo {
        let html = LANDING
            .replace(
                "{{REPO_URL}}",
                &format!("https://github.com/{}", repo.trim_matches('/')),
            )
            .replace("{{DATE}}", &latest.date)
            .replace("{{CLIPS}}", &latest.clips.to_string())
            .replace("{{MB}}", &format!("{:.0}", bytes as f64 / 1_048_576.0))
            .replace("{{ID}}", &latest.manifest_sha1);
        fs::write(site.join("index.html"), html)?;
        fs::write(site.join("lang.js"), LANG_JS)?;
    }
    eprintln!(
        "{} blobs, {} paths, {} clips ({:.1} MB), {} bundles, {} packs in {:.0}s -> {}\nvoice version {}",
        blobs.len(), m.default.len(), m.clips.len(), bytes as f64 / 1_048_576.0, m.bundles.len(), packs.packs.len(), t0.elapsed().as_secs_f64(), site.display(), latest.manifest_sha1
    );
    Ok(site)
}

/// Delete `dir` and everything in it, so a re-dump of the same date starts empty. No such directory is fine; one
/// that cannot be deleted is an error (a stale file would otherwise be deployed).
fn clear(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| dir.display().to_string())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory under this workspace's target directory, not the system temp dir.
    fn dir(name: &str) -> PathBuf {
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../target/dumper-tests")
            .join(name);
        clear(&d).unwrap();
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn clearing_deletes_the_site_and_forgives_only_a_missing_one() {
        let d = dir("clear");
        let site = d.join("2026-01-01");
        fs::create_dir_all(site.join("packs")).unwrap();
        fs::write(site.join("packs").join("stale"), b"x").unwrap();
        clear(&site).unwrap();
        assert!(!site.try_exists().unwrap());
        clear(&site).unwrap(); // already gone
                               // A path that is not a directory cannot be cleared: an error, not a site left as it was.
        fs::write(&site, b"not a directory").unwrap();
        assert!(clear(&site).is_err());
    }

    /// No index (the launcher updating it, here before it recreated the package): nothing is dumped.
    #[test]
    fn a_client_without_an_index_is_not_dumped() {
        let d = dir("no-index");
        let jp = d.join("jp");
        fs::create_dir_all(&jp).unwrap();
        let out = d.join("out");
        let e = dump(&jp, &out, "2026-01-01", None).unwrap_err();
        assert!(format!("{e:#}").contains("index missing"), "{e:#}");
        assert!(!out.try_exists().unwrap(), "nothing written");
    }

    /// A package directory the client does not have is skipped, not an error.
    #[test]
    fn a_missing_package_directory_is_skipped() {
        let d = dir("one-package");
        let jp = d.join("jp");
        fs::create_dir_all(jp.join("AssetPackages")).unwrap();
        let mut idx = Vec::new();
        idx.extend(index::INDEX_MAGIC.to_le_bytes());
        for n in [0u32, 0, 0] {
            idx.extend(n.to_le_bytes());
        }
        fs::write(jp.join("AssetPackages").join("index"), idx).unwrap();
        let site = dump(&jp, &d.join("out"), "2026-01-01", None).unwrap();
        assert!(site.join(LATEST).try_exists().unwrap());
    }

    /// The harness's synthetic client (`mmvp_shared::testkit`) goes through the real dump: one voice bundle in,
    /// one clip out. This is the check that the fixture is a client the dumper can read.
    #[test]
    fn a_synthetic_client_is_dumped() {
        use mmvp_shared::testkit::{self, ClipSpec, Package};
        let d = dir("synthetic");
        let jp = d.join("jp");
        let bundle = testkit::bundle(&[ClipSpec {
            path_id: 2,
            path: Some("assets/x/voice/a_vo_01"),
            frequency: 44100,
            length: 1.0,
            data: vec![9; 4000],
        }]);
        testkit::write_client(
            &jp,
            &[Package {
                dir: FAMILIES[0][0],
                blobs: vec![(1, vec![bundle])],
                index: testkit::index(&[(1, 0)], &[]),
            }],
        )
        .unwrap();
        let site = dump(&jp, &d.join("out"), "2026-01-01", None).unwrap();
        let manifest: Manifest =
            serde_json::from_slice(&fs::read(site.join(MANIFEST)).unwrap()).unwrap();
        assert_eq!(manifest.clips.len(), 1);
    }
}
