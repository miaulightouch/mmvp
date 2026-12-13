//! Test fixtures: a UnityFS bundle with a SerializedFile (format 22, type trees) holding one AssetBundle
//! and AudioClips, built here byte by byte.
//!
//! The layout follows the TW and JP clients as measured on 12/11 with mmvp's parsers and, independently,
//! UnityPy 1.25.4 (every referenced bundle of both clients' AssetPackages; 40 sample bundles per region
//! cross-checked, 0 mismatches): UnityFS 8, header flags 0x243 (LZ4HC, directory combined, block info
//! after the header, padded), engine 2021.3.51f1, SerializedFile 22 little-endian with type trees,
//! node flags 4 (serialized) and 0 (resource), `m_Source` = `archive:/<CAB>/<CAB>.resource`, clips
//! 32-byte aligned, every container `m_FileID` 0, and the AudioClip / AssetBundle type trees below
//! (one tree of each per client). No game data is in this public repository.
//!
//! Also the package files around the bundles (`.blob`, `index`) and a whole client folder of them
//! ([`write_client`]), and the one place the exploring tests read their seed ([`explore`]). Built with
//! `cfg(test)` here and, for the tests of the other crates, with the `testkit` feature.

const ALIGN_META: u32 = 0x4000;

/// One type-tree node: (level, type, name, byte size, meta flags).
pub(crate) type N = (u8, &'static str, &'static str, i32, u32);

/// The nodes of a string field `name` at `level`.
fn string(level: u8, name: &'static str, align: u32) -> Vec<N> {
    vec![
        (level, "string", name, -1, align),
        (level + 1, "Array", "Array", -1, ALIGN_META),
        (level + 2, "int", "size", 4, 0),
        (level + 2, "char", "data", 1, 0),
    ]
}

/// PPtr<Object> `name` at `level`.
fn pptr(level: u8, name: &'static str) -> Vec<N> {
    vec![
        (level, "PPtr<Object>", name, 12, 0),
        (level + 1, "int", "m_FileID", 4, 0),
        (level + 1, "SInt64", "m_PathID", 8, 0),
    ]
}

/// AssetInfo `name` at `level`.
fn asset_info(level: u8, name: &'static str) -> Vec<N> {
    let mut t = vec![
        (level, "AssetInfo", name, 20, 0),
        (level + 1, "int", "preloadIndex", 4, 0),
        (level + 1, "int", "preloadSize", 4, 0),
    ];
    t.extend(pptr(level + 1, "asset"));
    t
}

pub(crate) fn audio_clip_tree() -> Vec<N> {
    let mut t = vec![(0, "AudioClip", "Base", -1, 0)];
    t.extend(string(1, "m_Name", 0));
    t.extend([
        (1, "int", "m_LoadType", 4, 0),
        (1, "int", "m_Channels", 4, 0),
        (1, "int", "m_Frequency", 4, 0),
        (1, "int", "m_BitsPerSample", 4, 0),
        (1, "float", "m_Length", 4, 0),
        (1, "bool", "m_IsTrackerFormat", 1, 0),
        (1, "bool", "m_Ambisonic", 1, ALIGN_META),
        (1, "int", "m_SubsoundIndex", 4, 0),
        (1, "bool", "m_PreloadAudioData", 1, 0),
        (1, "bool", "m_LoadInBackground", 1, 0),
        (1, "bool", "m_Legacy3D", 1, ALIGN_META),
        (1, "StreamedResource", "m_Resource", -1, 0),
    ]);
    t.extend(string(2, "m_Source", 0));
    t.extend([
        (2, "FileSize", "m_Offset", 8, 0),
        (2, "UInt64", "m_Size", 8, 0),
        (1, "int", "m_CompressionFormat", 4, ALIGN_META),
    ]);
    t
}

pub(crate) fn asset_bundle_tree() -> Vec<N> {
    let mut t = vec![(0, "AssetBundle", "Base", -1, 0)];
    t.extend(string(1, "m_Name", 0));
    t.extend([
        (1, "vector", "m_PreloadTable", -1, 0),
        (2, "Array", "Array", -1, ALIGN_META),
        (3, "int", "size", 4, 0),
    ]);
    t.extend(pptr(3, "data"));
    t.extend([
        (1, "map", "m_Container", -1, 0),
        (2, "Array", "Array", -1, 0),
        (3, "int", "size", 4, 0),
        (3, "pair", "data", -1, 0),
    ]);
    t.extend(string(4, "first", 0));
    t.extend(asset_info(4, "second"));
    t.extend(asset_info(1, "m_MainAsset"));
    t.push((1, "unsigned int", "m_RuntimeCompatibility", 4, 0));
    t.extend(string(1, "m_AssetBundleName", 0));
    t.extend([
        (1, "vector", "m_Dependencies", -1, 0),
        (2, "Array", "Array", -1, ALIGN_META),
        (3, "int", "size", 4, 0),
    ]);
    t.extend(string(3, "data", 0));
    t.extend([
        (1, "bool", "m_IsStreamedSceneAssetBundle", 1, ALIGN_META),
        (1, "int", "m_ExplicitDataLayout", 4, 0),
        (1, "int", "m_PathFlags", 4, 0),
        (1, "map", "m_SceneHashes", -1, 0),
        (2, "Array", "Array", -1, 0),
        (3, "int", "size", 4, 0),
        (3, "pair", "data", -1, 0),
    ]);
    t.extend(string(4, "first", 0));
    t.extend(string(4, "second", 0));
    t
}

/// Little-endian object bytes, aligned relative to the object start like the reader.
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

/// An AudioClip in the fixture: its path id, container path (None: not in the container), and audio.
pub struct ClipSpec {
    pub path_id: i64,
    pub path: Option<&'static str>,
    pub frequency: i32,
    pub length: f32,
    pub data: Vec<u8>,
}

pub const BUNDLE_NAME: &str = "x/a.bundle";
pub const CAB: &str = "CAB-fixture";
/// The clients' engine version (UnityFS header and SerializedFile).
const ENGINE: &str = "2021.3.51f1";
/// Container path prefix of the entries that belong to another file.
pub const OTHER_FILE_PATH: &str = "assets/x/voice/other_file_vo_";

fn audio_clip(c: &ClipSpec, offset: u64) -> Vec<u8> {
    let mut w = W::default();
    w.str(&format!("clip{}", c.path_id))
        .i32(1)
        .i32(1)
        .i32(c.frequency)
        .i32(16)
        .f32(c.length)
        .u8(0)
        .u8(0)
        .align()
        .i32(0);
    w.u8(1).u8(0).u8(0).align(); // preload, load in background, legacy 3D
    w.str(&format!("archive:/{CAB}/{CAB}.resource"))
        .i64(offset as i64)
        .i64(c.data.len() as i64)
        .i32(2);
    w.0
}

fn asset_bundle(clips: &[ClipSpec]) -> Vec<u8> {
    let mut w = W::default();
    w.str(BUNDLE_NAME);
    w.i32(0); // empty preload table
              // a clip without a path still has a container entry with its path id, of another file (m_FileID 1)
    w.i32(clips.len() as i32);
    for c in clips {
        let (path, file) = match c.path {
            Some(p) => (p.to_string(), 0),
            None => (format!("{OTHER_FILE_PATH}{}", c.path_id), 1),
        };
        w.str(&path).i32(0).i32(0).i32(file).i64(c.path_id);
    }
    w.i32(0).i32(0).i32(0).i64(0); // main asset: none
    w.i32(1); // runtime compatibility
    w.str(BUNDLE_NAME);
    w.i32(0); // no dependencies
    w.u8(0).align(); // not a scene bundle
    w.i32(0).i32(0); // explicit data layout, path flags
    w.i32(0); // no scene hashes
    w.0
}

fn tree_bytes(nodes: &[N]) -> Vec<u8> {
    let mut sbuf: Vec<u8> = Vec::new();
    let at = |s: &str, sbuf: &mut Vec<u8>| {
        let o = sbuf.len() as u32;
        sbuf.extend(s.as_bytes());
        sbuf.push(0);
        o
    };
    let mut raw = Vec::new();
    for (i, &(level, ty, name, size, meta)) in nodes.iter().enumerate() {
        let (t, n) = (at(ty, &mut sbuf), at(name, &mut sbuf));
        raw.extend(1u16.to_le_bytes());
        raw.push(level);
        raw.push(0);
        raw.extend(t.to_le_bytes());
        raw.extend(n.to_le_bytes());
        raw.extend(size.to_le_bytes());
        raw.extend((i as i32).to_le_bytes());
        raw.extend(meta.to_le_bytes());
        raw.extend(0u64.to_le_bytes()); // ref type hash
    }
    let mut out = Vec::new();
    out.extend((nodes.len() as i32).to_le_bytes());
    out.extend((sbuf.len() as i32).to_le_bytes());
    out.extend(raw);
    out.extend(sbuf);
    out
}

/// A SerializedFile (format 22) of `types` (class id, tree) and `objects` (path id, type index, bytes).
pub fn serialized(types: &[(i32, Vec<N>)], objects: &[(i64, i32, Vec<u8>)]) -> Vec<u8> {
    let mut meta = Vec::new();
    meta.extend(format!("{ENGINE}\0").as_bytes());
    meta.extend(19i32.to_le_bytes()); // platform
    meta.push(1); // type trees
    meta.extend((types.len() as i32).to_le_bytes());
    for (class_id, tree) in types {
        meta.extend(class_id.to_le_bytes());
        meta.push(0);
        meta.extend((-1i16).to_le_bytes());
        meta.extend([0u8; 16]);
        meta.extend(tree_bytes(tree));
        meta.extend(0i32.to_le_bytes()); // dependencies
    }
    const HEADER: usize = 48;
    meta.extend((objects.len() as i32).to_le_bytes());
    let mut data = Vec::new();
    for (path_id, type_idx, bytes) in objects {
        meta.resize((HEADER + meta.len()).next_multiple_of(4) - HEADER, 0); // aligned in the file
        data.resize(data.len().next_multiple_of(8), 0);
        meta.extend(path_id.to_le_bytes());
        meta.extend((data.len() as i64).to_le_bytes());
        meta.extend((bytes.len() as u32).to_le_bytes());
        meta.extend(type_idx.to_le_bytes());
        data.extend(bytes);
    }
    meta.extend(0i32.to_le_bytes()); // script types
    meta.extend(0i32.to_le_bytes()); // externals
    meta.extend(0i32.to_le_bytes()); // ref types
    meta.push(0); // user information: empty string
    let data_offset = (HEADER + meta.len()).next_multiple_of(16);
    let mut out = Vec::new();
    out.extend([0u8; 8]);
    out.extend(22u32.to_be_bytes());
    out.extend([0u8; 4]);
    out.push(0); // little-endian
    out.extend([0u8; 3]);
    out.extend((meta.len() as u32).to_be_bytes());
    out.extend(((data_offset + data.len()) as i64).to_be_bytes());
    out.extend((data_offset as i64).to_be_bytes());
    out.extend(0i64.to_be_bytes());
    assert_eq!(out.len(), HEADER);
    out.extend(meta);
    out.resize(data_offset, 0);
    out.extend(data);
    out
}

/// A bundle with an AssetBundle (path id 1) naming the clips that have a path, the clips, and their
/// audio in one resource stream, each clip 32-byte aligned.
pub fn bundle(clips: &[ClipSpec]) -> Vec<u8> {
    let mut stream = Vec::new();
    let mut objects = vec![(1i64, 0i32, asset_bundle(clips))];
    for c in clips {
        stream.resize(stream.len().next_multiple_of(32), 0);
        objects.push((c.path_id, 1, audio_clip(c, stream.len() as u64)));
        stream.extend(&c.data);
    }
    let sf = serialized(
        &[(142, asset_bundle_tree()), (83, audio_clip_tree())],
        &objects,
    );
    let resource = format!("{CAB}.resource");
    game_layout(&[(4, CAB, &sf), (0, &resource, &stream)])
}

/// The clients' UnityFS layout (flags 0x243): LZ4HC blocks, the block info right after the header, padded
/// to 16 bytes. `unityfs::write_raw` writes the other layout (0xC2: block info at the end), which is what
/// `Audio::replace` produces.
fn game_layout(nodes: &[(u32, &str, &[u8])]) -> Vec<u8> {
    const LZ4HC: u32 = 3;
    let data: Vec<u8> = nodes.iter().flat_map(|n| n.2.iter().copied()).collect();
    let mut packed = Vec::new();
    let mut info = vec![0u8; 16];
    let chunks: Vec<&[u8]> = data.chunks(0x20000).collect();
    info.extend((chunks.len() as i32).to_be_bytes());
    for chunk in chunks {
        let c = lz4_flex::block::compress(chunk); // the reader decodes LZ4HC and LZ4 blocks alike
        info.extend((chunk.len() as u32).to_be_bytes());
        info.extend((c.len() as u32).to_be_bytes());
        info.extend((LZ4HC as u16).to_be_bytes());
        packed.extend(c);
    }
    info.extend((nodes.len() as i32).to_be_bytes());
    let mut off = 0u64;
    for (flags, name, d) in nodes {
        info.extend(off.to_be_bytes());
        info.extend((d.len() as u64).to_be_bytes());
        info.extend(flags.to_be_bytes());
        info.extend(name.as_bytes());
        info.push(0);
        off += d.len() as u64;
    }
    let info_c = lz4_flex::block::compress(&info);
    let mut out = Vec::new();
    out.extend(b"UnityFS\0");
    out.extend(8u32.to_be_bytes());
    out.extend(b"5.x.x\0");
    out.extend(format!("{ENGINE}\0").as_bytes());
    let size_at = out.len();
    out.extend(0i64.to_be_bytes());
    out.extend((info_c.len() as u32).to_be_bytes());
    out.extend((info.len() as u32).to_be_bytes());
    out.extend((LZ4HC | 0x40 | 0x200).to_be_bytes());
    out.resize(out.len().next_multiple_of(16), 0);
    out.extend(info_c);
    out.resize(out.len().next_multiple_of(16), 0);
    out.extend(packed);
    let size = out.len() as i64;
    out[size_at..size_at + 8].copy_from_slice(&size.to_be_bytes());
    out
}

/// A bundle with only an AssetBundle object: no audio.
pub fn bundle_without_audio() -> Vec<u8> {
    let sf = serialized(&[(142, asset_bundle_tree())], &[(1, 0, asset_bundle(&[]))]);
    game_layout(&[(4, CAB, &sf)])
}

/// A location in an index: (blob number with the Starter flag, slot).
pub type Loc = (u16, u16);

/// A `.blob` file: the header (magic, end of header, the end offset of every slot) and the bundles one
/// after the other. The same bytes as `blob::Writer` writes (the self-test below compares them).
pub fn blob(bundles: &[&[u8]]) -> Vec<u8> {
    let hdr_end = 8 + 4 * bundles.len() as u32;
    let mut out = Vec::new();
    out.extend(crate::blob::MAGIC.to_le_bytes());
    out.extend(hdr_end.to_le_bytes());
    let mut end = hdr_end;
    for b in bundles {
        end += b.len() as u32;
        out.extend(end.to_le_bytes());
    }
    bundles.iter().for_each(|b| out.extend(*b));
    out
}

/// A package `index`: the asset entries' locations, then the dependency groups (a location and the
/// locations it depends on), then the entry count again and four bytes per entry. 「推論」: what the
/// trailer holds is unknown; the reader (`index::locations`) checks only the count.
pub fn index(entries: &[Loc], deps: &[(Loc, Vec<Loc>)]) -> Vec<u8> {
    let loc = |out: &mut Vec<u8>, (b, s): Loc| {
        out.extend(b.to_le_bytes());
        out.extend(s.to_le_bytes());
    };
    let mut out = Vec::new();
    out.extend(crate::index::INDEX_MAGIC.to_le_bytes());
    out.extend((entries.len() as u32).to_le_bytes());
    entries.iter().for_each(|&l| loc(&mut out, l));
    out.extend((deps.len() as u32).to_le_bytes());
    for (l, on) in deps {
        loc(&mut out, *l);
        out.extend((on.len() as u32).to_le_bytes());
        on.iter().for_each(|&d| loc(&mut out, d));
    }
    out.extend((entries.len() as u32).to_le_bytes());
    out.extend(vec![0u8; 4 * entries.len()]);
    out
}

/// One package folder of a client: its path under the client root (one of `FAMILIES`), the blobs in it
/// (number, bundles by slot), and its `index`.
pub struct Package<'a> {
    pub dir: &'a str,
    pub blobs: Vec<(u16, Vec<Vec<u8>>)>,
    pub index: Vec<u8>,
}

/// Write the package folders of a client under `root`: `<dir>/<NNNN>.blob` and `<dir>/index`. Nothing is
/// written for the game's executable; the folder is a client that has never run.
pub fn write_client(root: &std::path::Path, packages: &[Package]) -> std::io::Result<()> {
    for p in packages {
        let dir = root.join(p.dir);
        std::fs::create_dir_all(&dir)?;
        for (n, bundles) in &p.blobs {
            let refs: Vec<&[u8]> = bundles.iter().map(|b| b.as_slice()).collect();
            std::fs::write(dir.join(format!("{n:04}.blob")), blob(&refs))?;
        }
        std::fs::write(dir.join("index"), &p.index)?;
    }
    Ok(())
}

/// How many cases and which seed an exploring test uses. The pull request's run: the fixed `cases` and
/// `seed` (the same every run). The daily run sets `MMVP_EXPLORE_SEED` (and `MMVP_EXPLORE_CASES`): the
/// run's own seed and `explore_cases`, printed once so that a failure can be run again with it.
/// -> (cases, seed)
pub fn explore(cases: u32, seed: u64, explore_cases: u32) -> (u32, u64) {
    let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
    match env("MMVP_EXPLORE_SEED") {
        Some(s) => {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| println!("exploring with MMVP_EXPLORE_SEED={s}"));
            (
                env("MMVP_EXPLORE_CASES").map_or(explore_cases, |c| c as u32),
                s,
            )
        }
        None => (cases, seed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{audio::Audio, blob as blob_file, index as index_file};
    use proptest::prelude::*;
    use std::collections::HashSet;

    fn clips() -> Vec<ClipSpec> {
        vec![ClipSpec {
            path_id: 2,
            path: Some("assets/x/voice/a_vo_01"),
            frequency: 44100,
            length: 1.0,
            data: vec![7; 64],
        }]
    }

    fn config() -> ProptestConfig {
        let (cases, seed) = explore(256, 0x6d6d_7670, 20_000);
        ProptestConfig {
            cases,
            failure_persistence: None,
            rng_seed: proptest::test_runner::RngSeed::Fixed(seed),
            ..ProptestConfig::default()
        }
    }

    proptest! {
        #![proptest_config(config())]

        /// `blob()` is what `blob::Writer` writes, and `blob::table` reads its slots back.
        #[test]
        fn the_blob_builder_matches_the_writer(
            bundles in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..40), 0..6)
        ) {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/testkit-tests/blob");
            std::fs::create_dir_all(&path).unwrap();
            let path = path.join("1.blob");
            let mut w = blob_file::Writer::create(path.clone(), bundles.len()).unwrap();
            for b in &bundles {
                w.append(b).unwrap();
            }
            w.finish().unwrap();
            let refs: Vec<&[u8]> = bundles.iter().map(|b| b.as_slice()).collect();
            let built = blob(&refs);
            prop_assert_eq!(&std::fs::read(&path).unwrap(), &built);
            let table = blob_file::table(&mut &built[..]).unwrap();
            prop_assert_eq!(table.len(), bundles.len());
            for ((start, end), b) in table.iter().zip(&bundles) {
                prop_assert_eq!(&built[*start as usize..*end as usize], b.as_slice());
            }
        }

        /// `index()` is read by `index::slots` (masking the flag) and `index::redirect_blobs`.
        #[test]
        fn the_index_builder_is_read_back(
            entries in proptest::collection::vec((0u16..0xFFFF, any::<u16>()), 0..8),
            deps in proptest::collection::vec(
                ((0u16..0xFFFF, any::<u16>()), proptest::collection::vec((0u16..0xFFFF, any::<u16>()), 0..4)),
                0..4
            ),
        ) {
            let idx = index(&entries, &deps);
            let want: HashSet<index_file::Key> =
                entries.iter().map(|&(b, s)| (b & index_file::MASK, s)).collect();
            prop_assert_eq!(index_file::slots(&idx).unwrap(), want);
            let ours: HashSet<u16> = entries
                .iter()
                .chain(deps.iter().flat_map(|(l, on)| std::iter::once(l).chain(on)))
                .map(|&(b, _)| b & index_file::MASK)
                .filter(|&b| index_file::is_ours(b))
                .collect();
            prop_assert_eq!(index_file::redirect_blobs(&idx).unwrap(), ours);
        }
    }

    /// A client folder written by `write_client`: the index names the slots, the blob holds a bundle the
    /// AudioClip reader finds its clip in.
    #[test]
    fn a_written_client_is_read_by_the_old_code() {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/testkit-tests/client");
        let _ = std::fs::remove_dir_all(&root);
        let bundle = bundle(&clips());
        write_client(
            &root,
            &[Package {
                dir: crate::FAMILIES[0][0],
                blobs: vec![(3, vec![bundle.clone(), bundle_without_audio()])],
                index: index(&[(3, 0), (3, 1)], &[((3, 1), vec![(3, 0)])]),
            }],
        )
        .unwrap();
        let dir = root.join(crate::FAMILIES[0][0]);
        let idx = std::fs::read(dir.join("index")).unwrap();
        assert_eq!(
            index_file::slots(&idx).unwrap(),
            [(3, 0), (3, 1)].into_iter().collect()
        );
        let raw = std::fs::read(dir.join("0003.blob")).unwrap();
        let table = blob_file::table(&mut &raw[..]).unwrap();
        let (start, end) = table[0];
        let mut audio = Audio::parse(&raw[start as usize..end as usize])
            .unwrap()
            .unwrap();
        assert_eq!(audio.voices().unwrap().len(), 1);
        let (start, end) = table[1];
        assert!(Audio::parse(&raw[start as usize..end as usize])
            .unwrap()
            .is_none());
    }

    #[test]
    fn explore_is_fixed_without_the_environment() {
        if std::env::var_os("MMVP_EXPLORE_SEED").is_none() {
            assert_eq!(explore(256, 5, 9), (256, 5));
        }
    }
}
