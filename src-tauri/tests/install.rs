//! End-to-end check against a real (copied!) TW install. It needs game files that cannot be in the
//! repository, so it is ignored (reported as such, never as passed) and fails when run without:
//!   MMVP_TEST_ROOT    a copy of …\MabinogiMobile_TW\appdata (it gets patched and restored)
//!   MMVP_TEST_SOURCE  voice site URL or a local mmvp-dumper output directory
//! cargo test -p mmvp --release --test install -- --ignored --nocapture
use mmvp_lib::patcher::{Install, Lang, Source, State, Voices};
use std::path::PathBuf;

#[test]
#[ignore = "needs a copied TW install: set MMVP_TEST_ROOT and MMVP_TEST_SOURCE, run with --ignored"]
fn apply_reapply_restore() {
    let var = |k: &str| {
        std::env::var(k).unwrap_or_else(|_| panic!("{k} is not set (see the top of this file)"))
    };
    let (root, src) = (
        PathBuf::from(var("MMVP_TEST_ROOT")),
        var("MMVP_TEST_SOURCE"),
    );
    let install = Install::open(&root, Lang::default()).unwrap();
    let cache = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mmvp-test-cache");
    let voices = Voices::open(Source::new(&src), &cache, Lang::default()).unwrap();
    let index = |pkg: &str| std::fs::read(root.join(pkg).join("index")).unwrap();
    let originals = [index("AssetPackages"), index("AssetPackages\\Starter")];
    assert!(matches!(install.status().unwrap().state, State::Original));

    let t = std::time::Instant::now();
    let applied = install.apply(&voices, &|_, _, _| {}).unwrap();
    eprintln!(
        "applied {} bundles / {} clips in {:.1}s",
        applied.bundles,
        applied.clips,
        t.elapsed().as_secs_f64()
    );
    let st = install.status().unwrap();
    assert!(matches!(st.state, State::Patched));
    assert_eq!(
        st.voice.map(|v| v.id),
        Some(voices.latest.manifest_sha1.clone())
    );
    assert!(root.join("AssetPackages\\9876.blob").exists());

    install.apply(&voices, &|_, _, _| {}).unwrap(); // re-apply alternates the blob number
    assert!(
        root.join("AssetPackages\\9877.blob").exists()
            && !root.join("AssetPackages\\9876.blob").exists()
    );

    if std::env::var("MMVP_TEST_KEEP").is_ok() {
        return; // leave the patched copy for inspection
    }
    install.restore().unwrap();
    assert_eq!(
        [index("AssetPackages"), index("AssetPackages\\Starter")],
        originals
    );
    assert!(matches!(install.status().unwrap().state, State::Original));
}
