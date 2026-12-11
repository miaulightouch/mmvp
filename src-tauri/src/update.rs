//! Self-update from GitHub Releases. A release carries `mmvp.exe`, its signature `mmvp.exe.sig`
//! (Tauri / minisign format) and `latest.json` = {"version": "x.y.z"}. When the latest release is
//! newer, its exe is downloaded, checked against the public key built in, swapped for the running
//! one, and started.
//!
//! Build-time settings (release workflow): MMVP_REPO = GitHub OWNER/REPO,
//! MMVP_UPDATER_PUBKEY = the signing key's public key (base64, as printed by `tauri signer`).
//! Testing: MMVP_UPDATE_BASE = a directory URL holding latest.json, mmvp.exe and mmvp.exe.sig.
use crate::i18n::Lang;
use crate::net;
use crate::patcher::install::remove_if_exists;
use anyhow::{anyhow, bail, Result};
use base64::Engine;
use std::fs;

const EXE: &str = "mmvp.exe";

/// URL of a file of the latest release.
fn url(file: &str, lang: Lang) -> Result<String> {
    if let Ok(base) = std::env::var("MMVP_UPDATE_BASE") {
        return Ok(format!("{}/{file}", base.trim_end_matches('/')));
    }
    let repo = option_env!("MMVP_REPO").ok_or_else(|| {
        anyhow!(tr!(
            lang,
            "No update source is configured in this build",
            "這個版本沒有設定更新來源"
        ))
    })?;
    Ok(format!(
        "https://github.com/{repo}/releases/latest/download/{file}"
    ))
}

/// "x.y.z" as a comparable key. A part that is not a number is an error, not 0: "0.4.0-rc1" read as
/// 0.4.0 would be offered as an update over itself.
fn version_key(v: &str, lang: Lang) -> Result<Vec<u64>> {
    let bad = || anyhow!(tr!(lang, "not a version: {v}", "版本格式錯誤：{v}"));
    v.trim_start_matches('v')
        .split('.')
        .map(|p| p.parse().map_err(|_| bad()))
        .collect()
}

/// Version of the latest release, if newer than this build.
pub fn check(lang: Lang) -> Result<Option<String>> {
    let v: serde_json::Value =
        serde_json::from_slice(&net::get(&url("latest.json", lang)?, &|_, _| {})?)?;
    let version = v.get("version").and_then(|v| v.as_str()).ok_or_else(|| {
        anyhow!(tr!(
            lang,
            "latest.json is malformed",
            "latest.json 格式錯誤"
        ))
    })?;
    Ok(
        (version_key(version, lang)? > version_key(env!("CARGO_PKG_VERSION"), lang)?)
            .then(|| version.to_string()),
    )
}

/// Download the latest exe, verify it, replace the running exe and start the new one. Returns only on error.
pub fn install(progress: &dyn Fn(u64, u64), lang: Lang) -> Result<()> {
    let sig = net::get(&url(&format!("{EXE}.sig"), lang)?, &|_, _| {})?;
    let new = net::get(&url(EXE, lang)?, progress)?;
    verify(&new, &sig, lang)?;
    let exe = std::env::current_exe()?;
    let (tmp, old) = (exe.with_extension("exe.new"), exe.with_extension("exe.old"));
    fs::write(&tmp, &new)?;
    remove_if_exists(&old)?;
    fs::rename(&exe, &old).map_err(|e| {
        anyhow!(tr!(
            lang,
            "Cannot replace the program (folder not writable?): {e}",
            "無法替換程式（資料夾不可寫入？）：{e}"
        ))
    })?;
    if let Err(e) = fs::rename(&tmp, &exe) {
        if let Err(back) = fs::rename(&old, &exe) {
            bail!(tr!(
                lang,
                "Cannot replace the program: {e}; the old one is left as {}: {back}",
                "無法替換程式：{e}；舊程式留在 {}：{back}",
                old.display()
            ));
        }
        bail!(tr!(
            lang,
            "Cannot replace the program: {e}",
            "無法替換程式：{e}"
        ));
    }
    std::process::Command::new(&exe).spawn()?;
    std::process::exit(0);
}

/// Delete the `<exe>.old` an update left behind. If the old process is still exiting, it stays until
/// the next start: that failure (and any other) is returned, the caller shows it.
pub fn cleanup_old() -> Result<()> {
    remove_if_exists(&std::env::current_exe()?.with_extension("exe.old"))
}

/// Tauri signature: base64 of a minisign signature, checked with the built-in public key.
fn verify(data: &[u8], sig: &[u8], lang: Lang) -> Result<()> {
    let b64 = |s: &str| -> Result<String> {
        Ok(String::from_utf8(
            base64::engine::general_purpose::STANDARD.decode(s.trim())?,
        )?)
    };
    let key = option_env!("MMVP_UPDATER_PUBKEY")
        .filter(|k| !k.is_empty())
        .ok_or_else(|| {
            anyhow!(tr!(
                lang,
                "No update key is configured in this build",
                "這個版本沒有設定更新公鑰"
            ))
        })?;
    let pk = minisign_verify::PublicKey::decode(&b64(key)?)
        .map_err(|e| anyhow!(tr!(lang, "Bad public key: {e}", "公鑰格式錯誤：{e}")))?;
    let sig = minisign_verify::Signature::decode(&b64(&String::from_utf8_lossy(sig))?)
        .map_err(|e| anyhow!(tr!(lang, "Bad signature: {e}", "簽章格式錯誤：{e}")))?;
    pk.verify(data, &sig, true).map_err(|e| {
        anyhow!(tr!(
            lang,
            "Signature check failed: {e}",
            "簽章驗證失敗：{e}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const EN: Lang = Lang { zh: false };

    #[test]
    fn versions_compare_by_number_and_reject_the_rest() {
        assert!(version_key("v0.10.0", EN).unwrap() > version_key("0.9.9", EN).unwrap());
        assert_eq!(version_key("0.3.1", EN).unwrap(), [0, 3, 1]);
        assert!(version_key("0.4.0-rc1", EN).is_err());
        assert!(version_key("", EN).is_err());
        assert!(version_key(env!("CARGO_PKG_VERSION"), EN).is_ok());
    }
}
