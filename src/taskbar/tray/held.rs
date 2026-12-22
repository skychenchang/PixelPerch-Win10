//! Icons Windows' taskbar already holds that their apps never sent us.
//!
//! When our bar starts it asks running apps to add their icons again, but
//! Windows keeps that request from apps running as administrator, a few apps
//! ignore it, and at sign-in others answer while Windows' taskbar is in front
//! of ours. Explorer still has their icons, and Windows' settings keep each
//! one's picture and tip, so we take them from there. Where their clicks go
//! isn't kept anywhere: `ask_again` has their apps say it.

use std::collections::HashMap;
use std::sync::Arc;

use windows::Win32::Foundation::{CloseHandle, E_INVALIDARG, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapPaletteTypeMedianCut,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx, VirtualFreeEx};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE};
use windows::Win32::UI::Controls::{TB_BUTTONCOUNT, TB_GETBUTTON, TB_GETBUTTONTEXTW, TBBUTTON};
use windows::Win32::UI::Shell::ExtractIconExW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconFromResourceEx, FindWindowExW, GetShellWindow, GetWindowThreadProcessId, HICON, HWND_MESSAGE, LR_DEFAULTCOLOR, PostMessageW, RegisterWindowMessageW,
    SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_COPYDATA, WM_MOUSEMOVE, WM_USER,
};

use super::click::VERSION_3;
use super::host::{DATA_ICON_RECT, FIRST_REGISTERED, Icon, OwnedIcon, QUERY_SIZE};
use super::parse::{TrayId, icon_query};
use super::settings::{self, IconSetting, read_look, tip_for};
use super::wide_handle;
use crate::events::WM_APP_TRAY;
use crate::log;
use crate::taskmgr::sys;
use windows::core::{PCWSTR, Result, w};

/// How long Explorer gets to answer each question.
const ASK_MS: u32 = 500;
/// The icon format CreateIconFromResourceEx reads (also for PNG data).
const ICON_FORMAT: u32 = 0x0003_0000;
/// The largest saved picture worth reading (px; Windows keeps up to 256).
const MAX_PICTURE: u32 = 512;
/// How far apart a grey's channels may be.
const GREY_SPREAD: u8 = 4;

/// A window and the file name of its program.
#[derive(Clone, Debug, PartialEq)]
pub struct Owner {
    pub hwnd: u32,
    pub pid: u32,
    pub image: String,
}

/// The windows that may own the icon of `s`: those of its program. Icons
/// known by GUID only can't be asked about this way.
pub fn candidates<'a>(s: &IconSetting, windows: &'a [Owner]) -> Vec<&'a Owner> {
    let file = s.exe.rsplit(['\\', '/']).next().unwrap_or_default();
    if s.uid.is_none() || file.is_empty() {
        return Vec::new();
    }
    windows.iter().filter(|w| w.image.eq_ignore_ascii_case(file)).collect()
}

/// The message an icon's app takes its clicks as, given which messages
/// Windows lets through to it: the icon's own is the only one opened.
pub fn click_message(lets_in: &mut dyn FnMut(u32) -> bool) -> Option<u32> {
    let mut open = (WM_USER..FIRST_REGISTERED).filter(|&m| lets_in(m));
    let first = open.next()?;
    open.next().is_none().then_some(first)
}

/// Whose icons are looked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Whose {
    Everyone,
    /// Only Explorer's own (Bluetooth's), which it never tells us about.
    Explorer,
}

/// Looks for icons only Explorer holds, again and again: what is slow to
/// read and seldom changes is kept from one look to the next.
#[derive(Default)]
pub struct Finder {
    settings: Vec<IconSetting>,
    /// What `settings::stamp` said when they were read.
    stamp: Option<(u32, u64)>,
    /// The programs of the processes that have windows.
    names: HashMap<u32, String>,
}

impl Finder {
    /// Every icon Explorer holds that isn't among `known`. Runs on a thread
    /// of its own (it waits for Explorer, and sets up COM for the pictures).
    pub fn missing(&mut self, explorer: HWND, known: &[TrayId], known_exes: &[String], whose: Whose) -> Vec<Icon> {
        self.read_settings(whose);
        if !crate::winver::is_11() {
            return missing_icons_10(explorer, &self.settings, known, known_exes);
        }
        let mut shell = 0u32;
        unsafe { GetWindowThreadProcessId(explorer, Some(&mut shell)) };
        let mut windows = self.windows();
        if whose == Whose::Explorer {
            windows.retain(|w| w.pid == shell);
        }
        let mut found: Vec<(&IconSetting, &Owner, u32)> = Vec::new();
        for s in &self.settings {
            let Some(uid) = s.uid else { continue };
            for w in candidates(s, &windows) {
                let seen = known.contains(&TrayId::Window(w.hwnd, uid)) || found.iter().any(|(_, o, u)| (o.hwnd, *u) == (w.hwnd, uid));
                if !seen && holds(explorer, w.hwnd, uid) {
                    found.push((s, w, uid));
                }
            }
        }
        if found.is_empty() {
            return Vec::new();
        }
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let icons = found.into_iter().map(|(s, w, uid)| held_icon(s, w, uid)).collect();
        if com.is_ok() {
            unsafe { CoUninitialize() };
        }
        icons
    }

    /// Windows' settings, when an icon was added to them. A look for
    /// everyone reads them anyway: a new one may not have been whole yet.
    fn read_settings(&mut self, whose: Whose) {
        let stamp = settings::stamp();
        if whose == Whose::Everyone || stamp.is_none() || stamp != self.stamp {
            self.settings = settings::read_settings();
            self.stamp = stamp;
        }
    }

    /// Every top-level and message-only window, with its program's file name
    /// (admin apps' paths can't be read, their names can).
    fn windows(&mut self) -> Vec<Owner> {
        let found = window_pids();
        if found.iter().any(|(_, pid)| !self.names.contains_key(pid)) {
            self.names = sys::ProcReader::default().read().into_iter().map(|p| (p.id.pid, p.image)).collect();
        }
        // A process that has gone gives its number back: forgotten here.
        self.names.retain(|pid, _| found.iter().any(|(_, p)| p == pid));
        found.into_iter().filter_map(|(hwnd, pid)| Some(Owner { hwnd, pid, image: self.names.get(&pid)?.clone() })).collect()
    }
}

/// The tray toolbars Explorer holds on Windows 10.
fn toolbars_10(explorer: HWND) -> Vec<HWND> {
    let mut out = Vec::new();
    if let Ok(notify) = unsafe { FindWindowExW(Some(explorer), None, w!("TrayNotifyWnd"), None) } {
        if let Ok(pager) = unsafe { FindWindowExW(Some(notify), None, w!("SysPager"), None) } {
            if let Ok(tb) = unsafe { FindWindowExW(Some(pager), None, w!("ToolbarWindow32"), None) } {
                out.push(tb);
            }
        }
        if let Ok(tb) = unsafe { FindWindowExW(Some(notify), None, w!("ToolbarWindow32"), None) } {
            out.push(tb);
        }
    }
    if let Ok(overflow) = unsafe { FindWindowExW(None, None, w!("NotifyIconOverflowWindow"), None) } {
        if let Ok(tb) = unsafe { FindWindowExW(Some(overflow), None, w!("ToolbarWindow32"), None) } {
            out.push(tb);
        }
    }
    out
}

/// The data Explorer keeps for one toolbar button.
#[repr(C)]
#[derive(Clone, Copy)]
struct TrayData {
    hwnd: usize,
    uid: u32,
    callback: u32,
    state: u32,
}

/// A small buffer in Explorer's address space for toolbar queries.
struct Remote {
    process: HANDLE,
    mem: *mut std::ffi::c_void,
}

impl Remote {
    fn open(pid: u32) -> Option<Self> {
        let process = unsafe { OpenProcess(PROCESS_VM_READ | PROCESS_VM_WRITE | PROCESS_VM_OPERATION, false, pid) }.ok()?;
        let mem = unsafe { VirtualAllocEx(process, None, 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
        if mem.is_null() {
            unsafe {
                let _ = CloseHandle(process);
            }
            return None;
        }
        Some(Remote { process, mem })
    }

    fn read<T: Copy>(&self, at: usize) -> Option<T> {
        let mut value = std::mem::MaybeUninit::<T>::uninit();
        let mut got = 0usize;
        let ok = unsafe { ReadProcessMemory(self.process, at as *const std::ffi::c_void, value.as_mut_ptr().cast(), size_of::<T>(), Some(&mut got)) };
        (ok.is_ok() && got == size_of::<T>()).then(|| unsafe { value.assume_init() })
    }

    fn button_text(&self, toolbar: HWND, index: usize) -> String {
        let mut len = 0usize;
        let sent = unsafe {
            SendMessageTimeoutW(toolbar, TB_GETBUTTONTEXTW, WPARAM(index), LPARAM(self.mem as isize), SMTO_ABORTIFHUNG, ASK_MS, Some(&mut len))
        };
        if sent.0 == 0 || len == 0 || len > 1024 {
            return String::new();
        }
        let mut buf = vec![0u16; len + 1];
        let mut got = 0usize;
        if unsafe { ReadProcessMemory(self.process, self.mem, buf.as_mut_ptr().cast(), buf.len() * 2, Some(&mut got)) }.is_err() {
            return String::new();
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        unsafe {
            let _ = VirtualFreeEx(self.process, self.mem, 0, MEM_RELEASE);
            let _ = CloseHandle(self.process);
        }
    }
}

fn extract_icon(exe: &str) -> Option<Arc<OwnedIcon>> {
    if exe.is_empty() {
        return None;
    }
    let wide: Vec<u16> = exe.encode_utf16().chain(std::iter::once(0)).collect();
    let mut small = HICON(std::ptr::null_mut());
    let n = unsafe { ExtractIconExW(PCWSTR(wide.as_ptr()), 0, None, Some(&mut small), 1) };
    (n > 0 && !small.0.is_null()).then(|| Arc::new(OwnedIcon::new(small)))
}

fn missing_icons_10(explorer: HWND, settings: &[IconSetting], known: &[TrayId], known_exes: &[String]) -> Vec<Icon> {
    let mut out: Vec<Icon> = Vec::new();
    let mut explorer_pid = 0u32;
    unsafe { GetWindowThreadProcessId(explorer, Some(&mut explorer_pid)) };
    for toolbar in toolbars_10(explorer) {
        let mut count = 0usize;
        let sent = unsafe { SendMessageTimeoutW(toolbar, TB_BUTTONCOUNT, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, ASK_MS, Some(&mut count)) };
        if sent.0 == 0 || count == 0 {
            continue;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(toolbar, Some(&mut pid)) };
        let Some(remote) = Remote::open(pid) else { continue };
        for i in 0..count.min(64) {
            let mut got = 0usize;
            let sent = unsafe {
                SendMessageTimeoutW(toolbar, TB_GETBUTTON, WPARAM(i), LPARAM(remote.mem as isize), SMTO_ABORTIFHUNG, ASK_MS, Some(&mut got))
            };
            if sent.0 == 0 {
                continue;
            }
            let Some(button) = remote.read::<TBBUTTON>(remote.mem as usize) else { continue };
            if button.dwData == 0 {
                continue;
            }
            let Some(data) = remote.read::<TrayData>(button.dwData) else { continue };
            let hwnd = data.hwnd as u32;
            if hwnd == 0 {
                continue;
            }
            let mut owner = 0u32;
            unsafe { GetWindowThreadProcessId(HWND(wide_handle(hwnd) as *mut _), Some(&mut owner)) };
            // Explorer's own icons (battery, network, volume, eject) are
            // drawn by the dock itself; taking them would duplicate it.
            if owner == explorer_pid || owner == 0 {
                continue;
            }
            let id = TrayId::Window(hwnd, data.uid);
            if known.contains(&id) || out.iter().any(|i| i.id == id) {
                continue;
            }
            // TB_GETBUTTONTEXTW takes the command id, not the index.
            let button_tip = remote.button_text(toolbar, button.idCommand as u32 as usize);
            let mut exe = sys::exe_path(owner).unwrap_or_default();
            // A protected app's path can't be read; the icon stream knows it.
            if exe.is_empty() {
                let by_tip = settings.iter().find(|s| s.uid == Some(data.uid) && !button_tip.is_empty() && s.tip == button_tip);
                let by_uid = settings.iter().find(|s| s.uid == Some(data.uid));
                if let Some(s) = by_tip.or(by_uid) {
                    exe = s.exe.clone();
                }
            }
            if exe.to_ascii_lowercase().ends_with("\\explorer.exe") {
                continue;
            }
            // Once the app has added its icon (maybe from another window),
            // Explorer's toolbar copy is stale: adopting it again would ask
            // the app again and pile up duplicates.
            if !exe.is_empty() && known_exes.iter().any(|e| e.eq_ignore_ascii_case(&exe)) {
                continue;
            }
            let mut tip = tip_for(settings, None, data.uid, &exe).to_string();
            if tip.is_empty() {
                tip = button_tip;
            }
            out.push(Icon {
                id,
                hwnd,
                uid: data.uid,
                callback: data.callback,
                icon: extract_icon(&exe),
                tip,
                hidden: false,
                version: VERSION_3,
                exe,
            });
        }
    }
    // Icons Windows keeps under "^" aren't in the toolbar. Ask their apps
    // to add them again, so they land in the overflow like on Windows 11.
    let windows = all_windows();
    for s in settings {
        let Some(uid) = s.uid else { continue };
        if s.promoted
            || out.iter().any(|i| i.uid == uid && i.exe.eq_ignore_ascii_case(&s.exe))
            || known_exes.iter().any(|e| e.eq_ignore_ascii_case(&s.exe))
        {
            continue;
        }
        let hwnds: Vec<u32> = candidates(s, &windows).iter().filter(|w| !known.contains(&TrayId::Window(w.hwnd, uid))).map(|w| w.hwnd).collect();
        if !hwnds.is_empty() {
            ask_again(&hwnds);
        }
    }
    out
}


/// Every top-level and message-only window, with its program's file name
/// (admin apps' paths can't be read, their names can).
fn all_windows() -> Vec<Owner> {
    let names: std::collections::HashMap<u32, String> =
        sys::ProcReader::default().read().into_iter().map(|p| (p.id.pid, p.image)).collect();
    let mut out = Vec::new();
    for parent in [None, Some(HWND_MESSAGE)] {
        let mut after = None;
        while let Ok(h) = unsafe { FindWindowExW(parent, after, None, None) } {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            if let Some(image) = names.get(&pid) {
                out.push(Owner { hwnd: h.0 as isize as u32, pid, image: image.clone() });
            }
            after = Some(h);
        }
    }
    out
}

/// Asks the apps of these windows to add their icons again, as Windows does
/// after Explorer restarts. The window that listens is often another one of
/// the same app, so all its windows are asked.
pub fn ask_again(hwnds: &[u32]) {
    let pid_of = |h: HWND| {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        pid
    };
    // Explorer is what would have restarted: it isn't asked.
    let shell = pid_of(unsafe { GetShellWindow() });
    let pids: Vec<u32> = hwnds.iter().map(|&h| pid_of(HWND(wide_handle(h) as *mut _))).filter(|&p| p != 0 && p != shell).collect();
    if pids.is_empty() {
        return;
    }
    let created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let mut after = None;
    while let Ok(h) = unsafe { FindWindowExW(None, after, None, None) } {
        if pids.contains(&pid_of(h)) {
            // Refused by most administrator apps.
            let _ = unsafe { PostMessageW(Some(h), created, WPARAM(0), LPARAM(0)) };
        }
        after = Some(h);
    }
}

fn held_icon(s: &IconSetting, w: &Owner, uid: u32) -> Icon {
    let (tip, png) = read_look(&s.key);
    let hwnd = HWND(wide_handle(w.hwnd) as *mut _);
    // Any message reaches an ordinary app, so only an admin app's can be told.
    let callback = if w.pid == std::process::id() {
        Some(WM_APP_TRAY)
    } else if sys::needs_admin(w.pid) {
        // A pointer passing over the icon: what Windows itself sends.
        click_message(&mut |m| unsafe { PostMessageW(Some(hwnd), m, WPARAM(uid as usize), LPARAM(WM_MOUSEMOVE as isize)) }.is_ok())
    } else {
        None
    };
    Icon {
        id: TrayId::Window(w.hwnd, uid),
        hwnd: w.hwnd,
        uid,
        callback: callback.unwrap_or(0),
        icon: png.and_then(|b| icon_from_png(&b)),
        tip,
        hidden: false,
        // Not kept either: with this one the app gets every message it may be
        // waiting for.
        version: VERSION_3,
        exe: s.exe.clone(),
    }
}

fn icon_from_png(png: &[u8]) -> Option<Arc<OwnedIcon>> {
    let (w, h, px) = decode(png).map_err(|e| log::debug(&format!("tray: saved picture failed: {e}"))).ok()?;
    let data = icon_resource(w, h, &without_backing(w as usize, h as usize, px));
    let icon = unsafe { CreateIconFromResourceEx(&data, true, ICON_FORMAT, w as i32, h as i32, LR_DEFAULTCOLOR) }.ok()?;
    Some(Arc::new(OwnedIcon::new(icon)))
}

/// A PNG as (width, height, BGRA).
fn decode(png: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = wic.CreateStream()?;
        stream.InitializeFromMemory(png)?;
        let frame = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?.GetFrame(0)?;
        let conv = wic.CreateFormatConverter()?;
        conv.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut)?;
        let (mut w, mut h) = (0u32, 0u32);
        conv.GetSize(&mut w, &mut h)?;
        if w.max(h) > MAX_PICTURE {
            return Err(E_INVALIDARG.into());
        }
        let mut px = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut px)?;
        Ok((w, h, px))
    }
}

/// BGRA pixels in the form an icon is stored in a program: a bitmap header
/// (twice the height), the rows bottom-up, and an empty mask.
fn icon_resource(w: u32, h: u32, px: &[u8]) -> Vec<u8> {
    let header: [u32; 10] = [40, w, h * 2, 1 | (32 << 16), 0, 0, 0, 0, 0, 0];
    let mask = (w.div_ceil(32) * 4 * h) as usize;
    let mut out: Vec<u8> = header.iter().flat_map(|v| v.to_le_bytes()).collect();
    px.chunks_exact((w * 4) as usize).rev().for_each(|row| out.extend_from_slice(row));
    out.resize(out.len() + mask, 0);
    out
}

/// `px` (BGRA) without the plain grey backing Windows bakes into some saved
/// pictures: what differs from the backing stays, as strongly as it does.
/// Anything else comes back as it is.
fn without_backing(w: usize, h: usize, px: Vec<u8>) -> Vec<u8> {
    let at = |x: usize, y: usize| px.get((y * w + x) * 4..(y * w + x) * 4 + 4);
    if w == 0 || h == 0 || px.len() != w * h * 4 {
        return px;
    }
    let Some(&[b, g, r, a]) = at(0, 0) else { return px };
    let corners = [at(w - 1, 0), at(0, h - 1), at(w - 1, h - 1)];
    let grey = b.max(g).max(r) - b.min(g).min(r) <= GREY_SPREAD;
    if a != 255 || !grey || corners.iter().any(|c| *c != at(0, 0)) {
        return px;
    }
    let back = [b, g, r].map(|v| v as f32);
    px.chunks_exact(4).flat_map(|p| lifted(p, back)).collect()
}

/// One pixel lifted off `back`: the least alpha that still gives its colour.
fn lifted(p: &[u8], back: [f32; 3]) -> [u8; 4] {
    let part = |i: usize| {
        let d = p[i] as f32 - back[i];
        d.abs() / (if d > 0.0 { 255.0 - back[i] } else { back[i] }).max(1.0)
    };
    let alpha = part(0).max(part(1)).max(part(2)).min(1.0);
    if alpha == 0.0 {
        return [0; 4];
    }
    let c = |i: usize| (back[i] + (p[i] as f32 - back[i]) / alpha).round().clamp(0.0, 255.0) as u8;
    [c(0), c(1), c(2), (alpha * 255.0).round() as u8]
}

/// Whether Explorer has an icon `uid` of window `hwnd`.
fn holds(explorer: HWND, hwnd: u32, uid: u32) -> bool {
    still_holds(explorer, hwnd, uid) == Some(true)
}

/// The same; None when Explorer didn't answer.
pub fn still_holds(explorer: HWND, hwnd: u32, uid: u32) -> Option<bool> {
    let q = icon_query(QUERY_SIZE, hwnd, uid);
    let cds = COPYDATASTRUCT { dwData: DATA_ICON_RECT, cbData: q.len() as u32, lpData: q.as_ptr() as *mut _ };
    let mut answer = 0usize;
    let (wp, lp) = (WPARAM(wide_handle(hwnd) as usize), LPARAM(&cds as *const COPYDATASTRUCT as isize));
    let sent = unsafe { SendMessageTimeoutW(explorer, WM_COPYDATA, wp, lp, SMTO_ABORTIFHUNG, ASK_MS, Some(&mut answer)) };
    (sent.0 != 0).then_some(answer != 0)
}

/// Every top-level and message-only window, and its process.
fn window_pids() -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    for parent in [None, Some(HWND_MESSAGE)] {
        let mut after = None;
        while let Ok(h) = unsafe { FindWindowExW(parent, after, None, None) } {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            if pid != 0 {
                out.push((h.0 as isize as u32, pid));
            }
            after = Some(h);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(hwnd: u32, image: &str) -> Owner {
        Owner { hwnd, pid: 1, image: image.into() }
    }

    fn setting(uid: Option<u32>, exe: &str) -> IconSetting {
        IconSetting { key: String::new(), guid: None, uid, exe: exe.into(), promoted: false, tip: String::new() }
    }

    #[test]
    fn an_icon_belongs_to_a_window_of_its_program() {
        let wins = [owner(1, "Fan.EXE"), owner(2, "otherfan.exe"), owner(3, "fan.exe"), owner(4, "")];
        let hwnds = |s: &IconSetting| candidates(s, &wins).iter().map(|w| w.hwnd).collect::<Vec<_>>();
        assert_eq!(hwnds(&setting(Some(1), r"C:\Tools\fan.exe")), vec![1, 3]);
        assert!(hwnds(&setting(None, r"C:\Tools\fan.exe")).is_empty());
        assert!(hwnds(&setting(Some(1), "")).is_empty());
    }

    #[test]
    fn a_picture_is_stored_bottom_up_with_a_mask() {
        let r = icon_resource(1, 2, &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!((r.len(), r[0], r[4], r[8], r[12], r[14]), (40 + 8 + 8, 40, 1, 4, 1, 32));
        assert_eq!(r[40..48], [5, 6, 7, 8, 1, 2, 3, 4]);
    }

    #[test]
    fn a_saved_pictures_grey_backing_is_removed() {
        let grey = [30u8, 30, 29, 255];
        let mut px = grey.repeat(9);
        px[16..20].copy_from_slice(&[0, 255, 0, 255]);
        let out = without_backing(3, 3, px);
        assert_eq!(out[0..4], [0, 0, 0, 0]);
        assert_eq!(out[16..20], [0, 255, 0, 255]);
        // Clear corners, or a coloured tile: the picture is its own.
        let mut clear = grey.repeat(9);
        clear[3] = 0;
        assert_eq!(without_backing(3, 3, clear.clone()), clear);
        let tile = [200u8, 80, 20, 255].repeat(9);
        assert_eq!(without_backing(3, 3, tile.clone()), tile);
    }

    #[test]
    fn the_one_message_let_in_is_the_icons() {
        assert_eq!(click_message(&mut |m| m == 0xB00), Some(0xB00));
        assert_eq!(click_message(&mut |_| false), None);
        // An app that takes anything: none can be told apart, and it isn't
        // flooded with guesses.
        let mut sent = 0;
        assert_eq!(click_message(&mut |_| { sent += 1; true }), None);
        assert_eq!(sent, 2);
    }

    /// Live check (run with --ignored): with the tray just started, what
    /// Explorer holds and we don't is found. Counts only.
    #[test]
    #[ignore]
    fn live_held_icons_are_found() {
        let explorer = crate::taskbar::explorer::explorer_main_tray().expect("taskbar");
        let icons = Finder::default().missing(explorer, &[], &[], Whose::Everyone);
        let n = |f: &dyn Fn(&Icon) -> bool| icons.iter().filter(|i| f(i)).count();
        println!("held {}, with picture {}, with tip {}, clickable {}", icons.len(), n(&|i| i.icon.is_some()), n(&|i| !i.tip.is_empty()), n(&|i| i.callback != 0));
        assert!(!icons.is_empty());
        assert!(icons.iter().all(|i| i.icon.is_some()));
    }

    /// Live check (run with --ignored): what each look costs, and that one
    /// with kept names finds the same windows as a fresh one. Counts only.
    #[test]
    #[ignore]
    fn live_a_look_costs_little() {
        let explorer = crate::taskbar::explorer::explorer_main_tray().expect("taskbar");
        let mut finder = Finder::default();
        for whose in [Whose::Everyone, Whose::Everyone, Whose::Explorer, Whose::Explorer] {
            let at = std::time::Instant::now();
            let n = finder.missing(explorer, &[], &[], whose).len();
            println!("{whose:?}: {n} held, {:?}", at.elapsed());
        }
        let pids = |mut f: Finder| f.windows().into_iter().map(|w| (w.pid, w.image)).collect::<std::collections::BTreeSet<_>>();
        assert_eq!(pids(finder), pids(Finder::default()));
    }

    /// Live check (run with --ignored): how many of Explorer's own icons
    /// (Bluetooth's among them) it holds now. Counts only.
    #[test]
    #[ignore]
    fn live_explorers_own_icons_held() {
        let explorer = crate::taskbar::explorer::explorer_main_tray().expect("taskbar");
        let settings = super::super::settings::read_settings();
        let own: Vec<_> = settings.iter().filter(|s| s.exe.to_ascii_lowercase().ends_with("\\explorer.exe") && s.uid.is_some()).collect();
        let windows = Finder::default().windows();
        let held: usize = own.iter().map(|s| candidates(s, &windows).iter().filter(|w| s.uid.is_some_and(|u| holds(explorer, w.hwnd, u))).count()).sum();
        println!("Explorer's own icons: known {}, held now {}", own.len(), held);
    }
}
