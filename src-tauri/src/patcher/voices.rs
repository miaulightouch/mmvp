//! JP voices from the voice site: the pointer, the manifest, the packs and the local clip cache
//! (docs/spec/voices.md, V1 and V2).
use super::install::{exists, remove_if_exists};
use crate::i18n::Lang;
use crate::net;
use anyhow::{bail, Context, Result};
use mmvp_shared::sha1_hex;
use mmvp_shared::site::{Latest, Manifest, Packs, LATEST, MANIFEST, PACKS, VERSION};
use rayon::prelude::*;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// Where the voice site is: an `http(s)` URL or a local directory.
#[derive(Clone, Debug)]
pub struct Source(String);

impl Source {
    /// The source named `s`, without the `/` at its end.
    pub fn new(s: &str) -> Source {
        Source(s.trim_end_matches('/').to_string())
    }

    /// The file `rel` of the site.
    fn get(&self, rel: &str) -> Result<Vec<u8>> {
        let base = &self.0;
        if base.starts_with("http://") || base.starts_with("https://") {
            net::get(&format!("{base}/{rel}"), &|_, _| {})
        } else {
            fs::read(Path::new(base).join(rel)).with_context(|| format!("{base}/{rel}"))
        }
    }

    /// The pointer to the newest voices.
    pub fn latest(&self, lang: Lang) -> Result<Latest> {
        let raw = self.get(LATEST)?;
        let value: Value = serde_json::from_slice(&raw).context(LATEST)?;
        if value.get("version").and_then(Value::as_u64) != Some(u64::from(VERSION)) {
            let v = value.get("version").unwrap_or(&Value::Null);
            bail!(tr!(
                lang,
                "Voice source format {} is not supported; update the program",
                "語音來源格式不符（{}），請更新程式",
                v
            ));
        }
        serde_json::from_value::<Latest>(value).context(LATEST)
    }
}

/// One version of the voices of a source, and the cache its clips are kept in.
pub struct Voices {
    source: Source,
    /// The voice version.
    pub latest: Latest,
    manifest: Manifest,
    packs: Packs,
    cache: PathBuf,
    pub(crate) lang: Lang,
}

impl Voices {
    /// Reads the pointer, the manifest and the pack index of `source` and checks that they belong together.
    /// Nothing is created on disk; the clips of this source are cached in `cache/clips`.
    pub fn open(source: Source, cache: &Path, lang: Lang) -> Result<Voices> {
        let latest = source.latest(lang)?;
        let raw = source.get(MANIFEST)?;
        if sha1_hex(&raw) != latest.manifest_sha1 {
            bail!(tr!(
                lang,
                "manifest.json does not match latest.json (voices being updated? try again later)",
                "manifest.json 與 latest.json 不符（語音正在更新？請稍後再試）"
            ));
        }
        let manifest = serde_json::from_slice::<Manifest>(&raw).context(MANIFEST)?;
        let packs = serde_json::from_slice::<Packs>(&source.get(PACKS)?).context(PACKS)?;
        if packs.manifest_sha1 != latest.manifest_sha1 {
            bail!(tr!(
                lang,
                "packs.json does not match latest.json (voices being updated? try again later)",
                "packs.json 與 latest.json 不符（語音正在更新？請稍後再試）"
            ));
        }
        Ok(Voices {
            source,
            latest,
            manifest,
            packs,
            cache: cache.join("clips"),
            lang,
        })
    }

    /// The sha1 of the clip at `path` as seen from `bundle`.
    pub fn lookup(&self, bundle: &str, path: &str) -> Option<&str> {
        self.manifest.lookup(bundle, path)
    }

    /// The AudioClip format fields of the clip `sha1`.
    pub fn fields(&self, sha1: &str) -> Option<&Map<String, Value>> {
        self.manifest.clips.get(sha1).map(|c| &c.fields)
    }

    /// Puts the clips `need` into the cache: downloads, checks and unpacks the packs that hold the ones not cached yet.
    /// `progress(done, total)` is called once for each pack, with the bytes of the packs downloaded so far and the
    /// bytes of all the packs to download.
    pub fn fetch(
        &self,
        need: &HashSet<String>,
        progress: &(dyn Fn(u64, u64) + Sync),
    ) -> Result<()> {
        let lang = self.lang;
        fs::create_dir_all(&self.cache)?;
        let mut missing: HashSet<&str> = HashSet::new();
        for h in need {
            if !exists(&self.cache.join(h))? {
                missing.insert(h);
            }
        }
        let chosen: Vec<_> = self
            .packs
            .packs
            .iter()
            .filter(|(_, p)| p.clips.iter().any(|(h, _)| missing.contains(h.as_str())))
            .collect();
        let packed: HashSet<&str> = chosen
            .iter()
            .flat_map(|(_, p)| p.clips.iter().map(|(h, _)| h.as_str()))
            .collect();
        if let Some(h) = missing.iter().filter(|h| !packed.contains(*h)).min() {
            bail!(tr!(
                lang,
                "voice {h} is in no pack",
                "語音 {h} 不在任何 pack 裡"
            ));
        }
        if chosen.is_empty() {
            return Ok(());
        }
        let total = chosen
            .iter()
            .fold(0u64, |t, (_, p)| t.saturating_add(p.size));
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(net::PARALLEL)
            .build()?;
        // The same clip can be in several packs; its `.part` file must not be written by two threads at once.
        let writing = Mutex::new(());
        let done = Mutex::new(0u64);
        pool.install(|| {
            chosen.par_iter().try_for_each(|(ph, pack)| -> Result<()> {
                let data = self.source.get(&format!("packs/{ph}"))?;
                if sha1_hex(&data) != **ph {
                    bail!(tr!(
                        lang,
                        "pack {ph}: incomplete download",
                        "pack {ph} 下載不完整"
                    ));
                }
                for (h, off) in &pack.clips {
                    let size = self
                        .manifest
                        .clips
                        .get(h)
                        .map_or(0, |c| usize::try_from(c.size).unwrap_or(usize::MAX));
                    let slice = usize::try_from(*off)
                        .ok()
                        .and_then(|o| data.get(o..o.checked_add(size)?))
                        .filter(|s| sha1_hex(s) == *h);
                    let Some(slice) = slice else {
                        bail!(tr!(
                            lang,
                            "pack {ph} does not match the manifest",
                            "pack {ph} 與 manifest 不符"
                        ));
                    };
                    let _w = writing.lock().unwrap_or_else(PoisonError::into_inner);
                    let dest = self.cache.join(h);
                    let part = dest.with_extension("part");
                    fs::write(&part, slice)?;
                    fs::rename(&part, &dest)?;
                }
                let mut done = done.lock().unwrap_or_else(PoisonError::into_inner);
                *done += data.len() as u64;
                progress(*done, total);
                Ok(())
            })
        })
    }

    /// The bytes of the cached clip `sha1`; a damaged one is deleted and is an error.
    pub fn clip(&self, sha1: &str) -> Result<Vec<u8>> {
        let lang = self.lang;
        let data = fs::read(self.cache.join(sha1)).with_context(|| {
            tr!(
                lang,
                "voice {sha1} is not in the cache",
                "語音 {sha1} 不在快取"
            )
        })?;
        if sha1_hex(&data) != sha1 {
            remove_if_exists(&self.cache.join(sha1))?;
            bail!(tr!(
                lang,
                "cached voice {sha1} is damaged; apply again",
                "快取的語音 {sha1} 損壞，請重新套用"
            ));
        }
        Ok(data)
    }

    /// Deletes the cached files the manifest does not list.
    pub fn prune_cache(&self) -> Result<()> {
        let entries = match fs::read_dir(&self.cache) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e).with_context(|| self.cache.display().to_string()),
        };
        for entry in entries {
            let entry = entry.with_context(|| self.cache.display().to_string())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !self.manifest.clips.contains_key(&name) {
                remove_if_exists(&entry.path())?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::tests::{serve, serve_dir, Reply};
    use mmvp_shared::site::{Clip, Pack};
    use std::collections::BTreeMap;

    const ZH: Lang = Lang { zh: true };
    const EN: Lang = Lang { zh: false };

    /// A fresh directory under this build's OUT_DIR.
    fn dir(name: &str) -> PathBuf {
        let d = Path::new(env!("OUT_DIR"))
            .join("tests")
            .join(format!("voices_{name}"));
        if d.exists() {
            fs::remove_dir_all(&d).unwrap();
        }
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn err<T>(r: Result<T>) -> anyhow::Error {
        match r {
            Ok(_) => panic!("expected an error"),
            Err(e) => e,
        }
    }

    /// A voice site in memory.
    struct Site {
        manifest: Manifest,
        packs: Packs,
        /// pack sha1 to its bytes
        files: BTreeMap<String, Vec<u8>>,
        /// pack sha1 in creation order
        order: Vec<String>,
        /// the clips of each pack, in order
        clips: Vec<Vec<Vec<u8>>>,
    }

    impl Site {
        /// One pack for each element of `packs`, each holding the given clips.
        fn new(packs: &[&[&[u8]]]) -> Site {
            let mut manifest = Manifest {
                version: VERSION,
                clips: BTreeMap::new(),
                default: BTreeMap::new(),
                bundles: BTreeMap::new(),
            };
            let mut list = BTreeMap::new();
            let mut files = BTreeMap::new();
            let mut order = Vec::new();
            let mut all = Vec::new();
            for (i, clips) in packs.iter().enumerate() {
                let mut bytes = Vec::new();
                let mut in_pack = Vec::new();
                for (j, c) in clips.iter().enumerate() {
                    let h = sha1_hex(c);
                    in_pack.push((h.clone(), bytes.len() as u64));
                    bytes.extend_from_slice(c);
                    let mut fields = Map::new();
                    fields.insert("m_Length".into(), Value::from(1.5));
                    manifest.clips.insert(
                        h.clone(),
                        Clip {
                            size: c.len() as u64,
                            fields,
                        },
                    );
                    manifest.default.insert(format!("p/{i}/{j}"), h);
                }
                if let Some((h, _)) = in_pack.first() {
                    manifest
                        .bundles
                        .entry(format!("b{i}"))
                        .or_default()
                        .insert("own".into(), h.clone());
                }
                let ph = sha1_hex(&bytes);
                list.insert(
                    ph.clone(),
                    Pack {
                        bundle: format!("b{i}"),
                        size: bytes.len() as u64,
                        clips: in_pack,
                    },
                );
                files.insert(ph.clone(), bytes);
                order.push(ph);
                all.push(clips.iter().map(|c| c.to_vec()).collect());
            }
            Site {
                manifest,
                packs: Packs {
                    manifest_sha1: String::new(),
                    packs: list,
                },
                files,
                order,
                clips: all,
            }
        }

        fn raw_manifest(&self) -> Vec<u8> {
            serde_json::to_vec(&self.manifest).unwrap()
        }

        /// Writes the site into `d/site`; `packs.json` belongs to the manifest unless set otherwise.
        fn write(&mut self, d: &Path) -> PathBuf {
            let site = d.join("site");
            fs::create_dir_all(site.join("packs")).unwrap();
            let raw = self.raw_manifest();
            let sha = sha1_hex(&raw);
            if self.packs.manifest_sha1.is_empty() {
                self.packs.manifest_sha1 = sha.clone();
            }
            let latest = Latest {
                version: VERSION,
                date: "2026-01-01".into(),
                manifest_sha1: sha,
                clips: self.manifest.clips.len(),
                bytes: 0,
            };
            fs::write(site.join(LATEST), serde_json::to_vec(&latest).unwrap()).unwrap();
            fs::write(site.join(MANIFEST), raw).unwrap();
            fs::write(site.join(PACKS), serde_json::to_vec(&self.packs).unwrap()).unwrap();
            for (ph, bytes) in &self.files {
                fs::write(site.join("packs").join(ph), bytes).unwrap();
            }
            site
        }
    }

    fn open_at(site: &Path, d: &Path, lang: Lang) -> Result<Voices> {
        Voices::open(
            Source::new(&site.display().to_string()),
            &d.join("cache"),
            lang,
        )
    }

    /// A site of three packs, written and opened from a local directory.
    fn three(name: &str) -> (PathBuf, Site, Voices) {
        let d = dir(name);
        let mut s = Site::new(&[
            &[b"a-one-aaaa", b"a-two-bbbbbb"],
            &[b"b-one-cccccccc"],
            &[b"c-one-d", b"c-two-ee", b"c-three-fff"],
        ]);
        let site = s.write(&d);
        let v = open_at(&site, &d, EN).unwrap();
        (d, s, v)
    }

    fn need(items: &[&[u8]]) -> HashSet<String> {
        items.iter().map(|c| sha1_hex(c)).collect()
    }

    fn cache_names(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = match fs::read_dir(d.join("cache").join("clips")) {
            Ok(r) => r
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect(),
            Err(_) => vec![],
        };
        v.sort();
        v
    }

    fn noprog(_: u64, _: u64) {}

    // ---- V1: Source ----

    #[test]
    fn new_removes_all_trailing_slashes_and_only_those() {
        assert_eq!(format!("{:?}", Source::new("a/b///")), r#"Source("a/b")"#);
        assert_eq!(
            format!("{:?}", Source::new("http://x//")),
            r#"Source("http://x")"#
        );
        assert_eq!(format!("{:?}", Source::new("/")), r#"Source("")"#);
        assert_eq!(format!("{:?}", Source::new("")), r#"Source("")"#);
        assert_eq!(format!("{:?}", Source::new("/a//b")), r#"Source("/a//b")"#);
        let s = Source::new("x/");
        assert_eq!(format!("{:?}", s.clone()), format!("{s:?}"));
    }

    #[test]
    fn latest_is_read_from_a_directory() {
        let d = dir("latest_ok");
        let site = Site::new(&[&[b"x"]]).write(&d);
        let l = Source::new(&site.display().to_string()).latest(EN).unwrap();
        assert_eq!(l.version, VERSION);
        assert_eq!(l.date, "2026-01-01");
        assert_eq!(l.clips, 1);
    }

    #[test]
    fn a_local_read_error_has_the_path_as_context() {
        let d = dir("latest_missing");
        let base = format!("{}/", d.display());
        let e = err(Source::new(&base).latest(EN));
        let want = format!("{}/latest.json", d.display());
        assert_eq!(e.to_string(), want);
        assert!(format!("{e:#}").starts_with(&format!("{want}: ")));
        assert!(format!("{e:#}").len() > want.len() + 2);
    }

    #[test]
    fn latest_that_is_not_json_has_the_context_latest_json() {
        let d = dir("latest_bad");
        fs::write(d.join("latest.json"), b"nope").unwrap();
        let e = err(Source::new(&d.display().to_string()).latest(EN));
        assert_eq!(e.to_string(), "latest.json");
        assert!(format!("{e:#}").starts_with("latest.json: "));
    }

    #[test]
    fn latest_version_must_be_the_unsigned_integer_4() {
        let d = dir("latest_version");
        let src = Source::new(&d.display().to_string());
        let cases = [
            (r#"{"version":5}"#, "5"),
            (r#"{"version":3}"#, "3"),
            (r#"{"version":"4"}"#, r#""4""#),
            (r#"{"version":4.0}"#, "4.0"),
            (r#"{"version":-1}"#, "-1"),
            (r#"{"version":true}"#, "true"),
            (r#"{"version":null}"#, "null"),
            (r#"{"version":[4]}"#, "[4]"),
            (r#"{}"#, "null"),
            (r#"{"date":"x"}"#, "null"),
            (r#"[4]"#, "null"),
            (r#"4"#, "null"),
            (r#""version""#, "null"),
        ];
        for (text, shown) in cases {
            fs::write(d.join("latest.json"), text).unwrap();
            assert_eq!(
                err(src.latest(EN)).to_string(),
                format!("Voice source format {shown} is not supported; update the program"),
                "{text}"
            );
            assert_eq!(
                err(src.latest(ZH)).to_string(),
                format!("語音來源格式不符（{shown}），請更新程式"),
                "{text}"
            );
        }
    }

    #[test]
    fn latest_of_the_right_version_but_wrong_shape_has_the_context() {
        let d = dir("latest_shape");
        let src = Source::new(&d.display().to_string());
        for text in [
            r#"{"version":4}"#,
            r#"{"version":4,"date":"d","manifest_sha1":"m","clips":-1,"bytes":0}"#,
            r#"{"version":4,"date":"d","manifest_sha1":"m","clips":1}"#,
        ] {
            fs::write(d.join("latest.json"), text).unwrap();
            let e = err(src.latest(EN));
            assert_eq!(e.to_string(), "latest.json", "{text}");
            assert!(format!("{e:#}").starts_with("latest.json: "));
        }
    }

    #[test]
    fn latest_ignores_unknown_members() {
        let d = dir("latest_extra");
        fs::write(
            d.join("latest.json"),
            r#"{"extra":[1],"version":4,"date":"d","manifest_sha1":"m","clips":1,"bytes":2}"#,
        )
        .unwrap();
        let l = Source::new(&d.display().to_string()).latest(EN).unwrap();
        assert_eq!((l.manifest_sha1.as_str(), l.bytes), ("m", 2));
    }

    // ---- V2: open ----

    #[test]
    fn open_creates_nothing_on_disk() {
        let d = dir("open_nothing");
        let site = Site::new(&[&[b"x"]]).write(&d);
        let before = fs::read_dir(&d).unwrap().count();
        let v = open_at(&site, &d, EN).unwrap();
        assert_eq!(fs::read_dir(&d).unwrap().count(), before);
        assert!(!d.join("cache").exists());
        assert_eq!(
            v.latest.manifest_sha1,
            sha1_hex(&Site::new(&[&[b"x"]]).raw_manifest())
        );
        assert_eq!(v.lang, EN);
    }

    #[test]
    fn open_checks_latest_first() {
        let d = dir("open_order_latest");
        let site = d.join("site");
        fs::create_dir_all(&site).unwrap();
        fs::write(site.join("latest.json"), r#"{"version":9}"#).unwrap();
        // no manifest.json, no packs.json: the format error comes first
        let e = err(open_at(&site, &d, EN));
        assert!(e.to_string().starts_with("Voice source format 9"), "{e}");
        let e = err(open_at(&site, &d, ZH));
        assert!(e.to_string().starts_with("語音來源格式不符（9）"), "{e}");
    }

    #[test]
    fn open_reads_the_manifest_second_and_a_missing_one_has_the_path() {
        let d = dir("open_no_manifest");
        let site = Site::new(&[&[b"x"]]).write(&d);
        fs::remove_file(site.join("manifest.json")).unwrap();
        let e = err(open_at(&site, &d, EN));
        assert_eq!(e.to_string(), format!("{}/manifest.json", site.display()));
    }

    #[test]
    fn open_compares_the_manifest_hash_before_parsing_it() {
        let d = dir("open_manifest_hash");
        let site = Site::new(&[&[b"x"]]).write(&d);
        // not JSON at all, and not what latest.json names: the mismatch is reported, not the parse error
        fs::write(site.join("manifest.json"), b"garbage").unwrap();
        fs::remove_file(site.join("packs.json")).unwrap();
        assert_eq!(
            err(open_at(&site, &d, EN)).to_string(),
            "manifest.json does not match latest.json (voices being updated? try again later)"
        );
        assert_eq!(
            err(open_at(&site, &d, ZH)).to_string(),
            "manifest.json 與 latest.json 不符（語音正在更新？請稍後再試）"
        );
    }

    #[test]
    fn open_parses_the_manifest_before_reading_packs() {
        let d = dir("open_manifest_parse");
        let site = Site::new(&[&[b"x"]]).write(&d);
        let raw = b"not a manifest";
        fs::write(site.join("manifest.json"), raw).unwrap();
        let latest = Latest {
            version: VERSION,
            date: "d".into(),
            manifest_sha1: sha1_hex(raw),
            clips: 0,
            bytes: 0,
        };
        fs::write(
            site.join("latest.json"),
            serde_json::to_vec(&latest).unwrap(),
        )
        .unwrap();
        fs::remove_file(site.join("packs.json")).unwrap();
        let e = err(open_at(&site, &d, EN));
        assert_eq!(e.to_string(), "manifest.json");
        assert!(format!("{e:#}").starts_with("manifest.json: "));
    }

    #[test]
    fn open_packs_json_read_and_parse_errors() {
        let d = dir("open_packs");
        let site = Site::new(&[&[b"x"]]).write(&d);
        fs::write(site.join("packs.json"), b"[]").unwrap();
        let e = err(open_at(&site, &d, EN));
        assert_eq!(e.to_string(), "packs.json");
        assert!(format!("{e:#}").starts_with("packs.json: "));
        fs::remove_file(site.join("packs.json")).unwrap();
        let e = err(open_at(&site, &d, EN));
        assert_eq!(e.to_string(), format!("{}/packs.json", site.display()));
    }

    #[test]
    fn open_packs_of_another_manifest() {
        let d = dir("open_packs_hash");
        let mut s = Site::new(&[&[b"x"]]);
        s.packs.manifest_sha1 = "0".repeat(40);
        let site = s.write(&d);
        assert_eq!(
            err(open_at(&site, &d, EN)).to_string(),
            "packs.json does not match latest.json (voices being updated? try again later)"
        );
        assert_eq!(
            err(open_at(&site, &d, ZH)).to_string(),
            "packs.json 與 latest.json 不符（語音正在更新？請稍後再試）"
        );
    }

    #[test]
    fn lookup_and_fields() {
        let (_d, s, v) = three("lookup");
        let h = sha1_hex(b"a-two-bbbbbb");
        assert_eq!(
            v.lookup("b0", "own"),
            Some(sha1_hex(b"a-one-aaaa").as_str())
        );
        // a bundle without the path, and an unknown bundle, fall back to the default
        assert_eq!(v.lookup("b0", "p/0/1"), Some(h.as_str()));
        assert_eq!(v.lookup("zz", "p/0/1"), Some(h.as_str()));
        assert_eq!(v.lookup("b0", "nowhere"), None);
        let f = v.fields(&h).unwrap();
        assert_eq!(f["m_Length"], 1.5);
        assert!(v.fields("unknown").is_none());
        assert_eq!(s.clips.len(), 3);
    }

    // ---- V2: fetch ----

    #[test]
    fn fetch_creates_the_cache_directory_even_when_nothing_is_needed() {
        let (d, _s, v) = three("fetch_empty");
        assert!(!d.join("cache").exists());
        let calls = Mutex::new(0);
        v.fetch(&HashSet::new(), &|_, _| *calls.lock().unwrap() += 1)
            .unwrap();
        assert!(d.join("cache").join("clips").is_dir());
        assert_eq!(*calls.lock().unwrap(), 0);
    }

    #[test]
    fn fetch_puts_all_the_clips_of_the_pack_in_the_cache() {
        let (d, _s, v) = three("fetch_pack");
        v.fetch(&need(&[b"c-two-ee"]), &noprog).unwrap();
        let mut want: Vec<String> = [&b"c-one-d"[..], b"c-two-ee", b"c-three-fff"]
            .iter()
            .map(|c| sha1_hex(c))
            .collect();
        want.sort();
        // exactly the pack's clips: no other pack, no `.part` file left
        assert_eq!(cache_names(&d), want);
        assert_eq!(v.clip(&sha1_hex(b"c-one-d")).unwrap(), b"c-one-d");
        assert_eq!(v.clip(&sha1_hex(b"c-three-fff")).unwrap(), b"c-three-fff");
    }

    #[test]
    fn fetch_does_not_touch_the_site_for_clips_already_cached() {
        let (d, _s, v) = three("fetch_cached");
        v.fetch(&need(&[b"b-one-cccccccc"]), &noprog).unwrap();
        fs::remove_dir_all(d.join("site").join("packs")).unwrap();
        let calls = Mutex::new(0);
        v.fetch(&need(&[b"b-one-cccccccc"]), &|_, _| {
            *calls.lock().unwrap() += 1
        })
        .unwrap();
        assert_eq!(*calls.lock().unwrap(), 0);
    }

    #[test]
    fn fetch_takes_only_the_packs_with_a_missing_clip() {
        let (d, s, v) = three("fetch_only");
        // the other two packs are gone from the site; they must not be asked for
        for ph in [&s.order[1], &s.order[2]] {
            fs::remove_file(d.join("site").join("packs").join(ph)).unwrap();
        }
        let calls = Mutex::new(Vec::new());
        v.fetch(&need(&[b"a-one-aaaa"]), &|done, total| {
            calls.lock().unwrap().push((done, total))
        })
        .unwrap();
        let size = s.files[&s.order[0]].len() as u64;
        assert_eq!(calls.into_inner().unwrap(), vec![(size, size)]);
        assert_eq!(cache_names(&d).len(), 2);
    }

    #[test]
    fn fetch_progress_is_once_per_pack_with_a_running_total_of_downloaded_bytes() {
        let d = dir("fetch_progress");
        let mut s = Site::new(&[&[b"a-aaaa"], &[b"b-bbbbbbbb"], &[b"c-cc"]]);
        // `total` is what packs.json declares, `done` what was downloaded
        for p in s.packs.packs.values_mut() {
            p.size += 1000;
        }
        let site = s.write(&d);
        let v = open_at(&site, &d, EN).unwrap();
        let calls = Mutex::new(Vec::new());
        v.fetch(
            &need(&[b"a-aaaa", b"b-bbbbbbbb", b"c-cc"]),
            &|done, total| calls.lock().unwrap().push((done, total)),
        )
        .unwrap();
        let calls = calls.into_inner().unwrap();
        let actual: u64 = s.files.values().map(|f| f.len() as u64).sum();
        assert_eq!(calls.len(), 3);
        assert!(calls.iter().all(|c| c.1 == actual + 3000));
        assert!(calls.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(calls.last().unwrap().0, actual);
    }

    #[test]
    fn fetch_a_voice_in_no_pack_is_an_error_before_any_download() {
        let (d, _s, v) = three("fetch_no_pack");
        let mut n = need(&[b"a-one-aaaa"]);
        n.insert("deadbeef".to_string());
        assert_eq!(
            err(v.fetch(&n, &noprog)).to_string(),
            "voice deadbeef is in no pack"
        );
        // nothing was downloaded, but the directory was made
        assert!(cache_names(&d).is_empty());
        assert!(d.join("cache").join("clips").is_dir());
    }

    #[test]
    fn fetch_a_voice_in_no_pack_in_chinese() {
        let d = dir("fetch_no_pack_zh");
        let site = Site::new(&[&[b"x"]]).write(&d);
        let v = open_at(&site, &d, ZH).unwrap();
        let n: HashSet<String> = ["ff".to_string()].into();
        assert_eq!(
            err(v.fetch(&n, &noprog)).to_string(),
            "語音 ff 不在任何 pack 裡"
        );
    }

    #[test]
    fn fetch_checks_in_no_pack_only_for_clips_not_cached() {
        let (d, _s, v) = three("fetch_cached_unpacked");
        let cache = d.join("cache").join("clips");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("feed"), b"whatever").unwrap();
        let n: HashSet<String> = ["feed".to_string()].into();
        v.fetch(&n, &noprog).unwrap();
        assert_eq!(cache_names(&d), ["feed"]);
    }

    #[test]
    fn fetch_pack_that_is_not_what_its_name_says() {
        let (d, s, v) = three("fetch_incomplete");
        let ph = &s.order[1];
        let p = d.join("site").join("packs").join(ph);
        let mut bytes = fs::read(&p).unwrap();
        bytes[0] ^= 1;
        fs::write(&p, &bytes).unwrap();
        assert_eq!(
            err(v.fetch(&need(&[b"b-one-cccccccc"]), &noprog)).to_string(),
            format!("pack {ph}: incomplete download")
        );
        // a truncated one too, in Chinese
        fs::write(&p, &bytes[..3]).unwrap();
        let site = d.join("site");
        let vz = open_at(&site, &d, ZH).unwrap();
        assert_eq!(
            err(vz.fetch(&need(&[b"b-one-cccccccc"]), &noprog)).to_string(),
            format!("pack {ph} 下載不完整")
        );
        assert!(cache_names(&d).is_empty());
    }

    #[test]
    fn fetch_pack_missing_from_the_site_is_the_read_error() {
        let (d, s, v) = three("fetch_pack_missing");
        let ph = &s.order[0];
        fs::remove_file(d.join("site").join("packs").join(ph)).unwrap();
        let e = err(v.fetch(&need(&[b"a-one-aaaa"]), &noprog));
        assert_eq!(
            e.to_string(),
            format!("{}/packs/{ph}", d.join("site").display())
        );
    }

    #[test]
    fn fetch_clip_that_does_not_match_the_manifest_keeps_the_ones_before_it() {
        let d = dir("fetch_mismatch");
        let mut s = Site::new(&[&[b"one-1111", b"two-2222", b"three-3"]]);
        s.manifest
            .clips
            .get_mut(&sha1_hex(b"two-2222"))
            .unwrap()
            .size += 1;
        let site = s.write(&d);
        let v = open_at(&site, &d, EN).unwrap();
        let ph = &s.order[0];
        assert_eq!(
            err(v.fetch(&need(&[b"three-3"]), &noprog)).to_string(),
            format!("pack {ph} does not match the manifest")
        );
        assert_eq!(cache_names(&d), [sha1_hex(b"one-1111")]);
        let vz = open_at(&site, &d, ZH).unwrap();
        assert_eq!(
            err(vz.fetch(&need(&[b"three-3"]), &noprog)).to_string(),
            format!("pack {ph} 與 manifest 不符")
        );
    }

    #[test]
    fn fetch_checks_the_cached_clips_of_the_pack_as_well() {
        let d = dir("fetch_mismatch_cached");
        let mut s = Site::new(&[&[b"one-1111", b"two-2222"]]);
        s.manifest
            .clips
            .get_mut(&sha1_hex(b"one-1111"))
            .unwrap()
            .size -= 1;
        let site = s.write(&d);
        let v = open_at(&site, &d, EN).unwrap();
        let cache = d.join("cache").join("clips");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join(sha1_hex(b"one-1111")), b"cached").unwrap();
        let e = err(v.fetch(&need(&[b"two-2222"]), &noprog));
        assert!(
            e.to_string().ends_with("does not match the manifest"),
            "{e}"
        );
        // the clip after the bad one was not written
        assert!(!cache.join(sha1_hex(b"two-2222")).exists());
        assert_eq!(
            fs::read(cache.join(sha1_hex(b"one-1111"))).unwrap(),
            b"cached"
        );
    }

    #[test]
    fn fetch_overwrites_a_cached_file_of_the_pack() {
        let (d, _s, v) = three("fetch_overwrite");
        let cache = d.join("cache").join("clips");
        fs::create_dir_all(&cache).unwrap();
        let h = sha1_hex(b"a-one-aaaa");
        fs::write(cache.join(&h), b"damaged").unwrap();
        v.fetch(&need(&[b"a-two-bbbbbb"]), &noprog).unwrap();
        assert_eq!(fs::read(cache.join(&h)).unwrap(), b"a-one-aaaa");
    }

    #[test]
    fn fetch_offsets_that_do_not_fit_are_errors_not_panics() {
        for (name, off) in [
            ("max", u64::MAX),
            ("past_end", 1_000_000),
            ("overflow", u64::MAX - 2),
        ] {
            let d = dir(&format!("fetch_offset_{name}"));
            let mut s = Site::new(&[&[b"one-1111", b"two-2222"]]);
            let ph = s.order[0].clone();
            s.packs.packs.get_mut(&ph).unwrap().clips[1].1 = off;
            let site = s.write(&d);
            let v = open_at(&site, &d, EN).unwrap();
            let e = err(v.fetch(&need(&[b"two-2222"]), &noprog));
            assert_eq!(
                e.to_string(),
                format!("pack {ph} does not match the manifest")
            );
        }
    }

    #[test]
    fn fetch_clip_not_in_the_manifest_has_size_zero() {
        let d = dir("fetch_size_zero");
        let mut s = Site::new(&[&[b"one-1111"]]);
        let ph = s.order[0].clone();
        let empty = sha1_hex(b"");
        // not in the manifest: size 0, and the empty slice is the empty clip
        s.packs
            .packs
            .get_mut(&ph)
            .unwrap()
            .clips
            .push((empty.clone(), 3));
        let site = s.write(&d);
        let v = open_at(&site, &d, EN).unwrap();
        v.fetch(&need(&[b"one-1111"]), &noprog).unwrap();
        assert_eq!(fs::read(d.join("cache/clips").join(&empty)).unwrap(), b"");
        // any other hash that is not in the manifest cannot match the empty slice
        let d = dir("fetch_size_zero_bad");
        let mut s = Site::new(&[&[b"one-1111"]]);
        let ph = s.order[0].clone();
        s.packs
            .packs
            .get_mut(&ph)
            .unwrap()
            .clips
            .push(("0".repeat(40), 0));
        let site = s.write(&d);
        let v = open_at(&site, &d, EN).unwrap();
        assert!(err(v.fetch(&need(&[b"one-1111"]), &noprog))
            .to_string()
            .contains("does not match the manifest"));
    }

    #[test]
    fn fetch_a_clip_in_two_packs_is_written_once_without_a_race() {
        let d = dir("fetch_shared_clip");
        let packs: Vec<Vec<u8>> = (0..8)
            .map(|i| format!("unique-{i}-xxxxxxxx").into_bytes())
            .collect();
        let shared = vec![9u8; 200_000];
        let lists: Vec<[&[u8]; 2]> = packs.iter().map(|p| [&shared[..], &p[..]]).collect();
        let refs: Vec<&[&[u8]]> = lists.iter().map(|l| &l[..]).collect();
        let mut s = Site::new(&refs);
        let site = s.write(&d);
        let v = open_at(&site, &d, EN).unwrap();
        let n: HashSet<String> = std::iter::once(sha1_hex(&shared))
            .chain(packs.iter().map(|p| sha1_hex(p)))
            .collect();
        v.fetch(&n, &noprog).unwrap();
        assert_eq!(v.clip(&sha1_hex(&shared)).unwrap(), shared);
        assert_eq!(cache_names(&d).len(), 9);
    }

    #[test]
    fn fetch_cache_directory_that_cannot_be_made_is_a_plain_error() {
        let d = dir("fetch_no_dir");
        let site = Site::new(&[&[b"x"]]).write(&d);
        fs::write(d.join("blocker"), b"file").unwrap();
        let v = Voices::open(
            Source::new(&site.display().to_string()),
            &d.join("blocker"),
            EN,
        )
        .unwrap();
        let e = err(v.fetch(&HashSet::new(), &noprog));
        // no context: the one message, no path
        assert_eq!(format!("{e:#}"), e.to_string());
        assert!(!e.to_string().contains("clips"));
        assert!(e.downcast_ref::<std::io::Error>().is_some());
    }

    // ---- V2: clip ----

    #[test]
    fn clip_of_a_cached_clip() {
        let (_d, _s, v) = three("clip_ok");
        v.fetch(&need(&[b"b-one-cccccccc"]), &noprog).unwrap();
        assert_eq!(
            v.clip(&sha1_hex(b"b-one-cccccccc")).unwrap(),
            b"b-one-cccccccc"
        );
    }

    #[test]
    fn clip_not_in_the_cache_has_the_message_as_context() {
        let (_d, _s, v) = three("clip_missing");
        let h = sha1_hex(b"zzz");
        let e = err(v.clip(&h));
        assert_eq!(e.to_string(), format!("voice {h} is not in the cache"));
        assert!(format!("{e:#}").starts_with(&format!("voice {h} is not in the cache: ")));
        assert!(format!("{e:#}").len() > e.to_string().len() + 2);
        assert!(e.downcast_ref::<std::io::Error>().is_some());
    }

    #[test]
    fn clip_not_in_the_cache_in_chinese() {
        let d = dir("clip_missing_zh");
        let site = Site::new(&[&[b"x"]]).write(&d);
        let v = open_at(&site, &d, ZH).unwrap();
        assert_eq!(err(v.clip("ab")).to_string(), "語音 ab 不在快取");
    }

    #[test]
    fn clip_damaged_is_deleted_and_reported() {
        let (d, _s, v) = three("clip_damaged");
        v.fetch(&need(&[b"b-one-cccccccc"]), &noprog).unwrap();
        let h = sha1_hex(b"b-one-cccccccc");
        let p = d.join("cache").join("clips").join(&h);
        fs::write(&p, b"damaged").unwrap();
        let e = err(v.clip(&h));
        assert_eq!(
            e.to_string(),
            format!("cached voice {h} is damaged; apply again")
        );
        assert_eq!(format!("{e:#}"), e.to_string());
        assert!(!p.exists());
        // the next call finds it missing
        assert_eq!(
            err(v.clip(&h)).to_string(),
            format!("voice {h} is not in the cache")
        );
    }

    #[test]
    fn clip_damaged_in_chinese() {
        let d = dir("clip_damaged_zh");
        let site = Site::new(&[&[b"x"]]).write(&d);
        let v = open_at(&site, &d, ZH).unwrap();
        let cache = d.join("cache").join("clips");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("ab"), b"x").unwrap();
        assert_eq!(
            err(v.clip("ab")).to_string(),
            "快取的語音 ab 損壞，請重新套用"
        );
        assert!(!cache.join("ab").exists());
    }

    // ---- V2: prune_cache ----

    #[test]
    fn prune_removes_what_the_manifest_does_not_list() {
        let (d, _s, v) = three("prune");
        v.fetch(&need(&[b"b-one-cccccccc"]), &noprog).unwrap();
        let cache = d.join("cache").join("clips");
        let keep = sha1_hex(b"b-one-cccccccc");
        fs::write(cache.join("stranger"), b"x").unwrap();
        fs::write(cache.join(format!("{keep}.part")), b"x").unwrap();
        fs::write(cache.join(sha1_hex(b"unlisted")), b"x").unwrap();
        v.prune_cache().unwrap();
        assert_eq!(cache_names(&d), std::slice::from_ref(&keep));
        // nothing to prune: still fine
        v.prune_cache().unwrap();
        assert_eq!(v.clip(&keep).unwrap(), b"b-one-cccccccc");
    }

    #[test]
    fn prune_keeps_listed_clips_even_when_damaged() {
        let (d, _s, v) = three("prune_keep");
        let cache = d.join("cache").join("clips");
        fs::create_dir_all(&cache).unwrap();
        let h = sha1_hex(b"a-one-aaaa");
        fs::write(cache.join(&h), b"not the clip").unwrap();
        v.prune_cache().unwrap();
        assert_eq!(fs::read(cache.join(&h)).unwrap(), b"not the clip");
    }

    #[test]
    fn prune_without_a_cache_directory_is_fine() {
        let (d, _s, v) = three("prune_none");
        v.prune_cache().unwrap();
        assert!(!d.join("cache").exists());
    }

    #[test]
    fn prune_a_directory_in_the_cache_is_an_error_with_its_path() {
        let (d, _s, v) = three("prune_dir");
        let sub = d.join("cache").join("clips").join("sub");
        fs::create_dir_all(&sub).unwrap();
        let e = err(v.prune_cache());
        assert_eq!(e.to_string(), sub.display().to_string());
        assert!(sub.exists());
    }

    #[test]
    fn prune_a_cache_path_that_is_a_file_names_the_cache() {
        let (d, _s, v) = three("prune_file");
        fs::create_dir_all(d.join("cache")).unwrap();
        let cache = d.join("cache").join("clips");
        fs::write(&cache, b"file").unwrap();
        let e = err(v.prune_cache());
        assert_eq!(e.to_string(), cache.display().to_string());
        assert!(format!("{e:#}").len() > e.to_string().len());
    }

    // ---- over HTTP ----

    #[test]
    fn http_gives_the_same_results_and_asks_in_order_once() {
        let d = dir("http_same");
        let mut s = Site::new(&[&[b"a-one-aaaa", b"a-two-bbbbbb"], &[b"b-one-cccccccc"]]);
        let site = s.write(&d);
        let server = serve_dir(site.clone());
        // trailing slashes of the source are removed
        let v = Voices::open(
            Source::new(&format!("{}//", server.base)),
            &d.join("cache"),
            EN,
        )
        .unwrap();
        let local = open_at(&site, &d, EN).unwrap();
        assert_eq!(v.latest.manifest_sha1, local.latest.manifest_sha1);
        assert_eq!(v.lookup("b1", "own"), local.lookup("b1", "own"));
        assert_eq!(
            v.fields(&sha1_hex(b"a-one-aaaa")),
            local.fields(&sha1_hex(b"a-one-aaaa"))
        );
        assert_eq!(
            server.requests(),
            ["latest.json", "manifest.json", "packs.json"]
        );

        let calls = Mutex::new(Vec::new());
        v.fetch(&need(&[b"a-two-bbbbbb", b"b-one-cccccccc"]), &|d, t| {
            calls.lock().unwrap().push((d, t))
        })
        .unwrap();
        for ph in &s.order {
            assert_eq!(server.count(&format!("packs/{ph}")), 1);
        }
        assert_eq!(server.requests().len(), 5);
        let total: u64 = s.files.values().map(|f| f.len() as u64).sum();
        assert_eq!(calls.lock().unwrap().last(), Some(&(total, total)));
        assert_eq!(v.clip(&sha1_hex(b"a-one-aaaa")).unwrap(), b"a-one-aaaa");
        // cached now: no more requests
        v.fetch(&need(&[b"a-two-bbbbbb"]), &noprog).unwrap();
        assert_eq!(server.requests().len(), 5);
    }

    #[test]
    fn http_asks_only_for_the_packs_it_needs() {
        let d = dir("http_only");
        let mut s = Site::new(&[&[b"a-one-aaaa"], &[b"b-one-cccccccc"]]);
        let site = s.write(&d);
        let server = serve_dir(site);
        let v = Voices::open(Source::new(&server.base), &d.join("cache"), EN).unwrap();
        v.fetch(&need(&[b"b-one-cccccccc"]), &noprog).unwrap();
        assert_eq!(server.count(&format!("packs/{}", s.order[1])), 1);
        assert_eq!(server.count(&format!("packs/{}", s.order[0])), 0);
    }

    #[test]
    fn http_a_4xx_is_the_error_of_get_unchanged() {
        let d = dir("http_404");
        let mut s = Site::new(&[&[b"a-one-aaaa"]]);
        let site = s.write(&d);
        let server = serve_dir(site.clone());
        let v = Voices::open(Source::new(&server.base), &d.join("cache"), EN).unwrap();
        let ph = &s.order[0];
        fs::remove_file(site.join("packs").join(ph)).unwrap();
        let e = err(v.fetch(&need(&[b"a-one-aaaa"]), &noprog));
        assert_eq!(
            e.to_string(),
            format!("{}/packs/{ph}: HTTP 404", server.base)
        );
        assert_eq!(server.count(&format!("packs/{ph}")), 1);
        // and the same for the first file
        fs::remove_file(site.join("latest.json")).unwrap();
        let e = err(Source::new(&server.base).latest(EN));
        assert_eq!(
            e.to_string(),
            format!("{}/latest.json: HTTP 404", server.base)
        );
        // once when opening, once now (a 4xx is not retried)
        assert_eq!(server.count("latest.json"), 2);
    }

    #[test]
    fn http_a_pack_that_is_not_what_its_name_says_is_incomplete() {
        let d = dir("http_incomplete");
        let mut s = Site::new(&[&[b"a-one-aaaa", b"a-two-bbbbbb"]]);
        let site = s.write(&d);
        let ph = s.order[0].clone();
        let (p2, ph2) = (site.clone(), ph.clone());
        let server = serve(move |_, path| {
            if path == format!("packs/{ph2}") {
                Reply::Ok(b"short".to_vec())
            } else {
                Reply::Ok(fs::read(p2.join(path)).unwrap())
            }
        });
        let v = Voices::open(Source::new(&server.base), &d.join("cache"), ZH).unwrap();
        let e = err(v.fetch(&need(&[b"a-one-aaaa"]), &noprog));
        assert_eq!(e.to_string(), format!("pack {ph} 下載不完整"));
        assert!(cache_names(&d).is_empty());
    }

    #[test]
    fn http_manifest_that_is_not_the_one_latest_names() {
        let d = dir("http_manifest_mismatch");
        let mut s = Site::new(&[&[b"a-one-aaaa"]]);
        let site = s.write(&d);
        fs::write(site.join("manifest.json"), b"{}").unwrap();
        let server = serve_dir(site);
        let e = err(Voices::open(
            Source::new(&server.base),
            &d.join("cache"),
            EN,
        ));
        assert!(e.to_string().starts_with("manifest.json does not match"));
        // packs.json was not asked for
        assert_eq!(server.requests(), ["latest.json", "manifest.json"]);
    }
}

#[cfg(test)]
mod diff;
#[cfg(test)]
pub(crate) mod oracle_v0;
