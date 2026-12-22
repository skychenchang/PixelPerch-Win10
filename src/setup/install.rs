//! Putting the app in its folder, taking its place in an update, and
//! removing it. Only for this account: nothing here needs an administrator.

use crate::i18n::{tr, trf};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_DWORD, REG_SZ, RRF_RT_REG_SZ, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_Programs, IShellLinkW, IsUserAnAdmin, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId, PostMessageW};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, w};

use super::identity::{self, Outcome};
use crate::events::WM_APP_QUIT;
use crate::log;
use crate::window::overlay::CLASS_NAME;

pub const EXE: &str = "pixelperch.exe";
const NEW: &str = "pixelperch.new";
/// What an update took the place of.
const OLD: &str = "pixelperch.old";
const NAME: &str = "PixelPerch";
/// How Windows' list of apps knows it.
const APPS_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\PixelPerch");
/// The app has this long to end by itself.
const ENDING: Duration = Duration::from_secs(10);

pub fn known(folder: &GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(folder, KF_FLAG_DEFAULT, None).ok()?;
        let path = p.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(p.0 as *const _));
        path
    }
}

/// Where it was installed before.
fn installed() -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let mut len = size_of_val(&buf) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, APPS_KEY, w!("InstallLocation"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
    let n = buf.iter().position(|c| *c == 0)?;
    (r.is_ok() && n > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])))
}

pub fn default_dir() -> PathBuf {
    let usual = || known(&FOLDERID_LocalAppData).unwrap_or_else(|| PathBuf::from(r"C:\")).join(r"Programs\PixelPerch");
    installed().filter(|d| d.is_absolute()).unwrap_or_else(usual)
}

/// A folder of its own in the one picked.
pub fn folder_in(picked: &Path) -> PathBuf {
    let own = picked.file_name().is_some_and(|n| n.eq_ignore_ascii_case(NAME)) || picked.join(EXE).is_file();
    if own { picked.into() } else { picked.join(NAME) }
}

/// Whether `path` is a PixelPerch process in `dir`: the app, its watchdog, or
/// an older copy still running from a file an update renamed.
fn is_ours(path: &Path, dir: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_ascii_lowercase();
    let same = path.parent().is_some_and(|p| p.to_string_lossy().eq_ignore_ascii_case(&dir.to_string_lossy()));
    same && (name == EXE || name.starts_with(OLD))
}

/// Pids of PixelPerch processes running from `dir`, besides this one.
fn processes_in(dir: &Path) -> Vec<u32> {
    let mut out = Vec::new();
    let me = std::process::id();
    unsafe {
        let Ok(all) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(all, &mut e).is_ok();
        while more {
            let pid = e.th32ProcessID;
            if pid != 0 && pid != me && crate::taskmgr::sys::exe_path(pid).is_some_and(|p| is_ours(Path::new(&p), dir)) {
                out.push(pid);
            }
            more = Process32NextW(all, &mut e).is_ok();
        }
        let _ = CloseHandle(all);
    }
    out
}

/// Ends the running app, wherever it was started from, and every copy in
/// `dir`: an older one that didn't end and holds its renamed file, or a
/// watchdog. Without them the old exe can't be put aside.
fn quit_running(dir: &Path) -> Result<(), String> {
    let app = unsafe { FindWindowW(CLASS_NAME, None) }.ok();
    let mut pids = processes_in(dir);
    if let Some(app) = app {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(app, Some(&mut pid)) };
        if pid != 0 && !pids.contains(&pid) {
            pids.push(pid);
        }
        // Asked to end by itself first: it gives Windows' taskbar back.
        let _ = unsafe { PostMessageW(Some(app), WM_APP_QUIT, WPARAM(0), LPARAM(0)) };
    }
    let mut handles = Vec::new();
    for pid in pids {
        match unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid) } {
            Ok(h) => handles.push(h),
            // It has ended meanwhile.
            Err(_) if crate::taskmgr::sys::exe_path(pid).is_none() => {}
            Err(e) => {
                for h in handles {
                    let _ = unsafe { CloseHandle(h) };
                }
                return Err(trf("PixelPerch is still running and couldn't be closed: {}", &[&e]));
            }
        }
    }
    let deadline = Instant::now() + ENDING;
    for h in &handles {
        let left = deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
        let _ = unsafe { WaitForSingleObject(*h, left) };
    }
    let mut done = Ok(());
    for h in &handles {
        if unsafe { WaitForSingleObject(*h, 0) } != WAIT_OBJECT_0 {
            if let Err(e) = unsafe { TerminateProcess(*h, 1) } {
                done = Err(e);
            }
            let _ = unsafe { WaitForSingleObject(*h, 2000) };
        }
    }
    for h in handles {
        let _ = unsafe { CloseHandle(h) };
    }
    done.map_err(|e| trf("PixelPerch is still running and couldn't be closed: {}", &[&e]))
}

/// Lays `program` ready in `dir`. Whatever is wrong with the folder shows
/// here, before the running app is closed.
fn stage(program: &[u8], dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(NEW), program)
}

/// A free name for the exe being replaced. An older one that is still
/// running can be renamed but not deleted, so it may hold `pixelperch.old`.
fn aside_path(dir: &Path) -> PathBuf {
    let old = dir.join(OLD);
    if !old.exists() || std::fs::remove_file(&old).is_ok() {
        return old;
    }
    (1..)
        .map(|n| dir.join(format!("{OLD}.{n}")))
        .find(|p| !p.exists())
        .unwrap_or_else(|| dir.join(format!("{OLD}.{}", std::process::id())))
}

/// Makes what `stage` laid there the app. One that is there (or still
/// running) is moved aside first, and comes back if anything goes wrong.
fn swap(dir: &Path) -> io::Result<()> {
    swap_to(&dir.join(EXE))
}

/// The same for a program that may have another name (a portable copy).
fn swap_to(exe: &Path) -> io::Result<()> {
    let (new, old) = (exe.with_file_name(NEW), exe.with_file_name(OLD));
    // A virus scanner or the program's last moments can hold it.
    let had = exe.is_file();
    if had {
        patiently(|| {
            let _ = std::fs::remove_file(&old);
            std::fs::rename(exe, &old)
        })?;
    }
    if let Err(e) = patiently(|| std::fs::rename(&new, exe)) {
        if had {
            let _ = std::fs::rename(&old, exe);
        }
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }
    Ok(())
}

fn patiently(act: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let since = Instant::now();
    loop {
        match act() {
            Err(_) if since.elapsed() < Duration::from_secs(5) => std::thread::sleep(Duration::from_millis(200)),
            done => return done,
        }
    }
}

/// Old copies an update moved aside, and a new one it left when it failed.
fn leftovers(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy().to_ascii_lowercase();
            if name == NEW || name == OLD || name.starts_with(&format!("{OLD}.")) {
                out.push(e.path());
            }
        }
    }
    out
}

/// At the app's start: what it took the place of goes.
pub fn tidy(dir: &Path) {
    let left = leftovers(dir);
    if left.is_empty() {
        return;
    }
    crate::net::spawn("setup-tidy", move || {
        // Its watchdog can take a moment to end.
        let gone = patiently(|| {
            for p in &left {
                match std::fs::remove_file(p) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        });
        if let Err(e) = gone {
            log::debug(&format!("setup: the old version is still there: {e}"));
        }
    });
}

/// This program, as the app or as a setup. Read and written, not copied: the
/// mark of a download would go along.
fn this_as(app: bool) -> Result<Vec<u8>, String> {
    let bytes = std::env::current_exe().and_then(std::fs::read).map_err(|e| trf("This file can't be read: {}", &[&e]))?;
    identity::belonging(&bytes, app)
}

/// Makes the program at `exe` the app if it is still named a setup, as the
/// portable copies up to 1.3.0 are: Windows never gave those their identity,
/// however often they were set up (#253). Whether it changed anything; the
/// new one counts from the next start on.
pub fn become_app(exe: &Path) -> Result<bool, String> {
    let now = std::fs::read(exe).map_err(|e| trf("This file can't be read: {}", &[&e]))?;
    let app = identity::belonging(&now, true)?;
    if app == now {
        return Ok(false);
    }
    let dir = exe.parent().unwrap_or(exe);
    stage(&app, dir).and_then(|_| swap_to(exe)).map_err(|e| trf("It couldn't be put in that folder: {}", &[&e]))?;
    Ok(true)
}

pub fn install(dir: &Path, notifications: bool) -> Result<Option<Outcome>, String> {
    let program = this_as(true)?;
    let unfit = |e: io::Error| trf("It couldn't be put in that folder: {}", &[&e]);
    stage(&program, dir).map_err(unfit)?;
    quit_running(dir)?;
    if let Err(e) = swap(dir) {
        // The one that was closed goes on.
        if let Some(d) = installed().filter(|d| d.join(EXE).is_file()) {
            let _ = start(&d);
        }
        return Err(unfit(e));
    }
    if let Err(e) = list(dir, program.len()) {
        log::debug(&format!("setup: not in the list of apps: {e}"));
    }
    if let Err(e) = shortcut(dir) {
        log::debug(&format!("setup: no shortcut: {e}"));
    }
    let known = notifications.then(|| identity::register(dir, true));
    start(dir)?;
    Ok(known)
}

/// Takes the place of the app in `dir` and starts it. If that can't be done,
/// the old one starts again.
pub fn update(dir: &Path) -> Result<(), String> {
    if !dir.join(EXE).is_file() {
        return Err(tr("there is no app to update").into());
    }
    let done = this_as(true).and_then(|program| {
        stage(&program, dir).map_err(|e| e.to_string())?;
        quit_running(dir)?;
        swap(dir).map_err(|e| e.to_string())?;
        // Copies that were only unpacked aren't in Windows' list.
        if installed().is_some_and(|d| d == dir) {
            let _ = list(dir, program.len()).inspect_err(|e| log::debug(&format!("setup: {e}")));
        }
        identity::refresh(dir);
        Ok(())
    });
    start(dir)?;
    done
}

/// Starts the app, as the user and not as an administrator.
fn start(dir: &Path) -> Result<(), String> {
    let exe = dir.join(EXE);
    let mut run = if unsafe { IsUserAnAdmin() }.as_bool() {
        let mut shell = Command::new("explorer.exe");
        shell.arg(&exe);
        shell
    } else {
        Command::new(&exe)
    };
    run.current_dir(dir).spawn().map(|_| ()).map_err(|e| trf("It couldn't be started: {}", &[&e]))
}

fn write(name: &str, text: &str) -> windows::core::Result<()> {
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, APPS_KEY, &HSTRING::from(name), REG_SZ.0, Some(wide.as_ptr().cast()), size_of_val(&wide[..]) as u32) }.ok()
}

fn write_number(name: &str, n: u32) -> windows::core::Result<()> {
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, APPS_KEY, &HSTRING::from(name), REG_DWORD.0, Some((&raw const n).cast()), 4) }.ok()
}

/// Into Windows' list of installed apps.
fn list(dir: &Path, size: usize) -> windows::core::Result<()> {
    let exe = dir.join(EXE);
    write("DisplayName", NAME)?;
    write("DisplayVersion", env!("CARGO_PKG_VERSION"))?;
    write("Publisher", env!("CARGO_PKG_AUTHORS"))?;
    write("DisplayIcon", &exe.to_string_lossy())?;
    write("InstallLocation", &dir.to_string_lossy())?;
    write("UninstallString", &format!("\"{}\" {}", exe.display(), super::UNINSTALL))?;
    write("URLInfoAbout", crate::update::PAGE)?;
    write_number("EstimatedSize", (size / 1024) as u32)?;
    write_number("NoModify", 1)?;
    write_number("NoRepair", 1)
}

fn shortcut_file() -> Option<PathBuf> {
    known(&FOLDERID_Programs).map(|d| d.join("PixelPerch.lnk"))
}

/// In the Start menu. The app has no window to show, so it opens Settings.
fn shortcut(dir: &Path) -> windows::core::Result<()> {
    let Some(file) = shortcut_file() else { return Ok(()) };
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(dir.join(EXE).as_path()))?;
        link.SetArguments(w!("--settings"))?;
        link.SetWorkingDirectory(&HSTRING::from(dir))?;
        link.SetDescription(&HSTRING::from(tr("Dynamic Island and dock")))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(file.as_path()), true)
    }
}

/// Started in the folder that is to go: a copy outside of it does the rest.
/// It stays in the folder for temporary files, which Windows clears.
pub fn leave_and_uninstall() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().ok_or("no folder")?;
    let copy = std::env::temp_dir().join("PixelPerch-Uninstall.exe");
    std::fs::write(&copy, this_as(false)?).map_err(|e| e.to_string())?;
    start_setup(&copy, super::UNINSTALL_FROM, dir)
}

/// Starts the setup `exe` from its own folder, to do `what` with `dir`.
pub fn start_setup(exe: &Path, what: &str, dir: &Path) -> Result<(), String> {
    let home = exe.parent().ok_or("no folder")?;
    Command::new(exe).arg(what).arg(dir).current_dir(home).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Takes everything back; settings and history only if `data`.
pub fn uninstall(dir: &Path, data: bool) -> Result<(), String> {
    if !dir.join(EXE).is_file() {
        return Err(tr("PixelPerch isn't in that folder any more").into());
    }
    quit_running(dir)?;
    // All or nothing: its watchdog, or a scanner, can still hold it.
    if let Err(e) = patiently(|| free(&dir.join(EXE))) {
        let _ = start(dir);
        return Err(trf("PixelPerch is still in use: {}", &[&e]));
    }
    identity::unregister();
    if let Err(e) = crate::autostart::remove() {
        log::debug(&format!("setup: {e}"));
    }
    if let Some(link) = shortcut_file() {
        let _ = std::fs::remove_file(link);
    }
    remove_files(dir, data).map_err(|e| trf("Some files are still in use: {}", &[&e]))?;
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, APPS_KEY) };
    Ok(())
}

/// Whether nothing runs or holds it.
fn free(exe: &Path) -> io::Result<()> {
    std::fs::OpenOptions::new().write(true).open(exe).map(|_| ())
}

/// Only what is ours; the folder too, if nothing else is in it.
fn remove_files(dir: &Path, data: bool) -> io::Result<()> {
    patiently(|| std::fs::remove_file(dir.join(EXE)))?;
    for left in leftovers(dir) {
        let _ = std::fs::remove_file(left);
    }
    let kept = dir.join("data");
    if data && kept.is_dir() {
        patiently(|| std::fs::remove_dir_all(&kept))?;
    }
    let _ = std::fs::remove_dir(dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("np-setup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn it_gets_a_folder_of_its_own() {
        assert_eq!(folder_in(Path::new(r"D:\Apps")), Path::new(r"D:\Apps\PixelPerch"));
        assert_eq!(folder_in(Path::new(r"D:\")), Path::new(r"D:\PixelPerch"));
        assert_eq!(folder_in(Path::new(r"D:\Apps\pixelperch")), Path::new(r"D:\Apps\pixelperch"));
        let d = folder("own");
        std::fs::write(d.join(EXE), "x").unwrap();
        assert_eq!(folder_in(&d), d);
        let _ = std::fs::remove_dir_all(&d);
    }

    fn put(program: &[u8], dir: &Path) -> io::Result<()> {
        stage(program, dir).and_then(|_| swap(dir))
    }

    #[test]
    fn a_portable_copy_becomes_the_app_whatever_its_name() {
        let d = folder("portable");
        let exe = d.join("My PixelPerch.exe");
        let setup = include_bytes!("../../res/app.manifest");
        std::fs::write(&exe, setup).unwrap();
        assert_eq!(become_app(&exe), Ok(true));
        assert_eq!(std::fs::read(&exe).unwrap(), identity::belonging(setup, true).unwrap());
        assert_eq!(std::fs::read(d.join(OLD)).unwrap(), setup, "the running one is moved aside");
        assert_eq!(become_app(&exe), Ok(false), "only once");
        std::fs::write(&exe, "something else").unwrap();
        assert!(become_app(&exe).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_folder_it_cant_be_in_shows_before_anything_is_closed() {
        let d = folder("unfit");
        std::fs::write(d.join("file"), "x").unwrap();
        assert!(stage(b"one", &d.join("file").join("PixelPerch")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_new_version_takes_the_place_and_settings_stay() {
        let d = folder("put").join("PixelPerch");
        put(b"one", &d).unwrap();
        std::fs::create_dir_all(d.join("data")).unwrap();
        std::fs::write(d.join("data").join("config.toml"), "theme").unwrap();
        put(b"two", &d).unwrap();
        assert_eq!(std::fs::read(d.join(EXE)).unwrap(), b"two");
        assert_eq!(std::fs::read(d.join("data").join("config.toml")).unwrap(), b"theme");
        tidy(&d);
        patiently(|| if leftovers(&d).is_empty() { Ok(()) } else { Err(io::ErrorKind::ResourceBusy.into()) }).unwrap();
        assert!(!d.join(NEW).exists());
        let _ = std::fs::remove_dir_all(d.parent().unwrap());
    }

    #[test]
    fn a_running_program_can_be_replaced() {
        let d = folder("running");
        std::fs::copy(r"C:\Windows\System32\PING.EXE", d.join(EXE)).unwrap();
        let mut child = Command::new(d.join(EXE)).args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let busy = free(&d.join(EXE)).is_err();
        let done = put(b"new", &d);
        let _ = child.kill();
        let _ = child.wait();
        done.unwrap();
        assert!(busy && free(&d.join(EXE)).is_ok());
        assert_eq!(std::fs::read(d.join(EXE)).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_old_copy_that_cannot_be_removed_does_not_block_the_swap() {
        let d = folder("stuck-old");
        std::fs::write(d.join(EXE), b"old").unwrap();
        std::fs::write(d.join(OLD), b"older").unwrap();
        // A running exe can be renamed but not deleted: the old one stays.
        let held = std::fs::OpenOptions::new().read(true).write(true).open(d.join(OLD)).unwrap();
        put(b"new", &d).unwrap();
        assert_eq!(std::fs::read(d.join(EXE)).unwrap(), b"new");
        assert!(d.join(OLD).exists());
        drop(held);
        tidy(&d);
        patiently(|| if leftovers(&d).is_empty() { Ok(()) } else { Err(io::ErrorKind::ResourceBusy.into()) }).unwrap();
        assert_eq!(std::fs::read(d.join(EXE)).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn only_copies_in_the_same_folder_are_ours() {
        let d = Path::new(r"C:\Apps\PixelPerch");
        assert!(is_ours(Path::new(r"C:\Apps\PixelPerch\pixelperch.exe"), d));
        assert!(is_ours(Path::new(r"C:\Apps\PixelPerch\pixelperch.old"), d));
        assert!(is_ours(Path::new(r"C:\Apps\PixelPerch\pixelperch.old.1"), d));
        assert!(!is_ours(Path::new(r"C:\Apps\PixelPerch\PixelPerch-Setup.exe"), d));
        assert!(!is_ours(Path::new(r"C:\Apps\PixelPerch\pixelperch.new"), d));
        assert!(!is_ours(Path::new(r"C:\Other\pixelperch.exe"), d));
    }

    #[test]
    fn removing_leaves_what_isnt_ours() {
        let fill = |d: &Path| {
            std::fs::create_dir_all(d.join("data")).unwrap();
            std::fs::write(d.join(EXE), "x").unwrap();
            std::fs::write(d.join("data").join("a"), "x").unwrap();
        };
        let d = folder("remove");
        fill(&d);
        remove_files(&d, false).unwrap();
        assert!(d.join("data").join("a").exists() && !d.join(EXE).exists());
        fill(&d);
        std::fs::write(d.join("mine.txt"), "x").unwrap();
        remove_files(&d, true).unwrap();
        assert!(d.join("mine.txt").exists() && !d.join("data").exists());
        std::fs::remove_file(d.join("mine.txt")).unwrap();
        fill(&d);
        remove_files(&d, true).unwrap();
        assert!(!d.exists());
    }
}
