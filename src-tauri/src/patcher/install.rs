//! A client install (TW; any other region's client with the same layout works the same way, unverified):
//! status, apply, restore.
//!
//! Apply = scan the referenced audio bundles, download the JP clips that differ, rebuild those bundles
//! into `<pkg>/9876.blob` (or 9877, whichever the live index does not use) and redirect every index
//! location of a rebuilt bundle to its new slot. Original blobs are never touched.
//!
//! State lives in the install itself:
//!  * an index is patched if a location points at 9876 or 9877; its original is `<pkg>/index.bak`
//!    (only ever written from an unpatched index);
//!  * `9876.blob` / `9877.blob` in a package directory are ours, any other blob is a game file;
//!  * `<pkg>/index.mmvp.json` records the voice version the index was patched with.
use super::voices::Voices;
use crate::i18n::Lang;
use anyhow::{anyhow, bail, Context, Result};
use mmvp_shared::index::{self, Key, BLOBS};
use mmvp_shared::{audio, blob, blob_no, sha1_hex, FAMILIES};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

pub const GAME_EXE: &str = "MabinogiMobile.exe";
const MARKER: &str = "index.mmvp.json";

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Scan,
    Download,
    Rebuild,
    Commit,
}
/// `(step, done, total)`
pub type Progress<'a> = &'a (dyn Fn(Step, u64, u64) + Sync);

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Original,
    Patched,
    /// a game update or launcher repair replaced the patched index
    Reverted,
    /// an index is missing: the launcher is updating
    Missing,
}

/// A voice version: the manifest SHA1 and the date it was dumped.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Voice {
    pub id: String,
    pub date: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Status {
    pub state: State,
    /// asset entries pointing at our blobs
    pub redirected: usize,
    /// voice version the install was patched with, if known
    pub voice: Option<Voice>,
}

/// What an apply did.
#[derive(Clone, Debug, Serialize)]
pub struct Applied {
    pub bundles: usize,
    pub clips: usize,
}

#[derive(Serialize, Deserialize)]
struct Marker {
    voice_id: String,
    voice_date: String,
    /// the patched index the marker belongs to
    index_sha1: String,
}

struct Pkg {
    name: &'static str,
    family: usize,
    member: usize, // 0 = base, 1 = Starter
    dir: PathBuf,
    live: Vec<u8>,
    orig: Vec<u8>,
    patched: bool,
}

/// A bundle to rebuild: slot `slot` of `<blob>.blob`, with the JP clip (SHA1) per container path.
struct Item {
    blob: u16,
    slot: u16,
    jp: Vec<(String, String)>,
}

/// Redirects (old location -> new location) per package, as `[family][member]`.
type Redirects = [[HashMap<Key, Key>; 2]; 2];

pub struct Install {
    pub root: PathBuf,
    /// the language of its messages
    lang: Lang,
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".mmvp.tmp");
    fs::write(&tmp, data).with_context(|| path.display().to_string())?;
    fs::rename(&tmp, path).with_context(|| path.display().to_string())
}

fn blob_path(dir: &Path, blob: u16) -> PathBuf {
    dir.join(format!("{blob:04}.blob"))
}

fn read_slot(path: &Path, slot: u16) -> Result<Vec<u8>> {
    let mut f = fs::File::open(path)?;
    let (s, e) = *blob::table(&mut f)?
        .get(slot as usize)
        .ok_or_else(|| anyhow!("no slot {slot}"))?;
    f.seek(SeekFrom::Start(s))?;
    let mut buf = vec![0; (e - s) as usize];
    f.read_exact(&mut buf)?;
    Ok(buf)
}

/// Our blobs (9876 / 9877) in a package directory, with their numbers. A directory that cannot be listed is an
/// error, not one without our blobs: a blob left behind would never be deleted.
fn our_blobs(dir: &Path) -> Result<Vec<(u16, PathBuf)>> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).with_context(|| dir.display().to_string())? {
        let e = e.with_context(|| dir.display().to_string())?;
        if let Some(b) = blob_no(&e.file_name().to_string_lossy()).filter(|&b| index::is_ours(b)) {
            out.push((b, e.path()));
        }
    }
    Ok(out)
}

/// Whether `path` exists; one that cannot be checked (no permission, …) is an error, not "missing".
pub(crate) fn exists(path: &Path) -> Result<bool> {
    path.try_exists()
        .with_context(|| path.display().to_string())
}

/// Deletes `path`; one already gone is fine, any other failure is an error.
pub(crate) fn remove_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| path.display().to_string())
        }
        _ => Ok(()),
    }
}

/// The marker in `dir`: None if there is none; one that cannot be read or parsed is an error, not "unknown voice".
fn read_marker(dir: &Path) -> Result<Option<Marker>> {
    let path = dir.join(MARKER);
    match fs::read(&path) {
        Ok(b) => Ok(Some(
            serde_json::from_slice(&b).with_context(|| path.display().to_string())?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

/// The blob number a family's live indexes do not use.
fn spare_blob(pkgs: &[Pkg], family: usize) -> Result<u16> {
    let mut used = HashSet::new();
    for p in pkgs.iter().filter(|p| p.family == family && p.patched) {
        used.extend(index::redirect_blobs(&p.live)?);
    }
    Ok(if used.contains(&BLOBS[0]) {
        BLOBS[1]
    } else {
        BLOBS[0]
    })
}

/// One bundle with its JP clips in place.
fn rebuild_bundle(p: &Pkg, it: &Item, voices: &Voices) -> Result<Vec<u8>> {
    let raw = read_slot(&blob_path(&p.dir, it.blob), it.slot)?;
    let mut jp = HashMap::new();
    for (path, h) in &it.jp {
        let fields = voices.fields(h).ok_or_else(|| {
            anyhow!(tr!(
                voices.lang,
                "the manifest has no entry for {h}",
                "manifest 缺少 {h}"
            ))
        })?;
        jp.insert(
            path.clone(),
            audio::Replacement {
                fields,
                data: voices.clip(h)?,
            },
        );
    }
    let audio = audio::Audio::parse(&raw)?.ok_or_else(|| {
        anyhow!(tr!(
            voices.lang,
            "no voices in it (game files changed after the scan?)",
            "沒有語音（遊戲檔案在掃描後被改動？）"
        ))
    })?;
    let (bundle, n) = audio.replace(&jp)?;
    if n < it.jp.len() {
        bail!(tr!(
            voices.lang,
            "only {n} of {} clips were replaced",
            "只換了 {n}/{} 段語音",
            it.jp.len()
        ));
    }
    Ok(bundle)
}

impl Install {
    /// `root` is the folder that holds AssetPackages (…\MabinogiMobile_TW\appdata).
    pub fn open(root: &Path, lang: Lang) -> Result<Install> {
        let ap = root.join("AssetPackages");
        if !exists(&ap.join("index"))? && !exists(&ap.join("index.bak"))? {
            bail!(tr!(
                lang,
                "{} is not a Mabinogi Mobile game folder (AssetPackages\\index not found)",
                "{} 不是瑪奇 Mobile 的遊戲目錄（找不到 AssetPackages\\index）",
                root.display()
            ));
        }
        Ok(Install {
            root: root.to_path_buf(),
            lang,
        })
    }

    /// True if this install's game is running: Windows refuses write access to a running exe.
    pub fn game_running(&self) -> bool {
        let exe = fs::OpenOptions::new()
            .write(true)
            .open(self.root.join(GAME_EXE));
        matches!(exe, Err(e) if e.raw_os_error() == Some(32)) // ERROR_SHARING_VIOLATION
    }

    /// (family, member, name, directory) of every package directory that exists; one that cannot be checked
    /// is an error.
    fn dirs(&self) -> Result<Vec<(usize, usize, &'static str, PathBuf)>> {
        let mut out = Vec::new();
        for (family, members) in FAMILIES.iter().enumerate() {
            for (member, &name) in members.iter().enumerate() {
                let dir = self.root.join(name);
                if exists(&dir)? {
                    out.push((family, member, name, dir));
                }
            }
        }
        Ok(out)
    }

    fn pkgs(&self) -> Result<Vec<Pkg>> {
        let mut out = Vec::new();
        for (family, member, name, dir) in self.dirs()? {
            let live = fs::read(dir.join("index")).with_context(|| {
                tr!(
                    self.lang,
                    "{name}/index is missing (is the launcher updating?)",
                    "{name}/index 不存在（launcher 正在更新？）"
                )
            })?;
            let patched = index::is_patched(&live).with_context(|| format!("{name}/index"))?;
            let orig = if patched {
                let bak = fs::read(dir.join("index.bak")).with_context(|| {
                    tr!(
                        self.lang,
                        "{name}/index.bak is missing; repair the game with the launcher",
                        "{name}/index.bak 不存在，請用 launcher 修復遊戲"
                    )
                })?;
                if index::is_patched(&bak)? {
                    bail!(tr!(self.lang, "{name}/index.bak is not an original index; repair the game with the launcher", "{name}/index.bak 不是原始檔，請用 launcher 修復遊戲"));
                }
                bak
            } else {
                live.clone()
            };
            out.push(Pkg {
                name,
                family,
                member,
                dir,
                live,
                orig,
                patched,
            });
        }
        Ok(out)
    }

    pub fn status(&self) -> Result<Status> {
        let mut st = Status {
            state: State::Original,
            redirected: 0,
            voice: None,
        };
        let mut ours = false;
        let mut voices = Vec::new(); // the voice version of each patched package, None if unknown
        for (_, _, _, dir) in self.dirs()? {
            let path = dir.join("index");
            let live = match fs::read(&path) {
                Ok(live) => live,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    st.state = State::Missing;
                    return Ok(st);
                }
                Err(e) => return Err(e).with_context(|| path.display().to_string()),
            };
            let marker = read_marker(&dir)?;
            ours |= marker.is_some() || !our_blobs(&dir)?.is_empty();
            if !index::is_patched(&live)? {
                continue;
            }
            st.redirected += index::redirected_entries(&live)?;
            let marker = marker.filter(|m| m.index_sha1 == sha1_hex(&live));
            voices.push(marker.map(|m| Voice {
                id: m.voice_id,
                date: m.voice_date,
            }));
        }
        st.state = if !voices.is_empty() {
            State::Patched
        } else if ours {
            State::Reverted
        } else {
            State::Original
        };
        voices.dedup();
        if let [voice] = voices.as_slice() {
            st.voice = voice.clone(); // every patched package has the same version
        }
        Ok(st)
    }

    /// Scan the referenced audio bundles of every package; -> per package, those whose clips differ from JP.
    fn plan(&self, pkgs: &[Pkg], voices: &Voices, progress: Progress) -> Result<Vec<Vec<Item>>> {
        // (pkg, blob) -> referenced slots, from the original indexes
        let mut blobs: BTreeMap<(usize, u16), Vec<u16>> = BTreeMap::new();
        for (pi, p) in pkgs.iter().enumerate() {
            for (b, s) in index::slots(&p.orig)? {
                blobs.entry((pi, b)).or_default().push(s);
            }
        }
        let total = blobs.len() as u64;
        let done = AtomicU64::new(0);
        let scan = |(&(pi, b), slots): (&(usize, u16), &Vec<u16>)| -> Result<(usize, Vec<Item>)> {
            let path = blob_path(&pkgs[pi].dir, b);
            let data = fs::read(&path).with_context(|| path.display().to_string())?;
            let table = blob::table(&mut &data[..]).with_context(|| path.display().to_string())?;
            let mut out = Vec::new();
            for &s in slots {
                // The index names it, so the blob must have it: the index and the blob do not belong together
                // (the launcher is writing one of them).
                let Some(raw) = table
                    .get(s as usize)
                    .and_then(|&(a, z)| data.get(a as usize..z as usize))
                else {
                    bail!(tr!(self.lang, "{}: the index names slot {s}, which the blob does not have (is the launcher updating?)", "{}：index 指向的 slot {s} 不在 blob 裡（launcher 正在更新？）", path.display()));
                };
                let Some(mut a) =
                    audio::Audio::parse(raw).with_context(|| format!("{}#{s}", path.display()))?
                else {
                    continue;
                };
                let tw = a.hashes()?;
                let differs = |(p, tw): (String, String)| {
                    voices
                        .lookup(&a.name, &p)
                        .filter(|jp| *jp != tw)
                        .map(|jp| (p, jp.to_string()))
                };
                let jp: Vec<(String, String)> = tw.into_iter().filter_map(differs).collect();
                if !jp.is_empty() {
                    out.push(Item {
                        blob: b,
                        slot: s,
                        jp,
                    });
                }
            }
            progress(Step::Scan, done.fetch_add(1, Ordering::Relaxed) + 1, total);
            Ok((pi, out))
        };
        let mut items: Vec<Vec<Item>> = pkgs.iter().map(|_| Vec::new()).collect();
        for (pi, found) in blobs.par_iter().map(scan).collect::<Result<Vec<_>>>()? {
            items[pi].extend(found);
        }
        Ok(items)
    }

    /// Rebuild every item into its package's blob `number[family]`, in parallel, each bundle appended
    /// as it is done.
    fn rebuild(
        &self,
        pkgs: &[Pkg],
        items: &[Vec<Item>],
        number: [u16; 2],
        voices: &Voices,
        progress: Progress,
    ) -> Result<Redirects> {
        let total = items.iter().map(Vec::len).sum::<usize>() as u64;
        let done = AtomicU64::new(0);
        let mut redirects = Redirects::default();
        for (p, items) in pkgs
            .iter()
            .zip(items)
            .filter(|(_, items)| !items.is_empty())
        {
            let no = number[p.family];
            let writer = Mutex::new(blob::Writer::create(blob_path(&p.dir, no), items.len())?);
            let one = |it: &Item| -> Result<(Key, Key)> {
                let bundle = rebuild_bundle(p, it, voices)
                    .with_context(|| format!("{}/{:04}.blob#{}", p.name, it.blob, it.slot))?;
                let slot = writer.lock().unwrap().append(&bundle)?;
                progress(
                    Step::Rebuild,
                    done.fetch_add(1, Ordering::Relaxed) + 1,
                    total,
                );
                Ok(((it.blob, it.slot), (no, slot)))
            };
            redirects[p.family][p.member] = items.par_iter().map(one).collect::<Result<_>>()?;
            writer.into_inner().unwrap().finish()?;
        }
        Ok(redirects)
    }

    /// index.bak -> indexes (a family's indexes point into each other's blobs) -> markers -> old blobs.
    /// The new blobs are already in place, so an interruption leaves every index pointing at existing files.
    fn commit(
        &self,
        pkgs: &[Pkg],
        items: &[Vec<Item>],
        number: [u16; 2],
        redirects: &Redirects,
        voices: &Voices,
    ) -> Result<()> {
        let mut new_index = Vec::new();
        for p in pkgs {
            new_index.push(
                index::patch(&p.orig, &redirects[p.family])
                    .with_context(|| format!("{}/index", p.name))?,
            );
        }
        for p in pkgs.iter().filter(|p| !p.patched) {
            write_atomic(&p.dir.join("index.bak"), &p.live)?;
        }
        for (p, (new, changed)) in pkgs.iter().zip(&new_index) {
            if *new != p.live {
                write_atomic(&p.dir.join("index"), new)?;
            }
            if *changed == 0 {
                remove_if_exists(&p.dir.join(MARKER))?;
                continue;
            }
            let latest = &voices.latest;
            let m = Marker {
                voice_id: latest.manifest_sha1.clone(),
                voice_date: latest.date.clone(),
                index_sha1: sha1_hex(new),
            };
            write_atomic(&p.dir.join(MARKER), &serde_json::to_vec_pretty(&m)?)?;
        }
        for (p, items) in pkgs.iter().zip(items) {
            for (no, path) in our_blobs(&p.dir)? {
                if items.is_empty() || no != number[p.family] {
                    fs::remove_file(&path).with_context(|| path.display().to_string())?;
                }
            }
        }
        Ok(())
    }

    pub fn apply(&self, voices: &Voices, progress: Progress) -> Result<Applied> {
        if self.game_running() {
            bail!(tr!(self.lang, "Close the game first", "請先關閉遊戲"));
        }
        let pkgs = self.pkgs()?;
        let items = self.plan(&pkgs, voices, progress)?;
        let need: HashSet<String> = items
            .iter()
            .flatten()
            .flat_map(|i| i.jp.iter().map(|(_, h)| h.clone()))
            .collect();
        voices.fetch(&need, &|d, t| progress(Step::Download, d, t))?;
        // Before any game file changes: a cache that cannot be cleaned stops the apply instead of failing after it.
        voices.prune_cache()?;
        let number = [spare_blob(&pkgs, 0)?, spare_blob(&pkgs, 1)?];
        let redirects = self.rebuild(&pkgs, &items, number, voices, progress)?;
        progress(Step::Commit, 0, 1);
        self.commit(&pkgs, &items, number, &redirects, voices)?;
        Ok(Applied {
            bundles: items.iter().map(Vec::len).sum(),
            clips: need.len(),
        })
    }

    pub fn restore(&self) -> Result<()> {
        if self.game_running() {
            bail!(tr!(self.lang, "Close the game first", "請先關閉遊戲"));
        }
        for p in self.pkgs()? {
            if p.patched {
                write_atomic(&p.dir.join("index"), &p.orig)?;
            }
            for (_, path) in our_blobs(&p.dir)? {
                fs::remove_file(&path).with_context(|| path.display().to_string())?;
            }
            remove_if_exists(&p.dir.join(MARKER))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mmvp_shared::index::INDEX_MAGIC;
    use mmvp_shared::site::{
        Clip, Latest, Manifest, Pack, Packs, LATEST, MANIFEST, PACKS, VERSION,
    };

    /// A fresh directory under this build's OUT_DIR, not the system temp dir.
    fn dir(name: &str) -> PathBuf {
        let d = Path::new(env!("OUT_DIR")).join("tests").join(name);
        if d.exists() {
            fs::remove_dir_all(&d).unwrap();
        }
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// A voice site with no clips, read from a local directory.
    fn no_voices(root: &Path) -> Voices {
        voices_with(root, &[])
    }

    /// A voice site of `clips`, all in one pack, read from a local directory.
    fn voices_with(root: &Path, clips: &[&[u8]]) -> Voices {
        let site = root.join("site");
        fs::create_dir_all(site.join("packs")).unwrap();
        let mut pack = Vec::new();
        let mut in_pack = Vec::new();
        for c in clips {
            in_pack.push((sha1_hex(c), pack.len() as u64));
            pack.extend_from_slice(c);
        }
        let mut packs = std::collections::BTreeMap::new();
        if !clips.is_empty() {
            fs::write(site.join("packs").join(sha1_hex(&pack)), &pack).unwrap();
            packs.insert(
                sha1_hex(&pack),
                Pack {
                    bundle: "x/a.bundle".into(),
                    size: pack.len() as u64,
                    clips: in_pack,
                },
            );
        }
        let manifest = Manifest {
            version: VERSION,
            clips: clips
                .iter()
                .map(|c| {
                    (
                        sha1_hex(c),
                        Clip {
                            size: c.len() as u64,
                            fields: Default::default(),
                        },
                    )
                })
                .collect(),
            default: Default::default(),
            bundles: Default::default(),
        };
        let raw = serde_json::to_vec(&manifest).unwrap();
        let sha1 = sha1_hex(&raw);
        let latest = Latest {
            version: VERSION,
            date: "2026-01-01".into(),
            manifest_sha1: sha1.clone(),
            clips: 0,
            bytes: 0,
        };
        fs::write(site.join(MANIFEST), raw).unwrap();
        fs::write(site.join(LATEST), serde_json::to_vec(&latest).unwrap()).unwrap();
        fs::write(
            site.join(PACKS),
            serde_json::to_vec(&Packs {
                manifest_sha1: sha1,
                packs: packs.into_iter().collect(),
            })
            .unwrap(),
        )
        .unwrap();
        Voices::open(
            super::super::Source::new(&site.display().to_string()),
            &root.join("cache"),
            Lang::default(),
        )
        .unwrap()
    }

    /// An index whose one asset entry names (blob, slot), and nothing else.
    fn index_naming(blob: u16, slot: u16) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend(INDEX_MAGIC.to_le_bytes());
        b.extend(1u32.to_le_bytes());
        b.extend(blob.to_le_bytes());
        b.extend(slot.to_le_bytes());
        b.extend(0u32.to_le_bytes());
        b.extend(1u32.to_le_bytes());
        b.extend([0u8; 4]);
        b
    }

    #[test]
    fn only_a_missing_file_is_forgiven() {
        let d = dir("remove");
        remove_if_exists(&d.join("none")).unwrap();
        fs::write(d.join("f"), b"x").unwrap();
        remove_if_exists(&d.join("f")).unwrap();
        assert!(!d.join("f").exists());
        fs::create_dir(d.join("sub")).unwrap();
        assert!(remove_if_exists(&d.join("sub")).is_err()); // not a file: the failure is returned
    }

    #[test]
    fn a_marker_that_cannot_be_parsed_is_an_error() {
        let d = dir("marker");
        assert!(read_marker(&d).unwrap().is_none());
        fs::write(d.join(MARKER), b"{").unwrap();
        assert!(read_marker(&d).is_err());
        let m = Marker {
            voice_id: "a".into(),
            voice_date: "b".into(),
            index_sha1: "c".into(),
        };
        fs::write(d.join(MARKER), serde_json::to_vec(&m).unwrap()).unwrap();
        assert_eq!(read_marker(&d).unwrap().unwrap().voice_id, "a");
    }

    #[test]
    fn our_blobs_of_an_unlistable_dir_is_an_error() {
        let d = dir("ours");
        assert!(our_blobs(&d.join("none")).is_err());
        for f in ["0001.blob", "9876.blob", "9877.blob", "index"] {
            fs::write(d.join(f), b"").unwrap();
        }
        let mut found: Vec<u16> = our_blobs(&d).unwrap().into_iter().map(|(b, _)| b).collect();
        found.sort();
        assert_eq!(found, [9876, 9877]);
    }

    #[test]
    fn status_says_missing_only_for_a_missing_index() {
        let root = dir("status");
        let ap = root.join("AssetPackages");
        fs::create_dir_all(&ap).unwrap();
        fs::write(ap.join("index.bak"), b"").unwrap();
        let install = Install::open(&root, Lang::default()).unwrap();
        assert!(matches!(install.status().unwrap().state, State::Missing));
        fs::create_dir(ap.join("index")).unwrap(); // exists but cannot be read as a file
        assert!(install.status().is_err());
    }

    #[test]
    fn status_fails_on_a_broken_marker() {
        let root = dir("status-marker");
        let ap = root.join("AssetPackages");
        fs::create_dir_all(&ap).unwrap();
        fs::write(ap.join("index"), index_naming(1, 0)).unwrap();
        fs::write(ap.join(MARKER), b"not json").unwrap();
        let install = Install::open(&root, Lang::default()).unwrap();
        assert!(install.status().is_err());
        fs::remove_file(ap.join(MARKER)).unwrap();
        assert!(matches!(install.status().unwrap().state, State::Original));
    }

    #[test]
    fn a_slot_the_blob_lacks_stops_the_plan() {
        let root = dir("plan");
        let ap = root.join("AssetPackages");
        fs::create_dir_all(&ap).unwrap();
        let mut w = blob::Writer::create(blob_path(&ap, 1), 2).unwrap();
        w.append(b"a").unwrap();
        w.append(b"b").unwrap();
        w.finish().unwrap();
        let orig = index_naming(1, 5); // the blob has slots 0 and 1 only
        fs::write(ap.join("index"), &orig).unwrap();
        let pkg = Pkg {
            name: "AssetPackages",
            family: 0,
            member: 0,
            dir: ap,
            live: orig.clone(),
            orig,
            patched: false,
        };
        let install = Install::open(&root, Lang::default()).unwrap();
        let e = install
            .plan(&[pkg], &no_voices(&root), &|_, _, _| {})
            .err()
            .expect("slot 5 is not in the blob");
        assert!(format!("{e:#}").contains("slot 5"), "{e:#}");
    }

    #[test]
    fn no_cache_yet_is_nothing_to_prune() {
        let root = dir("prune");
        let voices = no_voices(&root);
        voices.prune_cache().unwrap();
        fs::create_dir_all(root.join("cache").join("clips")).unwrap();
        fs::write(root.join("cache").join("clips").join("old"), b"x").unwrap();
        voices.prune_cache().unwrap();
        assert!(!root.join("cache").join("clips").join("old").exists());
    }

    /// An apply whose cache cannot be cleaned stops before any game file changes.
    #[test]
    fn a_cache_that_cannot_be_pruned_stops_the_apply() {
        let root = dir("apply-prune");
        let ap = root.join("AssetPackages");
        fs::create_dir_all(&ap).unwrap();
        let mut orig = Vec::new();
        orig.extend(INDEX_MAGIC.to_le_bytes());
        for n in [0u32, 0, 0] {
            orig.extend(n.to_le_bytes());
        }
        fs::write(ap.join("index"), &orig).unwrap();
        let voices = no_voices(&root);
        // An entry of the cache that is not a clip and cannot be deleted as one.
        fs::create_dir_all(root.join("cache").join("clips").join("not-a-clip")).unwrap();
        let install = Install::open(&root, Lang::default()).unwrap();
        let Err(e) = install.apply(&voices, &|_, _, _| {}) else {
            panic!("the cache cannot be pruned");
        };
        assert!(format!("{e:#}").contains("not-a-clip"), "{e:#}");
        assert_eq!(fs::read(ap.join("index")).unwrap(), orig);
        let names: Vec<_> = fs::read_dir(&ap)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["index"], "nothing written next to the index");
    }

    #[test]
    fn a_folder_without_an_index_is_not_a_game_folder() {
        let root = dir("open");
        assert!(Install::open(&root, Lang::default()).is_err());
        fs::create_dir_all(root.join("AssetPackages")).unwrap();
        fs::write(root.join("AssetPackages").join("index.bak"), b"").unwrap();
        assert!(Install::open(&root, Lang::default()).is_ok());
    }

    /// Fetching downloads the clips not cached yet, and only those: a cached clip needs no pack.
    #[test]
    fn only_clips_not_cached_are_fetched() {
        let root = dir("fetch");
        let clip: &[u8] = b"voice";
        let voices = voices_with(&root, &[clip]);
        let need: HashSet<String> = [sha1_hex(clip)].into();
        voices.fetch(&need, &|_, _| {}).unwrap();
        assert_eq!(voices.clip(&sha1_hex(clip)).unwrap(), clip);
        // Cached now: with the pack gone from the site, fetching again still succeeds.
        let packs = root.join("site").join("packs");
        fs::remove_dir_all(&packs).unwrap();
        voices.fetch(&need, &|_, _| {}).unwrap();
        // Not cached and no pack to fetch it from: an error, not a clip taken as there.
        fs::remove_dir_all(root.join("cache").join("clips")).unwrap();
        assert!(voices.fetch(&need, &|_, _| {}).is_err());
    }

    /// The harness's synthetic client (`mmvp_shared::testkit`) is a game folder `Install` opens, and an
    /// original one. This is the check that the fixture is a client the installer can read.
    #[test]
    fn a_synthetic_client_is_an_original_install() {
        use mmvp_shared::testkit::{self, Package};
        let root = dir("synthetic-client");
        testkit::write_client(
            &root,
            &[Package {
                dir: FAMILIES[0][0],
                blobs: vec![(1, vec![testkit::bundle_without_audio()])],
                index: testkit::index(&[(1, 0)], &[]),
            }],
        )
        .unwrap();
        let install = Install::open(&root, Lang::default()).unwrap();
        assert!(matches!(install.status().unwrap().state, State::Original));
    }
}
