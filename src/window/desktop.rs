//! Shows or hides the desktop icons, which live in Explorer's list view.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, FindWindowW, IsWindowVisible, SW_HIDE, SW_SHOW, ShowWindow};
use windows::core::w;

fn non_null(h: HWND) -> Option<HWND> {
    (!h.0.is_null()).then_some(h)
}

/// Explorer's desktop list view, under Progman or a WorkerW (wallpaper slideshow).
fn list_view() -> Option<HWND> {
    unsafe {
        let progman = non_null(FindWindowW(w!("Progman"), None).ok()?)?;
        let mut def = non_null(FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None).ok()?);
        if def.is_none() {
            let mut after: Option<HWND> = None;
            loop {
                let Ok(worker) = FindWindowExW(None, after, w!("WorkerW"), None) else { break };
                let Some(worker) = non_null(worker) else { break };
                if let Ok(found) = FindWindowExW(Some(worker), None, w!("SHELLDLL_DefView"), None)
                    && let Some(found) = non_null(found)
                {
                    def = Some(found);
                    break;
                }
                after = Some(worker);
            }
        }
        let def = def?;
        non_null(FindWindowExW(Some(def), None, w!("SysListView32"), None).ok()?)
    }
}

/// Whether the icons are hidden now; None when the desktop list isn't found.
pub fn hidden() -> Option<bool> {
    let view = list_view()?;
    Some(!unsafe { IsWindowVisible(view).as_bool() })
}

/// Hides or shows the desktop icons; false when Explorer's list wasn't found.
pub fn set_hidden(hide: bool) -> bool {
    let Some(view) = list_view() else { return false };
    unsafe {
        let _ = ShowWindow(view, if hide { SW_HIDE } else { SW_SHOW });
    }
    true
}
