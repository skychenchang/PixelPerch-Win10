//! The Apps tab: a grid of applications the user added, launched with a
//! click. Apps can be added from Windows' file dialog or from the list of
//! apps Windows knows.

pub mod panel;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
use windows::core::{HSTRING, Result, w};

use crate::events::{AppEvent, EventSender};
use crate::i18n::tr;
use crate::log;

/// One app on the tab.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LauncherApp {
    pub name: String,
    /// A program's full path or a `shell:AppsFolder\…` id.
    pub target: String,
    /// The folder it sits in, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

/// What the app-picking thread sends back.
#[derive(Clone, Debug)]
pub enum News {
    /// An app picked in Windows' dialog.
    Picked(LauncherApp),
    /// Every shortcut in a folder picked in Windows' dialog.
    PickedFolder(Vec<LauncherApp>),
    /// The apps Windows lists (name, AppUserModelID).
    All(Vec<(String, String)>),
}

const APPS_FOLDER: &str = r"shell:AppsFolder\";

/// The target of an app Windows lists.
pub fn installed_target(id: &str) -> String {
    format!("{APPS_FOLDER}{id}")
}

/// A program file or shortcut picked by the user.
pub fn app_from_path(path: &str) -> Option<LauncherApp> {
    if !crate::ai::opens(path) || crate::ai::is_site(path) || !std::path::Path::new(path).is_file() {
        return None;
    }
    let name = crate::taskbar::icons::shell_name(path)
        .filter(|s| !s.is_empty())
        .or_else(|| std::path::Path::new(path).file_stem().map(|s| s.to_string_lossy().to_string()))?;
    Some(LauncherApp { name: name.chars().take(32).collect(), target: path.to_string(), folder: None })
}

fn pick() -> Result<String> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM)?;
        dialog.SetTitle(&HSTRING::from(tr("Add app")))?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("Applications"), pszSpec: w!("*.exe;*.lnk") }])?;
        dialog.Show(None)?;
        let item = dialog.GetResult()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(s)
    }
}

/// Shows Windows' dialog for picking an application (on a thread of its own).
pub fn choose(tx: EventSender) {
    static UP: AtomicBool = AtomicBool::new(false);
    if UP.swap(true, Ordering::Relaxed) {
        return;
    }
    let spawned = std::thread::Builder::new().name("choose-app".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        if let Some(app) = pick().ok().as_deref().and_then(app_from_path) {
            tx.send(AppEvent::Launcher(News::Picked(app)));
        }
        UP.store(false, Ordering::Relaxed);
    });
    if let Err(e) = spawned {
        UP.store(false, Ordering::Relaxed);
        log::debug(&format!("app dialog thread failed: {e}"));
    }
}

fn pick_folder() -> Result<String> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        dialog.SetTitle(&HSTRING::from(tr("Add folder")))?;
        dialog.Show(None)?;
        let item = dialog.GetResult()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(s)
    }
}

/// The `.lnk` files directly in `dir`, by name.
pub fn shortcuts_in(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|r| r.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")))
        .collect();
    out.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default());
    out
}

/// Every shortcut in `dir` that PixelPerch can start.
pub fn folder_apps(dir: &Path) -> Vec<LauncherApp> {
    shortcuts_in(dir).iter().filter_map(|p| app_from_path(&p.to_string_lossy())).collect()
}

/// Shows Windows' folder dialog and adds every shortcut in it (on a thread of its own).
pub fn choose_folder(tx: EventSender) {
    static UP: AtomicBool = AtomicBool::new(false);
    if UP.swap(true, Ordering::Relaxed) {
        return;
    }
    let spawned = std::thread::Builder::new().name("choose-folder".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        if let Ok(dir) = pick_folder() {
            let apps = folder_apps(Path::new(&dir));
            tx.send(AppEvent::Launcher(News::PickedFolder(apps)));
        }
        UP.store(false, Ordering::Relaxed);
    });
    if let Err(e) = spawned {
        UP.store(false, Ordering::Relaxed);
        log::debug(&format!("folder dialog thread failed: {e}"));
    }
}

/// Reads the apps Windows lists, on a thread of its own.
pub fn all_apps(tx: EventSender) {
    static LOADING: AtomicBool = AtomicBool::new(false);
    if LOADING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("launcher-apps".into()).spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let list = crate::search::shell::app_list();
        LOADING.store(false, Ordering::SeqCst);
        tx.send(AppEvent::Launcher(News::All(list)));
    });
    if let Err(e) = spawned {
        LOADING.store(false, Ordering::SeqCst);
        log::debug(&format!("launcher apps thread failed: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_path_becomes_an_app_named_after_its_file() {
        let exe = std::env::current_exe().unwrap().to_string_lossy().to_string();
        let app = app_from_path(&exe).expect("this test's own program");
        assert!(!app.name.is_empty());
        assert_eq!(app.target, exe);
        assert!(app_from_path("https://example.com/").is_none());
        assert!(app_from_path(r"C:\nowhere\none.exe").is_none());
    }

    #[test]
    fn an_installed_app_target_is_in_windows_apps_folder() {
        assert_eq!(installed_target("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
    }

    #[test]
    fn only_shortcuts_in_a_folder_are_listed_by_name() {
        let dir = std::env::temp_dir().join(format!("pixelperch-shortcuts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["b.LNK", "a.lnk", "notes.txt"] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let names: Vec<String> = shortcuts_in(&dir).iter().map(|p| p.file_name().unwrap().to_string_lossy().to_string()).collect();
        assert_eq!(names, ["a.lnk", "b.LNK"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
