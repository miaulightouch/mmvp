//! UnityFS asset bundles (format versions 6 to 8): parsing with lazy block decompression, and
//! writing an LZ4-packed bundle with the layout of `save(packer="lz4")`.
//!
//! A bundle is a big-endian header, a compressed block table (`info`) listing the data blocks and
//! the nodes (files) inside the decompressed stream, and the data blocks. Encrypted bundles are not
//! supported. Blocks are decompressed only as far as a node read needs.

use crate::rd::Rd;
use anyhow::{anyhow, Context, Result};

/// Size of the chunks the written bundle data is split into.
const CHUNK: usize = 0x20000;
/// Mask of the compression type in the bundle flags and in the block flags.
const COMPRESSION_MASK: u32 = 0x3F;
/// Bundle flag: block table and node table are combined (set by the writer, not interpreted).
const FLAG_COMBINED: u32 = 0x40;
/// Bundle flag: the block table is at the end of the file.
const FLAG_INFO_AT_END: u32 = 0x80;
/// Bundle flag: padding after the block table at the start.
const FLAG_PAD_AT_START: u32 = 0x200;
/// Bundle flag: encrypted.
const FLAG_ENCRYPTED: u32 = 0x400;

/// A node (file) of the bundle: its place in the decompressed stream.
#[derive(Clone, Debug)]
pub struct Node {
    /// Offset of the node's data in the decompressed stream.
    pub offset: u64,
    /// Size of the node's data.
    pub size: u64,
    /// Node flags.
    pub flags: u32,
    /// Node name.
    pub name: String,
}

/// One data block of the bundle.
struct Block {
    /// Declared decompressed size.
    usize: usize,
    /// Compressed size.
    csize: usize,
    /// Block flags (the low 6 bits give the compression).
    flags: u16,
    /// Offset of the compressed bytes in the bundle.
    src: usize,
}

/// A parsed UnityFS bundle. Blocks are decompressed on demand by `node_data`.
pub struct Bundle<'a> {
    /// Format version.
    pub version: u32,
    /// Player version string.
    pub player_ver: String,
    /// Engine version string.
    pub engine_ver: String,
    /// The nodes in table order.
    pub nodes: Vec<Node>,
    raw: &'a [u8],
    blocks: Vec<Block>,
    /// Number of blocks already decompressed into `data`.
    next: usize,
    /// The decompressed stream so far.
    data: Vec<u8>,
}

/// Decompresses `src` with compression type `comp` (0 none, 2 and 3 LZ4) into `usize` bytes.
fn decompress(src: &[u8], usize: usize, comp: u32) -> Result<Vec<u8>> {
    match comp {
        0 => Ok(src.to_vec()),
        2 | 3 => lz4_flex::block::decompress(src, usize).context("lz4 decompress"),
        _ => Err(anyhow!("unsupported compression {comp}")),
    }
}

impl<'a> Bundle<'a> {
    /// Parses the header, the block table and the node table. No block is decompressed yet.
    pub fn parse(raw: &'a [u8]) -> Result<Self> {
        let mut r = Rd::new(raw, true);
        if r.cstr()? != "UnityFS" {
            return Err(anyhow!("not UnityFS"));
        }
        let version = r.u32()?;
        let player_ver = r.cstr()?;
        let engine_ver = r.cstr()?;
        r.i64()?;
        let ci_size = r.u32()? as usize;
        let ui_size = r.u32()? as usize;
        let flags = r.u32()?;

        if flags & FLAG_ENCRYPTED != 0 {
            return Err(anyhow!("encrypted bundle"));
        }
        if version >= 7 {
            r.align(16);
        }

        let info_c = if flags & FLAG_INFO_AT_END != 0 {
            let start = raw
                .len()
                .checked_sub(ci_size)
                .ok_or_else(|| anyhow!("block info past start of bundle"))?;
            &raw[start..]
        } else {
            r.take(ci_size)?
        };
        if flags & FLAG_PAD_AT_START != 0 && flags & FLAG_INFO_AT_END == 0 {
            r.align(16);
        }

        let info = decompress(info_c, ui_size, flags & COMPRESSION_MASK)?;

        let mut ir = Rd::new(&info, true);
        ir.take(16)?;
        let nb = ir.i32()? as usize;
        let mut src = r.pos;
        let mut blocks = Vec::new();
        for _ in 0..nb {
            let usize = ir.u32()? as usize;
            let csize = ir.u32()? as usize;
            let bflags = ir.u16()?;
            blocks.push(Block {
                usize,
                csize,
                flags: bflags,
                src,
            });
            src = src.saturating_add(csize);
        }
        if src > raw.len() {
            return Err(anyhow!("block data past end of bundle"));
        }

        let nn = ir.i32()? as usize;
        let mut nodes = Vec::new();
        for _ in 0..nn {
            let offset = ir.u64()?;
            let size = ir.u64()?;
            let nflags = ir.u32()?;
            let name = ir.cstr()?;
            nodes.push(Node {
                offset,
                size,
                flags: nflags,
                name,
            });
        }

        Ok(Bundle {
            version,
            player_ver,
            engine_ver,
            nodes,
            raw,
            blocks,
            next: 0,
            data: Vec::new(),
        })
    }

    /// The data of node `i`, decompressing blocks as far as needed.
    pub fn node_data(&mut self, i: usize) -> Result<&[u8]> {
        let (o, s) = (self.nodes[i].offset as usize, self.nodes[i].size as usize);
        let end = o
            .checked_add(s)
            .ok_or_else(|| anyhow!("bundle data shorter than node table says"))?;
        self.ensure(end)?;
        Ok(&self.data[o..end])
    }

    /// Decompresses blocks until the stream holds at least `end` bytes or no block remains.
    fn ensure(&mut self, end: usize) -> Result<()> {
        while self.data.len() < end && self.next < self.blocks.len() {
            let b = &self.blocks[self.next];
            let bytes = decompress(
                &self.raw[b.src..b.src + b.csize],
                b.usize,
                u32::from(b.flags) & COMPRESSION_MASK,
            )?;
            self.data.extend_from_slice(&bytes);
            self.next += 1;
        }
        if self.data.len() < end {
            return Err(anyhow!("bundle data shorter than node table says"));
        }
        Ok(())
    }

    /// The index of the first node named `name`.
    pub fn node_index(&self, name: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.name == name)
    }
}

/// Writes a bundle with the version and strings of `like` and the given nodes `(flags, name, data)`.
pub fn write(like: &Bundle, nodes: &[(u32, &str, &[u8])]) -> Vec<u8> {
    write_raw(like.version, &like.player_ver, &like.engine_ver, nodes)
}

/// Writes an LZ4 bundle: data split into 0x20000-byte chunks (stored raw when LZ4 does not shrink
/// them), block table at the end of the file.
fn write_raw(
    version: u32,
    player_ver: &str,
    engine_ver: &str,
    nodes: &[(u32, &str, &[u8])],
) -> Vec<u8> {
    let file_data: Vec<u8> = nodes.iter().flat_map(|n| n.2.iter().copied()).collect();
    // (usize, csize, flags, bytes)
    let mut blocks: Vec<(usize, usize, u16, Vec<u8>)> = Vec::new();
    for chunk in file_data.chunks(CHUNK) {
        let c = lz4_flex::block::compress(chunk);
        if c.len() >= chunk.len() {
            blocks.push((chunk.len(), chunk.len(), 0, chunk.to_vec()));
        } else {
            blocks.push((chunk.len(), c.len(), 2, c));
        }
    }

    let mut info: Vec<u8> = vec![0u8; 16];
    info.extend_from_slice(&(blocks.len() as i32).to_be_bytes());
    for (us, cs, fl, _) in &blocks {
        info.extend_from_slice(&(*us as u32).to_be_bytes());
        info.extend_from_slice(&(*cs as u32).to_be_bytes());
        info.extend_from_slice(&fl.to_be_bytes());
    }
    info.extend_from_slice(&(nodes.len() as i32).to_be_bytes());
    let mut offset = 0u64;
    for (fl, name, data) in nodes {
        info.extend_from_slice(&offset.to_be_bytes());
        info.extend_from_slice(&(data.len() as u64).to_be_bytes());
        info.extend_from_slice(&fl.to_be_bytes());
        info.extend_from_slice(name.as_bytes());
        info.push(0);
        offset += data.len() as u64;
    }
    let info_c = lz4_flex::block::compress(&info);

    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"UnityFS\0");
    out.extend_from_slice(&version.to_be_bytes());
    out.extend_from_slice(player_ver.as_bytes());
    out.push(0);
    out.extend_from_slice(engine_ver.as_bytes());
    out.push(0);
    let size_pos = out.len();
    out.extend_from_slice(&0i64.to_be_bytes());
    out.extend_from_slice(&(info_c.len() as u32).to_be_bytes());
    out.extend_from_slice(&(info.len() as u32).to_be_bytes());
    out.extend_from_slice(&(2 | FLAG_COMBINED | FLAG_INFO_AT_END).to_be_bytes());
    if version >= 7 {
        while !out.len().is_multiple_of(16) {
            out.push(0);
        }
    }
    for (_, _, _, bytes) in &blocks {
        out.extend_from_slice(bytes);
    }
    out.extend_from_slice(&info_c);
    let total = out.len() as i64;
    out[size_pos..size_pos + 8].copy_from_slice(&total.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic pseudo-random bytes (incompressible for LZ4).
    fn noise(n: usize, mut seed: u64) -> Vec<u8> {
        (0..n)
            .map(|_| {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (seed >> 33) as u8
            })
            .collect()
    }

    fn lz4_block(data: &[u8]) -> (usize, Vec<u8>, u16) {
        (data.len(), lz4_flex::block::compress(data), 2)
    }

    fn raw_block(data: &[u8]) -> (usize, Vec<u8>, u16) {
        (data.len(), data.to_vec(), 0)
    }

    type TestNode<'a> = (u64, u64, u32, &'a str);
    /// (declared size, stored bytes, block flags)
    type TestBlock = (usize, Vec<u8>, u16);

    /// The uncompressed `info` structure.
    fn info_bytes(blocks: &[(usize, Vec<u8>, u16)], nodes: &[TestNode]) -> Vec<u8> {
        let mut i = vec![0u8; 16];
        i.extend_from_slice(&(blocks.len() as i32).to_be_bytes());
        for (us, c, fl) in blocks {
            i.extend_from_slice(&(*us as u32).to_be_bytes());
            i.extend_from_slice(&(c.len() as u32).to_be_bytes());
            i.extend_from_slice(&fl.to_be_bytes());
        }
        i.extend_from_slice(&(nodes.len() as i32).to_be_bytes());
        for (o, s, f, n) in nodes {
            i.extend_from_slice(&o.to_be_bytes());
            i.extend_from_slice(&s.to_be_bytes());
            i.extend_from_slice(&f.to_be_bytes());
            i.extend_from_slice(n.as_bytes());
            i.push(0);
        }
        i
    }

    fn pad16(v: &mut Vec<u8>) {
        while !v.len().is_multiple_of(16) {
            v.push(0);
        }
    }

    /// Hand-made bundle. `info_comp` is 0 (stored) or 2 (LZ4) and goes into the low flag bits;
    /// `extra` are the other flag bits (0x80 at end, 0x200 pad).
    fn build(
        version: u32,
        info_comp: u32,
        extra: u32,
        blocks: &[(usize, Vec<u8>, u16)],
        nodes: &[TestNode],
    ) -> Vec<u8> {
        let info = info_bytes(blocks, nodes);
        let info_c = match info_comp {
            0 => info.clone(),
            _ => lz4_flex::block::compress(&info),
        };
        let flags = info_comp | extra;
        let mut o = Vec::new();
        o.extend_from_slice(b"UnityFS\0");
        o.extend_from_slice(&version.to_be_bytes());
        o.extend_from_slice(b"5.x.x\0");
        o.extend_from_slice(b"2022.3.0f1\0");
        o.extend_from_slice(&0i64.to_be_bytes());
        o.extend_from_slice(&(info_c.len() as u32).to_be_bytes());
        o.extend_from_slice(&(info.len() as u32).to_be_bytes());
        o.extend_from_slice(&flags.to_be_bytes());
        if version >= 7 {
            pad16(&mut o);
        }
        let at_end = extra & 0x80 != 0;
        if !at_end {
            o.extend_from_slice(&info_c);
            if extra & 0x200 != 0 {
                pad16(&mut o);
            }
        }
        for (_, c, _) in blocks {
            o.extend_from_slice(c);
        }
        if at_end {
            o.extend_from_slice(&info_c);
        }
        let n = o.len() as i64;
        let pos = 8 + 4 + 6 + 11;
        o[pos..pos + 8].copy_from_slice(&n.to_be_bytes());
        o
    }

    fn simple_blocks() -> (Vec<TestBlock>, Vec<TestNode<'static>>, Vec<u8>) {
        let d1: Vec<u8> = (0..100u8).collect();
        let d2: Vec<u8> = vec![7u8; 5000];
        let blocks = vec![lz4_block(&d1), raw_block(&d2)];
        let nodes: Vec<TestNode> = vec![(0, 100, 4, "first"), (100, 5000, 0, "second")];
        let mut all = d1;
        all.extend_from_slice(&d2);
        (blocks, nodes, all)
    }

    #[test]
    fn not_unityfs() {
        let e = Bundle::parse(b"UnityWeb\0\0\0\0\x06").err().unwrap();
        assert_eq!(e.to_string(), "not UnityFS");
        let e = Bundle::parse(b"").err().unwrap();
        assert_eq!(e.to_string(), "unterminated string");
        let e = Bundle::parse(b"UnityFS").err().unwrap();
        assert_eq!(e.to_string(), "unterminated string");
    }

    #[test]
    fn truncated_header() {
        let e = Bundle::parse(b"UnityFS\0\0\0").err().unwrap();
        assert_eq!(e.to_string(), "read past end (8 + 4 > 10)");
        let full = build(6, 0, 0, &[], &[]);
        for cut in [13, 20, 29, 40, 45] {
            let e = Bundle::parse(&full[..cut]).err().unwrap();
            let m = e.to_string();
            assert!(
                m.starts_with("read past end (") || m == "unterminated string",
                "{cut}: {m}"
            );
        }
    }

    #[test]
    fn encrypted_bundle() {
        let mut b = build(6, 0, 0, &[], &[]);
        let fpos = 8 + 4 + 6 + 11 + 8 + 4 + 4;
        let f = u32::from_be_bytes(b[fpos..fpos + 4].try_into().unwrap()) | 0x400;
        b[fpos..fpos + 4].copy_from_slice(&f.to_be_bytes());
        let e = Bundle::parse(&b).err().unwrap();
        assert_eq!(e.to_string(), "encrypted bundle");
    }

    #[test]
    fn encrypted_is_checked_before_info() {
        // Info size is bogus, but the encrypted check comes first.
        let mut o = Vec::new();
        o.extend_from_slice(b"UnityFS\0");
        o.extend_from_slice(&6u32.to_be_bytes());
        o.extend_from_slice(b"a\0b\0");
        o.extend_from_slice(&0i64.to_be_bytes());
        o.extend_from_slice(&999u32.to_be_bytes());
        o.extend_from_slice(&999u32.to_be_bytes());
        o.extend_from_slice(&0x402u32.to_be_bytes());
        assert_eq!(
            Bundle::parse(&o).err().unwrap().to_string(),
            "encrypted bundle"
        );
    }

    #[test]
    fn parses_info_at_start_and_at_end() {
        let (blocks, nodes, all) = simple_blocks();
        for (ver, comp, extra) in [
            (6u32, 2u32, 0u32),
            (6, 0, 0),
            (7, 2, 0),
            (8, 2, 0x80),
            (6, 2, 0x80),
            (7, 0, 0x80),
            (7, 2, 0x200),
            (6, 2, 0x200),
            (7, 2, 0x280),
            (6, 2, 0x40),
            (6, 2, 0xC0),
        ] {
            let raw = build(ver, comp, extra, &blocks, &nodes);
            let mut b = Bundle::parse(&raw).unwrap();
            let tag = format!("v{ver} comp{comp} extra{extra:#x}");
            assert_eq!(b.version, ver, "{tag}");
            assert_eq!(b.player_ver, "5.x.x", "{tag}");
            assert_eq!(b.engine_ver, "2022.3.0f1", "{tag}");
            assert_eq!(b.nodes.len(), 2, "{tag}");
            assert_eq!(b.nodes[0].flags, 4);
            assert_eq!(b.nodes[1].name, "second");
            assert_eq!(b.nodes[1].offset, 100);
            assert_eq!(b.nodes[1].size, 5000);
            assert_eq!(b.node_data(0).unwrap(), &all[..100], "{tag}");
            assert_eq!(b.node_data(1).unwrap(), &all[100..], "{tag}");
        }
    }

    #[test]
    fn pad_flag_aligns_blocks_after_info_only_when_info_at_start() {
        // Info at start with pad: blocks start at a 16-multiple after the info.
        let (blocks, nodes, all) = simple_blocks();
        let raw = build(6, 2, 0x200, &blocks, &nodes);
        let mut b = Bundle::parse(&raw).unwrap();
        assert_eq!(b.blocks[0].src % 16, 0);
        assert_eq!(b.node_data(1).unwrap(), &all[100..]);
        // The same bytes parsed as if no pad: the block source would be unaligned, so the data
        // would be wrong or fail; so check the layout without the flag differs.
        let raw2 = build(6, 2, 0, &blocks, &nodes);
        let b2 = Bundle::parse(&raw2).unwrap();
        assert_ne!(
            b2.blocks[0].src % 16,
            0,
            "test layout must be unaligned without the pad flag"
        );
        // Info at end with 0x200: no align after the (absent) info; blocks follow the header directly.
        let raw3 = build(6, 2, 0x280, &blocks, &nodes);
        let b3 = Bundle::parse(&raw3).unwrap();
        assert_eq!(b3.blocks[0].src, 8 + 4 + 6 + 11 + 8 + 12);
    }

    #[test]
    fn version_7_aligns_header_end() {
        let (blocks, nodes, all) = simple_blocks();
        let hdr = 8 + 4 + 6 + 11 + 8 + 12;
        assert_eq!(hdr, 49);
        let b6 = build(6, 2, 0x80, &blocks, &nodes);
        assert_eq!(Bundle::parse(&b6).unwrap().blocks[0].src, 49);
        let b7 = build(7, 2, 0x80, &blocks, &nodes);
        let mut p7 = Bundle::parse(&b7).unwrap();
        assert_eq!(p7.blocks[0].src, 64);
        assert_eq!(p7.node_data(1).unwrap(), &all[100..]);
        let b8 = build(8, 2, 0, &blocks, &nodes);
        let p8 = Bundle::parse(&b8).unwrap();
        // info follows the aligned header, blocks right after it
        assert!(p8.blocks[0].src > 64);
    }

    #[test]
    fn version_7_with_header_already_aligned_does_not_pad() {
        let mut o = Vec::new();
        o.extend_from_slice(b"UnityFS\0");
        o.extend_from_slice(&7u32.to_be_bytes());
        o.extend_from_slice(b"abc\0");
        o.extend_from_slice(b"abcdefghijk\0");
        o.extend_from_slice(&0i64.to_be_bytes());
        let info = info_bytes(&[raw_block(b"xy")], &[(0, 2, 0, "n")]);
        o.extend_from_slice(&(info.len() as u32).to_be_bytes());
        o.extend_from_slice(&(info.len() as u32).to_be_bytes());
        o.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(o.len(), 48);
        o.extend_from_slice(&info);
        o.extend_from_slice(b"xy");
        let mut b = Bundle::parse(&o).unwrap();
        assert_eq!(b.node_data(0).unwrap(), b"xy");
    }

    #[test]
    fn unsupported_compression() {
        let info = info_bytes(&[], &[]);
        for comp in [1u32, 4, 5] {
            let mut o = Vec::new();
            o.extend_from_slice(b"UnityFS\0");
            o.extend_from_slice(&6u32.to_be_bytes());
            o.extend_from_slice(b"a\0b\0");
            o.extend_from_slice(&0i64.to_be_bytes());
            o.extend_from_slice(&(info.len() as u32).to_be_bytes());
            o.extend_from_slice(&(info.len() as u32).to_be_bytes());
            o.extend_from_slice(&(comp | 0x40).to_be_bytes());
            o.extend_from_slice(&info);
            let e = Bundle::parse(&o).err().unwrap();
            assert_eq!(e.to_string(), format!("unsupported compression {comp}"));
        }
    }

    #[test]
    fn lz4_info_error_has_context() {
        let (blocks, nodes, _) = simple_blocks();
        let mut raw = build(6, 2, 0x80, &blocks, &nodes);
        let ci = u32::from_be_bytes(raw[37..41].try_into().unwrap()) as usize;
        let n = raw.len();
        for b in &mut raw[n - ci..] {
            *b = 0xFF;
        }
        let e = Bundle::parse(&raw).err().unwrap();
        assert_eq!(e.to_string(), "lz4 decompress");
        assert!(format!("{e:#}").starts_with("lz4 decompress: "), "{e:#}");
    }

    #[test]
    fn decompress_helper() {
        assert_eq!(decompress(b"abc", 99, 0).unwrap(), b"abc");
        let c = lz4_flex::block::compress(b"hello hello hello hello");
        for comp in [2, 3] {
            assert_eq!(
                decompress(&c, 23, comp).unwrap(),
                b"hello hello hello hello"
            );
        }
        let e = decompress(&c, 5, 2).unwrap_err();
        assert_eq!(e.to_string(), "lz4 decompress");
        let e = decompress(b"", 1 << 30, 2).unwrap_err();
        assert_eq!(e.to_string(), "lz4 decompress");
        let e = decompress(b"x", 1, 1).unwrap_err();
        assert_eq!(e.to_string(), "unsupported compression 1");
        assert_eq!(
            decompress(b"x", 1, 63).unwrap_err().to_string(),
            "unsupported compression 63"
        );
    }

    #[test]
    fn info_at_end_larger_than_file() {
        let (blocks, nodes, _) = simple_blocks();
        let mut raw = build(6, 2, 0x80, &blocks, &nodes);
        // Set ci_size to something bigger than the file.
        let pos = 8 + 4 + 6 + 11 + 8;
        raw[pos..pos + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(Bundle::parse(&raw).is_err());
    }

    #[test]
    fn info_past_end_when_at_start() {
        let (blocks, nodes, _) = simple_blocks();
        let raw = build(6, 2, 0, &blocks, &nodes);
        let e = Bundle::parse(&raw[..50]).err().unwrap();
        assert!(e.to_string().starts_with("read past end ("), "{e}");
    }

    #[test]
    fn block_data_past_end() {
        let (blocks, nodes, _) = simple_blocks();
        let raw = build(6, 2, 0, &blocks, &nodes);
        let e = Bundle::parse(&raw[..raw.len() - 1]).err().unwrap();
        assert_eq!(e.to_string(), "block data past end of bundle");
        // Exactly fitting is fine.
        assert!(Bundle::parse(&raw).is_ok());
        // A block table with no blocks never fails this check.
        let raw = build(6, 2, 0, &[], &[]);
        assert!(Bundle::parse(&raw).is_ok());
    }

    #[test]
    fn truncated_info_content() {
        // info with block count 3 but data for one
        let mut info = vec![0u8; 16];
        info.extend_from_slice(&3i32.to_be_bytes());
        info.extend_from_slice(&[0u8; 10]);
        let mut o = Vec::new();
        o.extend_from_slice(b"UnityFS\0");
        o.extend_from_slice(&6u32.to_be_bytes());
        o.extend_from_slice(b"a\0b\0");
        o.extend_from_slice(&0i64.to_be_bytes());
        o.extend_from_slice(&(info.len() as u32).to_be_bytes());
        o.extend_from_slice(&(info.len() as u32).to_be_bytes());
        o.extend_from_slice(&0u32.to_be_bytes());
        o.extend_from_slice(&info);
        let e = Bundle::parse(&o).err().unwrap();
        assert!(e.to_string().starts_with("read past end ("), "{e}");

        // Unterminated node name.
        let mut info = info_bytes(&[], &[(0, 0, 0, "abc")]);
        info.pop();
        let mut o = Vec::new();
        o.extend_from_slice(b"UnityFS\0");
        o.extend_from_slice(&6u32.to_be_bytes());
        o.extend_from_slice(b"a\0b\0");
        o.extend_from_slice(&0i64.to_be_bytes());
        o.extend_from_slice(&(info.len() as u32).to_be_bytes());
        o.extend_from_slice(&(info.len() as u32).to_be_bytes());
        o.extend_from_slice(&0u32.to_be_bytes());
        o.extend_from_slice(&info);
        let e = Bundle::parse(&o).err().unwrap();
        assert_eq!(e.to_string(), "unterminated string");
    }

    #[test]
    fn data_after_last_node_is_ignored() {
        let mut info = info_bytes(&[raw_block(b"hi")], &[(0, 2, 1, "n")]);
        info.extend_from_slice(&[9u8; 20]);
        let mut o = Vec::new();
        o.extend_from_slice(b"UnityFS\0");
        o.extend_from_slice(&6u32.to_be_bytes());
        o.extend_from_slice(b"a\0b\0");
        o.extend_from_slice(&0i64.to_be_bytes());
        o.extend_from_slice(&(info.len() as u32).to_be_bytes());
        o.extend_from_slice(&(info.len() as u32).to_be_bytes());
        o.extend_from_slice(&0u32.to_be_bytes());
        o.extend_from_slice(&info);
        o.extend_from_slice(b"hi");
        let mut b = Bundle::parse(&o).unwrap();
        assert_eq!(b.node_data(0).unwrap(), b"hi");
    }

    #[test]
    fn node_index_returns_first_match() {
        let nodes: Vec<TestNode> = vec![(0, 1, 0, "a"), (1, 1, 0, "b"), (2, 1, 0, "a")];
        let raw = build(6, 2, 0x80, &[raw_block(b"xyz")], &nodes);
        let b = Bundle::parse(&raw).unwrap();
        assert_eq!(b.node_index("a"), Some(0));
        assert_eq!(b.node_index("b"), Some(1));
        assert_eq!(b.node_index("c"), None);
        assert_eq!(b.node_index(""), None);
    }

    /// Three LZ4 blocks of 4 KiB zeros, node 0 in block 0, node 1 spanning blocks 0..2, node 2 in block 2.
    fn three_blocks() -> (Vec<u8>, Vec<u8>) {
        let mut all = Vec::new();
        let mut blocks = Vec::new();
        for k in 0..3u8 {
            let d = vec![k + 1; 4096];
            all.extend_from_slice(&d);
            blocks.push(lz4_block(&d));
        }
        let nodes: Vec<TestNode> = vec![
            (0, 100, 0, "early"),
            (4000, 200, 0, "span"),
            (8192, 100, 0, "late"),
            (0, 12288, 0, "everything"),
            (12288, 1, 0, "beyond"),
        ];
        (build(6, 2, 0x80, &blocks, &nodes), all)
    }

    fn corrupt_block(raw: &mut [u8], k: usize) {
        let (s, c) = {
            let b = Bundle::parse(raw).unwrap();
            (b.blocks[k].src, b.blocks[k].csize)
        };
        for x in &mut raw[s..s + c] {
            *x = 0xFF;
        }
    }

    #[test]
    fn blocks_decompress_lazily() {
        let (raw, all) = three_blocks();
        let mut b = Bundle::parse(&raw).unwrap();
        assert_eq!(b.data.len(), 0);
        assert_eq!(b.node_data(0).unwrap(), &all[..100]);
        assert_eq!(b.data.len(), 4096);
        assert_eq!(b.next, 1);
        assert_eq!(b.node_data(1).unwrap(), &all[4000..4200]);
        assert_eq!(b.data.len(), 8192);
        assert_eq!(b.next, 2);
        // Earlier data is kept: reading node 0 again does not change the state.
        assert_eq!(b.node_data(0).unwrap(), &all[..100]);
        assert_eq!(b.next, 2);
        assert_eq!(b.node_data(2).unwrap(), &all[8192..8292]);
        assert_eq!(b.next, 3);
        assert_eq!(b.node_data(3).unwrap(), &all[..]);
    }

    #[test]
    fn corrupt_later_block_only_fails_when_reached() {
        let (mut raw, all) = three_blocks();
        corrupt_block(&mut raw, 2);
        let mut b = Bundle::parse(&raw).unwrap();
        assert_eq!(b.node_data(0).unwrap(), &all[..100]);
        assert_eq!(b.node_data(1).unwrap(), &all[4000..4200]);
        let e = b.node_data(2).unwrap_err();
        assert_eq!(e.to_string(), "lz4 decompress");
        // The error repeats; what was decompressed stays usable.
        assert!(b.node_data(3).is_err());
        assert_eq!(b.next, 2);
        assert_eq!(b.node_data(1).unwrap(), &all[4000..4200]);
        assert_eq!(b.node_data(0).unwrap(), &all[..100]);
    }

    #[test]
    fn corrupt_middle_block_fails_for_spanning_node_only() {
        let (mut raw, all) = three_blocks();
        corrupt_block(&mut raw, 1);
        let mut b = Bundle::parse(&raw).unwrap();
        assert_eq!(b.node_data(0).unwrap(), &all[..100]);
        assert!(b.node_data(1).is_err());
        assert!(b.node_data(2).is_err());
    }

    #[test]
    fn data_shorter_than_node_table() {
        let (raw, _) = three_blocks();
        let mut b = Bundle::parse(&raw).unwrap();
        let e = b.node_data(4).unwrap_err();
        assert_eq!(e.to_string(), "bundle data shorter than node table says");
        // All blocks were used up trying.
        assert_eq!(b.next, 3);
        assert_eq!(b.data.len(), 12288);
        // A node past the end of an empty stream.
        let raw = build(6, 2, 0, &[], &[(0, 1, 0, "x")]);
        let mut b = Bundle::parse(&raw).unwrap();
        assert_eq!(
            b.node_data(0).unwrap_err().to_string(),
            "bundle data shorter than node table says"
        );
    }

    #[test]
    fn empty_node_needs_no_block() {
        let raw = build(6, 2, 0, &[], &[(0, 0, 0, "empty")]);
        let mut b = Bundle::parse(&raw).unwrap();
        assert_eq!(b.node_data(0).unwrap(), b"");
        assert_eq!(b.next, 0);
    }

    #[test]
    fn appended_bytes_are_those_returned_not_the_declared_size() {
        // Stored block whose declared usize (1000) differs from the bytes it holds (10).
        let blocks = vec![
            (1000usize, b"0123456789".to_vec(), 0u16),
            raw_block(b"abcdef"),
        ];
        let nodes: Vec<TestNode> =
            vec![(8, 4, 0, "mid"), (0, 16, 0, "all"), (0, 17, 0, "too_long")];
        let raw = build(6, 0, 0, &blocks, &nodes);
        let mut b = Bundle::parse(&raw).unwrap();
        assert_eq!(b.node_data(0).unwrap(), b"89ab");
        assert_eq!(b.node_data(1).unwrap(), b"0123456789abcdef");
        assert!(b.node_data(2).is_err());
    }

    #[test]
    fn block_flags_low_six_bits_choose_compression() {
        let d = vec![3u8; 1000];
        let (us, c, _) = lz4_block(&d);
        let blocks = vec![
            (us, c.clone(), 0x42u16), // 0x40 ignored, compression 2
            (us, c.clone(), 3u16),    // LZ4HC decodes the same
            (4, b"zzzz".to_vec(), 0x40),
        ];
        let nodes: Vec<TestNode> = vec![(0, 2000, 0, "a"), (2000, 4, 0, "b")];
        let raw = build(6, 2, 0, &blocks, &nodes);
        let mut b = Bundle::parse(&raw).unwrap();
        assert_eq!(b.node_data(0).unwrap().len(), 2000);
        assert_eq!(b.node_data(1).unwrap(), b"zzzz");
        // An unsupported block compression fails only when reached.
        let blocks = vec![raw_block(b"ok"), (3, b"abc".to_vec(), 1u16)];
        let nodes: Vec<TestNode> = vec![(0, 2, 0, "a"), (2, 1, 0, "b")];
        let raw = build(6, 2, 0, &blocks, &nodes);
        let mut b = Bundle::parse(&raw).unwrap();
        assert_eq!(b.node_data(0).unwrap(), b"ok");
        assert_eq!(
            b.node_data(1).unwrap_err().to_string(),
            "unsupported compression 1"
        );
    }

    fn sample_nodes() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        (
            b"first node data".to_vec(),
            vec![0u8; 300_000], // compressible, three chunks (two full, one partial)
            noise(1000, 5),
        )
    }

    #[test]
    fn write_round_trips_through_parse() {
        let (a, bdat, c) = sample_nodes();
        let nodes: Vec<(u32, &str, &[u8])> = vec![
            (4, "CAB-one", &a),
            (0, "CAB-two.resS", &bdat),
            (9, "three", &c),
            (1, "empty", &[]),
        ];
        for ver in [6u32, 7, 8] {
            let raw = write_raw(ver, "5.x.x", "2022.3.0f1", &nodes);
            let mut b = Bundle::parse(&raw).unwrap();
            assert_eq!(b.version, ver);
            assert_eq!(b.player_ver, "5.x.x");
            assert_eq!(b.engine_ver, "2022.3.0f1");
            assert_eq!(b.nodes.len(), 4);
            let mut off = 0u64;
            for (i, (fl, name, d)) in nodes.iter().enumerate() {
                assert_eq!(b.nodes[i].name, *name);
                assert_eq!(b.nodes[i].flags, *fl);
                assert_eq!(b.nodes[i].offset, off);
                assert_eq!(b.nodes[i].size, d.len() as u64);
                off += d.len() as u64;
                assert_eq!(b.node_data(i).unwrap(), *d, "v{ver} node {i}");
            }
            assert_eq!(b.node_index("three"), Some(2));
        }
    }

    #[test]
    fn write_layout() {
        let (a, bdat, c) = sample_nodes();
        let nodes: Vec<(u32, &str, &[u8])> = vec![(4, "n1", &a), (0, "n2", &bdat), (9, "n3", &c)];
        let total_data = a.len() + bdat.len() + c.len();
        let raw = write_raw(7, "5.x.x", "2022.3.0f1", &nodes);
        assert_eq!(&raw[..8], b"UnityFS\0");
        assert_eq!(&raw[8..12], &7u32.to_be_bytes());
        assert_eq!(&raw[12..18], b"5.x.x\0");
        assert_eq!(&raw[18..29], b"2022.3.0f1\0");
        assert_eq!(&raw[29..37], &(raw.len() as i64).to_be_bytes());
        let ci = u32::from_be_bytes(raw[37..41].try_into().unwrap()) as usize;
        let ui = u32::from_be_bytes(raw[41..45].try_into().unwrap()) as usize;
        assert_eq!(&raw[45..49], &0xC2u32.to_be_bytes());
        assert!(raw[49..64].iter().all(|&x| x == 0), "padding zeros");
        // Info sits at the end.
        let info = lz4_flex::block::decompress(&raw[raw.len() - ci..], ui).unwrap();
        assert_eq!(&info[..16], &[0u8; 16]);
        let nb = i32::from_be_bytes(info[16..20].try_into().unwrap()) as usize;
        assert_eq!(nb, total_data.div_ceil(0x20000));
        assert_eq!(nb, 3);
        let mut p = 20;
        let mut src = 64usize;
        let mut usum = 0usize;
        for k in 0..nb {
            let us = u32::from_be_bytes(info[p..p + 4].try_into().unwrap()) as usize;
            let cs = u32::from_be_bytes(info[p + 4..p + 8].try_into().unwrap()) as usize;
            let fl = u16::from_be_bytes(info[p + 8..p + 10].try_into().unwrap());
            p += 10;
            assert_eq!(
                us,
                if k < nb - 1 {
                    0x20000
                } else {
                    total_data - 0x40000
                }
            );
            assert!(cs <= us);
            assert_eq!(fl, if cs < us { 2 } else { 0 }, "block {k}");
            if k == 0 {
                // First chunk has compressible zeros after the first node, so it is compressed.
                assert_eq!(fl, 2);
            }
            src += cs;
            usum += us;
        }
        assert_eq!(usum, total_data);
        assert_eq!(src, raw.len() - ci, "blocks end where info starts");
        let nn = i32::from_be_bytes(info[p..p + 4].try_into().unwrap());
        assert_eq!(nn, 3);
        p += 4;
        let mut off = 0u64;
        for (fl, name, d) in &nodes {
            assert_eq!(&info[p..p + 8], &off.to_be_bytes());
            assert_eq!(&info[p + 8..p + 16], &(d.len() as u64).to_be_bytes());
            assert_eq!(&info[p + 16..p + 20], &fl.to_be_bytes());
            assert_eq!(&info[p + 20..p + 20 + name.len()], name.as_bytes());
            assert_eq!(info[p + 20 + name.len()], 0);
            p += 21 + name.len();
            off += d.len() as u64;
        }
        assert_eq!(p, info.len());
    }

    #[test]
    fn write_version_6_has_no_padding_and_7_pads_to_16() {
        let nodes: Vec<(u32, &str, &[u8])> = vec![(0, "x", &[0u8; 64])];
        let c = lz4_flex::block::compress(&[0u8; 64]);
        let r6 = write_raw(6, "5.x.x", "2022.3.0f1", &nodes);
        assert_eq!(&r6[49..49 + c.len()], &c[..]);
        let r7 = write_raw(7, "5.x.x", "2022.3.0f1", &nodes);
        assert_eq!(&r7[64..64 + c.len()], &c[..]);
        assert_eq!(r7.len() - r6.len(), 15);
        // Header already a multiple of 16 stays put.
        let r7 = write_raw(7, "abc", "abcdefghijk", &nodes);
        assert_eq!(&r7[48..48 + c.len()], &c[..]);
        let r8 = write_raw(8, "abc", "abcdefghijk", &nodes);
        assert_eq!(&r8[48..48 + c.len()], &c[..]);
        let r5 = write_raw(6, "abc", "abcdefghijk", &nodes);
        assert_eq!(&r5[48..48 + c.len()], &c[..]);
    }

    #[test]
    fn write_stores_incompressible_chunks_raw() {
        let n = noise(0x20000 + 777, 42);
        let nodes: Vec<(u32, &str, &[u8])> = vec![(0, "noise", &n)];
        let raw = write_raw(6, "a", "b", &nodes);
        let b = Bundle::parse(&raw).unwrap();
        assert_eq!(b.blocks.len(), 2);
        assert_eq!(b.blocks[0].flags, 0);
        assert_eq!(b.blocks[0].csize, 0x20000);
        assert_eq!(b.blocks[0].usize, 0x20000);
        assert_eq!(b.blocks[1].flags, 0);
        assert_eq!(b.blocks[1].csize, 777);
        let hdr = 8 + 4 + 2 + 2 + 8 + 12;
        assert_eq!(&raw[hdr..hdr + 0x20000], &n[..0x20000]);
        let mut b = Bundle::parse(&raw).unwrap();
        assert_eq!(b.node_data(0).unwrap(), &n[..]);
    }

    #[test]
    fn write_mixed_raw_and_compressed_blocks() {
        let mut d = noise(0x20000, 1);
        d.extend_from_slice(&vec![5u8; 0x20000]);
        let nodes: Vec<(u32, &str, &[u8])> = vec![(0, "mix", &d)];
        let raw = write_raw(6, "a", "b", &nodes);
        let mut b = Bundle::parse(&raw).unwrap();
        assert_eq!(b.blocks[0].flags, 0);
        assert_eq!(b.blocks[1].flags, 2);
        assert!(b.blocks[1].csize < 0x20000);
        assert_eq!(b.node_data(0).unwrap(), &d[..]);
    }

    #[test]
    fn write_chunk_boundaries() {
        for n in [1usize, 0x1FFFF, 0x20000, 0x20001, 0x40000] {
            let d = vec![9u8; n];
            let nodes: Vec<(u32, &str, &[u8])> = vec![(0, "d", &d)];
            let raw = write_raw(6, "a", "b", &nodes);
            let mut b = Bundle::parse(&raw).unwrap();
            assert_eq!(b.blocks.len(), n.div_ceil(0x20000), "n={n}");
            assert_eq!(b.node_data(0).unwrap(), &d[..], "n={n}");
        }
        // A single byte cannot be compressed smaller: stored raw.
        let nodes: Vec<(u32, &str, &[u8])> = vec![(0, "d", &[1u8])];
        let raw = write_raw(6, "a", "b", &nodes);
        let b = Bundle::parse(&raw).unwrap();
        assert_eq!(b.blocks[0].flags, 0);
        assert_eq!((b.blocks[0].usize, b.blocks[0].csize), (1, 1));
    }

    #[test]
    fn write_without_data_has_no_blocks() {
        let nodes: Vec<(u32, &str, &[u8])> = vec![(3, "a", &[]), (4, "b", &[])];
        let raw = write_raw(6, "p", "e", &nodes);
        let mut b = Bundle::parse(&raw).unwrap();
        assert!(b.blocks.is_empty());
        assert_eq!(b.nodes.len(), 2);
        assert_eq!(b.node_data(1).unwrap(), b"");
        let raw = write_raw(8, "p", "e", &[]);
        let b = Bundle::parse(&raw).unwrap();
        assert!(b.blocks.is_empty());
        assert!(b.nodes.is_empty());
    }

    #[test]
    fn write_is_deterministic_and_total_size_matches() {
        let (a, bdat, _) = sample_nodes();
        let nodes: Vec<(u32, &str, &[u8])> = vec![(1, "a", &a), (2, "b", &bdat)];
        let r1 = write_raw(7, "5.x.x", "2022.3.0f1", &nodes);
        let r2 = write_raw(7, "5.x.x", "2022.3.0f1", &nodes);
        assert_eq!(r1, r2);
        assert_eq!(&r1[29..37], &(r1.len() as i64).to_be_bytes());
    }

    #[test]
    fn write_uses_version_and_strings_of_like() {
        let (blocks, nodes, _) = simple_blocks();
        let raw = build(7, 2, 0x80, &blocks, &nodes);
        let like = Bundle::parse(&raw).unwrap();
        let new_nodes: Vec<(u32, &str, &[u8])> = vec![(5, "replaced", b"new data")];
        let out = write(&like, &new_nodes);
        assert_eq!(out, write_raw(7, "5.x.x", "2022.3.0f1", &new_nodes));
        let mut b = Bundle::parse(&out).unwrap();
        assert_eq!(b.version, 7);
        assert_eq!(b.player_ver, "5.x.x");
        assert_eq!(b.engine_ver, "2022.3.0f1");
        let i = b.node_index("replaced").unwrap();
        assert_eq!(b.nodes[i].flags, 5);
        assert_eq!(b.node_data(i).unwrap(), b"new data");
    }

    #[test]
    fn rewriting_a_parsed_bundle_round_trips_node_data() {
        let (a, bdat, c) = sample_nodes();
        let nodes: Vec<(u32, &str, &[u8])> = vec![(4, "a", &a), (0, "b", &bdat), (9, "c", &c)];
        let raw = write_raw(7, "5.x.x", "2022.3.0f1", &nodes);
        let mut b = Bundle::parse(&raw).unwrap();
        let datas: Vec<Vec<u8>> = (0..3).map(|i| b.node_data(i).unwrap().to_vec()).collect();
        let again: Vec<(u32, &str, &[u8])> = (0..3)
            .map(|i| {
                (
                    b.nodes[i].flags,
                    b.nodes[i].name.as_str(),
                    datas[i].as_slice(),
                )
            })
            .collect();
        let out = write(&b, &again);
        assert_eq!(out, raw);
    }
}

#[cfg(test)]
mod diff;
