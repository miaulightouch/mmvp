//! AudioClips of one UnityFS bundle: discovery (name, container path, raw bytes) and replacement.
//!
//! Replacement rebuilds only the resource streams that receive JP audio (clips in their old order,
//! 32-byte aligned) and overwrites AudioClip fields in place: [確認] every field we change is
//! fixed-size, so no object moves and everything except the audio stays byte-identical.
use crate::serialized::SerializedFile;
use crate::typetree::{read_object, Val};
use crate::unityfs::{self, Bundle};
use anyhow::{anyhow, Context, Result};
use serde_json::{Map, Value};
use std::collections::HashMap;

const AUDIO_CLIP: i32 = 83;
const ASSET_BUNDLE: i32 = 142;
const NODE_SERIALIZED: u32 = 4;
const ALIGN: usize = 32;
/// AudioClip fields that describe the audio format; copied from JP when a clip is replaced.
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

struct Clip {
    node: usize,
    obj: usize, // object start inside the serialized node
    path: Option<String>,
    stream: String,
    offset: usize,
    size: usize,
    val: Val,
}

pub struct Audio<'a> {
    bundle: Bundle<'a>,
    /// AssetBundle.m_Name, identical in the JP and TW builds
    pub name: String,
    clips: Vec<Clip>,
}

/// One voice clip for the voice site: (container path, AudioClip format fields, raw audio).
pub type Voice = (String, Map<String, Value>, Vec<u8>);

/// JP replacement for one clip: AudioClip fields to overwrite and the raw audio.
pub struct Replacement<'a> {
    pub fields: &'a Map<String, Value>,
    pub data: Vec<u8>,
}

impl<'a> Audio<'a> {
    /// None if `raw` is not a UnityFS bundle or holds no AudioClip. Decompresses only up to the
    /// serialized files.
    pub fn parse(raw: &'a [u8]) -> Result<Option<Audio<'a>>> {
        if !raw.starts_with(b"UnityFS\0") {
            return Ok(None);
        }
        let mut bundle = Bundle::parse(raw)?;
        let (mut name, mut clips) = (String::new(), Vec::new());
        for ni in 0..bundle.nodes.len() {
            if bundle.nodes[ni].flags & NODE_SERIALIZED == 0 {
                continue;
            }
            let data = bundle.node_data(ni)?;
            let sf = SerializedFile::parse(data).with_context(|| format!("node {ni}"))?;
            if !sf.types.iter().any(|t| t.class_id == AUDIO_CLIP) {
                continue;
            }
            let sf = &sf;
            let objects = |class: i32| {
                sf.objects
                    .iter()
                    .filter(move |o| sf.types[o.type_idx].class_id == class)
            };
            let read = |o: &crate::serialized::Obj| {
                read_object(&sf.types[o.type_idx].tree, &data[o.start..o.start + o.size])
            };
            let mut paths: HashMap<i64, String> = HashMap::new();
            for o in objects(ASSET_BUNDLE) {
                let v = read(o)?;
                if name.is_empty() {
                    name = v
                        .get("m_Name")
                        .and_then(Val::str)
                        .unwrap_or_default()
                        .to_string();
                }
                for pair in v.get("m_Container").and_then(Val::arr).unwrap_or_default() {
                    let asset = pair.get("second").and_then(|s| s.get("asset"));
                    let (Some(path), Some(asset)) = (pair.get("first").and_then(Val::str), asset)
                    else {
                        continue;
                    };
                    if asset.get("m_FileID").and_then(Val::int) == Some(0) {
                        if let Some(id) = asset.get("m_PathID").and_then(Val::int) {
                            paths.entry(id).or_insert_with(|| path.to_string());
                        }
                    }
                }
            }
            for o in objects(AUDIO_CLIP) {
                let val = read(o)?;
                let res = val
                    .get("m_Resource")
                    .ok_or_else(|| anyhow!("AudioClip without m_Resource"))?;
                let src = res.get("m_Source").and_then(Val::str).unwrap_or_default();
                let num = |k| res.get(k).and_then(Val::int).unwrap_or(0) as usize;
                clips.push(Clip {
                    node: ni,
                    obj: o.start,
                    path: paths.get(&o.path_id).cloned(),
                    stream: src.rsplit('/').next().unwrap_or_default().to_string(),
                    offset: num("m_Offset"),
                    size: num("m_Size"),
                    val,
                });
            }
        }
        Ok((!clips.is_empty()).then_some(Audio {
            bundle,
            name,
            clips,
        }))
    }

    fn bytes(&mut self, i: usize) -> Result<&[u8]> {
        let c = &self.clips[i];
        let (s, e) = (c.offset, c.offset + c.size);
        let ri = self
            .bundle
            .node_index(&c.stream)
            .ok_or_else(|| anyhow!("stream {} not in bundle", c.stream))?;
        self.bundle
            .node_data(ri)?
            .get(s..e)
            .ok_or_else(|| anyhow!("clip past end of stream"))
    }

    /// (container path, SHA1 of the raw audio) of every clip with a path; first clip per path.
    pub fn hashes(&mut self) -> Result<Vec<(String, String)>> {
        let mut out: Vec<(String, String)> = Vec::new();
        for i in 0..self.clips.len() {
            let Some(path) = self.clips[i].path.clone() else {
                continue;
            };
            if !out.iter().any(|(p, _)| *p == path) {
                out.push((path, crate::sha1_hex(self.bytes(i)?)));
            }
        }
        Ok(out)
    }

    /// Voice clips for the voice site: (container path, AudioClip format fields, raw audio), in object
    /// order; clips without a container path or outside the voice filter are left out.
    pub fn voices(&mut self) -> Result<Vec<Voice>> {
        let mut out = Vec::new();
        for i in 0..self.clips.len() {
            let Some(path) = self.clips[i]
                .path
                .clone()
                .filter(|p| crate::site::is_voice(p))
            else {
                continue;
            };
            let val = &self.clips[i].val;
            let fields = FIELDS
                .iter()
                .filter_map(|k| Some((k.to_string(), val.get(k)?.json()?)))
                .collect();
            out.push((path, fields, self.bytes(i)?.to_vec()));
        }
        Ok(out)
    }

    /// Replace the clips whose container path is in `jp`. -> (new bundle, clips replaced)
    pub fn replace(mut self, jp: &HashMap<String, Replacement>) -> Result<(Vec<u8>, usize)> {
        let b = &mut self.bundle;
        let mut nodes: Vec<Vec<u8>> = (0..b.nodes.len())
            .map(|i| b.node_data(i).map(<[u8]>::to_vec))
            .collect::<Result<_>>()?;
        let hit = |c: &Clip| c.path.as_ref().is_some_and(|p| jp.contains_key(p));
        let streams: Vec<&str> = {
            let mut s: Vec<&str> = self
                .clips
                .iter()
                .filter(|c| hit(c))
                .map(|c| c.stream.as_str())
                .collect();
            s.sort();
            s.dedup();
            s
        };
        let mut replaced = 0;
        for stream in streams {
            let ri = b
                .node_index(stream)
                .ok_or_else(|| anyhow!("stream {stream} not in bundle"))?;
            let old = std::mem::take(&mut nodes[ri]);
            let mut clips: Vec<&Clip> = self.clips.iter().filter(|c| c.stream == stream).collect();
            clips.sort_by_key(|c| c.offset);
            let mut buf = Vec::with_capacity(old.len());
            for c in clips {
                let rep = c.path.as_ref().and_then(|p| jp.get(p));
                let data = match rep {
                    Some(r) => r.data.as_slice(),
                    None => old
                        .get(c.offset..c.offset + c.size)
                        .ok_or_else(|| anyhow!("clip past end of {stream}"))?,
                };
                buf.resize(buf.len().next_multiple_of(ALIGN), 0);
                let res = c.val.get("m_Resource").unwrap();
                let sf = &mut nodes[c.node];
                set(sf, c.obj, res.get("m_Offset"), &Value::from(buf.len()))?;
                set(sf, c.obj, res.get("m_Size"), &Value::from(data.len()))?;
                if let Some(r) = rep {
                    for (k, v) in r.fields {
                        set(sf, c.obj, c.val.get(k), v)?;
                    }
                    replaced += 1;
                }
                buf.extend_from_slice(data);
            }
            nodes[ri] = buf;
        }
        let out: Vec<(u32, &str, &[u8])> = b
            .nodes
            .iter()
            .zip(&nodes)
            .map(|(n, d)| (n.flags, n.name.as_str(), d.as_slice()))
            .collect();
        Ok((unityfs::write(b, &out), replaced))
    }
}

/// Overwrite one fixed-size primitive field (little-endian) at `base + field offset`.
fn set(buf: &mut [u8], base: usize, field: Option<&Val>, v: &Value) -> Result<()> {
    let field = field.ok_or_else(|| anyhow!("AudioClip field missing"))?;
    let (off, size) = field
        .loc()
        .ok_or_else(|| anyhow!("AudioClip field is not a primitive"))?;
    let bytes: Vec<u8> = match field {
        Val::Float { .. } => {
            let x = v
                .as_f64()
                .ok_or_else(|| anyhow!("expected number, got {v}"))?;
            if size == 4 {
                (x as f32).to_le_bytes().to_vec()
            } else {
                x.to_le_bytes().to_vec()
            }
        }
        _ => {
            let x = v
                .as_i64()
                .or_else(|| v.as_u64().map(|u| u as i64))
                .or_else(|| v.as_bool().map(i64::from));
            let x = x.ok_or_else(|| anyhow!("expected integer, got {v}"))?;
            x.to_le_bytes()[..size].to_vec()
        }
    };
    buf[base + off..base + off + size].copy_from_slice(&bytes);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serialized::TNode;
    use crate::testkit::{self, ClipSpec};

    fn audio(n: usize, seed: u8) -> Vec<u8> {
        (0..n)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
            .collect()
    }

    fn clips() -> Vec<ClipSpec> {
        vec![
            ClipSpec {
                path_id: 10,
                path: Some("assets/sound/voice/npc/a_vo_01.wav"),
                frequency: 44100,
                length: 1.5,
                data: audio(100, 1),
            },
            ClipSpec {
                path_id: 11,
                path: Some("assets/sound/sfx/door.wav"),
                frequency: 22050,
                length: 0.5,
                data: audio(70, 2),
            },
            ClipSpec {
                path_id: 12,
                path: None,
                frequency: 48000,
                length: 2.0,
                data: audio(33, 3),
            },
        ]
    }

    /// The fixture's AudioClip type tree as the parser reads it.
    fn clip_tree() -> Vec<TNode> {
        let raw = testkit::bundle(&clips());
        let mut b = Bundle::parse(&raw).unwrap();
        let sf = SerializedFile::parse(b.node_data(0).unwrap()).unwrap();
        sf.types
            .iter()
            .find(|t| t.class_id == AUDIO_CLIP)
            .unwrap()
            .tree
            .clone()
    }

    #[test]
    fn finds_the_name_paths_and_audio() {
        let raw = testkit::bundle(&clips());
        let mut a = Audio::parse(&raw).unwrap().expect("has clips");
        assert_eq!(a.name, testkit::BUNDLE_NAME);
        let want: Vec<(String, String)> = clips()
            .iter()
            .filter_map(|c| Some((c.path?.to_string(), crate::sha1_hex(&c.data))))
            .collect();
        assert_eq!(a.hashes().unwrap(), want); // the clip without a container path is left out
        let voices = a.voices().unwrap();
        assert_eq!(voices.len(), 1); // the door is not a voice
        let (path, fields, data) = &voices[0];
        assert_eq!(path, "assets/sound/voice/npc/a_vo_01.wav");
        assert_eq!(data, &clips()[0].data);
        assert_eq!(
            fields.keys().map(String::as_str).collect::<Vec<_>>(),
            FIELDS
        );
        assert_eq!(fields["m_Frequency"], 44100);
        assert_eq!(fields["m_Length"], 1.5);
        assert_eq!(fields["m_Ambisonic"], false);
    }

    #[test]
    fn not_a_bundle_or_no_audio_is_none() {
        assert!(Audio::parse(b"not a bundle").unwrap().is_none());
        assert!(Audio::parse(&testkit::bundle_without_audio())
            .unwrap()
            .is_none());
    }

    #[test]
    fn replace_changes_only_the_named_clip() {
        let raw = testkit::bundle(&clips());
        let jp_fields: Map<String, Value> = [
            ("m_Frequency".to_string(), Value::from(24000)),
            ("m_Length".to_string(), Value::from(3.25)),
        ]
        .into_iter()
        .collect();
        let jp_data = audio(250, 9);
        let jp = HashMap::from([(
            "assets/sound/voice/npc/a_vo_01.wav".to_string(),
            Replacement {
                fields: &jp_fields,
                data: jp_data.clone(),
            },
        )]);
        let (out, n) = Audio::parse(&raw).unwrap().unwrap().replace(&jp).unwrap();
        assert_eq!(n, 1);

        let mut after = Audio::parse(&out).unwrap().unwrap();
        let hashes = after.hashes().unwrap();
        assert_eq!(hashes[0].1, crate::sha1_hex(&jp_data));
        assert_eq!(hashes[1].1, crate::sha1_hex(&clips()[1].data)); // untouched clip, moved
        assert_eq!(after.bytes(2).unwrap(), clips()[2].data.as_slice()); // the one without a path too
        let v = &after.clips[0].val;
        assert_eq!(v.get("m_Frequency").and_then(Val::int), Some(24000));
        assert_eq!(
            v.get("m_Length").and_then(Val::json),
            Some(Value::from(3.25))
        );
        assert_eq!(v.get("m_Channels").and_then(Val::int), Some(1)); // not in the replacement
        for c in &after.clips {
            assert_eq!(c.offset % ALIGN, 0);
        }

        // the serialized file keeps its size and changes only in the overwritten fields
        let (mut before_b, mut after_b) =
            (Bundle::parse(&raw).unwrap(), Bundle::parse(&out).unwrap());
        let (sf0, sf1) = (
            before_b.node_data(0).unwrap().to_vec(),
            after_b.node_data(0).unwrap().to_vec(),
        );
        assert_eq!(sf0.len(), sf1.len());
        let changed = sf0.iter().zip(&sf1).filter(|(a, b)| a != b).count();
        assert!(
            changed > 0 && changed <= 4 + 4 + 8 * 6,
            "{changed} bytes changed"
        ); // frequency, length, offsets, sizes
    }

    #[test]
    fn replace_without_a_match_changes_nothing_but_the_packing() {
        let raw = testkit::bundle(&clips());
        let (out, n) = Audio::parse(&raw)
            .unwrap()
            .unwrap()
            .replace(&HashMap::new())
            .unwrap();
        assert_eq!(n, 0);
        let mut b = Bundle::parse(&out).unwrap();
        let mut a = Bundle::parse(&raw).unwrap();
        for i in 0..a.nodes.len() {
            assert_eq!(a.node_data(i).unwrap(), b.node_data(i).unwrap());
        }
    }

    #[test]
    fn a_field_of_the_wrong_kind_is_an_error() {
        let raw = testkit::bundle(&clips());
        let bad: Map<String, Value> = [("m_Frequency".to_string(), Value::from("fast"))]
            .into_iter()
            .collect();
        let jp = HashMap::from([(
            "assets/sound/voice/npc/a_vo_01.wav".to_string(),
            Replacement {
                fields: &bad,
                data: vec![1],
            },
        )]);
        assert!(Audio::parse(&raw).unwrap().unwrap().replace(&jp).is_err());
        let missing: Map<String, Value> = [("m_NoSuchField".to_string(), Value::from(1))]
            .into_iter()
            .collect();
        let jp = HashMap::from([(
            "assets/sound/voice/npc/a_vo_01.wav".to_string(),
            Replacement {
                fields: &missing,
                data: vec![1],
            },
        )]);
        assert!(Audio::parse(&raw).unwrap().unwrap().replace(&jp).is_err());
    }

    #[test]
    fn the_type_tree_reads_every_byte_or_fails() {
        let tree = clip_tree();
        let c = &clips()[0];
        let raw = testkit::bundle(std::slice::from_ref(c));
        let mut b = Bundle::parse(&raw).unwrap();
        let sf_bytes = b.node_data(0).unwrap().to_vec();
        let sf = SerializedFile::parse(&sf_bytes).unwrap();
        let o = sf
            .objects
            .iter()
            .find(|o| sf.types[o.type_idx].class_id == AUDIO_CLIP)
            .unwrap();
        let obj = &sf_bytes[o.start..o.start + o.size];
        assert!(read_object(&tree, obj).is_ok());
        assert!(read_object(&tree, &obj[..obj.len() - 1]).is_err()); // short
        let mut long = obj.to_vec();
        long.extend([0; 4]);
        assert!(read_object(&tree, &long)
            .unwrap_err()
            .to_string()
            .contains("type tree read"));
        assert!(read_object(&[], obj).is_err());
    }

    #[test]
    fn serialized_rejects_what_it_cannot_read() {
        let raw = testkit::bundle(&clips());
        let mut b = Bundle::parse(&raw).unwrap();
        let sf = b.node_data(0).unwrap().to_vec();
        let mut v21 = sf.clone();
        v21[8..12].copy_from_slice(&21u32.to_be_bytes());
        assert!(SerializedFile::parse(&v21).is_err());
        let mut big_endian = sf.clone();
        big_endian[16] = 1;
        assert!(SerializedFile::parse(&big_endian).is_err());
        assert!(SerializedFile::parse(&sf[..sf.len() - 1]).is_err()); // last object past the end
    }

    /// Where the UnityFS header flags are in the fixture bundles.
    const FLAGS_AT: usize =
        b"UnityFS\0".len() + 4 + b"5.x.x\0".len() + b"2021.3.51f1\0".len() + 8 + 4 + 4;

    fn header_flags(raw: &[u8]) -> u32 {
        u32::from_be_bytes(raw[FLAGS_AT..FLAGS_AT + 4].try_into().unwrap())
    }

    #[test]
    fn both_layouts_are_read() {
        let raw = testkit::bundle(&clips());
        assert_eq!(header_flags(&raw), 0x243); // the clients' layout: block info after the header
        let jp = HashMap::new();
        let (out, _) = Audio::parse(&raw).unwrap().unwrap().replace(&jp).unwrap();
        assert_eq!(header_flags(&out), 0xC2); // ours: block info at the end
        assert_eq!(
            Audio::parse(&out).unwrap().unwrap().hashes().unwrap(),
            Audio::parse(&raw).unwrap().unwrap().hashes().unwrap()
        );
    }

    #[test]
    fn an_encrypted_bundle_is_refused() {
        let mut raw = testkit::bundle(&clips());
        let flags_at = FLAGS_AT;
        let flags = u32::from_be_bytes(raw[flags_at..flags_at + 4].try_into().unwrap());
        raw[flags_at..flags_at + 4].copy_from_slice(&(flags | 0x400).to_be_bytes());
        assert!(Audio::parse(&raw)
            .err()
            .expect("refused")
            .to_string()
            .contains("encrypted"));
    }
}
