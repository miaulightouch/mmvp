//! Shared by the mmvp patcher and dumper: Mabinogi Mobile package formats (`.blob`, `index`),
//! the Unity parts needed to read and replace AudioClips, and the voice site schema.
pub mod audio;
pub mod blob;
mod common_strings;
pub mod index;
mod rd;
mod serialized;
pub mod site;
#[cfg(any(test, feature = "testkit"))]
pub mod testkit;
mod typetree;
#[cfg(test)]
mod unity_oracle_v0;
mod unityfs;

pub fn sha1_hex(b: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    Sha1::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

pub use blob::blob_no;
pub use index::FAMILIES;
