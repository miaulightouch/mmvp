//! Voice-site schema and voice rules.
//!
//! Layout of the site:
//!
//! - `latest.json` is a [`Latest`].
//! - `manifest.json` is a [`Manifest`] (content only).
//! - `packs.json` is a [`Packs`].
//! - `packs/<sha1>` is the JP clips of one bundle concatenated, content-addressed.
//! - `clips/<sha1>` is raw FSB5 audio, only for clients up to v0.2.
//!
//! The module is a leaf: it depends only on `serde` (derive), `serde_json` (`Map`, `Value`; with
//! the `preserve_order` feature a `Map` keeps insertion order) and `std::collections::BTreeMap`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Schema version of the site.
pub const VERSION: u32 = 4;
/// File name of the latest-version pointer.
pub const LATEST: &str = "latest.json";
/// File name of the manifest.
pub const MANIFEST: &str = "manifest.json";
/// File name of the pack index.
pub const PACKS: &str = "packs.json";
/// The largest file Cloudflare Pages accepts in one deployment.
pub const MAX_FILE_SIZE: u64 = 25 << 20;
/// Threshold of bytes per second of audio below which a clip is a placeholder.
pub const MIN_BYTES_PER_SEC: f64 = 1000.0;

/// Whether an asset path is a voice.
///
/// True exactly when, after lower-casing the ASCII letters of `path` (every other character,
/// including non-ASCII, unchanged), either the text contains `/voice/`, or it contains `_vo` at
/// some position `i` and the byte right after it (byte `i+3`) exists and is one of `_`, `x`, or an
/// ASCII digit. Every occurrence of `_vo` is tried.
///
/// The rule is inferred: it was generalised from the asset paths of the JP and TW clients. A voice
/// named another way is left out, a sound effect that happens to match is taken as a voice.
pub fn is_voice(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if lower.contains("/voice/") {
        return true;
    }
    let b = lower.as_bytes();
    b.windows(4)
        .any(|w| &w[..3] == b"_vo" && (w[3] == b'_' || w[3] == b'x' || w[3].is_ascii_digit()))
}

/// Whether a clip of `bytes` bytes and `length` seconds is a placeholder.
///
/// True exactly when `length > 0.0` and `(bytes as f64) < MIN_BYTES_PER_SEC * length`, with the
/// plain `f64` comparisons: a NaN, zero or negative `length` gives false, an infinite positive
/// `length` gives true for every `bytes`. The 1000 bytes/second threshold is inferred from one JP
/// version.
pub fn is_placeholder(bytes: usize, length: f64) -> bool {
    length > 0.0 && (bytes as f64) < MIN_BYTES_PER_SEC * length
}

/// Content of `latest.json`: the pointer to the newest manifest.
///
/// JSON object whose member names are the field names, in field order. Unknown members are
/// ignored when reading; a missing member is an error.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Latest {
    /// Schema version.
    pub version: u32,
    /// Date of the dump.
    pub date: String,
    /// SHA1 of the manifest's bytes (the voice version id).
    pub manifest_sha1: String,
    /// Number of clips.
    pub clips: usize,
    /// Total size in bytes.
    pub bytes: u64,
}

/// One audio clip of the manifest.
#[derive(Serialize, Deserialize)]
pub struct Clip {
    /// Size in bytes.
    pub size: u64,
    /// The AudioClip format fields (`m_Length`, `m_Channels`, ...) in field order.
    pub fields: Map<String, Value>,
}

/// Content of `manifest.json`.
///
/// Written as compact JSON by the dumper; the member order is part of the format, because the
/// SHA1 of the manifest's bytes is the voice version id. `BTreeMap` keeps the keys sorted.
#[derive(Serialize, Deserialize)]
pub struct Manifest {
    /// Schema version.
    pub version: u32,
    /// SHA1 to clip.
    pub clips: BTreeMap<String, Clip>,
    /// Container path to the most common SHA1.
    pub default: BTreeMap<String, String>,
    /// Bundle name to (container path to SHA1).
    pub bundles: BTreeMap<String, BTreeMap<String, String>>,
}

impl Manifest {
    /// The sha1 of the clip at `path` as seen from `bundle`.
    ///
    /// If `bundles` has an entry for `bundle` and that entry has `path`, that sha1. Otherwise, if
    /// `default` has `path`, that sha1. Otherwise `None`. A bundle that exists but lacks the path,
    /// and a bundle that does not exist, both fall back to `default`.
    pub fn lookup(&self, bundle: &str, path: &str) -> Option<&str> {
        self.bundles
            .get(bundle)
            .and_then(|b| b.get(path))
            .or_else(|| self.default.get(path))
            .map(String::as_str)
    }
}

/// Content of `packs.json`.
#[derive(Serialize, Deserialize)]
pub struct Packs {
    /// The manifest the packs belong to; a client ignores packs of another one.
    pub manifest_sha1: String,
    /// Pack sha1 to pack.
    pub packs: BTreeMap<String, Pack>,
}

/// One pack: the clips of one bundle concatenated.
#[derive(Serialize, Deserialize)]
pub struct Pack {
    /// Bundle name.
    pub bundle: String,
    /// Size of the pack in bytes.
    pub size: u64,
    /// `(clip sha1, offset)` in file order; a JSON array of two-element arrays.
    pub clips: Vec<(String, u64)>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn constants() {
        assert_eq!(VERSION, 4);
        assert_eq!(LATEST, "latest.json");
        assert_eq!(MANIFEST, "manifest.json");
        assert_eq!(PACKS, "packs.json");
        assert_eq!(MAX_FILE_SIZE, 26_214_400);
        assert_eq!(MIN_BYTES_PER_SEC, 1000.0);
    }

    #[test]
    fn voice_dir() {
        assert!(is_voice("assets/voice/a.ogg"));
        assert!(is_voice("A/VOICE/b"));
        assert!(!is_voice("assets/voice"));
        assert!(!is_voice("voice/a"));
    }

    #[test]
    fn voice_vo_suffix() {
        assert!(is_voice("a_vo_1"));
        assert!(is_voice("a_vox"));
        assert!(is_voice("a_vo0"));
        assert!(is_voice("a_vo9.ogg"));
        assert!(is_voice("A_VO_X"));
        assert!(is_voice("A_VOX"));
    }

    #[test]
    fn voice_negatives() {
        assert!(!is_voice(""));
        assert!(!is_voice("a_vo"));
        assert!(!is_voice("a_voa"));
        assert!(!is_voice("a_vo-"));
        assert!(!is_voice("a_vo."));
        assert!(!is_voice("a_voé"));
        assert!(!is_voice("a_vo\u{3042}"));
        assert!(!is_voice("a_v_o1"));
    }

    #[test]
    fn voice_later_occurrence() {
        assert!(is_voice("a_voa_vo1"));
        assert!(is_voice("_vo-_vo_"));
        assert!(!is_voice("_voa_vo"));
    }

    #[test]
    fn voice_non_ascii_unchanged() {
        assert!(is_voice("日本/voice/x"));
        assert!(is_voice("日本_vo1"));
        // Non-ASCII uppercase is not lower-cased, but the match is on ASCII bytes anyway.
        assert!(is_voice("É_vo_"));
    }

    #[test]
    fn placeholder_examples() {
        assert!(is_placeholder(999, 1.0));
        assert!(!is_placeholder(1000, 1.0));
        assert!(!is_placeholder(1001, 1.0));
        assert!(is_placeholder(0, 0.001));
        assert!(is_placeholder(1999, 2.0));
        assert!(!is_placeholder(2000, 2.0));
    }

    #[test]
    fn placeholder_degenerate_lengths() {
        assert!(!is_placeholder(0, 0.0));
        assert!(!is_placeholder(0, -0.0));
        assert!(!is_placeholder(0, -1.0));
        assert!(!is_placeholder(0, f64::NAN));
        assert!(!is_placeholder(0, f64::NEG_INFINITY));
        assert!(is_placeholder(0, f64::INFINITY));
        assert!(is_placeholder(usize::MAX, f64::INFINITY));
    }

    fn manifest() -> Manifest {
        let m = |p: &[(&str, &str)]| {
            p.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>()
        };
        let mut bundles = BTreeMap::new();
        bundles.insert("b1".to_string(), m(&[("p1", "s_b1_p1")]));
        bundles.insert("empty".to_string(), BTreeMap::new());
        Manifest {
            version: VERSION,
            clips: BTreeMap::new(),
            default: m(&[("p1", "s_def_p1"), ("p2", "s_def_p2")]),
            bundles,
        }
    }

    #[test]
    fn lookup_three_outcomes() {
        let mf = manifest();
        // bundle has the path
        assert_eq!(mf.lookup("b1", "p1"), Some("s_b1_p1"));
        // bundle exists but lacks the path: default
        assert_eq!(mf.lookup("b1", "p2"), Some("s_def_p2"));
        assert_eq!(mf.lookup("empty", "p1"), Some("s_def_p1"));
        // bundle does not exist: default
        assert_eq!(mf.lookup("nope", "p1"), Some("s_def_p1"));
        // nowhere
        assert_eq!(mf.lookup("b1", "p3"), None);
        assert_eq!(mf.lookup("nope", "p3"), None);
    }

    #[test]
    fn latest_json_order() {
        let l = Latest {
            version: 4,
            date: "2026-01-02".into(),
            manifest_sha1: "abc".into(),
            clips: 3,
            bytes: 99,
        };
        let s = serde_json::to_string(&l).unwrap();
        assert_eq!(
            s,
            r#"{"version":4,"date":"2026-01-02","manifest_sha1":"abc","clips":3,"bytes":99}"#
        );
        let back: Latest = serde_json::from_str(&s).unwrap();
        assert_eq!(back.clips, 3);
        assert_eq!(back.manifest_sha1, "abc");
        let _ = back.clone();
        assert!(format!("{back:?}").contains("Latest"));
    }

    #[test]
    fn latest_unknown_ignored_missing_error() {
        let ok = r#"{"extra":1,"version":4,"date":"d","manifest_sha1":"m","clips":1,"bytes":2}"#;
        let l: Latest = serde_json::from_str(ok).unwrap();
        assert_eq!(l.version, 4);
        assert_eq!(l.bytes, 2);
        let missing = r#"{"version":4,"date":"d","manifest_sha1":"m","clips":1}"#;
        assert!(serde_json::from_str::<Latest>(missing).is_err());
    }

    #[test]
    fn clip_json_order_and_fields_order() {
        let mut fields = Map::new();
        fields.insert("m_Name".into(), json!("x"));
        fields.insert("m_Length".into(), json!(1.5));
        fields.insert("m_Channels".into(), json!(2));
        fields.insert("a_first_alphabetically".into(), json!(null));
        let c = Clip { size: 10, fields };
        let s = serde_json::to_string(&c).unwrap();
        assert_eq!(
            s,
            r#"{"size":10,"fields":{"m_Name":"x","m_Length":1.5,"m_Channels":2,"a_first_alphabetically":null}}"#
        );
        let back: Clip = serde_json::from_str(&s).unwrap();
        assert_eq!(back.size, 10);
        let keys: Vec<&String> = back.fields.keys().collect();
        assert_eq!(
            keys,
            ["m_Name", "m_Length", "m_Channels", "a_first_alphabetically"]
        );
    }

    #[test]
    fn clip_unknown_ignored_missing_error() {
        let c: Clip = serde_json::from_str(r#"{"zzz":1,"size":5,"fields":{}}"#).unwrap();
        assert_eq!(c.size, 5);
        assert!(serde_json::from_str::<Clip>(r#"{"size":5}"#).is_err());
        assert!(serde_json::from_str::<Clip>(r#"{"fields":{}}"#).is_err());
    }

    #[test]
    fn manifest_json_member_and_key_order() {
        let mut mf = manifest();
        mf.clips.insert(
            "zz".into(),
            Clip {
                size: 1,
                fields: Map::new(),
            },
        );
        mf.clips.insert(
            "aa".into(),
            Clip {
                size: 2,
                fields: Map::new(),
            },
        );
        let s = serde_json::to_string(&mf).unwrap();
        assert_eq!(
            s,
            concat!(
                r#"{"version":4,"#,
                r#""clips":{"aa":{"size":2,"fields":{}},"zz":{"size":1,"fields":{}}},"#,
                r#""default":{"p1":"s_def_p1","p2":"s_def_p2"},"#,
                r#""bundles":{"b1":{"p1":"s_b1_p1"},"empty":{}}}"#
            )
        );
        let back: Manifest = serde_json::from_str(&s).unwrap();
        assert_eq!(back.lookup("b1", "p1"), Some("s_b1_p1"));
        assert_eq!(serde_json::to_string(&back).unwrap(), s);
    }

    #[test]
    fn manifest_unknown_ignored_missing_error() {
        let ok = r#"{"x":0,"version":4,"clips":{},"default":{},"bundles":{}}"#;
        let m: Manifest = serde_json::from_str(ok).unwrap();
        assert_eq!(m.version, 4);
        let missing = r#"{"version":4,"clips":{},"default":{}}"#;
        assert!(serde_json::from_str::<Manifest>(missing).is_err());
    }

    #[test]
    fn packs_json_order_and_clips_as_arrays() {
        let mut packs = BTreeMap::new();
        packs.insert(
            "p2".to_string(),
            Pack {
                bundle: "b2".into(),
                size: 7,
                clips: vec![],
            },
        );
        packs.insert(
            "p1".to_string(),
            Pack {
                bundle: "b1".into(),
                size: 30,
                clips: vec![("c1".into(), 0), ("c2".into(), 12)],
            },
        );
        let p = Packs {
            manifest_sha1: "m".into(),
            packs,
        };
        let s = serde_json::to_string(&p).unwrap();
        assert_eq!(
            s,
            concat!(
                r#"{"manifest_sha1":"m","packs":{"#,
                r#""p1":{"bundle":"b1","size":30,"clips":[["c1",0],["c2",12]]},"#,
                r#""p2":{"bundle":"b2","size":7,"clips":[]}}}"#
            )
        );
        let back: Packs = serde_json::from_str(&s).unwrap();
        assert_eq!(back.manifest_sha1, "m");
        assert_eq!(back.packs["p1"].clips[1], ("c2".to_string(), 12));
        assert_eq!(serde_json::to_string(&back).unwrap(), s);
    }

    #[test]
    fn pack_clips_must_be_arrays() {
        let obj = r#"{"bundle":"b","size":1,"clips":[{"sha1":"c","offset":0}]}"#;
        assert!(serde_json::from_str::<Pack>(obj).is_err());
        let three = r#"{"bundle":"b","size":1,"clips":[["c",0,1]]}"#;
        assert!(serde_json::from_str::<Pack>(three).is_err());
    }

    #[test]
    fn packs_unknown_ignored_missing_error() {
        let ok = r#"{"extra":[],"manifest_sha1":"m","packs":{"p":{"y":1,"bundle":"b","size":1,"clips":[]}}}"#;
        let p: Packs = serde_json::from_str(ok).unwrap();
        assert_eq!(p.packs["p"].bundle, "b");
        assert!(serde_json::from_str::<Packs>(r#"{"manifest_sha1":"m"}"#).is_err());
        assert!(serde_json::from_str::<Pack>(r#"{"bundle":"b","clips":[]}"#).is_err());
    }
}

#[cfg(test)]
mod diff;
#[cfg(test)]
mod oracle_v0;
