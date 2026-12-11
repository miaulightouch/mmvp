//! mmvp: apply / restore JP voices on a TW Mabinogi Mobile install. The TW install is found through
//! the Nexon Launcher; a client of another region with the same layout can be picked by hand
//! (experimental, see locate::experimental).
//!
//! Build-time settings (set by the release workflow): MMVP_SOURCE = voice site URL, MMVP_REPO =
//! GitHub OWNER/REPO. MMVP_SOURCE can be overridden at run time (a URL or a local dump directory).
#[macro_use]
mod i18n;
mod locate;
mod net;
pub mod patcher;
mod update;

use i18n::Lang;
use mmvp_shared::site::Latest;
use patcher::{Applied, Install, Source, Status, Voices};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

type Res<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    format!("{e:#}")
}

/// Run blocking work off the main thread.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Res<T> + Send + 'static) -> Res<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(err)?
}

fn source(lang: Lang) -> Res<Source> {
    let s = std::env::var("MMVP_SOURCE")
        .ok()
        .or_else(|| option_env!("MMVP_SOURCE").map(String::from));
    s.filter(|s| !s.is_empty())
        .map(|s| Source::new(&s))
        .ok_or_else(|| {
            tr!(
                lang,
                "No voice source is configured in this build",
                "這個版本沒有設定語音來源"
            )
        })
}

fn install(lang: Lang) -> Res<Install> {
    let root = locate::root(lang).map_err(err)?.ok_or_else(|| {
        tr!(
            lang,
            "Mabinogi Mobile (TW) was not found; choose the game folder",
            "找不到瑪奇 Mobile（台版），請手動選擇遊戲目錄"
        )
    })?;
    Install::open(&root, lang).map_err(err)
}

/// The app's state, managed by Tauri and handed to the commands that need it.
#[derive(Default)]
struct App {
    /// the GUI language the front end reported (set_lang)
    zh: AtomicBool,
    /// held for the duration of an apply / restore / update: only one at a time
    busy: Mutex<()>,
}

impl App {
    fn lang(&self) -> Lang {
        Lang {
            zh: self.zh.load(Ordering::Relaxed),
        }
    }

    fn busy(&self) -> Res<MutexGuard<'_, ()>> {
        match self.busy.try_lock() {
            Ok(guard) => Ok(guard),
            Err(TryLockError::Poisoned(e)) => Ok(e.into_inner()), // the previous holder panicked: not busy
            Err(TryLockError::WouldBlock) => Err(tr!(
                self.lang(),
                "Another task is running",
                "另一個作業正在進行中"
            )),
        }
    }
}

#[derive(Clone, Serialize)]
struct Progress<S> {
    step: S,
    done: u64,
    total: u64,
}

fn emit(app: &AppHandle, step: impl Serialize + Clone, done: u64, total: u64) {
    let _ = app.emit("progress", Progress { step, done, total });
}

#[derive(Serialize)]
struct View {
    version: &'static str,
    root: Option<String>,
    /// not the TW install the Nexon Launcher records (another region's client, or a copy)
    experimental: bool,
    game_running: bool,
    status: Option<Status>,
    error: Option<String>,
}

/// The front end reports its language (Traditional Chinese or English) before anything else.
#[tauri::command]
fn set_lang(app: AppHandle, st: State<'_, App>, zh: bool) {
    st.zh.store(zh, Ordering::Relaxed);
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_title(&tr!(
            st.lang(),
            "Mabinogi Mobile JP Voice",
            "瑪奇 Mobile 日文語音"
        ));
    }
}

#[tauri::command]
async fn state(st: State<'_, App>) -> Res<View> {
    let lang = st.lang();
    blocking(move || {
        let (root, experimental, game_running, status) = match install(lang) {
            Ok(i) => {
                let root = Some(i.root.display().to_string());
                match locate::experimental(&i.root, lang) {
                    Ok(x) => (root, x, i.game_running(), i.status().map_err(err)),
                    Err(e) => (root, true, i.game_running(), Err(err(e))),
                }
            }
            Err(e) => (None, false, false, Err(e)),
        };
        let error = status.as_ref().err().cloned();
        Ok(View {
            version: env!("CARGO_PKG_VERSION"),
            root,
            experimental,
            game_running,
            status: status.ok(),
            error,
        })
    })
    .await
}

#[tauri::command]
async fn pick_root(app: AppHandle, st: State<'_, App>) -> Res<bool> {
    let lang = st.lang();
    blocking(move || {
        let title = tr!(
            lang,
            "Choose the Mabinogi Mobile game folder (clients other than TW are experimental)",
            "選擇瑪奇 Mobile 遊戲目錄（台版以外為實驗性支援）"
        );
        let Some(p) = app.dialog().file().set_title(title).blocking_pick_folder() else {
            return Ok(false);
        };
        locate::set_root(&locate::normalize(&p.into_path().map_err(err)?, lang).map_err(err)?)
            .map_err(err)?;
        Ok(true)
    })
    .await
}

#[tauri::command]
async fn voices(st: State<'_, App>) -> Res<Latest> {
    let lang = st.lang();
    blocking(move || source(lang)?.latest(lang).map_err(err)).await
}

#[tauri::command]
async fn apply(app: AppHandle) -> Res<Applied> {
    blocking(move || {
        let st = app.state::<App>();
        let (lang, _busy) = (st.lang(), st.busy()?);
        let voices =
            Voices::open(source(lang)?, &locate::data_dir().join("voices"), lang).map_err(err)?;
        install(lang)?
            .apply(&voices, &|step, done, total| emit(&app, step, done, total))
            .map_err(err)
    })
    .await
}

#[tauri::command]
async fn restore(app: AppHandle) -> Res<()> {
    blocking(move || {
        let st = app.state::<App>();
        let (lang, _busy) = (st.lang(), st.busy()?);
        install(lang)?.restore().map_err(err)
    })
    .await
}

#[tauri::command]
async fn app_update(st: State<'_, App>) -> Res<Option<String>> {
    let lang = st.lang();
    blocking(move || update::check(lang).map_err(err)).await
}

/// Delete what the last self-update left behind; called by the front end once it can show the error.
#[tauri::command]
async fn cleanup_update() -> Res<()> {
    blocking(|| update::cleanup_old().map_err(err)).await
}

#[tauri::command]
async fn install_update(app: AppHandle) -> Res<()> {
    blocking(move || {
        let st = app.state::<App>();
        let (lang, _busy) = (st.lang(), st.busy()?);
        update::install(&|done, total| emit(&app, "app", done, total), lang).map_err(err)
    })
    .await
}

pub fn run() {
    tauri::Builder::default()
        .manage(App::default())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            set_lang,
            state,
            pick_root,
            voices,
            apply,
            restore,
            app_update,
            cleanup_update,
            install_update
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
