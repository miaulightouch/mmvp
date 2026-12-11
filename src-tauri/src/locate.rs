//! Where things are: our data directory, the game folder the user picked, and the TW install recorded
//! by the Nexon Launcher.
use crate::i18n::Lang;
use crate::patcher::Install;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("mmvp")
}

#[derive(Serialize, Deserialize, Default)]
struct Settings {
    root: Option<PathBuf>,
}

/// Accept the install root itself or its parent (…\MabinogiMobile_TW -> …\MabinogiMobile_TW\appdata).
pub fn normalize(p: &Path, lang: Lang) -> Result<PathBuf> {
    let open = |c: &Path| Install::open(c, lang).map(|i| i.root);
    open(p).or_else(|e| open(&p.join("appdata")).map_err(|_| e))
}

/// [確認] The TW client is installed by the Nexon Launcher, which records it in
/// %APPDATA%\NexonLauncher\installed-apps.db (JSON) as product 59826.
/// The JP client is product 2943 and must never be picked.
/// None: no launcher database, no TW record in it, or the recorded folder is no longer a game folder.
/// A database that cannot be read or parsed is an error, not "no TW install".
fn nexon_launcher(lang: Lang) -> Result<Option<PathBuf>> {
    let Some(appdata) = std::env::var_os("APPDATA") else {
        return Ok(None);
    };
    launcher_record(
        &PathBuf::from(appdata)
            .join("NexonLauncher")
            .join("installed-apps.db"),
        lang,
    )
}

fn launcher_record(db: &Path, lang: Lang) -> Result<Option<PathBuf>> {
    let Some(bytes) = read_if_exists(db)? else {
        return Ok(None);
    };
    let v: serde_json::Value =
        serde_json::from_slice(&bytes).with_context(|| db.display().to_string())?;
    let Some(tw) = v.get("installedApps").and_then(|a| a.get("59826")) else {
        return Ok(None);
    };
    let path = tw
        .get("installPath")
        .and_then(|p| p.as_str())
        .with_context(|| format!("{}: 59826 has no installPath", db.display()))?;
    Ok(normalize(Path::new(path), lang).ok())
}

/// The bytes of `path`, None if it does not exist; any other read failure is an error.
fn read_if_exists(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

/// True unless `root` is the TW install the Nexon Launcher records. Any folder with the same layout can
/// be picked by hand, which lets clients of other regions be tried; only TW is verified.
pub fn experimental(root: &Path, lang: Lang) -> Result<bool> {
    let Some(tw) = nexon_launcher(lang)? else {
        return Ok(true);
    };
    let canon = |p: &Path| fs::canonicalize(p).with_context(|| p.display().to_string());
    Ok(canon(&tw)? != canon(root)?)
}

/// The folder the user picked if still a game folder, else the Nexon Launcher's record. Settings that
/// cannot be read or parsed are an error, not "nothing picked".
pub fn root(lang: Lang) -> Result<Option<PathBuf>> {
    root_in(&data_dir(), lang)
}

fn root_in(data: &Path, lang: Lang) -> Result<Option<PathBuf>> {
    let path = data.join("settings.json");
    let saved: Settings = match read_if_exists(&path)? {
        Some(b) => serde_json::from_slice(&b).with_context(|| path.display().to_string())?,
        None => Settings::default(),
    };
    match saved.root.and_then(|r| normalize(&r, lang).ok()) {
        Some(r) => Ok(Some(r)),
        None => nexon_launcher(lang),
    }
}

pub fn set_root(root: &Path) -> Result<()> {
    set_root_in(&data_dir(), root)
}

fn set_root_in(data: &Path, root: &Path) -> Result<()> {
    fs::create_dir_all(data).with_context(|| data.display().to_string())?;
    let path = data.join("settings.json");
    let s = Settings {
        root: Some(root.to_path_buf()),
    };
    fs::write(&path, serde_json::to_vec_pretty(&s)?).with_context(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory under this build's OUT_DIR, not the system temp dir.
    fn dir(name: &str) -> PathBuf {
        let d = Path::new(env!("OUT_DIR")).join("tests").join(name);
        if d.exists() {
            fs::remove_dir_all(&d).unwrap();
        }
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn game(d: &Path) -> PathBuf {
        fs::create_dir_all(d.join("AssetPackages")).unwrap();
        fs::write(d.join("AssetPackages").join("index"), b"").unwrap();
        d.to_path_buf()
    }

    #[test]
    fn broken_settings_are_an_error_not_nothing_picked() {
        let d = dir("settings");
        let data = d.join("data");
        let root = game(&d.join("game"));
        set_root_in(&data, &root).unwrap();
        assert_eq!(root_in(&data, Lang::default()).unwrap(), Some(root));
        fs::write(data.join("settings.json"), b"{").unwrap();
        assert!(root_in(&data, Lang::default()).is_err());
    }

    #[test]
    fn settings_that_cannot_be_written_are_an_error() {
        let d = dir("settings-ro");
        fs::write(d.join("data"), b"a file, not a directory").unwrap();
        assert!(set_root_in(&d.join("data"), &d).is_err());
    }

    #[test]
    fn launcher_record() {
        let d = dir("launcher");
        let db = d.join("installed-apps.db");
        assert_eq!(super::launcher_record(&db, Lang::default()).unwrap(), None); // no launcher
        let root = game(&d.join("tw"));
        let record = serde_json::json!({ "installedApps": { "2943": { "installPath": "jp" }, "59826": { "installPath": root } } });
        fs::write(&db, record.to_string()).unwrap();
        assert_eq!(
            super::launcher_record(&db, Lang::default()).unwrap(),
            Some(root)
        );
        fs::write(&db, r#"{"installedApps":{"2943":{"installPath":"jp"}}}"#).unwrap();
        assert_eq!(super::launcher_record(&db, Lang::default()).unwrap(), None); // JP only: never picked
        fs::write(&db, r#"{"installedApps":{"59826":{}}}"#).unwrap();
        assert!(super::launcher_record(&db, Lang::default()).is_err());
        fs::write(&db, b"{").unwrap();
        assert!(super::launcher_record(&db, Lang::default()).is_err());
    }
}
