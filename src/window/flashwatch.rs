//! Taskbar flashes from chat apps (WeChat, QQ, WeCom, Feishu, DingTalk) are
//! unread marks: each flashing window counts once, so two accounts in two
//! windows count twice. Only the app and window are looked at, never what
//! was said.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

/// Chat apps whose flashes mean "a new message".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Messenger {
    WeChat,
    Qq,
    WeCom,
    Feishu,
    DingTalk,
}

/// The messenger a program's file name belongs to.
pub fn messenger_of(exe: &str) -> Option<Messenger> {
    let name = exe.rsplit(['\\', '/']).next().unwrap_or(exe).to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    match name {
        "wechat" | "weixin" => Some(Messenger::WeChat),
        "qq" | "qqnt" | "tim" => Some(Messenger::Qq),
        "wecom" | "wxwork" => Some(Messenger::WeCom),
        "feishu" | "lark" => Some(Messenger::Feishu),
        "dingtalk" => Some(Messenger::DingTalk),
        _ => None,
    }
}

/// The program behind a window, when it is one of the chat apps.
pub fn messenger_for_window(hwnd: isize) -> Option<Messenger> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    let exe = crate::taskmgr::sys::exe_path(pid)?;
    messenger_of(&exe)
}

/// What identifies one account's window for counting: the app's exe and the
/// window handle, so two windows of the same app are two unread marks.
pub fn window_key(exe: &str, hwnd: isize) -> String {
    format!("{}|{hwnd}", exe.to_ascii_lowercase())
}

/// Unread marks that came from flashes, by app id (lower case), each with
/// the window keys that flashed.
#[derive(Default)]
pub struct Flashes {
    /// app id -> window keys with an unseen flash.
    unread: std::collections::HashMap<String, std::collections::HashSet<String>>,
}

impl Flashes {
    /// One more flash from `app` (lower-case id) in window `key`.
    pub fn flash(&mut self, app: &str, key: String) {
        self.unread.entry(app.to_lowercase()).or_default().insert(key);
    }

    /// The app came to the front: its flashes are seen.
    pub fn saw(&mut self, app_ids: &[String]) {
        self.unread.retain(|app, _| !app_ids.contains(app));
    }

    /// A window went away: its mark goes too.
    pub fn forget_window(&mut self, key: &str) {
        for keys in self.unread.values_mut() {
            keys.remove(key);
        }
        self.unread.retain(|_, keys| !keys.is_empty());
    }

    pub fn count(&self, app_ids: &[String]) -> usize {
        app_ids.iter().filter_map(|a| self.unread.get(a).map(|s| s.len())).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_chat_programs_are_recognised_by_name() {
        assert_eq!(messenger_of("C:\\Program Files\\Tencent\\WeChat\\WeChat.exe"), Some(Messenger::WeChat));
        assert_eq!(messenger_of("C:\\Program Files\\Tencent\\QQNT\\QQ.exe"), Some(Messenger::Qq));
        assert_eq!(messenger_of("C:\\Program Files\\WXWork\\WXWork.exe"), Some(Messenger::WeCom));
        assert_eq!(messenger_of("C:\\Users\\x\\AppData\\Local\\Feishu\\Feishu.exe"), Some(Messenger::Feishu));
        assert_eq!(messenger_of("C:\\Program Files\\DingDing\\DingTalk.exe"), Some(Messenger::DingTalk));
        assert_eq!(messenger_of("C:\\Windows\\notepad.exe"), None);
    }

    #[test]
    fn two_account_windows_count_twice_and_opening_the_app_clears_both() {
        let mut f = Flashes::default();
        let app = ["wechat".to_string()];
        f.flash("WeChat", window_key("WeChat.exe", 1));
        f.flash("wechat", window_key("WeChat.exe", 2));
        assert_eq!(f.count(&app), 2);
        // A second flash in the same window still counts once.
        f.flash("wechat", window_key("WeChat.exe", 1));
        assert_eq!(f.count(&app), 2);
        f.saw(&app);
        assert_eq!(f.count(&app), 0);
        // A closed window's mark goes with it.
        f.flash("qq", window_key("QQ.exe", 7));
        f.forget_window(&window_key("QQ.exe", 7));
        assert_eq!(f.count(&["qq".into()]), 0);
    }
}
