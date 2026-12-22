//! Folder stacks and the Recycle Bin pin: a pinned folder opens a small
//! list of what is inside it; the Recycle Bin opens the shell's bin and can
//! be emptied after asking.

use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHEmptyRecycleBinW};
use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONWARNING, MB_YESNO, MessageBoxW};
use windows::core::{HSTRING, PCWSTR, w};

use super::pins::PinTarget;

/// The shell's parsing name for the Recycle Bin, used as a pin entry.
pub const RECYCLE_ENTRY: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";

pub fn is_recycle(entry: &str) -> bool {
    entry.eq_ignore_ascii_case(RECYCLE_ENTRY)
}

/// What one row of a stack popup shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackItem {
    pub name: String,
    pub path: String,
    pub dir: bool,
}

/// A pin that is a folder on disk (not an app, not the Recycle Bin).
pub fn stack_dir(entry: &str) -> Option<String> {
    if is_recycle(entry) {
        return None;
    }
    let path = match super::pins::pin_target(entry) {
        PinTarget::Path(p) => p,
        PinTarget::App(_) => return None,
    };
    let path = path.trim().trim_end_matches(['\\', '/']);
    if path.is_empty() {
        return None;
    }
    Path::new(path).is_dir().then(|| path.to_string())
}

/// The first `max` things in `dir`: folders first, then files, each by name
/// without regard to case. Hidden entries are left out.
pub fn list(dir: &Path, max: usize) -> Vec<StackItem> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<StackItem> = entries
        .filter_map(|e| {
            let e = e.ok()?;
            let name = e.file_name().into_string().ok()?;
            if name.starts_with('.') {
                return None;
            }
            let path = e.path();
            let dir = e.file_type().ok()?.is_dir();
            let path = path.to_string_lossy().into_owned();
            Some(StackItem { name, path, dir })
        })
        .collect();
    out.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out.truncate(max);
    out
}

/// Opens a stack item with the shell: a folder in Explorer, a file in its
/// program. Nothing with control characters is passed on.
pub fn open_item(item: &StackItem) -> bool {
    if item.path.chars().any(char::is_control) || item.path.is_empty() {
        return false;
    }
    super::pins::invoke_item(&item.path)
}

/// Whether `dir` must not be the target of a drop that moves or deletes
/// things: a drive root, or Windows' own folders.
pub fn blocked_dir(dir: &str) -> bool {
    let trimmed = dir.trim().trim_end_matches(['\\', '/']);
    let lower = trimmed.to_lowercase();
    // "C:" or "C:\" style roots.
    if trimmed.len() <= 2 && trimmed.as_bytes().get(1) == Some(&b':') {
        return true;
    }
    if trimmed.len() == 3 && trimmed.as_bytes()[1] == b':' && matches!(trimmed.as_bytes()[2], b'\\' | b'/') {
        return true;
    }
    let roots = ["\\windows", "\\program files", "\\program files (x86)", "\\programdata", "\\system volume information", "$recycle.bin"];
    let after_drive = lower.get(2..).unwrap_or(&lower);
    if roots.iter().any(|r| after_drive == *r || after_drive.starts_with(&format!("{r}\\"))) {
        return true;
    }
    // The profile folders themselves, not things inside them.
    let profile = std::env::var("USERPROFILE").unwrap_or_default().to_lowercase();
    if !profile.is_empty() && (lower == profile || lower == format!("{profile}\\desktop") || lower == format!("{profile}\\documents") || lower == format!("{profile}\\downloads")) {
        return true;
    }
    false
}

/// Asks before emptying the Recycle Bin, then empties it without the
/// shell's own progress window.
pub fn confirm_empty(hwnd: Option<HWND>) -> bool {
    let question = HSTRING::from(crate::i18n::tr("Empty the Recycle Bin?"));
    let title = HSTRING::from(crate::i18n::tr("Recycle Bin"));
    let yes = unsafe {
        MessageBoxW(hwnd, PCWSTR(question.as_ptr()), PCWSTR(title.as_ptr()), MB_YESNO | MB_ICONWARNING)
    };
    if yes != IDYES {
        return false;
    }
    empty_now(hwnd)
}

/// Empties the Recycle Bin without asking (the caller already did).
pub fn empty_now(hwnd: Option<HWND>) -> bool {
    let flags = SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND;
    unsafe { SHEmptyRecycleBinW(hwnd, PCWSTR::null(), flags) }.is_ok()
}

/// The label for the Recycle Bin pin (localised by Windows itself).
pub fn recycle_name() -> String {
    let _ = w!("");
    super::icons::shell_name(RECYCLE_ENTRY).unwrap_or_else(|| crate::i18n::tr("Recycle Bin").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pixelperch-stack-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_stack_lists_folders_first_then_files_and_skips_hidden() {
        let dir = temp("list");
        std::fs::create_dir_all(dir.join("Beta")).unwrap();
        std::fs::create_dir_all(dir.join("alpha")).unwrap();
        std::fs::write(dir.join("note.txt"), b"x").unwrap();
        std::fs::write(dir.join(".hidden"), b"x").unwrap();
        let items = list(&dir, 10);
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Beta", "note.txt"]);
        assert!(items[0].dir && !items[2].dir);
        assert_eq!(list(&dir, 2).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_folders_are_stacks_and_the_bin_is_special() {
        let dir = temp("stack");
        let entry = dir.to_string_lossy().into_owned();
        assert_eq!(stack_dir(&entry).as_deref(), Some(entry.as_str()));
        assert_eq!(stack_dir(RECYCLE_ENTRY), None);
        assert!(is_recycle(RECYCLE_ENTRY));
        assert!(!is_recycle("C:\\Windows"));
        let exe = dir.join("app.exe");
        std::fs::write(&exe, b"x").unwrap();
        assert_eq!(stack_dir(&exe.to_string_lossy()), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drive_roots_and_system_folders_refuse_drops() {
        assert!(blocked_dir("C:\\"));
        assert!(blocked_dir("C:"));
        assert!(blocked_dir("D:/"));
        assert!(blocked_dir("C:\\Windows"));
        assert!(blocked_dir("c:\\windows\\system32"));
        assert!(blocked_dir("C:\\Program Files\\App"));
        assert!(blocked_dir("C:\\ProgramData"));
        assert!(!blocked_dir("C:\\Users\\Administrator\\Documents\\Project"));
        assert!(!blocked_dir("D:\\codex\\Agent\\TRAE"));
    }
}
