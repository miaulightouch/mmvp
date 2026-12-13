//! AudioClips of one UnityFS bundle: finds them (name, container path, raw bytes) and replaces chosen
//! clips. See `docs/spec/audio.md`.

use crate::serialized::SerializedFile;
use crate::typetree::{read_object, Val};
use crate::unityfs::{self, Bundle};
use crate::{serialized::Obj, site};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

/// Class id of an AudioClip.
const AUDIO_CLIP: i32 = 83;
/// Class id of an AssetBundle.
const ASSET_BUNDLE: i32 = 142;
/// Node flag: the node is a SerializedFile.
const NODE_SERIALIZED: u32 = 4;
/// Alignment of a clip inside its resource stream.
const ALIGN: usize = 32;
/// The AudioClip format fields, in output order.
const FIELDS: [&str; 9] = [
    "m_LoadType",
    "m_Channels",
    "m_Frequency",
    "m_BitsPerSample",
    "m_Length",
    "m_IsTrackerFormat",
    "m_Ambisonic",
    "m_SubsoundIndex",
    "m_CompressionFormat",
];

/// (container path, format fields, raw audio)
pub type Voice = (String, Map<String, Value>, Vec<u8>);

/// What to put in place of a clip: the format fields to overwrite and the new raw audio.
pub struct Replacement<'a> {
    pub fields: &'a Map<String, Value>,
    pub data: Vec<u8>,
}

/// One AudioClip of the bundle.
struct Clip {
    /// Index of the SerializedFile node it lives in.
    node: usize,
    /// Start of the object in that node.
    obj: usize,
    /// Container path.
    path: Option<String>,
    /// Name of the resource file (node) holding the audio.
    stream: String,
    offset: usize,
    size: usize,
    val: Val,
}

/// The AudioClips of one bundle.
pub struct Audio<'a> {
    /// Name of the AssetBundle.
    pub name: String,
    bundle: Bundle<'a>,
    clips: Vec<Clip>,
}

fn class_of(sf: &SerializedFile, o: &Obj) -> Option<i32> {
    sf.types.get(o.type_idx).map(|t| t.class_id)
}

/// Reads object `o` of `sf`, whose file is `data`.
fn read(sf: &SerializedFile, data: &[u8], o: &Obj) -> Result<Val> {
    let ty = sf
        .types
        .get(o.type_idx)
        .ok_or_else(|| anyhow!("object type index out of range"))?;
    let bytes = o
        .start
        .checked_add(o.size)
        .and_then(|end| data.get(o.start..end))
        .ok_or_else(|| anyhow!("object past end of file"))?;
    read_object(&ty.tree, bytes)
}

/// The bytes of clip `c` in its stream.
fn clip_bytes<'b>(bundle: &'b mut Bundle, c: &Clip) -> Result<&'b [u8]> {
    let ri = bundle
        .node_index(&c.stream)
        .ok_or_else(|| anyhow!("stream {} not in bundle", c.stream))?;
    let d = bundle.node_data(ri)?;
    c.offset
        .checked_add(c.size)
        .and_then(|end| d.get(c.offset..end))
        .ok_or_else(|| anyhow!("clip past end of stream"))
}

/// Overwrites the fixed-size value `field` (of the object at `base` in `buf`) with `v`.
fn set(buf: &mut [u8], base: usize, field: Option<&Val>, v: &Value) -> Result<()> {
    let field = field.ok_or_else(|| anyhow!("AudioClip field missing"))?;
    let (off, size) = field
        .loc()
        .ok_or_else(|| anyhow!("AudioClip field is not a primitive"))?;
    let bytes: Vec<u8> = if matches!(field, Val::Float { .. }) {
        let x = v
            .as_f64()
            .ok_or_else(|| anyhow!("expected number, got {v}"))?;
        if size == 4 {
            (x as f32).to_le_bytes().to_vec()
        } else {
            x.to_le_bytes().to_vec()
        }
    } else {
        let x = v
            .as_i64()
            .or_else(|| v.as_u64().map(|u| u as i64))
            .or_else(|| v.as_bool().map(i64::from))
            .ok_or_else(|| anyhow!("expected integer, got {v}"))?;
        let b = x.to_le_bytes();
        b.get(..size)
            .ok_or_else(|| anyhow!("AudioClip field too wide"))?
            .to_vec()
    };
    if bytes.len() != size {
        bail!("AudioClip field has an unexpected width");
    }
    let dst = base
        .checked_add(off)
        .and_then(|s| Some(s..s.checked_add(size)?))
        .and_then(|r| buf.get_mut(r))
        .ok_or_else(|| anyhow!("AudioClip field out of range"))?;
    dst.copy_from_slice(&bytes);
    Ok(())
}

impl<'a> Audio<'a> {
    /// `Ok(None)` if `raw` is not a UnityFS bundle or holds no AudioClip.
    pub fn parse(raw: &'a [u8]) -> Result<Option<Audio<'a>>> {
        if !raw.starts_with(b"UnityFS\0") {
            return Ok(None);
        }
        let mut bundle = Bundle::parse(raw)?;
        let mut name = String::new();
        let mut clips = Vec::new();
        for ni in 0..bundle.nodes.len() {
            if bundle.nodes[ni].flags & NODE_SERIALIZED == 0 {
                continue;
            }
            let data = bundle.node_data(ni)?;
            let sf = SerializedFile::parse(data).with_context(|| format!("node {ni}"))?;
            if !sf.types.iter().any(|t| t.class_id == AUDIO_CLIP) {
                continue;
            }
            let mut paths: HashMap<i64, String> = HashMap::new();
            for o in sf
                .objects
                .iter()
                .filter(|o| class_of(&sf, o) == Some(ASSET_BUNDLE))
            {
                let v = read(&sf, data, o)?;
                if name.is_empty() {
                    name = v
                        .get("m_Name")
                        .and_then(Val::str)
                        .unwrap_or_default()
                        .to_string();
                }
                for pair in v.get("m_Container").and_then(Val::arr).unwrap_or_default() {
                    let path = pair.get("first").and_then(Val::str);
                    let asset = pair.get("second").and_then(|s| s.get("asset"));
                    let (Some(path), Some(asset)) = (path, asset) else {
                        continue;
                    };
                    if asset.get("m_FileID").and_then(Val::int) == Some(0) {
                        if let Some(id) = asset.get("m_PathID").and_then(Val::int) {
                            paths.entry(id).or_insert_with(|| path.to_string());
                        }
                    }
                }
            }
            for o in sf
                .objects
                .iter()
                .filter(|o| class_of(&sf, o) == Some(AUDIO_CLIP))
            {
                let val = read(&sf, data, o)?;
                let res = val
                    .get("m_Resource")
                    .ok_or_else(|| anyhow!("AudioClip without m_Resource"))?;
                let source = res.get("m_Source").and_then(Val::str).unwrap_or_default();
                let stream = source.rsplit('/').next().unwrap_or(source).to_string();
                let num = |k: &str| res.get(k).and_then(Val::int).unwrap_or(0) as usize;
                let (offset, size) = (num("m_Offset"), num("m_Size"));
                clips.push(Clip {
                    node: ni,
                    obj: o.start,
                    path: paths.get(&o.path_id).cloned(),
                    stream,
                    offset,
                    size,
                    val,
                });
            }
        }
        if clips.is_empty() {
            return Ok(None);
        }
        Ok(Some(Audio {
            name,
            bundle,
            clips,
        }))
    }

    /// (container path, SHA-1 of the audio) of every distinct path, in the order of first appearance.
    pub fn hashes(&mut self) -> Result<Vec<(String, String)>> {
        let mut out: Vec<(String, String)> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for c in &self.clips {
            let Some(path) = &c.path else { continue };
            if !seen.insert(path) {
                continue;
            }
            let h = crate::sha1_hex(clip_bytes(&mut self.bundle, c)?);
            out.push((path.clone(), h));
        }
        Ok(out)
    }

    /// The voice clips (container path satisfies `site::is_voice`), in clip order.
    pub fn voices(&mut self) -> Result<Vec<Voice>> {
        let mut out = Vec::new();
        for c in &self.clips {
            let Some(path) = &c.path else { continue };
            if !site::is_voice(path) {
                continue;
            }
            let mut fields = Map::new();
            for name in FIELDS {
                if let Some(j) = c.val.get(name).and_then(Val::json) {
                    fields.insert(name.to_string(), j);
                }
            }
            let bytes = clip_bytes(&mut self.bundle, c)?.to_vec();
            out.push((path.clone(), fields, bytes));
        }
        Ok(out)
    }

    /// Replaces the clips whose path is in `jp`; -> (the new bundle, number of clips replaced).
    pub fn replace(mut self, jp: &HashMap<String, Replacement>) -> Result<(Vec<u8>, usize)> {
        let hit = |c: &Clip| c.path.as_ref().and_then(|p| jp.get(p));
        let mut nodes: Vec<Vec<u8>> = Vec::with_capacity(self.bundle.nodes.len());
        for i in 0..self.bundle.nodes.len() {
            nodes.push(self.bundle.node_data(i)?.to_vec());
        }
        let mut streams: Vec<&str> = self
            .clips
            .iter()
            .filter(|c| hit(c).is_some())
            .map(|c| c.stream.as_str())
            .collect();
        streams.sort_unstable();
        streams.dedup();
        let mut replaced = 0;
        for stream in streams {
            let ri = self
                .bundle
                .node_index(stream)
                .ok_or_else(|| anyhow!("stream {stream} not in bundle"))?;
            let old = std::mem::take(&mut nodes[ri]);
            let mut list: Vec<&Clip> = self.clips.iter().filter(|c| c.stream == stream).collect();
            list.sort_by_key(|c| c.offset);
            let mut buf: Vec<u8> = Vec::new();
            for c in list {
                let rep = hit(c);
                let data: Vec<u8> = match rep {
                    Some(r) => r.data.clone(),
                    None => c
                        .offset
                        .checked_add(c.size)
                        .and_then(|end| old.get(c.offset..end))
                        .ok_or_else(|| anyhow!("clip past end of {stream}"))?
                        .to_vec(),
                };
                buf.resize(buf.len().next_multiple_of(ALIGN), 0);
                let res = c.val.get("m_Resource");
                let sf = &mut nodes[c.node];
                set(
                    sf,
                    c.obj,
                    res.and_then(|r| r.get("m_Offset")),
                    &Value::from(buf.len() as u64),
                )?;
                set(
                    sf,
                    c.obj,
                    res.and_then(|r| r.get("m_Size")),
                    &Value::from(data.len() as u64),
                )?;
                if let Some(r) = rep {
                    for (k, v) in r.fields {
                        set(sf, c.obj, c.val.get(k), v)?;
                    }
                    replaced += 1;
                }
                buf.extend_from_slice(&data);
            }
            nodes[ri] = buf;
        }
        let parts: Vec<(u32, &str, &[u8])> = self
            .bundle
            .nodes
            .iter()
            .zip(&nodes)
            .map(|(n, d)| (n.flags, n.name.as_str(), d.as_slice()))
            .collect();
        Ok((unityfs::write(&self.bundle, &parts), replaced))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{self, ClipSpec, BUNDLE_NAME, CAB};
    use serde_json::json;

    const V1: &str = "assets/x/voice/a_vo_1";
    const V2: &str = "assets/x/voice/b_vo_2";
    const SE: &str = "assets/x/se/click";
    const STREAM: &str = "CAB-fixture.resource";

    fn clip(path_id: i64, path: Option<&'static str>, data: &[u8]) -> ClipSpec {
        ClipSpec {
            path_id,
            path,
            frequency: 44100,
            length: 1.5,
            data: data.to_vec(),
        }
    }

    fn three() -> Vec<u8> {
        testkit::bundle(&[
            clip(10, Some(V1), &[1; 40]),
            clip(11, Some(SE), &[2; 5]),
            clip(12, Some(V2), &[3; 70]),
        ])
    }

    fn err<T>(r: Result<T>) -> String {
        match r {
            Err(e) => format!("{e}"),
            Ok(_) => panic!("expected an error"),
        }
    }

    /// Rewrites `raw` with the nodes changed by `f`.
    fn rebuild(raw: &[u8], f: impl FnOnce(&mut Vec<(u32, String, Vec<u8>)>)) -> Vec<u8> {
        let mut b = Bundle::parse(raw).unwrap();
        let mut nodes = Vec::new();
        for i in 0..b.nodes.len() {
            let (fl, n) = (b.nodes[i].flags, b.nodes[i].name.clone());
            nodes.push((fl, n, b.node_data(i).unwrap().to_vec()));
        }
        f(&mut nodes);
        let parts: Vec<(u32, &str, &[u8])> = nodes
            .iter()
            .map(|(f, n, d)| (*f, n.as_str(), d.as_slice()))
            .collect();
        unityfs::write(&b, &parts)
    }

    fn node_datas(raw: &[u8]) -> Vec<(u32, String, Vec<u8>)> {
        let mut b = Bundle::parse(raw).unwrap();
        (0..b.nodes.len())
            .map(|i| {
                let (f, n) = (b.nodes[i].flags, b.nodes[i].name.clone());
                (f, n, b.node_data(i).unwrap().to_vec())
            })
            .collect()
    }

    fn rep<'a>(fields: &'a Map<String, Value>, data: &[u8]) -> Replacement<'a> {
        Replacement {
            fields,
            data: data.to_vec(),
        }
    }

    fn fields(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    /// Replaces `f` on the first clip of `three()`, giving the error text.
    fn replace_err(f: Value) -> String {
        let raw = three();
        let audio = Audio::parse(&raw).unwrap().unwrap();
        let m = fields(f);
        let jp = HashMap::from([(V1.to_string(), rep(&m, b"new"))]);
        err(audio.replace(&jp))
    }

    // A1

    #[test]
    fn a1_not_unityfs_is_none() {
        assert!(Audio::parse(b"").unwrap().is_none());
        assert!(Audio::parse(b"NotUnity").unwrap().is_none());
        assert!(Audio::parse(b"UnityFS").unwrap().is_none());
        assert!(Audio::parse(b"UnityFS\x01rest").unwrap().is_none());
    }

    #[test]
    fn a1_bad_bundle_propagates() {
        assert!(Audio::parse(b"UnityFS\0garbage").is_err());
    }

    #[test]
    fn a1_no_audio_is_none() {
        let raw = testkit::bundle_without_audio();
        assert!(Audio::parse(&raw).unwrap().is_none());
    }

    #[test]
    fn a1_name_and_clips() {
        let raw = three();
        let mut a = Audio::parse(&raw).unwrap().unwrap();
        assert_eq!(a.name, BUNDLE_NAME);
        assert_eq!(a.clips.len(), 3);
        assert_eq!(a.clips[0].stream, STREAM);
        assert_eq!(a.clips[0].path.as_deref(), Some(V1));
        assert_eq!(a.clips[1].offset, 64);
        assert_eq!(a.clips[1].size, 5);
        assert_eq!(a.clips[2].offset, 96);
        assert_eq!(a.clips[2].size, 70);
        assert_eq!(a.hashes().unwrap().len(), 3);
    }

    #[test]
    fn a1_clip_in_other_file_has_no_path() {
        let raw = testkit::bundle(&[clip(10, None, &[1; 8]), clip(11, Some(V1), &[2; 8])]);
        let a = Audio::parse(&raw).unwrap().unwrap();
        assert_eq!(a.clips[0].path, None);
        assert_eq!(a.clips[1].path.as_deref(), Some(V1));
    }

    #[test]
    fn a1_first_container_entry_wins() {
        // two objects with the same path id: both get the path of the first container entry
        let raw = testkit::bundle(&[clip(7, Some(V1), &[1; 8]), clip(7, Some(V2), &[2; 8])]);
        let mut a = Audio::parse(&raw).unwrap().unwrap();
        assert_eq!(a.clips[0].path.as_deref(), Some(V1));
        assert_eq!(a.clips[1].path.as_deref(), Some(V1));
        assert_eq!(a.hashes().unwrap().len(), 1);
    }

    #[test]
    fn a1_bad_serialized_node_has_context() {
        let raw = rebuild(&three(), |n| n[0].2 = vec![0; 16]);
        let e = Audio::parse(&raw).err().unwrap();
        assert_eq!(format!("{e}"), "node 0");
        assert!(format!("{e:#}").starts_with("node 0: "));
    }

    fn no_resource_sf() -> Vec<u8> {
        testkit::serialized(
            &[(
                83,
                vec![(0, "AudioClip", "Base", -1, 0), (1, "int", "m_X", 4, 0)],
            )],
            &[(1, 0, vec![0; 4])],
        )
    }

    #[test]
    fn a1_clip_without_resource() {
        let raw = rebuild(&three(), |n| n[0].2 = no_resource_sf());
        assert_eq!(err(Audio::parse(&raw)), "AudioClip without m_Resource");
    }

    #[test]
    fn a1_serialized_without_audio_type_is_skipped() {
        let sf = testkit::serialized(
            &[(1, vec![(0, "GameObject", "Base", -1, 0)])],
            &[(1, 0, vec![])],
        );
        let raw = rebuild(&three(), |n| n[0].2 = sf);
        assert!(Audio::parse(&raw).unwrap().is_none());
    }

    #[test]
    fn a1_non_serialized_node_is_not_read() {
        // flags 0: the node is never parsed, so its content does not matter
        let raw = rebuild(&three(), |n| n[0].0 = 0);
        assert!(Audio::parse(&raw).unwrap().is_none());
    }

    // A2

    #[test]
    fn a2_stream_missing() {
        let raw = rebuild(&three(), |n| {
            n.pop();
        });
        let mut a = Audio::parse(&raw).unwrap().unwrap();
        assert_eq!(err(a.hashes()), format!("stream {STREAM} not in bundle"));
        assert_eq!(err(a.voices()), format!("stream {STREAM} not in bundle"));
    }

    #[test]
    fn a2_clip_past_end() {
        let raw = rebuild(&three(), |n| n[1].2.truncate(100));
        let mut a = Audio::parse(&raw).unwrap().unwrap();
        assert_eq!(err(a.hashes()), "clip past end of stream");
    }

    // A3

    #[test]
    fn a3_hashes() {
        let raw = three();
        let mut a = Audio::parse(&raw).unwrap().unwrap();
        assert_eq!(
            a.hashes().unwrap(),
            vec![
                (V1.to_string(), crate::sha1_hex(&[1; 40])),
                (SE.to_string(), crate::sha1_hex(&[2; 5])),
                (V2.to_string(), crate::sha1_hex(&[3; 70])),
            ]
        );
    }

    #[test]
    fn a3_skips_pathless_and_dedups() {
        let raw = testkit::bundle(&[
            clip(1, None, &[9; 3]),
            clip(2, Some(V1), &[1; 4]),
            clip(3, Some(V1), &[2; 4]),
            clip(4, Some(V2), &[3; 4]),
        ]);
        let mut a = Audio::parse(&raw).unwrap().unwrap();
        // distinct container entries with one path: hashes of the first clip with it
        assert_eq!(
            a.hashes().unwrap(),
            vec![
                (V1.to_string(), crate::sha1_hex(&[1; 4])),
                (V2.to_string(), crate::sha1_hex(&[3; 4])),
            ]
        );
    }

    // A4

    #[test]
    fn a4_voices_only_and_fields() {
        let raw = three();
        let mut a = Audio::parse(&raw).unwrap().unwrap();
        let v = a.voices().unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].0, V1);
        assert_eq!(v[0].2, vec![1; 40]);
        assert_eq!(v[1].0, V2);
        assert_eq!(v[1].2, vec![3; 70]);
        assert_eq!(
            v[0].1.keys().map(String::as_str).collect::<Vec<_>>(),
            FIELDS
        );
        assert_eq!(v[0].1["m_LoadType"], json!(1));
        assert_eq!(v[0].1["m_Channels"], json!(1));
        assert_eq!(v[0].1["m_Frequency"], json!(44100));
        assert_eq!(v[0].1["m_BitsPerSample"], json!(16));
        assert_eq!(v[0].1["m_Length"], json!(1.5));
        assert_eq!(v[0].1["m_IsTrackerFormat"], json!(false));
        assert_eq!(v[0].1["m_Ambisonic"], json!(false));
        assert_eq!(v[0].1["m_SubsoundIndex"], json!(0));
        assert_eq!(v[0].1["m_CompressionFormat"], json!(2));
    }

    #[test]
    fn a4_duplicates_not_merged_and_pathless_skipped() {
        let raw = testkit::bundle(&[
            clip(1, None, &[9; 3]),
            clip(2, Some(V1), &[1; 4]),
            clip(2, Some(V2), &[2; 4]),
        ]);
        let mut a = Audio::parse(&raw).unwrap().unwrap();
        let v = a.voices().unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].0.as_str(), v[1].0.as_str()), (V1, V1));
        assert_eq!((&v[0].2[..], &v[1].2[..]), (&[1u8; 4][..], &[2u8; 4][..]));
    }

    #[test]
    fn a4_non_finite_float_leaves_entry_out() {
        let raw = testkit::bundle(&[ClipSpec {
            length: f32::NAN,
            ..clip(1, Some(V1), &[1; 4])
        }]);
        let mut a = Audio::parse(&raw).unwrap().unwrap();
        let v = a.voices().unwrap();
        assert!(!v[0].1.contains_key("m_Length"));
        assert!(v[0].1.contains_key("m_Frequency"));
    }

    // A5

    #[test]
    fn a5_no_hit_keeps_node_data() {
        let raw = three();
        let a = Audio::parse(&raw).unwrap().unwrap();
        let (out, n) = a.replace(&HashMap::new()).unwrap();
        assert_eq!(n, 0);
        assert_eq!(node_datas(&out), node_datas(&raw));
        // same for a jp map that names no path of the bundle
        let m = Map::new();
        let jp = HashMap::from([("nope".to_string(), rep(&m, b"x"))]);
        let a = Audio::parse(&raw).unwrap().unwrap();
        let (out, n) = a.replace(&jp).unwrap();
        assert_eq!(n, 0);
        assert_eq!(node_datas(&out), node_datas(&raw));
    }

    #[test]
    fn a5_replace_one_clip() {
        let raw = three();
        let a = Audio::parse(&raw).unwrap().unwrap();
        let m = fields(json!({"m_Frequency": 48000, "m_Length": 2.25, "m_IsTrackerFormat": true}));
        let jp = HashMap::from([(V1.to_string(), rep(&m, &[7; 50]))]);
        let (out, n) = a.replace(&jp).unwrap();
        assert_eq!(n, 1);
        let mut b = Audio::parse(&out).unwrap().unwrap();
        assert_eq!(b.name, BUNDLE_NAME);
        let all = b.hashes().unwrap();
        assert_eq!(
            all,
            vec![
                (V1.to_string(), crate::sha1_hex(&[7; 50])),
                (SE.to_string(), crate::sha1_hex(&[2; 5])),
                (V2.to_string(), crate::sha1_hex(&[3; 70])),
            ]
        );
        let v = b.voices().unwrap();
        assert_eq!(v[0].1["m_Frequency"], json!(48000));
        assert_eq!(v[0].1["m_Length"], json!(2.25));
        assert_eq!(v[0].1["m_IsTrackerFormat"], json!(true));
        assert_eq!(v[0].1["m_Channels"], json!(1));
        assert_eq!(v[1].1["m_Frequency"], json!(44100));
        // layout: aligned offsets, exact sizes, no trailing padding
        for c in &b.clips {
            assert_eq!(c.offset % 32, 0);
        }
        assert_eq!(
            b.clips.iter().map(|c| c.size).collect::<Vec<_>>(),
            [50, 5, 70]
        );
        assert_eq!(
            b.clips.iter().map(|c| c.offset).collect::<Vec<_>>(),
            [0, 64, 96]
        );
        let nodes = node_datas(&out);
        assert_eq!(nodes[1].2.len(), 96 + 70);
        // the old clips' gaps are zero
        assert!(nodes[1].2[50..64].iter().all(|&x| x == 0));
        // node order, flags and names kept
        let old = node_datas(&raw);
        assert_eq!(nodes.len(), old.len());
        for (x, y) in nodes.iter().zip(&old) {
            assert_eq!((x.0, &x.1), (y.0, &y.1));
        }
        assert_eq!(nodes[0].1, CAB);
        assert_eq!(nodes[0].2.len(), old[0].2.len());
    }

    #[test]
    fn a5_only_expected_bytes_change() {
        let raw = three();
        let a = Audio::parse(&raw).unwrap().unwrap();
        let m = Map::new();
        let jp = HashMap::from([(V2.to_string(), rep(&m, &[3; 70]))]);
        let (out, n) = a.replace(&jp).unwrap();
        assert_eq!(n, 1);
        // same sizes and positions: the SerializedFile and the stream are unchanged
        assert_eq!(node_datas(&out), node_datas(&raw));
    }

    #[test]
    fn a5_replaced_counts_each_clip() {
        let raw = testkit::bundle(&[clip(1, Some(V1), &[1; 4]), clip(2, Some(V1), &[2; 4])]);
        // two container entries, one path: both clips are hit
        let a = Audio::parse(&raw).unwrap().unwrap();
        let m = Map::new();
        let jp = HashMap::from([(V1.to_string(), rep(&m, &[5; 6]))]);
        let (out, n) = a.replace(&jp).unwrap();
        assert_eq!(n, 2);
        let mut b = Audio::parse(&out).unwrap().unwrap();
        let v = b.voices().unwrap();
        assert_eq!((&v[0].2[..], &v[1].2[..]), (&[5u8; 6][..], &[5u8; 6][..]));
        assert_eq!(b.clips[1].offset, 32);
    }

    #[test]
    fn a5_stream_missing() {
        let raw = rebuild(&three(), |n| {
            n.pop();
        });
        let a = Audio::parse(&raw).unwrap().unwrap();
        let m = Map::new();
        let jp = HashMap::from([(V1.to_string(), rep(&m, b"x"))]);
        assert_eq!(
            err(a.replace(&jp)),
            format!("stream {STREAM} not in bundle")
        );
        // no hit: the missing stream is not looked at
        let a = Audio::parse(&raw).unwrap().unwrap();
        assert!(a.replace(&HashMap::new()).is_ok());
    }

    #[test]
    fn a5_unhit_clip_past_end() {
        let raw = rebuild(&three(), |n| n[1].2.truncate(100));
        let a = Audio::parse(&raw).unwrap().unwrap();
        let m = Map::new();
        let jp = HashMap::from([(V1.to_string(), rep(&m, b"x"))]);
        assert_eq!(err(a.replace(&jp)), format!("clip past end of {STREAM}"));
    }

    #[test]
    fn a5_hit_clip_past_end_is_fine() {
        // a hit clip's old bytes are never read
        let raw = rebuild(&three(), |n| n[1].2.truncate(100));
        let a = Audio::parse(&raw).unwrap().unwrap();
        let m = Map::new();
        let jp = HashMap::from([(V2.to_string(), rep(&m, b"x"))]);
        // the clip at 32 (SE) is still within 100; V2 at 64 + 70 is past the end but hit
        let (_, n) = a.replace(&jp).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn a5_node_data_error_comes_first() {
        // a node whose data is missing from the block stream: error before any stream lookup
        let mut raw = three();
        let len = raw.len();
        raw.truncate(len - 8);
        // either parse or the first node_data fails; both are the bundle's own errors
        match Audio::parse(&raw) {
            Err(_) => {}
            Ok(Some(a)) => assert!(a.replace(&HashMap::new()).is_err()),
            Ok(None) => panic!("expected an error"),
        }
    }

    // set

    #[test]
    fn set_missing_field() {
        assert_eq!(replace_err(json!({"m_Nope": 1})), "AudioClip field missing");
    }

    #[test]
    fn set_not_primitive() {
        assert_eq!(
            replace_err(json!({"m_Name": 1})),
            "AudioClip field is not a primitive"
        );
    }

    #[test]
    fn set_expected_number() {
        assert_eq!(
            replace_err(json!({"m_Length": "fast"})),
            "expected number, got \"fast\""
        );
        assert_eq!(
            replace_err(json!({"m_Length": true})),
            "expected number, got true"
        );
    }

    #[test]
    fn set_expected_integer() {
        assert_eq!(
            replace_err(json!({"m_Frequency": "x"})),
            "expected integer, got \"x\""
        );
        assert_eq!(
            replace_err(json!({"m_Frequency": 3.5})),
            "expected integer, got 3.5"
        );
        assert_eq!(
            replace_err(json!({"m_Frequency": 3.0})),
            "expected integer, got 3.0"
        );
        assert_eq!(
            replace_err(json!({"m_Frequency": null})),
            "expected integer, got null"
        );
    }

    #[test]
    fn set_first_error_wins() {
        assert_eq!(
            replace_err(json!({"m_Frequency": "x", "m_Nope": 1})),
            "expected integer, got \"x\""
        );
    }

    #[test]
    fn set_values_and_truncation() {
        let raw = three();
        let a = Audio::parse(&raw).unwrap().unwrap();
        let m = fields(json!({
            "m_Channels": 4_294_967_298u64, // 2^32 + 2: truncated to 4 bytes
            "m_BitsPerSample": -8,
            "m_Length": 3,                   // an integer is fine for a float field
            "m_Ambisonic": true,             // a bool is 0/1
            "m_SubsoundIndex": u64::MAX,     // as_u64 as i64 = -1
        }));
        let jp = HashMap::from([(V1.to_string(), rep(&m, b"abc"))]);
        let (out, _) = a.replace(&jp).unwrap();
        let mut b = Audio::parse(&out).unwrap().unwrap();
        let v = b.voices().unwrap();
        assert_eq!(v[0].1["m_Channels"], json!(2));
        assert_eq!(v[0].1["m_BitsPerSample"], json!(-8));
        assert_eq!(v[0].1["m_Length"], json!(3.0));
        assert_eq!(v[0].1["m_Ambisonic"], json!(true));
        assert_eq!(v[0].1["m_SubsoundIndex"], json!(-1));
        assert_eq!(v[0].2, b"abc");
    }

    #[test]
    fn set_offset_error_order() {
        // the replacement's bad field is met after the offsets were set, but nothing is returned on error
        let raw = three();
        let a = Audio::parse(&raw).unwrap().unwrap();
        let m = fields(json!({"m_Frequency": 1, "m_Nope": 1}));
        let jp = HashMap::from([(V1.to_string(), rep(&m, b"abc"))]);
        assert_eq!(err(a.replace(&jp)), "AudioClip field missing");
    }
}

#[cfg(test)]
mod diff;
#[cfg(test)]
mod oracle_v0;
