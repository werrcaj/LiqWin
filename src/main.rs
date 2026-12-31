//! LiqWin: a floating acrylic dock for Windows 11.
//! Pinned taskbar apps, search, CPU / RAM / battery, volume, clock and colour tints.
//! No network access except opening a web search in your browser when you ask for one.
#![windows_subsystem = "windows"]

mod apps;
mod calendar;
mod clipboard;
mod config;
mod ctxmenu;
mod desktops;
mod details;
mod editor;
mod elevate;
mod genie;
mod geometry;
mod i18n;
mod icons;
mod jumplist;
mod audiodev;
mod netstate;
mod notify;
mod dda;
mod liquid;
mod lyrics;
mod media;
mod minanim;
mod cloth;
mod popup;
mod power;
mod previews;
mod quick;
mod recent;
mod screen_time;
mod search;
mod settings_app;
mod settings_pages;
mod shell;
mod startmenu;
mod startpic;
mod sticker;
mod gpu;
mod files;
mod accent;
mod sysmon;
mod systray;
mod tray;
mod usb;
mod wizard;
mod island;
mod layouts;
mod timer;
mod weather;

use config::Config;
use i18n::t;

use popup::{Popups, Theme};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, pos2, Color32, ColorImage, Frame, Margin, Rect, RichText, Sense, TextureHandle, TextureOptions, Vec2,
    ViewportBuilder, ViewportCommand,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GetLocalTime, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{GetSystemTimes, OpenProcess, TerminateProcess, PROCESS_TERMINATE};
use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_D, VK_LWIN};
use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
use windows::Win32::UI::WindowsAndMessaging::*;

/// (i18n name key, tint RGBA painted over the acrylic, light text?)
const TINTS: &[(&str, [u8; 4], bool)] = &[
    ("tint.night", [18, 18, 24, 120], true),
    ("tint.ice", [245, 246, 250, 120], false),
    ("tint.rose", [200, 110, 135, 100], true),
    ("tint.ocean", [35, 95, 200, 100], true),
    ("tint.forest", [35, 130, 85, 100], true),
    ("tint.sunset", [225, 115, 45, 100], true),
];
/// Initial bar height (the default settings' `geometry::dock_height`).
const DOCK_H: f32 = 60.0;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

// ---------------------------------------------------------------- Windows helpers

fn open(target: &str) {
    elevate::open(target, "");
}

/// Shows the desktop, or brings the windows back: the command Explorer's own taskbar button sends.
/// Not Win+D: anti-cheats drop injected keys. Not the shell's `ToggleDesktop` either: it asks the
/// first "Shell_TrayWnd", which is our own (systray.rs).
fn show_desktop() {
    const TOGGLE_DESKTOP: usize = 407;
    if !ask_explorer(windows::Win32::UI::WindowsAndMessaging::WM_COMMAND, TOGGLE_DESKTOP) {
        win_combo(VK_D);
    }
}

/// Windows' Run dialog (Win+R).
fn run_dialog() {
    const FILE_RUN: usize = 401;
    ask_explorer(windows::Win32::UI::WindowsAndMessaging::WM_COMMAND, FILE_RUN);
}

/// Posts a command to Explorer's taskbar; false when it is not there.
fn ask_explorer(msg: u32, command: usize) -> bool {
    use windows::Win32::{Foundation::{LPARAM, WPARAM}, UI::WindowsAndMessaging::PostMessageW};
    shell::explorer_tray().is_some_and(|h| unsafe { PostMessageW(Some(h), msg, WPARAM(command), LPARAM(0)) }.is_ok())
}

/// Win + `key` (e.g. Win+Tab).
fn win_combo(key: VIRTUAL_KEY) {
    unsafe {
        keybd_event(VK_LWIN.0 as u8, 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(key.0 as u8, 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(key.0 as u8, 0, KEYEVENTF_KEYUP, 0);
        keybd_event(VK_LWIN.0 as u8, 0, KEYEVENTF_KEYUP, 0);
    }
}

/// Opens Windows' own Start: the request Explorer's taskbar answers with it. A Win key marked as ours
/// (so the hook does not take it for the user's) only when that cannot be sent: anti-cheats drop it.
fn windows_start() {
    use windows::Win32::UI::WindowsAndMessaging::{SC_TASKLIST, WM_SYSCOMMAND};
    if !ask_explorer(WM_SYSCOMMAND, SC_TASKLIST as usize) {
        unsafe {
            keybd_event(VK_LWIN.0 as u8, 0, KEYBD_EVENT_FLAGS(0), details::OWN_INPUT);
            keybd_event(VK_LWIN.0 as u8, 0, KEYEVENTF_KEYUP, details::OWN_INPUT);
        }
    }
}

pub(crate) fn work_area() -> RECT {
    let mut r = RECT::default();
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut r as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
    r
}

/// (monitor, work area, primary?) of every display, in physical pixels.
pub(crate) fn monitors() -> Vec<(RECT, RECT, bool)> {
    unsafe extern "system" fn add(h: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if unsafe { GetMonitorInfoW(h, &mut mi) }.as_bool() {
            let out = unsafe { &mut *(out.0 as *mut Vec<(RECT, RECT, bool)>) };
            out.push((mi.rcMonitor, mi.rcWork, mi.dwFlags & MONITORINFOF_PRIMARY != 0));
        }
        true.into()
    }
    let mut v = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(add), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// Style a window found by its exact title once (popups / extra windows). Cheap to call every frame:
/// "already styled" is a window property (it dies with the window, so a reused HWND is styled anew),
/// and the extended style winit may have reset is put back.
pub(crate) fn style_window_titled(title: &str) {
    style_titled(title, false);
}

fn style_titled(title: &str, app: bool) {
    let Some(h) = find_window(title) else { return };
    unsafe {
        if GetPropW(h, w!("LiqWinStyled")).is_invalid() {
            style_window(h);
            let _ = SetPropW(h, w!("LiqWinStyled"), Some(windows::Win32::Foundation::HANDLE(1 as _)));
        } else if !app {
            shell::ensure_ex_style(h, WS_EX_TOOLWINDOW.0, WS_EX_APPWINDOW.0);
        }
    }
}

/// Top-level window of this exact title.
pub(crate) fn find_window(title: &str) -> Option<HWND> {
    let t = wide(title);
    unsafe { FindWindowW(None, PCWSTR(t.as_ptr())) }.ok()
}

/// Like `style_window_titled`, but keeps the window in Alt+Tab (the settings app is a real window).
pub(crate) fn style_app_window_titled(title: &str) {
    style_titled(title, true);
    let t = wide(title);
    if let Ok(h) = unsafe { FindWindowW(None, PCWSTR(t.as_ptr())) } {
        unsafe {
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
            let want = (ex & !(WS_EX_TOOLWINDOW.0 as isize)) | WS_EX_APPWINDOW.0 as isize;
            if want != ex {
                SetWindowLongPtrW(h, GWL_EXSTYLE, want);
            }
        }
    }
}

/// Acrylic backdrop, rounded corners, hidden from Alt+Tab.
pub(crate) fn style_window(hwnd: HWND) {
    unsafe {
        let m = windows::Win32::UI::Controls::MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        let backdrop = DWMSBT_TRANSIENTWINDOW;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &backdrop as *const _ as _, 4);
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as _, 4);
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_TOOLWINDOW.0 as isize);
    }
}

fn ft(f: FILETIME) -> u64 {
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
}

/// (idle, total) CPU time since boot.
fn cpu_times() -> (u64, u64) {
    let (mut i, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        let _ = GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u));
    }
    (ft(i), ft(k) + ft(u))
}

fn ram_percent() -> u32 {
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe {
        let _ = GlobalMemoryStatusEx(&mut m);
    }
    m.dwMemoryLoad
}

/// Some((percent, charging)) on machines with a battery.
fn battery() -> Option<(u8, bool)> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s).ok()? };
    (s.BatteryFlag & 128 == 0 && s.BatteryLifePercent <= 100).then_some((s.BatteryLifePercent, s.ACLineStatus == 1))
}

/// The shell icon of a file (shortcut arrow excluded) as RGBA.
fn icon_rgba(path: &Path) -> Option<ColorImage> {
    icon_sized(path, false)
}

/// `big`: 128 px or more where the file has it (for the dock's magnified icons), else 32 px.
fn icon_sized(path: &Path, big: bool) -> Option<ColorImage> {
    // Shortcuts: take the program's own icon (no shortcut arrow), like the Windows taskbar.
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
        if let Some((file, idx)) = shell::shortcut_icon_source(path) {
            let w = wide(&file);
            if let Some(img) = big.then(|| file_icon(&file, idx)).flatten() {
                return Some(img);
            }
            let mut large = HICON::default();
            let n = unsafe { windows::Win32::UI::Shell::ExtractIconExW(PCWSTR(w.as_ptr()), idx, Some(&mut large), None, 1) };
            if n > 0 && !large.is_invalid() {
                let out = hicon_rgba(large);
                unsafe {
                    let _ = DestroyIcon(large);
                }
                if out.is_some() {
                    return out;
                }
            }
            if !file.to_ascii_lowercase().ends_with(".lnk") {
                if let Some(img) = icon_sized(Path::new(&file), big) {
                    return Some(img);
                }
            }
        }
    }
    // From the exe itself: the shell's cache keeps the old icon of an updated program.
    if big && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
        if let Some(img) = file_icon(&path.to_string_lossy(), 0) {
            return Some(img);
        }
    }
    unsafe {
        let p = wide(&path.to_string_lossy());
        let mut fi = SHFILEINFOW::default();
        SHGetFileInfoW(
            PCWSTR(p.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut fi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON | windows::Win32::UI::Shell::SHGFI_SYSICONINDEX,
        );
        if fi.hIcon.is_invalid() {
            return None;
        }
        let out = big.then(|| apps::system_icon(fi.iIcon)).flatten().or_else(|| hicon_rgba(fi.hIcon));
        let _ = DestroyIcon(fi.hIcon);
        out
    }
}

/// Icon `idx` of an exe / dll / ico at 128 px (its nearest size, scaled by Windows).
pub(crate) fn file_icon(file: &str, idx: i32) -> Option<ColorImage> {
    let mut name = [0u16; 260];
    let w = wide(file);
    name.get_mut(..w.len())?.copy_from_slice(&w);
    let mut icon = [HICON::default()];
    unsafe {
        let n = windows::Win32::UI::WindowsAndMessaging::PrivateExtractIconsW(&name, idx, 128, 128, Some(&mut icon), None, 0);
        if n == 0 || n == u32::MAX || icon[0].is_invalid() {
            return None;
        }
        let out = hicon_rgba(icon[0]);
        let _ = DestroyIcon(icon[0]);
        out
    }
}

/// An icon handle as RGBA (the handle is not destroyed).
pub(crate) fn hicon_rgba(icon: HICON) -> Option<ColorImage> {
    unsafe {
        let mut ii = ICONINFO::default();
        let ok = GetIconInfo(icon, &mut ii).is_ok();
        let mut out = None;
        if ok && !ii.hbmColor.is_invalid() {
            let mut bm = BITMAP::default();
            GetObjectW(ii.hbmColor.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _));
            let (w, h) = (bm.bmWidth as usize, bm.bmHeight as usize);
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let mut px = vec![0u8; w * h * 4];
            let dc = CreateCompatibleDC(None);
            let lines = GetDIBits(dc, ii.hbmColor, 0, h as u32, Some(px.as_mut_ptr() as _), &mut bmi, DIB_RGB_COLORS);
            let no_alpha = px.chunks(4).all(|c| c[3] == 0);
            // An old icon without alpha: its mask says what is see-through (white), else it gets a black box.
            let mut mask = vec![0u8; if no_alpha { px.len() } else { 0 }];
            if no_alpha && !ii.hbmMask.is_invalid() {
                GetDIBits(dc, ii.hbmMask, 0, h as u32, Some(mask.as_mut_ptr() as _), &mut bmi, DIB_RGB_COLORS);
            }
            let _ = DeleteDC(dc);
            if lines > 0 {
                for (i, c) in px.chunks_mut(4).enumerate() {
                    c.swap(0, 2); // BGRA -> RGBA
                    if no_alpha {
                        c[3] = if mask[i * 4] > 127 { 0 } else { 255 };
                    }
                }
                out = Some(ColorImage::from_rgba_unmultiplied([w, h], &px));
            }
        }
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(ii.hbmColor.into());
        }
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(ii.hbmMask.into());
        }
        out
    }
}

fn shortcuts(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            shortcuts(&p, out);
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
            out.push(p);
        }
    }
}

fn stem(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Scheduled task that starts the dock at this user's logon.
const AUTOSTART_TASK: &str = "LiqWin";

fn autostart_task() -> bool {
    hidden("schtasks", &["/Query", "/TN", AUTOSTART_TASK])
}

fn autostart_run_key() -> bool {
    hidden("reg", &["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "LiqWin"])
}

/// The command of the logon task, None when there is no task or it (or its trigger) is disabled.
fn autostart_task_command() -> Option<String> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("schtasks").args(["/Query", "/XML", "/TN", AUTOSTART_TASK]).creation_flags(0x0800_0000).output().ok()?;
    let xml = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || xml.contains("<Enabled>false</Enabled>") {
        return None;
    }
    let cmd = xml.split_once("<Command>")?.1.split_once("</Command>")?.0;
    Some(cmd.trim().trim_matches('"').replace("&amp;", "&"))
}

/// The logon task starts this exe elevated.
fn autostart_task_elevated() -> bool {
    use std::os::windows::process::CommandExt;
    autostart_task_command().is_some_and(|c| same_exe(&c, &current_exe()))
        && std::process::Command::new("schtasks")
            .args(["/Query", "/XML", "/TN", AUTOSTART_TASK])
            .creation_flags(0x0800_0000)
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("HighestAvailable"))
}

/// Paths `a` and `b` name the same file. Case-insensitive, and any non-ASCII character matches any
/// other: schtasks prints in the console code page, not UTF-8.
fn same_exe(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.chars().map(|c| if c.is_ascii() { c.to_ascii_lowercase() } else { '?' }).collect::<String>();
    norm(a) == norm(b)
}

fn current_exe() -> String {
    std::env::current_exe().unwrap_or_default().display().to_string()
}

/// Starts with Windows: an enabled logon task that runs this exe (a task left by a copy that was
/// moved or uninstalled would start nothing), or the Run-key fallback.
fn autostart_enabled() -> bool {
    autostart_task_command().is_some_and(|c| same_exe(&c, &current_exe())) || autostart_run_key()
}

/// The logon task: this user only, elevated for an installed copy (see `elevate`), a few seconds after logon (Explorer's taskbar is
/// up by then), never stopped for running long or on battery.
fn autostart_task_xml(user: &str, exe: &str) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let (user, exe) = (esc(user), esc(exe));
    let level = if elevate::protected() { "HighestAvailable" } else { "LeastPrivilege" };
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId><Delay>PT3S</Delay></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>{level}</RunLevel></Principal></Principals>
  <Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><ExecutionTimeLimit>PT0S</ExecutionTimeLimit><Priority>5</Priority></Settings>
  <Actions Context="Author"><Exec><Command>{exe}</Command></Exec></Actions>
</Task>"#
    )
}

/// Start with Windows. A logon task: Explorer on this machine (Atlas OS) skips our Run-key entry at
/// logon even when approved, while it runs others. The Run key is only the fallback when the task
/// cannot be created. Returns whether it worked (callers may ignore it). Runs schtasks / reg: a few
/// hundred ms, so better off the UI thread.
fn set_autostart(on: bool) -> bool {
    // The task of an elevated dock is out of reach for normal processes (settings from a shortcut).
    if elevate::protected() && !elevate::elevated() {
        return elevate::run_self(&format!("{} {}", elevate::AUTOSTART_FLAG, on as u8), true);
    }
    let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    // Explorer skips Run entries that have no StartupApproved value: mark ours enabled.
    let approved = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    let drop_run_key = || {
        hidden("reg", &["delete", key, "/v", "LiqWin", "/f"]);
        hidden("reg", &["delete", approved, "/v", "LiqWin", "/f"]);
    };
    if !on {
        hidden("schtasks", &["/Delete", "/TN", AUTOSTART_TASK, "/F"]);
        drop_run_key();
        return !autostart_task() && !autostart_run_key();
    }
    let exe = current_exe();
    let user = format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_default(), std::env::var("USERNAME").unwrap_or_default());
    // schtasks wants the XML as UTF-16 with a BOM.
    let xml: Vec<u8> = [0xFF, 0xFE].into_iter().chain(autostart_task_xml(&user, &exe).encode_utf16().flat_map(u16::to_le_bytes)).collect();
    // Next to an installed exe, not in the temp folder: nobody else may change it before it is read.
    let dir = if elevate::protected() { std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) } else { None };
    let file = dir.unwrap_or_else(std::env::temp_dir).join("LiqWin_task.xml");
    let ok = std::fs::write(&file, xml).is_ok() && hidden("schtasks", &["/Create", "/TN", AUTOSTART_TASK, "/XML", &file.to_string_lossy(), "/F"]);
    let _ = std::fs::remove_file(&file);
    if ok {
        drop_run_key();
        true
    } else {
        hidden("reg", &["add", key, "/v", "LiqWin", "/d", &format!("\"{exe}\""), "/f"])
            & hidden("reg", &["add", approved, "/v", "LiqWin", "/t", "REG_BINARY", "/d", "020000000000000000000000", "/f"])
    }
}

/// Something started at logon on this machine (Atlas OS tweaks) switches Windows' animations off for
/// the session without saving it, while the saved setting (WindowMetrics\MinAnimate) says on. Put
/// the session back to what the user saved; a choice made in Windows Settings saves MinAnimate=0
/// and is left alone.
fn restore_saved_animations() {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    if tray::reg_string(HKEY_CURRENT_USER, r"Control Panel\Desktop\WindowMetrics", "MinAnimate").as_deref() != Some("1") {
        return;
    }
    unsafe {
        let none = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
        let mut client = windows::core::BOOL(0);
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut client as *mut _ as _), none);
        let mut ai = ANIMATIONINFO { cbSize: 8, iMinAnimate: 0 };
        let _ = SystemParametersInfoW(SPI_GETANIMATION, 8, Some(&mut ai as *mut _ as _), none);
        if client.as_bool() && ai.iMinAnimate != 0 {
            return;
        }
        life_log("animations were off for this session: restoring the saved setting");
        ai.iMinAnimate = 1;
        let _ = SystemParametersInfoW(SPI_SETANIMATION, 8, Some(&mut ai as *mut _ as _), SPIF_SENDCHANGE);
        // Client area, menus, combo boxes, list scrolling, tooltips (+fade), selection fade, drop
        // shadow, menu fade, cursor shadow, UI effects: the set Windows' "Animation effects" covers.
        for set in [0x1043u32, 0x1003, 0x1005, 0x1007, 0x1017, 0x1019, 0x1015, 0x1025, 0x1013, 0x101B, 0x103F] {
            let _ = SystemParametersInfoW(SYSTEM_PARAMETERS_INFO_ACTION(set), 0, Some(1 as *mut std::ffi::c_void), SPIF_SENDCHANGE);
        }
    }
}

/// Once per dock start, off the UI thread: move the old Run-key autostart to the logon task (both
/// at once start the dock twice, and the second copy opens the settings window), and put
/// back animations a logon tool switched off (again later: such tools may start after the dock).
fn startup_chores() {
    std::thread::spawn(|| {
        if autostart_run_key() {
            set_autostart(true);
        } else if let Some(cmd) = autostart_task_command() {
            // Autostart is on but the task starts an exe that is gone (moved / reinstalled
            // elsewhere): point it at this one. Not while that exe still exists: it is another copy
            // (a dev build next to the installed one), and its autostart stays.
            if !same_exe(&cmd, &current_exe()) && !Path::new(&cmd).exists() {
                set_autostart(true);
            }
        }
        for wait in [0u64, 20, 70] {
            std::thread::sleep(Duration::from_secs(wait));
            restore_saved_animations();
        }
    });
}

fn hidden(cmd: &str, args: &[&str]) -> bool {
    use std::os::windows::process::CommandExt;
    std::process::Command::new(cmd).args(args).creation_flags(0x0800_0000).status().is_ok_and(|s| s.success())
}

fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

// ---------------------------------------------------------------- app

fn taskband_favorites() -> Vec<u8> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY};
    let (key, val) = (w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Taskband"), w!("Favorites"));
    let mut len = 0u32;
    unsafe {
        if RegGetValueW(HKEY_CURRENT_USER, key, val, RRF_RT_REG_BINARY, None, None, Some(&mut len)).is_err() {
            return Vec::new();
        }
        let mut buf = vec![0u8; len as usize];
        if RegGetValueW(HKEY_CURRENT_USER, key, val, RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)).is_err() {
            return Vec::new();
        }
        buf.truncate(len as usize);
        buf
    }
}

/// Byte offset of `name` (UTF-16LE, case-insensitive ASCII) in `hay`, at any alignment.
fn utf16_find(hay: &[u8], name: &str) -> Option<usize> {
    let needle: Vec<u8> = name.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    if needle.is_empty() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w.eq_ignore_ascii_case(&needle))
}

fn pin_icon(ctx: &egui::Context, path: &Path, name: &str) -> Option<TextureHandle> {
    let img = if apps::store_aumid(path).is_some() { apps::shell_item_icon(&path.to_string_lossy(), true) } else { icon_sized(path, true) };
    img.map(|img| ctx.load_texture(name, apps::dock_icon(img, ctx.pixels_per_point()), TextureOptions::LINEAR))
}

/// Taskbar pins (the shell's pinned-shortcut folder, in Windows' order) plus `pins.add`, minus `pins.hide`.
fn load_pins(ctx: &egui::Context, cfg: &Config) -> Vec<Pinned> {
    let appdata = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default());
    let mut pins = Vec::new();
    shortcuts(&appdata.join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"), &mut pins);
    pins.sort();
    // Windows' own pin order: the shortcuts' names appear in that order in Taskband\Favorites.
    let fav = taskband_favorites();
    pins.sort_by_key(|p| p.file_name().and_then(|n| utf16_find(&fav, &n.to_string_lossy())).unwrap_or(usize::MAX));
    pins.extend(cfg.paths("pins.add").into_iter().map(PathBuf::from).filter(|p| p.exists() || apps::store_aumid(p).is_some()));
    let hidden: Vec<String> = cfg.paths("pins.hide").iter().map(|p| p.to_lowercase()).collect();
    let mut seen = Vec::new();
    pins.retain(|p| {
        let key = p.to_string_lossy().to_lowercase();
        let keep = !hidden.contains(&key) && !seen.contains(&key);
        seen.push(key);
        keep
    });
    // User's drag-reordered pins (`pins.order`); anything not listed keeps its place after them.
    let order: Vec<String> = cfg.paths("pins.order").iter().map(|p| p.to_lowercase()).collect();
    if !order.is_empty() {
        pins.sort_by_key(|p| order.iter().position(|o| *o == p.to_string_lossy().to_lowercase()).unwrap_or(usize::MAX));
    }
    *PINNED.lock().unwrap_or_else(|e| e.into_inner()) = pins.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    pins.into_iter()
        .map(|path| {
            let lower = path.to_string_lossy().to_lowercase();
            if let Some(aumid) = apps::store_aumid(&path) {
                let name = apps::store_name(&aumid);
                let tex = pin_icon(ctx, &path, &name);
                return Pinned { name, exe: None, aumid: Some(aumid.to_lowercase()), tex, path };
            }
            let exe = if lower.ends_with(".exe") { Some(lower) } else { shell::resolve_shortcut(&path).map(|e| e.to_lowercase()) };
            Pinned {
                name: stem(&path),
                exe,
                aumid: None,
                tex: pin_icon(ctx, &path, &stem(&path)),
                path,
            }
        })
        .collect()
}

/// Paths of the dock's pins, for the menus of other modules.
static PINNED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
/// Apps to pin, asked for by a menu; the dock takes them on its next frame.
static PIN_ASKED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The same pin: one path, or two shortcuts of one name to one exe (Start's and the taskbar's copy).
fn same_pin(a: &str, b: &str) -> bool {
    let link = |p: &str| p.to_lowercase().ends_with(".lnk").then(|| stem(Path::new(p)).to_lowercase());
    let exe = |p: &str| shell::resolve_shortcut(Path::new(p)).map(|e| e.to_lowercase());
    a.eq_ignore_ascii_case(b) || (link(a).is_some_and(|n| link(b) == Some(n)) && exe(a) == exe(b))
}

pub(crate) fn is_pinned(path: &str) -> bool {
    PINNED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|p| same_pin(p, path))
}

pub(crate) fn ask_pin(path: String) {
    PIN_ASKED.lock().unwrap_or_else(|e| e.into_inner()).push(path);
    details::wake();
}

/// A dropped shortcut lives on in the dock's own folder, as Windows does it: deleting it from the
/// desktop keeps the pin. One in the Start menu stays where it is.
fn own_shortcut(p: PathBuf) -> PathBuf {
    let low = p.to_string_lossy().to_lowercase();
    if !low.ends_with(".lnk") || low.contains(r"\start menu\") {
        return p;
    }
    let dir = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join(r"LiqWin\pins");
    // Another app's shortcut of the same name keeps its file.
    let taken = |t: &PathBuf| t.exists() && PINNED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|q| q.eq_ignore_ascii_case(&t.to_string_lossy()));
    let name = stem(&p);
    let to = (1..100).map(|i| dir.join(if i == 1 { format!("{name}.lnk") } else { format!("{name} ({i}).lnk") })).find(|t| *t == p || !taken(t));
    let Some(to) = to else { return p };
    if to == p || (std::fs::create_dir_all(&dir).is_ok() && std::fs::copy(&p, &to).is_ok()) { to } else { p }
}

/// Where an app dropped at `x` is pinned: before the first pin whose centre is right of it. None in
/// the middle half of a button (dropped on that app). `slots`: the buttons' (left, right), pins first.
fn pin_spot(slots: &[(f32, f32)], pins: usize, x: f32) -> Option<usize> {
    let on_app = slots.iter().any(|(a, b)| (x - (a + b) / 2.0).abs() < (b - a) / 4.0);
    (!on_app).then(|| slots.iter().take(pins).filter(|(a, b)| (a + b) / 2.0 < x).count())
}

/// Right-click menu of a dock app.
struct AppMenu {
    name: String,
    /// Shortcut or exe that starts the app (None: unknown, e.g. a protected process).
    path: Option<PathBuf>,
    hwnds: Vec<HWND>,
    pinned: bool,
    /// The app's icon, shown on the "new instance" row.
    tex: Option<TextureHandle>,
    /// Jump list: pinned items, the app's tasks (e.g. "New window") and recent documents.
    jump: Vec<jumplist::JumpItem>,
    /// Config key of this app's pinned jump-list items.
    jump_key: String,
}

fn jump_pin_key(path: Option<&Path>, hwnds: &[HWND], windows: &[shell::OpenWindow]) -> String {
    let app = path
        .map(|p| p.to_string_lossy().to_lowercase())
        .or_else(|| hwnds.first().and_then(|h| windows.iter().find(|w| w.hwnd == *h)).map(|w| w.exe.to_lowercase()))
        .unwrap_or_default();
    format!("jumppins.{:016x}", jumplist::appid_hash(&app))
}

fn pinned_jump(cfg: &Config, key: &str) -> Vec<jumplist::JumpItem> {
    let cat = i18n::l("Sabitlenmiş", "Pinned").to_string();
    cfg.paths(key)
        .iter()
        .filter_map(|e| {
            let mut it = e.split('\u{1}');
            let (name, target, args) = (it.next()?, it.next()?, it.next().unwrap_or(""));
            Some(jumplist::JumpItem { name: name.into(), target: target.into(), args: args.into(), category: cat.clone() })
        })
        .collect()
}

/// Pinned items first, then the app's list without them.
fn with_pins(pins: Vec<jumplist::JumpItem>, rest: Vec<jumplist::JumpItem>) -> Vec<jumplist::JumpItem> {
    let keys: Vec<String> = pins.iter().map(|p| p.key()).collect();
    pins.into_iter().chain(rest.into_iter().filter(|r| !keys.contains(&r.key()))).collect()
}

/// Jump list for a dock app, read when its menu opens.
fn jump_items(path: Option<&Path>, hwnds: &[HWND], windows: &[shell::OpenWindow]) -> Vec<jumplist::JumpItem> {
    let lnk = path.filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")));
    let exe = hwnds
        .first()
        .and_then(|h| windows.iter().find(|w| w.hwnd == *h))
        .map(|w| w.exe.clone())
        .or_else(|| lnk.and_then(shell::resolve_shortcut))
        .or_else(|| path.map(|p| p.to_string_lossy().into_owned()));
    jumplist::items(hwnds.first().copied(), lnk, exe.as_deref(), 8)
}


enum MenuAction {
    Focus(HWND),
    Launch,
    Pin,
    Unpin,
    Close,
    /// Terminate the app's processes.
    EndTask,
    /// Open jump-list item `i`.
    Jump(usize),
    /// Pin / unpin jump-list item `i`.
    JumpPin(usize),
}

/// Processes that "End task" may terminate: the windows' owners, never Explorer or this dock.
fn killable_pids(hwnds: &[HWND], windows: &[shell::OpenWindow]) -> Vec<u32> {
    let mut pids: Vec<u32> = Vec::new();
    for h in hwnds {
        let exe = windows.iter().find(|w| w.hwnd == *h).map_or(String::new(), |w| w.exe.to_lowercase());
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(*h, Some(&mut pid)) };
        let shared_host = exe.ends_with("explorer.exe") || exe.ends_with("applicationframehost.exe");
        if pid != 0 && pid != std::process::id() && !shared_host && !pids.contains(&pid) {
            pids.push(pid);
        }
    }
    pids
}

/// Menu row with the app's own icon (a letter when it has none).
fn app_row(ui: &mut egui::Ui, theme: Theme, tex: Option<&TextureHandle>, name: &str) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), icons::ROW_H), Sense::click());
    let p = ui.painter().with_clip_rect(r);
    if resp.hovered() {
        p.rect_filled(r, 6, theme.fg.gamma_multiply(0.1));
    }
    let ir = Rect::from_center_size(pos2(r.left() + 8.0 + icons::ICON / 2.0, r.center().y), Vec2::splat(icons::ICON));
    match tex {
        Some(t) => {
            p.image(t.id(), ir, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        None => {
            p.text(ir.center(), egui::Align2::CENTER_CENTER, name.chars().next().unwrap_or('?'), egui::FontId::proportional(13.0), theme.fg);
        }
    }
    p.text(pos2(ir.right() + icons::GAP, r.center().y), egui::Align2::LEFT_CENTER, name, egui::FontId::proportional(13.0), theme.fg);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Menu contents like the Windows 11 taskbar's: window list (2+ windows), app = new instance,
/// pin / unpin, end task (second click), close. Returns the clicked action.
fn app_menu(ui: &mut egui::Ui, m: &mut AppMenu, windows: &[shell::OpenWindow], theme: Theme) -> Option<MenuAction> {
    use icons::Icon;
    let mut act = None;
    ui.spacing_mut().item_spacing.y = 2.0;
    // Jump list first, like the Windows taskbar: sections with headings, a pin on hover.
    if !m.jump.is_empty() {
        let pinned_cat = i18n::l("Sabitlenmiş", "Pinned");
        let mut last_cat: Option<&str> = None;
        for (i, j) in m.jump.iter().enumerate() {
            if last_cat != Some(j.category.as_str()) && !j.category.is_empty() {
                if last_cat.is_some() {
                    ui.add_space(4.0);
                }
                ui.label(RichText::new(&j.category).size(11.5).color(theme.fg.gamma_multiply(0.6)));
                last_cat = Some(j.category.as_str());
            }
            // Tasks start a program: show the app's own icon, like Windows; documents a file icon.
            let task = j.target.to_ascii_lowercase().ends_with(".exe");
            let resp = if task && m.tex.is_some() {
                app_row(ui, theme, m.tex.as_ref(), &j.name)
            } else {
                let icon = if Path::new(&j.target).is_dir() { Icon::Folder } else { Icon::File };
                icons::row(ui, theme, Some(icon), &j.name, None, None)
            };
            let is_pinned = j.category == pinned_cat;
            let pin = Rect::from_center_size(pos2(resp.rect.right() - 16.0, resp.rect.center().y), Vec2::splat(20.0));
            if resp.hovered() || is_pinned {
                let over = resp.hover_pos().is_some_and(|p| pin.contains(p));
                if over {
                    ui.painter().rect_filled(pin, 5, theme.fg.gamma_multiply(0.15));
                }
                let col = if is_pinned && !resp.hovered() { theme.fg.gamma_multiply(0.45) } else { theme.fg };
                icons::paint(ui.painter(), if is_pinned { Icon::Unpin } else { Icon::Pin }, pin.shrink(4.0), col);
            }
            if resp.clicked() {
                let on_pin = resp.interact_pointer_pos().is_some_and(|p| pin.contains(p));
                act = Some(if on_pin { MenuAction::JumpPin(i) } else { MenuAction::Jump(i) });
            }
        }
        ui.separator();
    }
    if m.hwnds.len() > 1 {
        for h in &m.hwnds {
            let title = windows.iter().find(|w| w.hwnd == *h).map_or(String::new(), |w| w.title.clone());
            if icons::row(ui, theme, Some(Icon::TaskView), &title, None, None).clicked() {
                act = Some(MenuAction::Focus(*h));
            }
        }
        ui.separator();
    }
    if m.path.is_some() {
        if app_row(ui, theme, m.tex.as_ref(), &m.name).clicked() {
            act = Some(MenuAction::Launch);
        }
    } else {
        ui.label(RichText::new(&m.name).strong().size(14.0));
    }
    // Real files and Store apps (their `shell:AppsFolder\…`, matched to windows by AUMID).
    if m.path.as_ref().is_some_and(|p| p.exists() || apps::store_aumid(p).is_some()) {
        let (icon, text) = if m.pinned {
            (Icon::Unpin, i18n::l("Dock'tan kaldır", "Unpin from the dock"))
        } else {
            (Icon::Pin, i18n::l("Dock'a sabitle", "Pin to the dock"))
        };
        if icons::row(ui, theme, Some(icon), text, None, None).clicked() {
            act = Some(if m.pinned { MenuAction::Unpin } else { MenuAction::Pin });
        }
    }
    if !m.hwnds.is_empty() {
        ui.separator();
        if !killable_pids(&m.hwnds, windows).is_empty() {
            // One click ends it (no second confirming click).
            let text = i18n::l("Görevi sonlandır", "End task");
            if icons::row(ui, theme, Some(Icon::Power), text, Some(Color32::from_rgb(255, 110, 110)), None).clicked() {
                act = Some(MenuAction::EndTask);
            }
        }
        let close = if m.hwnds.len() > 1 { i18n::l("Tüm pencereleri kapat", "Close all windows") } else { i18n::l("Pencereyi kapat", "Close window") };
        if icons::row(ui, theme, Some(Icon::Close), close, None, None).clicked() {
            act = Some(MenuAction::Close);
        }
    }
    act
}

/// One dock button: (pin shortcut / exe, its windows, rect in dock points). Unpinned apps have no path.
type Slot = (Option<PathBuf>, Vec<HWND>, Rect);

/// How long an app asking for attention pulses, seconds.
const ATTN_S: f32 = 6.0;

/// How long a launched app's icon pulses while waiting for its window.
const LAUNCH_PULSE: Duration = Duration::from_secs(3);

struct Pinned {
    name: String,
    path: PathBuf,
    /// Lower-case target exe, to match open windows.
    exe: Option<String>,
    /// Lower-case AUMID of a Store app pin (its windows are matched by it: no exe path).
    aumid: Option<String>,
    tex: Option<TextureHandle>,
}

/// A running app's icon texture (None: loading failed at `at`).
struct IconSlot {
    tex: Option<TextureHandle>,
    at: Instant,
}

/// A failed icon load is retried after this.
const ICON_RETRY: Duration = Duration::from_secs(10);

/// Reload an icon slot? Only failed ones, and not before `ICON_RETRY` has passed.
fn icon_stale(loaded: bool, age: Duration) -> bool {
    !loaded && age >= ICON_RETRY
}

/// Width (points) the app strip may take: `None` when it fits next to the other `fixed` items in
/// `avail`, else what is left for it (a scrolling strip), at least 60.
fn strip_limit(avail: f32, fixed: f32, natural: f32) -> Option<f32> {
    (fixed + natural > avail + 1.0).then(|| (avail - fixed).max(60.0))
}

struct Dock {
    cfg: Config,
    pinned: Vec<Pinned>,
    start_menu: Vec<PathBuf>,
    query: String,
    cpu_prev: (u64, u64),
    cpu: f32,
    ram: u32,
    bat: Option<(u8, bool)>,
    next_tick: Instant,
    /// Last placement (size w, h in points, pixels per point, x, y in px): re-placed when any changes.
    placed: [f32; 5],
    /// Last time the mouse was over the dock (or a popup / the search box was in use), for auto-hide.
    active_at: Instant,
    /// Last cursor x over the app icons (points), so magnified icons settle smoothly after the cursor leaves.
    mag_x: f32,
    /// Left / right x (points) of the app-icon strip last frame: only the cursor over it magnifies.
    apps_strip: (f32, f32),
    /// First-seen order of open windows and of unpinned running apps (focus never reorders the dock).
    win_order: Vec<String>,
    launch_order: Vec<String>,
    previews: previews::Previews,
    /// Native taskbar currently hidden by us.
    hidden: bool,
    windows: Vec<shell::OpenWindow>,
    /// Running-app icons by `apps::key`; failed loads are retried (`icon_stale`), gone windows dropped.
    icons: HashMap<String, IconSlot>,
    /// Screen px of the work area the AppBar currently reserves for the dock (0 = none).
    reserved_px: i32,
    /// Width (points) of everything but the app strip, and the strip's natural width, both last frame.
    strip_fixed: f32,
    strip_natural: f32,
    last_fg: Option<HWND>,
    fullscreen: bool,
    popups: Popups,
    /// Keyboard-selected app button (Win+T), index into `slots`.
    kb: Option<usize>,
    /// Screen x of the tray chevron (Win+B opens its popup there).
    tray_x: f32,
    /// GPU load in %.
    gpu: f32,
    /// Screen x of the volume tile, where the volume popup of a volume key opens.
    vol_x: f32,
    /// The volume popup opened by a volume key stays until then (and while the mouse is over it).
    volosd_until: Instant,
    /// Overlay badges (ITaskbarList3::SetOverlayIcon) per window: (gen, texture, last asked).
    badges: HashMap<isize, (u64, TextureHandle, Instant)>,
    menu: Option<AppMenu>,
    /// The dock's outer rect on screen (points), for anchoring popups.
    dock_rect: Rect,
    hwnd: Option<HWND>,
    /// Last scroll-wheel window switch on an app icon (`scroll_cycle`), to step once per notch.
    scroll_at: Instant,
    /// App button being dragged (pin path, or group key) and the cursor's offset from its centre.
    drag: Option<String>,
    drag_off: f32,
    /// Per button key: (last left x, visual offset) so buttons glide when the layout shifts.
    slide: HashMap<String, (f32, f32)>,
    /// Buttons of the last frame in dock order (Win+N, files dropped on an icon).
    slots: Vec<Slot>,
    /// Pinned apps just launched without a window (pulse until one appears or `LAUNCH_PULSE` passes).
    launching: HashMap<String, Instant>,
    tip: details::Tip,
    /// Edit mode (pencil button): right-side tiles are dragged to reorder and hidden with their badge.
    editing: bool,
    /// The tile being dragged in edit mode, where it was grabbed (pointer x minus its left edge), the
    /// tiles as they stood when the drag began, and the order they are drawn in meanwhile.
    edit_drag: Option<&'static str>,
    edit_grab: f32,
    edit_base: Vec<(&'static str, Rect)>,
    edit_preview: Option<Vec<&'static str>>,
    /// The same for a tray icon pinned next to the chevron (keys of `tray.pins`).
    pin_drag: Option<String>,
    pin_grab: f32,
    pin_base: Vec<(String, Rect)>,
    /// Pinned tray icons drawn this frame.
    pin_rects: Vec<(String, Rect)>,
    /// `systray::icons()` (it clones every icon image) and when it was taken: refreshed a few
    /// times a second instead of every frame.
    pin_icons: (Option<Instant>, Vec<systray::TrayIcon>),
    /// Per right-side tile / pinned icon: (last left x, visual offset) for `glide`.
    tile_slide: HashMap<String, (f32, f32)>,
    /// Screen x (points) of the Start button: the Start menu opens there.
    start_x: f32,
    /// Width of the right-side items last frame (full width pushes them to the edge by it).
    right_w_last: f32,
    // ==== FEATURE STATE (one field per feature module) ====
    media: media::Media,
    calendar: calendar::Calendar,
    sysmon: sysmon::SysMon,
    tray: tray::Tray,
    quick: quick::Quick,
    desktops: desktops::Desktops,
    usb: usb::Usb,
    power: power::Power,
    recent: recent::Recent,
    screentime: screen_time::ScreenTime,
    sticker: sticker::Sticker,
    island: island::Island,
    heard: Heard,
    timer: timer::Timer,
    weather: weather::Weather,
    notify: notify::Notify,
    layouts: layouts::Layouts,
    /// Card colour of the tile drawn last (its group's glass takes it).
    group_card: Color32,
    /// Running apps drawn last frame (None: not yet), and their icons.
    ran: Option<Vec<(String, Option<TextureHandle>)>>,
    /// When an app's button appeared.
    born: HashMap<String, Instant>,
    /// Buttons of closed apps on their way out: key, icon, since, place among the running ones.
    gone: Vec<(String, TextureHandle, Instant, usize)>,
    shadow: genie::Shadow,
    /// Liquid glass bulge under the hovered app icon: centre (window points) and fade 0..1.
    bulge: (egui::Pos2, f32),
    /// Picture on the Start button.
    start_pic: TextureHandle,
    /// `startpic::key` of what `start_pic` shows.
    start_key: String,
    /// When the Start button was last used (its click animation runs from here).
    start_hit: Option<Instant>,
    /// Frames until the Start menu opens: opening it holds up the frame, and the one that hands the
    /// button's picture over to `genie::burst` must be on screen first.
    start_open: u8,
    /// A drag from another app resting on a dock icon / the desktop sliver: (target, since, done).
    spring: Option<(usize, Instant, bool)>,
    /// Where the "show desktop" sliver was drawn.
    desktop_rect: Option<Rect>,
    /// Where the floating music player was last put or dragged (px).
    float_px: Option<(i32, i32)>,
    /// Pinned icons that failed to load (right after logon, a drive not there yet): last try, tries.
    pin_retry: (Instant, u8),
    accent: accent::Live,
    /// What shows through the dock is light (auto text colour, with hysteresis).
    light_bg: bool,
    /// Per widget: last width, and whether what is behind it is light (auto text colour).
    tile_w: HashMap<&'static str, f32>,
    tile_light: HashMap<&'static str, bool>,
    clipboard: clipboard::Clipboard,
    search: search::Search,
    startmenu: startmenu::StartMenu,
}

impl Dock {
    fn new(cc: &eframe::CreationContext) -> Self {
        if let Some(rs) = &cc.wgpu_render_state {
            liquid::init_gpu(rs);
        }
        startup_chores();
        minanim::start();
        let hwnd = match cc.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => Some(HWND(h.hwnd.get() as _)),
            _ => None,
        };
        if let Some(h) = hwnd {
            style_window(h);
            elevate::accept_from_below(h);
            // Clicking the taskbar does not activate it: no focus flicker in the app you work in
            // and no activation side effects. The search box asks for focus itself.
            shell::ensure_ex_style(h, WS_EX_NOACTIVATE.0, 0);
        }
        let appdata = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default());
        let programdata = PathBuf::from(std::env::var_os("ProgramData").unwrap_or_default());

        let mut start_menu = Vec::new();
        shortcuts(&appdata.join(r"Microsoft\Windows\Start Menu\Programs"), &mut start_menu);
        shortcuts(&programdata.join(r"Microsoft\Windows\Start Menu\Programs"), &mut start_menu);

        i18n::install_fonts(&cc.egui_ctx);
        let cfg = Config::load();
        if cfg.mtime.is_none() {
            settings_app::launch(); // first run: setup wizard
        }
        settings_app::ensure_shortcut();
        let pinned = load_pins(&cc.egui_ctx, &cfg);
        let mut dock = Self {
            cfg,
            pinned,
            start_menu,
            query: String::new(),
            cpu_prev: cpu_times(),
            cpu: 0.0,
            ram: 0,
            bat: None,
            next_tick: Instant::now(),
            placed: Default::default(),
            active_at: Instant::now(),
            mag_x: 0.0,
            apps_strip: (f32::INFINITY, f32::NEG_INFINITY),
            win_order: Vec::new(),
            launch_order: Vec::new(),
            previews: previews::Previews::default(),
            hidden: false,
            windows: Vec::new(),
            icons: HashMap::new(),
            reserved_px: 0,
            strip_fixed: 0.0,
            strip_natural: 0.0,
            last_fg: None,
            fullscreen: false,
            popups: Popups::default(),
            kb: None,
            tray_x: 0.0,
            gpu: 0.0,
            vol_x: 0.0,
            volosd_until: Instant::now(),
            badges: HashMap::new(),
            menu: None,
            dock_rect: Rect::ZERO,
            hwnd,
            scroll_at: Instant::now(),
            drag: None,
            drag_off: 0.0,
            slide: HashMap::new(),
            slots: Vec::new(),
            launching: HashMap::new(),
            tip: details::Tip::default(),
            editing: false,
            edit_drag: None,
            edit_grab: 0.0,
            edit_base: Vec::new(),
            edit_preview: None,
            pin_drag: None,
            pin_grab: 0.0,
            pin_base: Vec::new(),
            pin_rects: Vec::new(),
            pin_icons: (None, Vec::new()),
            tile_slide: HashMap::new(),
            start_x: 0.0,
            right_w_last: 0.0,
            // ==== FEATURE STATE INIT ====
            media: media::Media::new(),
            calendar: calendar::Calendar::new(),
            sysmon: sysmon::SysMon::new(),
            tray: tray::Tray::new(),
            quick: quick::Quick::new(),
            desktops: desktops::Desktops::new(),
            usb: usb::Usb::new(),
            power: power::Power::default(),
            recent: recent::Recent::new(),
            screentime: screen_time::ScreenTime::new(),
            sticker: sticker::Sticker::new(),
            island: Default::default(),
            heard: Heard { start: Instant::now(), song: None, song_at: Instant::now(), told: None, bat: None, online: None, caps: caps_on() },
            timer: Default::default(),
            weather: weather::Weather::new(),
            notify: Default::default(),
            layouts: Default::default(),
            group_card: Color32::TRANSPARENT,
            ran: None,
            born: HashMap::new(),
            gone: Vec::new(),
            shadow: Default::default(),
            bulge: (egui::Pos2::ZERO, 0.0),
            start_pic: cc.egui_ctx.load_texture("start-pic", ColorImage::filled([1, 1], Color32::TRANSPARENT), TextureOptions::LINEAR), // `apply_config`
            start_key: String::new(),
            start_hit: None,
            start_open: 0,
            spring: None,
            desktop_rect: None,
            float_px: None,
            pin_retry: (Instant::now(), 0),
            accent: Default::default(),
            light_bg: false,
            tile_w: HashMap::new(),
            tile_light: HashMap::new(),
            clipboard: clipboard::Clipboard::new(),
            search: search::Search::new(),
            startmenu: startmenu::StartMenu::new(),
        };
        dock.apply_config(&cc.egui_ctx);
        files::refresh();
        details::start(&cc.egui_ctx);
        details::hook_own_thread();
        dock
    }

    /// Apply taskbar / size / language of `self.cfg` (tint is read every frame).
    fn apply_config(&mut self, ctx: &egui::Context) {
        if self.cfg.own_tray {
            systray::start();
        } else if systray::running() {
            // Turned off: our tray window only goes away with this process.
            restart_dock(ctx);
        }
        liquid::SHOW_IN_CAPTURE.store(self.cfg.capturable, std::sync::atomic::Ordering::Relaxed);
        GAME_MODE.store(self.cfg.game_mode, std::sync::atomic::Ordering::Relaxed);
        self.tray.order = self.cfg.paths("tray.order");
        self.tray.pins = self.cfg.paths("tray.pins").iter().map(|k| systray::norm_key(k)).collect();
        if let Some(h) = self.hwnd {
            fullscreen_watch(h, ctx.clone());
        }
        details::set_take_win(self.cfg.takes_win_key());
        details::WIN_IN_GAMES.store(self.cfg.win_key_games, std::sync::atomic::Ordering::Relaxed);
        quick::FEEDBACK.store(self.cfg.volume_feedback, std::sync::atomic::Ordering::Relaxed);
        // No config yet = first run: leave the taskbar alone until the wizard is done.
        shell::set_all_monitors(self.cfg.all_monitors);
        let hide = self.cfg.hide_taskbar && self.cfg.mtime.is_some();
        if hide != self.hidden {
            if hide { shell::hide_taskbar() } else { shell::restore_taskbar() }
            self.hidden = hide;
        }
        ctx.set_zoom_factor(self.cfg.scale());
        i18n::set_lang(&self.cfg.language);
        i18n::cjk_font(ctx);
        let key = startpic::key(&self.cfg);
        if key != self.start_key {
            let (img, _) = startpic::image(&self.cfg);
            genie::set_start_picture(&img);
            self.start_pic = ctx.load_texture("start-pic", img, TextureOptions::LINEAR);
            self.start_key = key;
        }
        liquid::set_params(self.cfg.glass());
        genie::set_duration(self.cfg.anim_ms as u64);
        minanim::configure(self.cfg.min_anim, self.cfg.anim_ms, self.cfg.drag_anim);
        minanim::configure_more(self.cfg.close_anim, self.cfg.max_anim, self.cfg.open_anim);
        minanim::set_enabled(self.cfg.animations);
        self.media.fx = self.cfg.music_fx;
        self.media.lyrics = self.cfg.lyrics;
        popup::set_style(self.cfg.popup_anim); // `animations` is the windows' switch, not the dock's
        self.placed = Default::default(); // work area or size changed: re-place the dock
    }

    fn tick(&mut self, ctx: &egui::Context) {
        // winit resets our extended style on some viewport commands: keep it out of Alt+Tab / unfocused.
        if let Some(h) = self.hwnd {
            shell::ensure_ex_style(h, WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0, WS_EX_APPWINDOW.0);
        }
        if let Some(h) = shell::external_foreground() {
            self.last_fg = Some(h);
        }
        // The settings window is open: its edits show at once, not on the next 1 s tick.
        // (`fullscreen_watch` looks for them and asks for this frame; the dock itself stays still.)
        if Instant::now() < self.next_tick && !(find_window(settings_app::TITLE).is_some() && self.cfg.changed()) {
            return;
        }
        self.retry_pin_icons(ctx);
        shell::enforce_hidden();
        // Windows' minimize animation lands on the dock (once per Explorer instance).
        details::hook_explorer_min_rects();
        // A save that failed (file locked, busy): try again, before a reload could drop it.
        if self.cfg.unsaved() {
            self.cfg.save();
        }
        // Settings saved by the settings process. Not mid-drag (app, tile, tray pin, Start width):
        // the reload would drop the drag's unsaved state; it is applied on the first tick after.
        // Only with a button really down: a release that never reached the dock (another window took
        // the mouse) left a drag behind that kept every later setting out.
        let dragging = mouse_held() && (self.drag.is_some() || self.edit_drag.is_some() || self.pin_drag.is_some() || ctx.dragged_id().is_some());
        if self.cfg.changed() && !dragging && !self.cfg.unsaved() {
            let pins_of = |c: &Config| (c.paths("pins.add"), c.paths("pins.hide"), c.paths("pins.order"));
            let before = pins_of(&self.cfg);
            // Unreadable right now (locked by a scanner, mid-edit): keep the current config and its
            // mtime, so the next tick tries again.
            if let Ok(cfg) = Config::try_load() {
                self.cfg = cfg;
                self.apply_config(ctx);
                if pins_of(&self.cfg) != before {
                    self.pinned = load_pins(ctx, &self.cfg);
                }
            }
        }
        self.windows = shell::open_windows();
        details::prune(&self.windows.iter().map(|w| w.hwnd).collect::<Vec<_>>());
        apps::stable_order(&mut self.win_order, &mut self.windows, |w| format!("{:x}", w.hwnd.0 as usize));
        let live: std::collections::HashSet<String> = self.windows.iter().map(apps::key).collect();
        self.icons.retain(|k, _| live.contains(k));
        // Overlay badge textures of closed windows.
        self.badges.retain(|h, _| self.windows.iter().any(|w| w.hwnd.0 as isize == *h));
        for w in &self.windows {
            let key = apps::key(w);
            if self.icons.get(&key).is_none_or(|s| icon_stale(s.tex.is_some(), s.at.elapsed())) {
                let tex = apps::running_icon(w).map(|img| ctx.load_texture(&key, apps::dock_icon(img, ctx.pixels_per_point()), TextureOptions::LINEAR));
                self.icons.insert(key, IconSlot { tex, at: Instant::now() });
            }
        }
        // Let fullscreen games and videos cover the dock.
        let fs = shell::fullscreen_in_front();
        if fs != self.fullscreen {
            self.fullscreen = fs;
            let level = if fs { egui::WindowLevel::Normal } else { egui::WindowLevel::AlwaysOnTop };
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
        }
        self.next_tick = Instant::now() + Duration::from_secs(1);
        self.tray.tick();
        self.quick.tick(); // volume keys work over a game: keep the volume popup current
        self.screentime.tick(self.cfg.widget_on("screentime")); // the game's time counts too
        self.clipboard.tick(&self.cfg);
        // Game mode: the hidden dock's meters are not sampled behind a fullscreen game (the GPU
        // sampler stops ~3 s after its last call); the first tick after it picks them up again.
        if game_paused() {
            return;
        }
        let (idle, total) = cpu_times();
        // Saturating: a failed GetSystemTimes reads 0 and must not underflow (panic / garbage %).
        let (di, dt) = (idle.saturating_sub(self.cpu_prev.0), total.saturating_sub(self.cpu_prev.1));
        if dt > 0 {
            self.cpu = 100.0 * dt.saturating_sub(di) as f32 / dt as f32;
        }
        self.cpu_prev = (idle, total);
        self.ram = ram_percent();
        self.bat = battery();
        self.media.tick(ctx);
        if self.cfg.accent_live {
            let bare = self.hwnd.filter(|h| !covered(*h, &self.windows));
            self.accent.tick(bare.and_then(liquid::backdrop_avg));
        }
        if self.cfg.widget_on("gpu") {
            gpu::start();
            self.gpu = gpu::load();
        }
        self.sysmon.tick(self.cpu, self.ram, self.gpu, self.popups.open == Some("sysmon"));
        if self.cfg.widget_on("desktops") {
            self.desktops.tick();
        }
        if self.cfg.widget_on("usb") {
            if let Some(name) = self.usb.tick() {
                self.note("usb", icons::Icon::Usb, name, i18n::l("USB sürücü takıldı", "USB drive connected"), 5.0, Some("usb"));
            }
        }
        if self.cfg.widget_on("weather") {
            let city = self.cfg.paths("weather.city").first().cloned().unwrap_or_default();
            self.weather.tick(&city);
        }
        // Several at once: the pill shows the newest, the bell has them all.
        if let Some(n) = self.notify.tick(ctx, self.cfg.widget_on("notifications")).pop().filter(|_| self.cfg.island && self.popups.open != Some("notifications")) {
            let art = self.notify.icon(ctx, &n.aumid).map_or(island::Art::Icon(icons::Icon::Bell), island::Art::Picture);
            let (title, sub) = if n.title.is_empty() { (n.app, n.body) } else if n.body.is_empty() { (n.title, n.app) } else { (n.title, n.body) };
            self.island.push(island::Note { kind: "notify", art, color: self.note_color("notify", icons::Icon::Bell), title, sub, level: None, secs: 6.0, open: Some("notifications") });
        }
        self.watch_state();
    }

    /// The app a notification came from: its open window, else started.
    fn open_notified(&mut self, n: &notify::Item) {
        let name = n.app.to_lowercase();
        let ours = |w: &&shell::OpenWindow| match &w.aumid {
            Some(a) => a.eq_ignore_ascii_case(&n.aumid),
            // Classic apps: "Google Chrome" has chrome.exe.
            None => Path::new(&w.exe).file_stem().is_some_and(|s| s.len() > 2 && name.split_whitespace().any(|p| s.eq_ignore_ascii_case(p))),
        };
        if let Some(h) = self.windows.iter().find(ours).map(|w| w.hwnd) {
            shell::activate(h, false);
        } else if let Some(t) = notify::target(&n.aumid) {
            open(&t);
        }
    }

    /// A line of live info on the dock (config `island`).
    fn note(&mut self, kind: &'static str, icon: icons::Icon, title: String, sub: &str, secs: f32, open: Option<&'static str>) {
        if self.cfg.island || kind == "timer" {
            self.island.push(island::Note { kind, art: island::Art::Icon(icon), color: self.note_color(kind, icon), title, sub: sub.into(), level: None, secs, open });
        }
    }

    fn note_color(&self, kind: &str, icon: icons::Icon) -> Color32 {
        match (kind, icon) {
            (_, icons::Icon::NoNet | icons::Icon::Battery) => Color32::from_rgb(255, 105, 97),
            (_, icons::Icon::Bolt | icons::Icon::Net) => Color32::from_rgb(80, 215, 120),
            ("timer", _) => Color32::from_rgb(255, 179, 64),
            _ => Color32::from_rgb(120, 190, 255),
        }
    }

    /// Once a second: a new song, the charger, a low battery, the internet lost or back.
    fn watch_state(&mut self) {
        use icons::Icon;
        // A new song, once its title stood for a moment (the cover comes a little later) and not
        // over the player itself.
        let now = self.media.now().map(|(t, a, _)| (t.to_string(), a.to_string()));
        if now != self.heard.song {
            (self.heard.song, self.heard.song_at) = (now.clone(), Instant::now());
        } else if let Some(s) = now.filter(|s| self.heard.told.as_ref() != Some(s) && self.heard.song_at.elapsed() > Duration::from_millis(900)) {
            let first = self.heard.told.replace(s.clone()).is_none() && self.heard.start.elapsed() < Duration::from_secs(10);
            if self.cfg.island && !first && self.popups.open != Some("media") {
                let cover = self.media.now().and_then(|n| n.2);
                let art = cover.map_or(island::Art::Icon(Icon::Speaker), island::Art::Picture);
                self.island.push(island::Note { kind: "song", art, color: Color32::from_rgb(120, 190, 255), title: s.0, sub: s.1, level: None, secs: 3.5, open: Some("media") });
            }
        }
        if let (Some((was, plugged)), Some((pct, charging))) = (self.heard.bat, self.bat) {
            if charging != plugged {
                let sub = if charging { i18n::l("Şarj oluyor", "Charging") } else { i18n::l("Pilden çalışıyor", "On battery") };
                self.note("battery", if charging { Icon::Bolt } else { Icon::Battery }, i18n::pct(pct as f32), sub, 3.5, None);
            } else if !charging && [20, 10, 5].iter().any(|l| pct <= *l && was > *l) {
                self.note("battery", Icon::Battery, i18n::l("Pil azaldı", "Battery low").into(), &i18n::pct(pct as f32), 8.0, None);
            }
        }
        self.heard.bat = self.bat;
        // The first reads after a start (or sleep) say "not connected" for a moment.
        let online = self.quick.online();
        if self.heard.start.elapsed() > Duration::from_secs(15) {
            if self.heard.online.is_some_and(|w| w != online) {
                if online {
                    self.note("net", Icon::Net, i18n::l("İnternet geldi", "Back online").into(), "", 3.0, Some("quick"));
                } else {
                    self.note("net", Icon::NoNet, i18n::l("İnternet kesildi", "No internet").into(), "", 5.0, Some("quick"));
                }
            }
            self.heard.online = Some(online);
        }
    }

    /// The icon inside a button (local points), in screen px, for the genie warp.
    fn icon_rect(&self, rect: Rect, ppp: f32) -> Option<RECT> {
        let r = rect.shrink(geometry::BUTTON_PAD / 2.0).translate(self.dock_rect.min.to_vec2()) * ppp;
        // The dock's own switch only: a tuning tool switches Windows' "Animation effects" off now
        // and then, and the dock animations then quietly stopped.
        self.cfg.animations.then(|| RECT { left: r.min.x as i32, top: r.min.y as i32, right: r.max.x as i32, bottom: r.max.y as i32 })
    }

    /// Start `path` (a new instance) and pulse its icon until a window shows up.
    fn launch(&mut self, path: &str, admin: bool) {
        if admin {
            details::run_as_admin(path);
        } else {
            open(path);
        }
        self.launching.insert(path.to_string(), Instant::now());
    }

    /// A click on an app button (or Win+N): Ctrl+Shift = run as administrator, Shift = new instance,
    /// no window = launch, else minimise the active window (`click_active`), cycle a multi-window group
    /// (also Ctrl+click) or bring up the window used last.
    fn app_click(&mut self, path: Option<PathBuf>, hwnds: Vec<HWND>, icon: Option<RECT>, shift: bool, ctrl: bool) {
        let p = path.map(|p| p.to_string_lossy().into_owned());
        match (&p, shift) {
            (Some(p), true) => self.launch(p, ctrl),
            (Some(p), false) if hwnds.is_empty() => self.launch(p, false),
            _ if hwnds.is_empty() => {}
            _ => {
                let cur = hwnds.iter().position(|h| Some(*h) == self.last_fg);
                match cur {
                    Some(i) if hwnds.len() > 1 => {
                        let next = hwnds[(i + 1) % hwnds.len()];
                        genie::activate(next, false, icon);
                        self.last_fg = Some(next);
                    }
                    Some(i) if config::CLICK_ACTIVE[self.cfg.click_active] == "minimize" => {
                        genie::activate(hwnds[i], true, icon);
                        self.last_fg = None;
                    }
                    Some(_) => self.last_fg = None,
                    None => {
                        let h = shell::last_used(&hwnds).unwrap_or(hwnds[0]);
                        genie::activate(h, false, icon);
                        self.last_fg = Some(h);
                    }
                }
            }
        }
        self.next_tick = Instant::now();
    }

    /// Every `ICON_RETRY`, for the first few minutes: some shortcuts never get an icon.
    fn retry_pin_icons(&mut self, ctx: &egui::Context) {
        if self.pin_retry.1 >= 18 || self.pin_retry.0.elapsed() < ICON_RETRY || self.pinned.iter().all(|p| p.tex.is_some()) {
            return;
        }
        self.pin_retry = (Instant::now(), self.pin_retry.1 + 1);
        for p in self.pinned.iter_mut().filter(|p| p.tex.is_none()) {
            p.tex = pin_icon(ctx, &p.path, &p.name);
        }
    }

    /// Something dragged from another app and held over a dock icon opens / raises that app, over
    /// the sliver shows the desktop, so it can be dropped there (like the Windows taskbar).
    fn spring_load(&mut self, ctx: &egui::Context, incoming: bool, slot: Option<usize>, ppp: f32) {
        let over_desktop = self.desktop_rect.is_some_and(|r| {
            let mut pt = windows::Win32::Foundation::POINT::default();
            let ok = unsafe { GetCursorPos(&mut pt).is_ok() };
            ok && r.expand2(Vec2::new(8.0, 12.0)).contains(pos2(pt.x as f32 / ppp, pt.y as f32 / ppp) - self.dock_rect.min.to_vec2())
        });
        let target = if !incoming { None } else if over_desktop { Some(usize::MAX) } else { slot };
        if !spring_fires(&mut self.spring, target, Instant::now()) {
            if target.is_some() {
                ctx.request_repaint_after(Duration::from_millis(60));
            }
            return;
        }
        match target {
            Some(usize::MAX) => show_desktop(),
            Some(i) => {
                let Some((path, hwnds, _)) = self.slots.get(i).cloned() else { return };
                match shell::last_used(&hwnds) {
                    // Never minimizes: `false` = not the window in front.
                    Some(h) => shell::activate(h, false),
                    None => {
                        if let Some(p) = path {
                            self.launch(&p.to_string_lossy(), false);
                        }
                    }
                }
            }
            None => {}
        }
    }

    /// Index of the dock button under the cursor (screen position, so it also works during a file drag).
    /// `at`: where it was at a drop, else where it is now. Buttons scrolled out of sight do not count.
    fn slot_at_cursor(&self, ppp: f32, at: Option<POINT>) -> Option<usize> {
        let x = self.cursor_x(ppp, at)?;
        if x < self.apps_strip.0 || x > self.apps_strip.1 {
            return None;
        }
        self.slots.iter().position(|s| (s.2.min.x..=s.2.max.x).contains(&x))
    }

    /// The cursor's x in the dock, while it is over the dock.
    fn cursor_x(&self, ppp: f32, at: Option<POINT>) -> Option<f32> {
        let mut pt = at.unwrap_or_default();
        if at.is_none() {
            unsafe { GetCursorPos(&mut pt).ok()? };
        }
        let (x, y) = (pt.x as f32 / ppp, pt.y as f32 / ppp);
        if y < self.dock_rect.min.y || y > self.dock_rect.max.y {
            return None;
        }
        Some(x - self.dock_rect.min.x)
    }

    /// The pin order as currently shown, saved to `pins.order`.
    fn save_order(&mut self) {
        let v: Vec<String> = self.pinned.iter().map(|p| p.path.to_string_lossy().into_owned()).collect();
        self.cfg.set_paths("pins.order", &v);
        self.cfg.save();
    }

    /// Pin an app at position `at`; one that is pinned already moves there.
    fn pin_at(&mut self, ctx: &egui::Context, path: PathBuf, at: usize) {
        let key = path.to_string_lossy().into_owned();
        if let Some(i) = self.pinned.iter().position(|p| same_pin(&p.path.to_string_lossy(), &key)) {
            let it = self.pinned.remove(i);
            self.pinned.insert(if at > i { at - 1 } else { at }.min(self.pinned.len()), it);
            self.save_order();
            return;
        }
        let same = |p: &String| p.eq_ignore_ascii_case(&key);
        let (mut add, mut hide) = (self.cfg.paths("pins.add"), self.cfg.paths("pins.hide"));
        hide.retain(|p| !same(p));
        add.retain(|p| !same(p));
        add.push(key.clone());
        let mut order: Vec<String> = self.pinned.iter().map(|p| p.path.to_string_lossy().into_owned()).collect();
        order.insert(at.min(order.len()), key);
        self.cfg.set_paths("pins.add", &add);
        self.cfg.set_paths("pins.hide", &hide);
        self.cfg.set_paths("pins.order", &order);
        self.cfg.save();
        self.pinned = load_pins(ctx, &self.cfg);
    }

    fn run_menu_action(&mut self, ctx: &egui::Context, act: MenuAction) {
        let Some(m) = self.menu.take() else { return };
        let key = m.path.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        match act {
            MenuAction::Focus(h) => shell::activate(h, false),
            MenuAction::Launch => open(&key),
            MenuAction::JumpPin(i) => {
                if let Some(j) = m.jump.get(i) {
                    let entry = format!("{}\u{1}{}\u{1}{}", j.name, j.target, j.args);
                    let mut pins = self.cfg.paths(&m.jump_key);
                    let was = pins.iter().any(|p| p.split('\u{1}').skip(1).collect::<Vec<_>>().join("\u{1}") == j.key());
                    pins.retain(|p| p.split('\u{1}').skip(1).collect::<Vec<_>>().join("\u{1}") != j.key());
                    if !was {
                        pins.insert(0, entry);
                    }
                    self.cfg.set_paths(&m.jump_key, &pins);
                    self.cfg.save();
                }
            }
            MenuAction::Jump(i) => {
                if let Some(j) = m.jump.get(i) {
                    elevate::open(&j.target, &j.args);
                }
            }
            MenuAction::EndTask => {
                for pid in killable_pids(&m.hwnds, &self.windows) {
                    unsafe {
                        if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                            let _ = TerminateProcess(h, 1);
                            let _ = CloseHandle(h);
                        }
                    }
                }
            }
            MenuAction::Close => {
                for h in &m.hwnds {
                    unsafe {
                        let _ = PostMessageW(Some(*h), WM_CLOSE, windows::Win32::Foundation::WPARAM(0), windows::Win32::Foundation::LPARAM(0));
                    }
                }
            }
            MenuAction::Pin | MenuAction::Unpin => {
                let (mut add, mut hide) = (self.cfg.paths("pins.add"), self.cfg.paths("pins.hide"));
                let same = |p: &String| p.eq_ignore_ascii_case(&key);
                if matches!(act, MenuAction::Pin) {
                    hide.retain(|p| !same(p));
                    if !self.pinned.iter().any(|p| p.path.to_string_lossy().eq_ignore_ascii_case(&key)) {
                        add.push(key.clone());
                    }
                } else if add.iter().any(same) {
                    add.retain(|p| !same(p));
                } else {
                    hide.push(key.clone());
                }
                self.cfg.set_paths("pins.add", &add);
                self.cfg.set_paths("pins.hide", &hide);
                self.cfg.save();
                self.pinned = load_pins(ctx, &self.cfg);
            }
        }
        self.next_tick = Instant::now();
    }
}

/// Magnification and look shared by every app button in a frame.
#[derive(Clone, Copy)]
struct Mag {
    /// Cursor x over the dock (points).
    x: f32,
    /// 0 = off / cursor away .. 1 = fully magnified.
    w: f32,
    /// Lift direction: 1 = up (bottom dock), -1 = down (top dock).
    dir: f32,
    /// Peak scale (`magnify_amount`).
    peak: f32,
    /// Icon size (points); the button is `BUTTON_PAD` larger.
    icon: f32,
    /// One button plus item spacing: the unit of the magnification falloff.
    slot: f32,
    /// Index into `config::INDICATORS`.
    indicator: usize,
}

/// Per-button effects beyond the shared `Mag`.
#[derive(Default)]
struct Fx {
    /// Being dragged: x (points) the ghost follows; the slot itself stays empty.
    ghost: Option<f32>,
    /// A window of this app asks for attention (taskbar flash): pulsing orange background.
    /// Asking for attention, since this long.
    attn: Option<Duration>,
    /// Time since launch while waiting for the window: the icon bounces.
    launch: Option<Duration>,
    /// Files are being dragged over this button.
    hot: bool,
    /// Size of the icon while it grows in (its app just opened); 1 = at rest.
    pop: f32,
}

/// `--liqwin-after <pid>`: wait for the old dock to exit, then start normally (dock menu → Restart).
const RESTART_FLAG: &str = "--liqwin-after";

/// True while a fullscreen app/video covers the primary monitor and the dock is hidden for it.
pub(crate) static FS_HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Config `game_mode`, for threads without the config (liquid glass).
static GAME_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Game mode is on and a fullscreen app is in front: work nobody sees (glass capture, meters, music
/// effects) pauses; it resumes by itself once `FS_HIDDEN` clears.
pub(crate) fn game_paused() -> bool {
    GAME_MODE.load(std::sync::atomic::Ordering::Relaxed) && FS_HIDDEN.load(std::sync::atomic::Ordering::Relaxed)
}

/// An open window reaches behind the dock: what shows through it is not the desktop.
fn covered(dock: HWND, windows: &[shell::OpenWindow]) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic};
    let rect = |h: HWND| {
        let mut r = RECT::default();
        unsafe { GetWindowRect(h, &mut r) }.is_ok().then_some(r)
    };
    let Some(d) = rect(dock) else { return true };
    windows.iter().filter(|w| !unsafe { IsIconic(w.hwnd) }.as_bool()).filter_map(|w| rect(w.hwnd)).any(|r| r.left < d.right && r.right > d.left && r.top < d.bottom && r.bottom > d.top)
}

/// A mouse button is physically down (either one: the buttons may be swapped).
fn mouse_held() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    unsafe { GetAsyncKeyState(0x01) < 0 || GetAsyncKeyState(0x02) < 0 }
}

/// Held this long over a target, a drag opens it.
const SPRING: Duration = Duration::from_millis(550);

/// True once, when the drag has rested on the same `target` for `SPRING`.
fn spring_fires(state: &mut Option<(usize, Instant, bool)>, target: Option<usize>, now: Instant) -> bool {
    let Some(t) = target else {
        *state = None;
        return false;
    };
    match state {
        Some((cur, since, done)) if *cur == t => {
            let fire = !*done && now.duration_since(*since) >= SPRING;
            *done |= fire;
            fire
        }
        _ => {
            *state = Some((t, now, false));
            false
        }
    }
}

/// The left button went down outside the dock, is still held, and the pointer is on the dock: a
/// drag from somewhere else (files, a tab, a link, text). Moving a window does not count.
static EXTERNAL_DRAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Called by the watcher thread; true while such a drag is over the dock.
fn watch_drag(dock: HWND) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetGUIThreadInfo, GetWindowRect, GetWindowThreadProcessId, GUITHREADINFO, GUI_INMOVESIZE};
    // Where the current press began: 0 none, 1 outside the dock, 2 on it.
    static PRESS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    let held = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x01) } < 0;
    if !held {
        PRESS.store(0, Relaxed);
        return EXTERNAL_DRAG.swap(false, Relaxed); // one more frame, to drop the highlight
    }
    let (mut pt, mut r) = (windows::Win32::Foundation::POINT::default(), RECT::default());
    let on_dock = unsafe { GetCursorPos(&mut pt).is_ok() && GetWindowRect(dock, &mut r).is_ok() }
        && (r.left..r.right).contains(&pt.x)
        && (r.top..r.bottom).contains(&pt.y);
    if PRESS.load(Relaxed) == 0 {
        PRESS.store(if on_dock { 2 } else { 1 }, Relaxed);
    }
    let moving = unsafe {
        let mut g = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        GetGUIThreadInfo(thread, &mut g).is_ok() && g.flags.0 & GUI_INMOVESIZE.0 != 0
    };
    let is = on_dock && !moving && PRESS.load(Relaxed) == 1;
    EXTERNAL_DRAG.store(is, Relaxed);
    is
}

/// Hides the dock while something is fullscreen (video, game, F11 page) and shows it again after,
/// like the Windows taskbar. Runs on its own thread: a hidden window may get no repaint to notice.
fn fullscreen_watch(dock: HWND, ctx: egui::Context) {
    use std::sync::Once;
    static STARTED: Once = Once::new();
    let key = dock.0 as isize;
    STARTED.call_once(move || {
        let _ = std::thread::Builder::new().name("fullscreen-watch".into()).spawn(move || loop {
            static COM: std::sync::Once = std::sync::Once::new();
            COM.call_once(|| unsafe {
                let _ = CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            });
            let held = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x01) } < 0;
            let paused = game_paused();
            std::thread::sleep(Duration::from_millis(if paused { 250 } else if held { 60 } else { 100 }));
            if !paused && watch_drag(HWND(key as _)) {
                ctx.request_repaint();
            }
            // Edits in the settings window show at once: one frame per save.
            static SAVED: std::sync::Mutex<Option<std::time::SystemTime>> = std::sync::Mutex::new(None);
            if !paused && find_window(settings_app::TITLE).is_some() {
                let now = config::mtime();
                if std::mem::replace(&mut *SAVED.lock().unwrap_or_else(|e| e.into_inner()), now) != now {
                    ctx.request_repaint();
                }
            }
            let fs = shell::fullscreen_in_front();
            if fs != FS_HIDDEN.swap(fs, std::sync::atomic::Ordering::SeqCst) {
                // Cloaked, not hidden: a hidden window is never redrawn, and the dock's loop (Start menu,
                // volume popup over a game) would stall with it. DWM just stops showing it.
                unsafe {
                    let cloak = windows::core::BOOL(fs as i32);
                    let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(HWND(key as _), windows::Win32::Graphics::Dwm::DWMWA_CLOAK, &cloak as *const _ as _, 4);
                }
                ctx.request_repaint();
                if game_paused() {
                    // Hand the memory to the game; what the dock needs later comes back by itself.
                    std::thread::sleep(Duration::from_millis(500));
                    unsafe {
                        let _ = windows::Win32::System::Threading::SetProcessWorkingSetSize(windows::Win32::System::Threading::GetCurrentProcess(), usize::MAX, usize::MAX);
                    }
                }
            }
        });
    });
}

/// The tint as an opaque colour over a dark base (no window alpha with the wgpu renderer).
fn opaque_tint(t: Color32) -> Color32 {
    let a = t.a() as f32 / 255.0;
    let base = 22.0;
    let m = |c: u8| (c as f32 * a + base * (1.0 - a)) as u8;
    Color32::from_rgb(m(t.r()), m(t.g()), m(t.b()))
}

/// Windows-style task state on an app button: a progress bar along its bottom (accent / yellow
/// when paused / red on error, a moving segment when indeterminate) and the overlay badge.
fn task_state(ui: &egui::Ui, rect: Rect, hwnds: &[HWND], badges: &mut HashMap<isize, (u64, TextureHandle, Instant)>, theme: Theme) {
    if let Some(p) = hwnds.iter().find_map(|h| systray::progress(*h)) {
        let track = Rect::from_min_max(pos2(rect.left() + 6.0, rect.bottom() - 6.0), pos2(rect.right() - 6.0, rect.bottom() - 3.5));
        ui.painter().rect_filled(track, 1.5, theme.fg.gamma_multiply(0.18));
        let color = if p.state & systray::TBPF_ERROR != 0 {
            Color32::from_rgb(232, 72, 72)
        } else if p.state & systray::TBPF_PAUSED != 0 {
            Color32::from_rgb(235, 190, 60)
        } else {
            theme.accent
        };
        let fill = if p.state & systray::TBPF_INDETERMINATE != 0 {
            let t = (ui.input(|i| i.time) * 0.8).fract() as f32;
            let w = track.width() * 0.35;
            let x = track.left() - w + (track.width() + w) * t;
            // ~30 fps is smooth for this slow sweep; a bare request_repaint() redraws at full rate.
            if !game_paused() {
                ui.ctx().request_repaint_after(Duration::from_millis(33));
            }
            Rect::from_min_max(pos2(x.max(track.left()), track.top()), pos2((x + w).min(track.right()), track.bottom()))
        } else {
            Rect::from_min_max(track.min, pos2(track.left() + track.width() * p.value, track.bottom()))
        };
        ui.painter().rect_filled(fill, 1.5, color);
    }
    // `systray::overlay` clones the badge image: a badge asked for less than a second ago is drawn
    // from its texture without asking again.
    let now = Instant::now();
    let recent = hwnds.iter().map(|h| h.0 as isize).find(|h| badges.get(h).is_some_and(|b| now.duration_since(b.2) < Duration::from_secs(1)));
    let shown = recent.or_else(|| {
        let (h, (gen, img)) = hwnds.iter().find_map(|h| systray::overlay(*h).map(|o| (h.0 as isize, o)))?;
        match badges.get_mut(&h) {
            Some(b) if b.0 == gen => b.2 = now,
            _ => {
                let tex = ui.ctx().load_texture(format!("badge-{h}"), img, TextureOptions::LINEAR);
                badges.insert(h, (gen, tex, now));
            }
        }
        Some(h)
    });
    if let Some(h) = shown {
        if let Some((_, tex, _)) = badges.get(&h) {
            let r = Rect::from_center_size(pos2(rect.right() - 9.0, rect.bottom() - 11.0), Vec2::splat(14.0));
            ui.painter().image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
    }
}

/// Theme tinted with the wallpaper colour `c` (deepened so text stays readable), text colour by
/// luminance unless the user forced one (`text_color` 0 = auto).
/// Round button in the top right corner of the music player: "detach" (a box with an arrow leaving
/// it) in the dock's popup, "back to the dock" (arrow into a tray) in the floating player.
fn media_corner_button(ui: &mut egui::Ui, theme: Theme, detach: bool) -> bool {
    let c = pos2(ui.max_rect().right() - 11.0, ui.max_rect().top() + 11.0);
    let r = Rect::from_center_size(c, Vec2::splat(22.0));
    let resp = ui.interact(r, ui.id().with(("media-corner", detach)), Sense::click());
    let p = ui.painter();
    p.circle_filled(c, 11.0, if resp.hovered() { theme.card.gamma_multiply(2.2) } else { theme.card });
    let s = egui::Stroke::new(1.4_f32, if resp.hovered() { theme.accent } else { theme.fg });
    if detach {
        // Box with an arrow out of its top right.
        p.rect_stroke(Rect::from_center_size(c + Vec2::new(-1.5, 1.5), Vec2::splat(9.0)), 1.5, s, egui::StrokeKind::Middle);
        p.line_segment([c + Vec2::new(-0.5, 0.5), c + Vec2::new(5.0, -5.0)], s);
        p.line_segment([c + Vec2::new(1.5, -5.0), c + Vec2::new(5.0, -5.0)], s);
        p.line_segment([c + Vec2::new(5.0, -5.0), c + Vec2::new(5.0, -1.5)], s);
    } else {
        // Arrow down into a tray.
        p.line_segment([c + Vec2::new(0.0, -5.5), c + Vec2::new(0.0, 2.0)], s);
        p.line_segment([c + Vec2::new(-3.0, -1.0), c + Vec2::new(0.0, 2.0)], s);
        p.line_segment([c + Vec2::new(3.0, -1.0), c + Vec2::new(0.0, 2.0)], s);
        p.line_segment([c + Vec2::new(-5.0, 5.0), c + Vec2::new(5.0, 5.0)], s);
    }
    let tip = if detach { i18n::l("Dock'tan ayır: istediğin yere taşı", "Detach: move it anywhere") } else { i18n::l("Dock'a geri al", "Back to the dock") };
    resp.on_hover_text(tip).clicked()
}

/// Index of the next shape painted on `ui`'s layer (start of a range `glide` moves).
fn shape_idx(ui: &egui::Ui) -> egui::layers::ShapeIdx {
    ui.ctx().graphics(|g| g.get(ui.layer_id()).map_or(egui::layers::ShapeIdx(0), |l| l.next_idx()))
}

/// `order` with tile `d` dropped in slot `k` among the other shown tiles (`shown`, left to right):
/// right after `shown[k - 1]`, or first before `shown[0]`. Hidden ids keep their places.
fn move_tile<'a>(order: &[&'a str], d: &'a str, shown: &[&str], k: usize) -> Vec<&'a str> {
    let mut ord: Vec<&str> = order.iter().copied().filter(|o| *o != d).collect();
    let at = match k.checked_sub(1).and_then(|i| shown.get(i)) {
        Some(s) => ord.iter().position(|o| o == s).map(|i| i + 1),
        None => shown.first().and_then(|s| ord.iter().position(|o| o == s)),
    };
    ord.insert(at.unwrap_or(ord.len()), d);
    ord
}

/// Restart the dock: a fresh copy waits for this one to exit (single instance), then starts, with
/// the taskbar kept hidden in between.
fn restart_dock(ctx: &egui::Context) {
    if let Ok(exe) = std::env::current_exe() {
        shell::RESTARTING.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::process::Command::new(exe).arg(RESTART_FLAG).arg(std::process::id().to_string()).spawn();
    }
    ctx.send_viewport_cmd(ViewportCommand::Close);
}

/// Luminance of the dock as seen: its tint over the average of what is behind it.
fn seen_luma(tint: Color32, behind: [u8; 3]) -> f32 {
    let [r, g, b, a] = tint.to_srgba_unmultiplied();
    let a = liquid::dock_veil(a);
    let mix = |t: u8, s: u8| t as f32 * a + s as f32 * (1.0 - a);
    0.2126 * mix(r, behind[0]) + 0.7152 * mix(g, behind[1]) + 0.0722 * mix(b, behind[2])
}

/// Gives the texts painted between two shapes a soft outline in the opposite of `fg`.
fn outline_text(ui: &egui::Ui, from: egui::layers::ShapeIdx, to: egui::layers::ShapeIdx, fg: Color32) {
    let halo = if fg == Color32::WHITE { Color32::from_black_alpha(34) } else { Color32::from_white_alpha(34) };
    ui.ctx().graphics_mut(|g| {
        let list = g.entry(ui.layer_id());
        for i in from.0..to.0 {
            list.mutate_shape(egui::layers::ShapeIdx(i), |s| {
                let egui::Shape::Text(t) = &s.shape else { return };
                let around = [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (-0.7, -0.7), (0.7, -0.7), (-0.7, 0.7), (0.7, 0.7)];
                let mut all: Vec<egui::Shape> = around
                    .iter()
                    .map(|&(x, y)| {
                        let mut h = t.clone();
                        h.pos += egui::vec2(x, y);
                        h.override_text_color = Some(halo);
                        h.into()
                    })
                    .collect();
                all.push(t.clone().into());
                s.shape = egui::Shape::Vec(all);
            });
        }
    });
}

/// The text colour the user forced for the dock (config `text_color`; 0 = auto: left as it is).
fn force_text(t: &mut Theme, text_color: usize) {
    match text_color {
        1 => (t.fg, t.card) = (Color32::WHITE, Color32::from_white_alpha(22)),
        2 => (t.fg, t.card) = (Color32::from_rgb(20, 20, 26), Color32::from_black_alpha(18)),
        _ => {}
    }
}

fn wallpaper_theme(mut t: Theme, c: [u8; 3], opacity: f32) -> Theme {
    let lum = 0.2126 * c[0] as f32 + 0.7152 * c[1] as f32 + 0.0722 * c[2] as f32;
    // Keep the hue, pull very bright wallpapers down so the glass doesn't wash out.
    let k = if lum > 170.0 { 170.0 / lum } else { 1.0 };
    let rgb = c.map(|v| (v as f32 * k) as u8);
    t.tint = Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], t.tint.a().max((110.0 * opacity).round().clamp(0.0, 255.0) as u8));
    let light_bg = lum * k > 140.0;
    t.fg = if light_bg { Color32::from_rgb(20, 20, 26) } else { Color32::WHITE };
    t.card = if light_bg { Color32::from_black_alpha(18) } else { Color32::from_white_alpha(22) };
    t
}

const START_ANIM_S: f32 = 0.6;
/// Length of a new app's icon growing in, and of a closed one's shrinking away.
const POP_S: f32 = 0.32;
const GONE_S: f32 = 0.18;

/// Size of an icon `t` (0..1) into growing in: a little past its size, then settling.
fn pop_in(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0) - 1.0;
    1.0 + 2.7 * x.powi(3) + 1.7 * x.powi(2)
}

/// App icon with a hover lift, macOS-style magnification near the cursor (`grow`) and an open-window
/// indicator: one dot per window (max 3, wider accent bar when active), the count, or nothing.
/// Shrinks to 0.92 while pressed; `slide` = (last left x, offset) lets it glide when the layout shifts.
fn app_button(
    ui: &mut egui::Ui,
    tex: Option<&TextureHandle>,
    letter: char,
    open: usize,
    active: bool,
    theme: Theme,
    grow: Mag,
    fx: &Fx,
    slide: &mut (f32, f32),
    id: egui::Id,
) -> egui::Response {
    let (card, fg) = (theme.card, theme.fg);
    // Its own id (from the app, not its place): a drag that moves it keeps following it.
    let (r0, _) = ui.allocate_exact_size(Vec2::splat(grow.icon + geometry::BUTTON_PAD), Sense::hover());
    let resp = ui.interact(r0, id, Sense::click_and_drag());
    if slide.0 != 0.0 && (slide.0 - r0.left()).abs() < 200.0 {
        slide.1 += slide.0 - r0.left();
    }
    slide.0 = r0.left();
    slide.1 *= (-ui.input(|i| i.stable_dt).min(0.1) * 20.0).exp();
    if slide.1.abs() < 0.3 {
        slide.1 = 0.0;
    } else {
        ui.ctx().request_repaint();
    }
    let r = r0.translate(Vec2::new(slide.1, 0.0));
    let draw_icon = |p: &egui::Painter, icon: Rect, a: f32| match tex {
        Some(tex) => {
            p.image(tex.id(), icon, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE.gamma_multiply(a));
        }
        None => {
            p.rect_filled(icon, 6, card);
            p.text(icon.center(), egui::Align2::CENTER_CENTER, letter.to_string(), egui::FontId::proportional(15.0), fg);
        }
    };
    if let Some(gx) = fx.ghost {
        // The slot stays as a hole; the icon follows the cursor on top of everything.
        ui.painter().rect_filled(r, 8, card.gamma_multiply(0.6));
        let gp = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("lgw-drag-ghost")));
        let c = pos2(gx, r.center().y);
        gp.rect_filled(Rect::from_center_size(c, r.size()), 8, card);
        draw_icon(&gp, Rect::from_center_size(c - Vec2::new(0.0, 2.0), Vec2::splat(grow.icon * 1.12)), 0.9);
        return resp;
    }
    let t = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    let press = ui.ctx().animate_bool_with_time(resp.id.with("press"), resp.is_pointer_button_down_on() && !resp.dragged(), 0.07);
    if active {
        ui.painter().rect_filled(r, 8, card);
    } else if t > 0.0 {
        ui.painter().rect_filled(r, 8, card.gamma_multiply(t));
    }
    if let Some(t) = fx.attn.map(|d| d.as_secs_f32()) {
        // Pulses for a few seconds, then keeps the colour, like Windows; nothing moves behind a game.
        let k = 0.5 + 0.5 * (t * 5.0).sin() * (ATTN_S - t).clamp(0.0, 1.0);
        ui.painter().rect_filled(r, 8, Color32::from_rgb(255, 150, 40).gamma_multiply(0.3 + 0.45 * k));
        if t < ATTN_S && !game_paused() {
            ui.ctx().request_repaint_after(Duration::from_millis(40));
        }
    }
    if fx.hot {
        ui.painter().rect_stroke(r, 8, egui::Stroke::new(1.5_f32, theme.accent), egui::StrokeKind::Inside);
    }
    let bounce = fx.launch.map_or(0.0, |d| {
        ui.ctx().request_repaint_after(Duration::from_millis(16));
        (d.as_secs_f32() * 6.0).sin().abs() * 7.0
    });
    let s = (1.0 + (geometry::magnify_scale((grow.x - r.center().x) / grow.slot, grow.peak) - 1.0) * grow.w) * (1.0 - 0.08 * press) * fx.pop;
    let lift = 2.0 * t + geometry::MAG_LIFT * (s - 1.0).max(0.0) / (grow.peak - 1.0).max(1e-3) + bounce;
    let icon = Rect::from_center_size(r.center() - Vec2::new(0.0, 2.0 + grow.dir * lift), Vec2::splat(grow.icon * s));
    draw_icon(ui.painter(), icon, 1.0);
    let y = r.bottom() - 2.5;
    // Halo in the opposite tone, so the indicator reads on light and dark glass alike.
    let halo = if fg.r() as u32 + fg.g() as u32 + fg.b() as u32 > 384 {
        Color32::from_black_alpha(110)
    } else {
        Color32::from_white_alpha(140)
    };
    match config::INDICATORS[grow.indicator] {
        "dots" if open > 0 => {
            if active {
                let bar = Rect::from_center_size(pos2(r.center().x, y), Vec2::new(14.0, 3.0));
                ui.painter().rect_filled(bar.expand(1.0), 2.5, halo);
                ui.painter().rect_filled(bar, 1.5, theme.accent);
            } else {
                let dots = open.min(3);
                for i in 0..dots {
                    let x = r.center().x + (i as f32 - (dots - 1) as f32 / 2.0) * 5.0;
                    ui.painter().circle_filled(pos2(x, y), 2.5, halo);
                    ui.painter().circle_filled(pos2(x, y), 1.6, fg);
                }
            }
        }
        "numbers" if open > 0 => {
            let c = if active { theme.accent } else { fg.gamma_multiply(0.8) };
            ui.painter().text(pos2(r.center().x, r.bottom()), egui::Align2::CENTER_BOTTOM, open.to_string(), egui::FontId::proportional(9.5), c);
        }
        _ => {}
    }
    resp
}

/// Light caught by a tile's upper edge, fading down its sides: it reads as a piece of glass.
fn glass_edge(r: Rect, radius: f32) -> egui::Shape {
    let mut m = egui::Mesh::default();
    let (r, rad) = (r.shrink(0.5), radius - 0.5);
    // Up the left side, along the top, down the right side, as a 1 pt ribbon.
    let mut path = Vec::new();
    for (c, a0) in [(pos2(r.left() + rad, r.top() + rad), 180.0_f32), (pos2(r.right() - rad, r.top() + rad), 270.0)] {
        path.extend((0..=6).map(|i| (c, Vec2::angled((a0 + 15.0 * i as f32).to_radians()))));
    }
    let side = r.top() + r.height() * 0.6;
    let mut ring = vec![(pos2(r.left(), side), Vec2::new(-1.0, 0.0), 0.0)];
    ring.extend(path.into_iter().map(|(c, n)| (c + n * rad, n, 0.05 + 0.13 * (-n.y).max(0.0))));
    ring.push((pos2(r.right(), side), Vec2::new(1.0, 0.0), 0.0));
    for (i, (q, n, a)) in ring.into_iter().enumerate() {
        let c = Color32::from_white_alpha((255.0 * a) as u8);
        m.colored_vertex(q + n * 0.5, c);
        m.colored_vertex(q - n * 0.5, c);
        if i > 0 {
            let k = 2 * i as u32;
            m.add_triangle(k - 2, k - 1, k);
            m.add_triangle(k - 1, k + 1, k);
        }
    }
    egui::Shape::mesh(m)
}

/// Strength of a tile's small text.
const CAPTION: f32 = 0.85;

/// Small text a touch heavier (the dock loads one weight): a second, fainter pass exactly one pixel
/// over, so every glyph snaps the same way.
fn bold_galley(p: &egui::Painter, at: egui::Pos2, g: std::sync::Arc<egui::Galley>) {
    p.galley(at, g.clone(), Color32::WHITE);
    let over = at + Vec2::new(1.0 / p.ctx().pixels_per_point(), 0.0);
    p.add(egui::epaint::TextShape::new(over, g, Color32::WHITE).with_opacity_factor(0.4));
}

/// Tiles of the same kind side by side share one piece of glass (config `group_tiles`); 0 = alone.
fn tile_group(id: &str) -> u8 {
    match id {
        "search" | "media" | "desktop" => 0,
        "cpu" | "ram" | "gpu" | "battery" => 1,
        _ => 2,
    }
}

/// A rounded tile `h` points tall with a value on top and a caption below; `behind` paints under them.
fn tile(ui: &mut egui::Ui, fill: Color32, fg: Color32, min_w: f32, h: f32, value: &str, caption: &str, behind: impl FnOnce(&egui::Painter, Rect)) -> egui::Response {
    // Painted, not laid out: the two lines stay centred in the tile and grow with the dock.
    let k = icons::tile_k();
    let lay = |text: &str, size: f32, color: Color32| ui.fonts(|f| f.layout_no_wrap(text.to_owned(), egui::FontId::proportional(size), color));
    let top = lay(value, 14.0 * k, fg);
    let bottom = (!caption.is_empty()).then(|| lay(caption, 11.0 * k, fg.gamma_multiply(CAPTION)));
    let text_w = top.size().x.max(bottom.as_ref().map_or(0.0, |g| g.size().x));
    let (rect, resp) = ui.allocate_exact_size(Vec2::new((min_w * k).max(text_w) + 20.0 * k, h), Sense::click());
    let p = ui.painter();
    p.rect_filled(rect, 8, fill);
    behind(p, rect);
    let total = top.size().y + bottom.as_ref().map_or(0.0, |g| g.size().y - 1.0 * k);
    let y = rect.center().y - total / 2.0;
    let after = y + top.size().y - 1.0 * k;
    let cx = |g: &std::sync::Arc<egui::Galley>| (rect.center().x - g.size().x / 2.0).round();
    p.galley(pos2(cx(&top), y), top, fg);
    if let Some(g) = bottom {
        bold_galley(p, pos2(cx(&g), after), g);
    }
    // Same hover / press feel on every tile.
    if resp.is_pointer_button_down_on() || resp.hovered() {
        let a = if resp.is_pointer_button_down_on() { 0.16 } else { 0.08 };
        ui.painter().rect_filled(resp.rect, 8, fg.gamma_multiply(a));
    }
    resp
}

/// The "cpu" / "ram" / "gpu" tile: the load now over its last minute.
fn load_tile(ui: &mut egui::Ui, theme: Theme, mon: &sysmon::SysMon, id: &str, value: &str) -> egui::Response {
    tile(ui, theme.card, theme.fg, 54.0, icons::tile_h(), value, &id.to_uppercase(), |p, r| mon.spark(p, r, id, theme))
}

/// The same as a level bar, laid out like the volume tile: name, load, bar.
fn load_bar(ui: &mut egui::Ui, theme: Theme, id: &str, v: f32) -> egui::Response {
    let k = icons::tile_k();
    let (r, resp) = ui.allocate_exact_size(Vec2::new(80.0 * k, icons::tile_h()), Sense::click());
    let p = ui.painter();
    p.rect_filled(r, 8, theme.card);
    let (x0, x1, y) = (r.left() + 11.0 * k, r.right() - 11.0 * k, r.center().y - 6.0 * k);
    let name = p.layout_no_wrap(id.to_uppercase(), egui::FontId::proportional(11.0 * k), theme.fg.gamma_multiply(CAPTION));
    bold_galley(p, pos2(x0, y - name.size().y / 2.0), name);
    p.text(pos2(x1, y), egui::Align2::RIGHT_CENTER, i18n::pct(v), egui::FontId::proportional(13.0 * k), theme.fg);
    let track = Rect::from_min_max(pos2(x0, r.center().y + 7.0 * k), pos2(x1, r.center().y + 10.0 * k));
    p.rect_filled(track, 1.5, theme.fg.gamma_multiply(0.18));
    let shown = icons::glide(ui, resp.id.with("level"), (v / 100.0).clamp(0.0, 1.0));
    let bar = Rect::from_min_max(track.min, pos2(x0 + (x1 - x0) * shown, track.max.y));
    p.rect_filled(bar, 1.5, sysmon::load_color(theme.accent, shown * 100.0));
    if resp.is_pointer_button_down_on() || resp.hovered() {
        p.rect_filled(r, 8, theme.fg.gamma_multiply(if resp.is_pointer_button_down_on() { 0.16 } else { 0.08 }));
    }
    resp
}

/// Shortcut / exe / AppsFolder item that starts the app of an open window (None: unknown).
fn window_path(w: Option<&shell::OpenWindow>) -> Option<PathBuf> {
    // Store apps start / describe themselves through their AppsFolder item.
    w.and_then(|w| match &w.aumid {
        Some(a) => Some(PathBuf::from(apps::apps_folder(a))),
        None => Some(PathBuf::from(&w.exe)).filter(|p| p.exists()),
    })
}

/// What the live info has told already (`Dock::watch_state`).
struct Heard {
    start: Instant,
    song: Option<(String, String)>,
    song_at: Instant,
    told: Option<(String, String)>,
    bat: Option<(u8, bool)>,
    online: Option<bool>,
    caps: bool,
}

fn caps_on() -> bool {
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x14) & 1 != 0 }
}

/// A vertical divider, `h` tall, that fades out at both ends.
fn hairline(c: egui::Pos2, h: f32, color: Color32) -> egui::Shape {
    let mut m = egui::Mesh::default();
    for (i, k) in [0.0_f32, 0.3, 0.7, 1.0].into_iter().enumerate() {
        let col = if i == 0 || i == 3 { Color32::TRANSPARENT } else { color };
        for x in [-0.5, 0.5] {
            m.colored_vertex(pos2(c.x + x, c.y + (k - 0.5) * h), col);
        }
        if i > 0 {
            let n = 2 * i as u32;
            m.add_triangle(n - 2, n - 1, n);
            m.add_triangle(n - 1, n, n + 1);
        }
    }
    egui::Shape::mesh(m)
}

impl Dock {
    /// `widget`, and the rect it took (None when it drew nothing: switched off, no USB drive…). Its
    /// shapes glide to a new place instead of jumping, and follow the pointer while dragged.
    fn widget_rect(&mut self, ui: &mut egui::Ui, id: &'static str, theme: Theme, dock_x: f32, grouped: bool) -> Option<Rect> {
        let (c0, sp, start) = (ui.cursor(), ui.spacing().item_spacing.x, shape_idx(ui));
        // Filled in after the widget when it is hovered: its glow / shadow, behind it.
        let under = ui.painter().add(egui::Shape::Noop);
        // Auto text colour from what is behind this widget (last frame's width), not the whole dock.
        let mut theme = theme;
        // Half on light, half on dark (a window's edge behind it): no one colour reads on both.
        let mut mixed = false;
        if self.cfg.text_color == 0 {
            let ppp = ui.ctx().pixels_per_point();
            let w = self.tile_w.get(id).copied().unwrap_or(60.0);
            let (x0, x1) = ((dock_x + c0.min.x) * ppp, (dock_x + c0.min.x + w) * ppp);
            let luma = |a, b| self.hwnd.and_then(|h| liquid::backdrop_luma(h, a, b));
            let third = (x1 - x0) / 3.0;
            mixed = luma(x0, x0 + third).zip(luma(x1 - third, x1)).is_some_and(|(a, b)| (a - b).abs() > 70.0);
            if let Some(l) = luma(x0, x1) {
                let [r, g, b, a] = theme.tint.to_srgba_unmultiplied();
                let a = if self.cfg.transparency == 50.0 { a as f32 / 255.0 } else { liquid::dock_veil(a) };
                let tl = 0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32;
                let seen = tl * a + l * (1.0 - a);
                let light = self.tile_light.entry(id).or_insert(false);
                *light = if seen > 150.0 { true } else if seen < 118.0 { false } else { *light };
                theme.fg = if *light { Color32::from_rgb(20, 20, 26) } else { Color32::WHITE };
                theme.card = if *light { Color32::from_black_alpha(18) } else { Color32::from_white_alpha(22) };
            }
        }
        // In a group the shared glass is painted by the caller, behind all its tiles.
        // On thick glass the tiles sit on it without cards.
        let bare = self.cfg.thick && self.cfg.liquid && !self.editing;
        self.group_card = if bare { theme.fg.gamma_multiply(0.22) } else { theme.card };
        if grouped || bare {
            theme.card = Color32::TRANSPARENT;
        }
        let (prev_text, prev_strong) = (ui.visuals().override_text_color, ui.visuals().widgets.active.fg_stroke.color);
        ui.visuals_mut().override_text_color = Some(theme.fg);
        ui.visuals_mut().widgets.active.fg_stroke.color = theme.fg;
        self.widget(ui, id, theme, dock_x);
        let after = ui.painter().add(egui::Shape::Noop);
        if mixed {
            outline_text(ui, under, after, theme.fg);
        }
        ui.visuals_mut().override_text_color = prev_text;
        ui.visuals_mut().widgets.active.fg_stroke.color = prev_strong;
        let c1 = ui.cursor();
        let (l, r) = if ui.layout().main_dir() == egui::Direction::RightToLeft { (c1.max.x + sp, c0.max.x) } else { (c0.min.x, c1.min.x - sp) };
        let h = self.cfg.tile_height;
        let cy = ui.max_rect().center().y;
        let rect = (r - l > 2.0).then(|| Rect::from_min_max(pos2(l, cy - h / 2.0), pos2(r, cy + h / 2.0)))?;
        self.tile_w.insert(id, rect.width());
        if grouped {
            // `tile` and `load_bar` light up by themselves; the others do it with their card.
            if !matches!(id, "pins" | "cpu" | "ram" | "gpu" | "battery" | "clock") && ui.rect_contains_pointer(rect) {
                ui.painter().set(after, egui::Shape::rect_filled(rect, 8, theme.fg.gamma_multiply(0.08)));
            }
        } else if !bare && !matches!(id, "pins" | "desktop" | "search" | "tray") {
            ui.painter().set(after, glass_edge(rect, 8.0));
        }
        let drag = (self.edit_drag == Some(id)).then_some(self.edit_grab);
        self.glide(ui, id, start, rect, drag);
        if id != "pins" {
            self.hover_fx(ui, id, start, under, rect, theme);
        }
        Some(rect)
    }

    /// Hover animation of a dock widget (config `hover_anim`): lift (rises, grows a little, casts a
    /// shadow), glow (a halo of the accent colour), bounce (springs up past its size and settles).
    fn hover_fx(&self, ui: &egui::Ui, id: &str, start: egui::layers::ShapeIdx, under: egui::layers::ShapeIdx, rect: Rect, theme: Theme) {
        let style = self.cfg.hover_anim;
        if style >= 3 || self.editing {
            return;
        }
        let hov = ui.rect_contains_pointer(rect);
        let t = ui.ctx().animate_bool_with_time(egui::Id::new(("widget-hover", id)), hov, if style == 2 { 0.32 } else { 0.16 });
        if t <= 0.0 {
            return;
        }
        // Ease-out-back for the bounce, ease-out for the rest.
        let back = |x: f32| {
            let c1 = 1.70158 * 1.6;
            1.0 + (c1 + 1.0) * (x - 1.0).powi(3) + c1 * (x - 1.0).powi(2)
        };
        let out = 1.0 - (1.0 - t).powi(3);
        let (scale, lift) = match style {
            0 => (1.0 + 0.05 * out, -3.0 * out),
            1 => (1.0 + 0.02 * out, -1.0 * out),
            _ => (1.0 + 0.07 * back(t), -4.0 * back(t)),
        };
        let r = rect.shrink2(Vec2::new(0.0, 2.0));
        let shape = match style {
            0 => egui::epaint::Shadow { offset: [0, 5], blur: 14, spread: 0, color: Color32::from_black_alpha((70.0 * out) as u8) }.as_shape(r, 10).into(),
            1 => {
                let a = theme.accent;
                let halo = egui::epaint::Shadow { offset: [0, 0], blur: 18, spread: 2, color: Color32::from_rgba_unmultiplied(a.r(), a.g(), a.b(), (150.0 * out) as u8) }.as_shape(r, 10);
                let fill = egui::Shape::rect_filled(r, 10, Color32::from_white_alpha((16.0 * out) as u8));
                egui::Shape::Vec(vec![halo.into(), fill])
            }
            _ => egui::Shape::Noop,
        };
        ui.painter().set(under, shape);
        let c = rect.center().to_vec2();
        let tf = egui::emath::TSTransform::new(c * (1.0 - scale) + Vec2::new(0.0, lift), scale);
        let layer = ui.layer_id();
        ui.ctx().graphics_mut(|g| {
            let list = g.entry(layer);
            let end = list.next_idx();
            list.transform_range(start, end, tf);
        });
        if t < 1.0 {
            ui.ctx().request_repaint();
        }
    }

    /// Move the shapes of `key` drawn since `start` from where they were last frame toward `rect`
    /// (ease-out), or keep them under the pointer, lifted, while dragged (`grab` = pointer x minus
    /// the tile's left edge when the drag began).
    fn glide(&mut self, ui: &egui::Ui, key: &str, start: egui::layers::ShapeIdx, rect: Rect, grab: Option<f32>) {
        let dt = ui.input(|i| i.stable_dt).min(0.1);
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let e = self.tile_slide.entry(key.to_string()).or_insert((rect.left(), 0.0));
        let lifted = match (grab, pointer) {
            (Some(g), Some(p)) => {
                e.1 = p.x - g - rect.left();
                true
            }
            _ => {
                if (e.0 - rect.left()).abs() < 800.0 {
                    e.1 += e.0 - rect.left();
                }
                e.1 *= (-dt * 14.0).exp();
                if e.1.abs() < 0.3 {
                    e.1 = 0.0;
                }
                false
            }
        };
        e.0 = rect.left();
        let (dx, dy) = (e.1, if lifted { -3.0 } else { 0.0 });
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        ui.ctx().request_repaint();
        let layer = ui.layer_id();
        ui.ctx().graphics_mut(|g| {
            let list = g.entry(layer);
            let end = list.next_idx();
            list.transform_range(start, end, egui::emath::TSTransform::from_translation(Vec2::new(dx, dy)));
        });
    }

    /// Visual offset `glide` currently gives `key` (edit outlines follow their tiles).
    fn glide_offset(&self, key: &str) -> f32 {
        self.tile_slide.get(key).map_or(0.0, |e| e.1)
    }

    /// The music player detached from the dock: its own always-on-top glass window, dragged anywhere
    /// by its background (where it is saved when the drag ends); the corner button docks it again.
    fn media_float_window(&mut self, ctx: &egui::Context, theme: Theme) {
        const TITLE: &str = "LiqWin media";
        let size = Vec2::new(540.0, self.media.height());
        let ppp = ctx.pixels_per_point();
        let wa = work_area();
        // Kept in px: a display with another scale has points of its own.
        let px = |v: f32| (v * ppp).round() as i32;
        let screens: Vec<RECT> = monitors().into_iter().map(|m| m.0).collect();
        let saved = (self.cfg.media_x, self.cfg.media_y);
        let want = (saved != (-1.0, -1.0))
            .then(|| geometry::reachable((px(saved.0), px(saved.1)), (px(size.x), px(size.y)), &screens))
            .flatten()
            .unwrap_or((wa.right - px(size.x + 24.0), wa.top + px(24.0)));
        let mut dock_back = false;
        let mut moved_to = None;
        let mut builder = egui::ViewportBuilder::default();
        if find_window(TITLE).is_none() {
            // Only at birth: after that it is placed below, in px.
            self.float_px = None;
            builder = builder.with_position(pos2(want.0 as f32 / ppp, want.1 as f32 / ppp));
        }
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("liqwin-media-float"),
            builder
                .with_title(TITLE)
                .with_inner_size(size)
                .with_decorations(false)
                .with_transparent(true)
                .with_always_on_top()
                .with_taskbar(false)
                .with_resizable(false)
                .with_active(false),
            |ctx, _| {
                style_window_titled(TITLE);
                let liquid = find_window(TITLE).is_some_and(|h| liquid::paint(ctx, "mediafloat", h, theme.liquid, true, theme.tint));
                let fill = if liquid { Color32::TRANSPARENT } else { theme.tint };
                egui::CentralPanel::default().frame(Frame::NONE.fill(fill).inner_margin(Margin::same(12))).show(ctx, |ui| {
                    ui.visuals_mut().override_text_color = Some(theme.fg);
                    // The background drags the window (the controls on top take their own clicks).
                    let bg = ui.interact(ui.max_rect(), ui.id().with("media-float-bg"), Sense::drag());
                    if bg.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                    }
                    self.media.popup(ui, theme);
                    dock_back = media_corner_button(ui, self.media.card_theme(theme), false);
                });
                // Settled (no drag): a new place asked for (first show, "Reset") is applied, one the
                // user dragged it to is saved.
                let held = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x01) } < 0;
                let mut r = RECT::default();
                if let Some(h) = find_window(TITLE).filter(|h| !held && unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(*h, &mut r) }.is_ok()) {
                    let at = (r.left, r.top);
                    if self.float_px != Some(want) {
                        self.float_px = Some(want);
                        if at != want {
                            use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER};
                            let _ = unsafe { SetWindowPos(h, None, want.0, want.1, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
                        }
                    } else if at != want {
                        moved_to = Some(at);
                    }
                }
            },
        );
        if dock_back {
            self.cfg.media_float = false;
            self.cfg.save();
        } else if let Some(p) = moved_to {
            (self.cfg.media_x, self.cfg.media_y) = (p.0 as f32 / ppp, p.1 as f32 / ppp);
            // What the next frame reads back (the same place): not a new place to move it to.
            self.float_px = Some((px(self.cfg.media_x), px(self.cfg.media_y)));
            self.cfg.save();
        }
    }

    /// Pencil tile left of the search box: toggles edit mode (a check mark while editing).
    fn edit_button(&mut self, ui: &mut egui::Ui, theme: Theme, dock_x: f32) {
        let resp = tray::glyph_tile(ui, theme, 30.0, "");
        let glyph = if self.editing { icons::Icon::Check } else { icons::Icon::Edit };
        let col = if self.editing { theme.accent } else { theme.fg };
        icons::paint(ui.painter(), glyph, Rect::from_center_size(resp.rect.center(), Vec2::splat(16.0)), col);
        self.edit_click(resp, dock_x);
    }

    /// The divider before the tiles, turning into the pencil while the pointer is on the dock: the
    /// same width either way, so nothing moves under the pointer.
    fn edit_divider(&mut self, ui: &mut egui::Ui, theme: Theme, dock_x: f32, on_dock: bool) {
        let (r, resp) = ui.allocate_exact_size(Vec2::new(20.0, self.cfg.tile_height), Sense::click());
        let k = ui.ctx().animate_bool_with_time(resp.id.with("pencil"), on_dock || self.editing, 0.18);
        let p = ui.painter();
        if k < 1.0 {
            p.add(hairline(pos2(r.center().x.round(), r.center().y), r.height() - 6.0, theme.fg.gamma_multiply(0.34 * (1.0 - k))));
        }
        if resp.hovered() || self.editing {
            p.rect_filled(r, 8, theme.card.gamma_multiply(1.8));
        }
        let glyph = if self.editing { icons::Icon::Check } else { icons::Icon::Edit };
        let col = if self.editing { theme.accent } else { theme.fg.gamma_multiply(if resp.hovered() { 1.0 } else { 0.7 }) };
        icons::paint(p, glyph, Rect::from_center_size(r.center(), Vec2::splat(14.0)), col.gamma_multiply(k));
        self.edit_click(resp, dock_x);
    }

    fn edit_click(&mut self, resp: egui::Response, dock_x: f32) {
        self.tip.feed(&resp, dock_x + resp.rect.center().x, || {
            if self.editing {
                i18n::l("Düzenlemeyi bitir", "Done editing").to_string()
            } else {
                i18n::l("Dock'u düzenle: kutucukları sürükle, − ile gizle", "Edit the dock: drag tiles, − hides one").to_string()
            }
        });
        if resp.clicked() {
            self.editing = !self.editing;
            (self.edit_drag, self.edit_preview, self.pin_drag) = (None, None, None);
            self.popups.close();
        }
    }

    /// Edit mode over the right-side tiles: outlines and a − badge on each (hides a widget; Settings >
    /// Widgets brings it back), drag to reorder with the others making room live. Tray icons pinned
    /// next to the chevron are tiles of their own: dragged among themselves, − unpins one.
    fn edit_overlay(&mut self, ui: &mut egui::Ui, mut tiles: Vec<(&'static str, Rect)>, theme: Theme) {
        tiles.sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let released = ui.input(|i| !i.pointer.primary_down());
        // The pins group is handled through its icons (each a tile of its own).
        tiles.retain(|t| t.0 != "pins");
        let mut hide = None;
        let mut unpin = None;
        let mut items: Vec<(String, Rect, bool)> = tiles.iter().map(|t| (t.0.to_string(), t.1, false)).collect();
        items.extend(self.pin_rects.iter().map(|p| (format!("pin:{}", p.0), p.1, true)));
        for (key, r, is_pin) in &items {
            let resp = ui.interact(*r, egui::Id::new(("edit-tile", key)), Sense::click_and_drag());
            let dragging = if *is_pin { self.pin_drag.as_deref() == key.strip_prefix("pin:") } else { self.edit_drag.is_some_and(|d| d == key.as_str()) };
            let shown = r.translate(Vec2::new(self.glide_offset(key), if dragging { -3.0 } else { 0.0 }));
            let edge = theme.accent.gamma_multiply(if dragging || resp.hovered() { 1.0 } else { 0.55 });
            ui.painter().rect_stroke(shown, 8, egui::Stroke::new(if dragging { 2.0_f32 } else { 1.5 }, edge), egui::StrokeKind::Outside);
            if resp.hovered() || dragging {
                ui.ctx().set_cursor_icon(if dragging { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
            }
            if resp.drag_started() {
                if let Some(p) = pointer {
                    if let Some(pin) = key.strip_prefix("pin:") {
                        (self.pin_drag, self.pin_grab, self.pin_base) = (Some(pin.to_string()), p.x - r.left(), self.pin_rects.clone());
                    } else if let Some(t) = tiles.iter().find(|t| t.0 == key) {
                        (self.edit_drag, self.edit_grab, self.edit_base) = (Some(t.0), p.x - r.left(), tiles.clone());
                    }
                }
            }
            let b = Rect::from_center_size(pos2(shown.right() - 1.0, shown.top() + 1.0), Vec2::splat(14.0));
            let badge = ui.interact(b, egui::Id::new(("edit-hide", key)), Sense::click());
            let fill = if badge.hovered() { Color32::from_rgb(220, 60, 60) } else { theme.accent };
            ui.painter().circle_filled(b.center(), 7.0, fill);
            ui.painter().line_segment([b.center() - Vec2::new(3.5, 0.0), b.center() + Vec2::new(3.5, 0.0)], egui::Stroke::new(1.6_f32, Color32::WHITE));
            if badge.clicked() {
                match key.strip_prefix("pin:") {
                    Some(pin) => unpin = Some(pin.to_string()),
                    None => hide = tiles.iter().find(|t| t.0 == key).map(|t| t.0),
                }
            }
        }
        if let Some(id) = hide {
            self.cfg.set_widget(id, false);
            self.cfg.save();
        }
        if let Some(pin) = unpin {
            self.tray.unpin(&pin);
        }
        // Widget drag: the drop slot comes from where the tiles stood when the drag began, and the
        // tiles are drawn in that order already (they glide aside to make room).
        if let Some(d) = self.edit_drag {
            if let Some(p) = pointer {
                let others: Vec<&(&'static str, Rect)> = self.edit_base.iter().filter(|t| t.0 != d).collect();
                let k = others.iter().filter(|t| t.1.center().x < p.x).count();
                let shown: Vec<&str> = others.iter().map(|t| t.0).collect();
                self.edit_preview = Some(move_tile(&self.cfg.order(), d, &shown, k));
            }
            if released {
                if let Some(order) = self.edit_preview.take() {
                    self.cfg.set_order(&order);
                    self.cfg.save();
                }
                self.edit_drag = None;
            }
        }
        // Pinned tray icon drag: within the group it reorders `tray.pins`; pulled out past the
        // group's ends it carries the whole group to that place among the widgets. Saved on release.
        if let Some(d) = self.pin_drag.clone() {
            if let Some(p) = pointer {
                let (gl, gr) = self.pin_base.iter().fold((f32::MAX, f32::MIN), |(l, r), t| (l.min(t.1.left()), r.max(t.1.right())));
                let slack = 24.0;
                if p.x >= gl - slack && p.x <= gr + slack {
                    self.edit_preview = None;
                    let others: Vec<&(String, Rect)> = self.pin_base.iter().filter(|t| t.0 != d).collect();
                    let k = others.iter().filter(|t| t.1.center().x < p.x).count();
                    let shown: Vec<&str> = others.iter().map(|t| t.0.as_str()).collect();
                    let pins: Vec<&str> = self.tray.pins.iter().map(String::as_str).collect();
                    self.tray.pins = move_tile(&pins, &d, &shown, k).into_iter().map(String::from).collect();
                } else {
                    let others: Vec<&(&'static str, Rect)> = tiles.iter().filter(|t| t.0 != "pins").collect();
                    let k = others.iter().filter(|t| t.1.center().x < p.x).count();
                    let shown: Vec<&str> = others.iter().map(|t| t.0).collect();
                    self.edit_preview = Some(move_tile(&self.cfg.order(), "pins", &shown, k));
                }
            }
            if released {
                if let Some(order) = self.edit_preview.take() {
                    self.cfg.set_order(&order);
                    self.cfg.save();
                }
                self.tray.pins_changed = true;
                self.pin_drag = None;
            }
        }
    }

    /// One right-side item (`config::ORDER` id) unless switched off; ids drawn elsewhere are ignored.
    fn widget(&mut self, ui: &mut egui::Ui, id: &str, theme: Theme, dock_x: f32) {
        if !self.cfg.widget_on(id) {
            return;
        }
        let (card, fg, tile_h) = (theme.card, theme.fg, self.cfg.tile_height);
        icons::set_tile_h(tile_h);
        match id {
            "search" => {
                // Search box with the results flyout (search.rs).
                self.search.keys(ui, &self.popups);
                let boxed = Frame::NONE.fill(card).corner_radius(8).inner_margin(Margin::symmetric(10, 10)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        // Painted magnifier (the 🔍 emoji renders inconsistently in egui's fonts).
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                        icons::paint(ui.painter(), icons::Icon::Search, ir, fg.gamma_multiply(0.7));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.query)
                                .id(search::Search::edit_id())
                                .hint_text(RichText::new(t("dock.search")).color(fg.gamma_multiply(0.6)))
                                .desired_width(176.0)
                                .frame(false)
                                .text_color(fg),
                        )
                    })
                    .inner
                });
                // WS_EX_NOACTIVATE: typing needs the dock to be the foreground window.
                if boxed.inner.clicked() || boxed.inner.gained_focus() {
                    if let Some(h) = self.hwnd {
                        unsafe {
                            let _ = SetForegroundWindow(h);
                        }
                    }
                }
                let x = dock_x + boxed.response.rect.center().x;
                self.search.after_edit(ui, &boxed.inner, &mut self.query, &self.start_menu, &self.windows, &mut self.popups, x);
            }
            "desktops" => {
                let r = self.desktops.tile(ui, theme);
                self.tip.feed(&r, dock_x + r.rect.center().x, || i18n::l("Sanal masaüstleri", "Virtual desktops").to_string());
                if r.clicked() {
                    self.popups.toggle("desktops", dock_x + r.rect.center().x);
                }
            }
            "usb" => {
                if self.usb.any() {
                    let r = self.usb.tile(ui, theme);
                    self.tip.feed(&r, dock_x + r.rect.center().x, || i18n::l("USB sürücüyü çıkar", "Eject USB drive").to_string());
                    if r.clicked() {
                        self.popups.toggle("usb", dock_x + r.rect.center().x);
                    }
                }
            }
            "recent" => {
                let r = self.recent.tile(ui, theme);
                self.tip.feed(&r, dock_x + r.rect.center().x, || i18n::l("Son dosyalar", "Recent files").to_string());
                if r.clicked() {
                    self.popups.toggle("recent", dock_x + r.rect.center().x);
                }
            }
            "screentime" => {
                let r = self.screentime.tile(ui, theme);
                self.tip.feed(&r, dock_x + r.rect.center().x, || i18n::l("Bugünkü ekran süresi", "Screen time today").to_string());
                if r.clicked() {
                    self.popups.toggle("screentime", dock_x + r.rect.center().x);
                }
            }
            "clipboard" => {
                // Default off: only with widget.clipboard=1 (clipboard.rs checks the raw key too).
                if self.clipboard.enabled() {
                    let r = self.clipboard.tile(ui, theme);
                    self.tip.feed(&r, dock_x + r.rect.center().x, || i18n::l("Pano geçmişi", "Clipboard history").to_string());
                    if r.clicked() {
                        self.popups.toggle("clipboard", dock_x + r.rect.center().x);
                    }
                }
            }
            "power" => {
                let r = self.power.tile(ui, theme);
                self.tip.feed(&r, dock_x + r.rect.center().x, || i18n::l("Güç", "Power").to_string());
                if r.clicked() {
                    self.popups.toggle("power", dock_x + r.rect.center().x);
                }
            }
            // Detached: the player floats on its own (`media_float_window`).
            "media" if self.cfg.media_float => {}
            "media" => {
                let media = self.media.tile(ui, theme);
                if media.clicked() || media.secondary_clicked() {
                    self.popups.toggle("media", dock_x + media.rect.center().x);
                }
            }
            "cpu" | "ram" | "gpu" => {
                let v = match id {
                    "cpu" => self.cpu,
                    "gpu" => self.gpu,
                    _ => self.ram as f32,
                };
                let r = if self.cfg.load_bars { load_bar(ui, theme, id, v) } else { load_tile(ui, theme, &self.sysmon, id, &i18n::pct(v)) };
                if r.secondary_clicked() {
                    open("taskmgr.exe");
                }
                if r.clicked() && self.cfg.widget_on("sysmon") {
                    self.popups.toggle("sysmon", dock_x + r.rect.center().x);
                    self.next_tick = Instant::now(); // fill the popup right away
                }
            }
            "battery" => {
                if let Some((pct, charging)) = self.bat {
                    let r = tile(ui, card, fg, 54.0, tile_h, &i18n::pct(pct as f32), t(if charging { "dock.charging" } else { "dock.battery" }), |_, _| {});
                    self.tip.feed(&r, dock_x + r.rect.center().x, || details::battery_tip(pct, charging));
                    if r.clicked() {
                        open("ms-settings:batterysaver");
                    }
                    if r.secondary_clicked() {
                        open("ms-settings:powersleep");
                    }
                }
            }
            "volume" => {
                let vol = self.quick.volume_tile(ui, theme);
                self.vol_x = dock_x + vol.rect.center().x;
                self.tip.feed(&vol, dock_x + vol.rect.center().x, || self.quick.volume_tip());
                if vol.clicked() {
                    self.popups.toggle("volume", dock_x + vol.rect.center().x);
                }
                if vol.middle_clicked() {
                    open("ms-settings:sound");
                }
            }
            // Network tile (connection state); opens the control centre.
            "quick" => {
                let resp = self.quick.tile(ui, theme);
                self.tip.feed(&resp, dock_x + resp.rect.center().x, || self.quick.net_tip());
                if resp.clicked() {
                    self.popups.toggle("quick", dock_x + resp.rect.center().x);
                }
                if resp.secondary_clicked() {
                    open("ms-settings:network");
                }
            }
            // Hidden-icons chevron, right before the clock as on the Windows taskbar.
            "tray" => {
                let resp = self.tray.chevron_tile(ui, theme, self.popups.open == Some("tray"));
                self.tray_x = dock_x + resp.rect.center().x;
                if resp.clicked() {
                    self.popups.toggle("tray", dock_x + resp.rect.center().x);
                }
            }
            // Icons pinned out of the overflow (next to the chevron by default); each glides on its
            // own (edit mode reorders them, or moves the group elsewhere).
            "pins" => {
                if !self.tray.pins.is_empty() {
                    if self.pin_icons.0.is_none_or(|t| t.elapsed() > Duration::from_millis(250)) {
                        self.pin_icons = (Some(Instant::now()), systray::icons());
                    }
                    // Taken out for the loop (it borrows `self`), put back after.
                    let live = std::mem::take(&mut self.pin_icons.1);
                    for key in self.tray.pins.clone() {
                        let Some(ic) = live.iter().find(|i| !i.hidden && i.key() == key) else { continue };
                        let start = shape_idx(ui);
                        let under = ui.painter().add(egui::Shape::Noop);
                        let r = self.tray.pin_tile(ui, theme, ic);
                        let grab = (self.pin_drag.as_deref() == Some(key.as_str())).then_some(self.pin_grab);
                        self.glide(ui, &format!("pin:{key}"), start, r.rect, grab);
                        // Each icon has its own hover effect (the group's rect would light them all).
                        self.hover_fx(ui, &format!("pin:{key}"), start, under, r.rect, theme);
                        if !ic.tip.is_empty() {
                            let tip = ic.tip.clone();
                            self.tip.feed(&r, dock_x + r.rect.center().x, || tip);
                        }
                        self.pin_rects.push((key, r.rect));
                    }
                    self.pin_icons.1 = live;
                }
            }
            "weather" => {
                if self.weather.any() {
                    let r = self.weather.tile(ui, theme);
                    self.tip.feed(&r, dock_x + r.rect.center().x, || self.weather.tip());
                    if r.clicked() {
                        self.popups.toggle("weather", dock_x + r.rect.center().x);
                    }
                    if r.secondary_clicked() {
                        settings_app::launch();
                    }
                }
            }
            "notifications" => {
                let r = self.notify.tile(ui, theme);
                self.tip.feed(&r, dock_x + r.rect.center().x, || self.notify.tip());
                if r.clicked() {
                    self.popups.toggle("notifications", dock_x + r.rect.center().x);
                }
                // Windows' own notification centre.
                if r.secondary_clicked() {
                    open("ms-actioncenter:");
                }
            }
            "clock" => {
                if self.timer.active() {
                    let r = self.timer.tile(ui, theme);
                    if r.clicked() {
                        self.popups.toggle("calendar", dock_x + r.rect.center().x);
                    }
                    ui.add_space(-ui.spacing().item_spacing.x);
                }
                let st = unsafe { GetLocalTime() };
                let (time, caption) = self.cfg.clock_text(&st);
                let clock = tile(ui, card, fg, 72.0, tile_h, &time, &caption, |_, _| {});
                self.tip.feed(&clock, dock_x + clock.rect.center().x, || details::full_date(&st));
                if clock.secondary_clicked() {
                    open("ms-settings:dateandtime");
                }
                if clock.clicked() {
                    if self.cfg.widget_on("calendar") {
                        self.calendar = calendar::Calendar::new();
                        self.popups.toggle("calendar", dock_x + clock.rect.center().x);
                    } else {
                        open("ms-settings:dateandtime");
                    }
                }
            }
            // Show desktop (Win+D), the sliver at the far right of the Windows taskbar.
            "desktop" => {
                let (r, resp) = ui.allocate_exact_size(Vec2::new(12.0, tile_h), Sense::click());
                // Quiet until the pointer comes near.
                let line = fg.gamma_multiply(0.12 + 0.88 * ui.ctx().animate_bool_with_time(resp.id.with("line"), resp.hovered(), 0.14));
                if resp.hovered() {
                    ui.painter().rect_filled(r, 4, card);
                }
                ui.painter().line_segment([pos2(r.center().x, r.top() + 10.0), pos2(r.center().x, r.bottom() - 10.0)], egui::Stroke::new(1.5_f32, line));
                self.tip.feed(&resp, dock_x + resp.rect.center().x, || i18n::l("Masaüstünü göster", "Show desktop").to_string());
                self.desktop_rect = Some(resp.rect);
                if resp.clicked() {
                    show_desktop();
                }
            }
            // ==== DOCK TILES (feature widgets; open popups with self.popups.toggle("id", dock_x + resp.rect.center().x)) ====
            _ => {
                // The "keyboard" tile is no longer drawn (its config id stays harmless).
                let _ = tray::Tray::lang_tile;
            }
        }
    }
}

impl eframe::App for Dock {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        life_log("on_exit");
        screen_time::flush();
        if !shell::RESTARTING.load(std::sync::atomic::Ordering::SeqCst) {
            shell::restore_taskbar();
        }
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.tick(ctx);
        // With seconds on the clock, repaint at the next second boundary (500 ms skipped seconds).
        let wait = if self.cfg.clock_seconds {
            let ms = unsafe { GetLocalTime() }.wMilliseconds as u64;
            Duration::from_millis(1000 - ms.min(999) + 5)
        } else {
            Duration::from_millis(500)
        };
        // Nothing open and no pointer on the dock: one frame per `tick` is enough.
        let calm = self.popups.open.is_none() && !ctx.is_pointer_over_area();
        let wait = if calm && !self.cfg.clock_seconds { wait.max(self.next_tick.saturating_duration_since(Instant::now()) + Duration::from_millis(5)) } else { wait };
        // Game mode, nothing open over the game: the hidden dock sleeps (keys and the end of the game
        // wake it).
        let wait = if game_paused() && self.popups.open.is_none() { Duration::from_secs(10) } else { wait };
        ctx.request_repaint_after(wait);
        self.tip.begin();
        if let Some(d) = self.timer.tick(ctx) {
            timer::ring();
            self.note("timer", icons::Icon::Timer, i18n::l("Süre doldu", "Time is up").into(), &timer::clock(d.as_secs()), 30.0, Some("calendar"));
        }
        let caps = caps_on();
        if caps != self.heard.caps {
            self.heard.caps = caps;
            let (icon, text) = if caps { (icons::Icon::CapsOn, i18n::l("Caps Lock açık", "Caps Lock on")) } else { (icons::Icon::CapsOff, i18n::l("Caps Lock kapalı", "Caps Lock off")) };
            self.note("caps", icon, text.into(), "", 1.6, None);
        }
        let ppp0 = ctx.pixels_per_point();
        if self.start_open > 0 {
            self.start_open -= 1;
            if self.start_open == 0 {
                let x = if self.start_x > 0.0 { self.start_x } else { self.dock_rect.center().x };
                self.popups.toggle(startmenu::ID, x);
            }
            ctx.request_repaint();
        }
        // Lone Win key / Ctrl+Esc: our Start menu, or what the user chose instead.
        if details::take_start() && self.cfg.takes_win_key() {
            match config::WIN_KEYS[self.cfg.win_key] {
                "desktop" => show_desktop(),
                "taskview" => win_combo(windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB),
                "app" => {
                    if let Some(app) = self.cfg.paths("win.app").first() {
                        open(app);
                    }
                }
                "none" => {}
                _ => {
                    self.start_hit = Some(Instant::now());
                    files::refresh(); // new downloads are searchable
                    self.start_open = 1;
                    ctx.request_repaint();
                }
            }
        }
        // A mouse click anywhere ends keyboard navigation (it would keep Space / arrows from the app).
        if details::nav_mode() && unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x01) < 0 || windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x02) < 0 } {
            details::set_nav_mode(false);
            self.kb = None;
        }
        // Keyboard navigation: Win+T focuses the app buttons, arrows move, Enter opens; Win+B the tray.
        for nav in details::take_nav() {
            let n = self.slots.len();
            match nav {
                details::Nav::FocusApps if n > 0 => {
                    self.kb = Some(self.kb.map_or(0, |i| (i + 1) % n));
                    details::set_nav_mode(true);
                    details::request_reveal();
                }
                details::Nav::Tray => {
                    details::request_reveal();
                    self.popups.toggle("tray", self.tray_x);
                }
                details::Nav::Left => self.kb = self.kb.map(|i| (i + n.max(1) - 1) % n.max(1)),
                details::Nav::Right => self.kb = self.kb.map(|i| (i + 1) % n.max(1)),
                details::Nav::Home => self.kb = self.kb.map(|_| 0),
                details::Nav::End => self.kb = self.kb.map(|_| n.saturating_sub(1)),
                details::Nav::Enter | details::Nav::ShiftEnter => {
                    if let Some((path, hwnds, rect)) = self.kb.and_then(|i| self.slots.get(i).cloned()) {
                        let path = path.or_else(|| window_path(self.windows.iter().find(|w| Some(&w.hwnd) == hwnds.first())));
                        let icon = self.icon_rect(rect, ppp0);
                        self.app_click(path, hwnds, icon, nav == details::Nav::ShiftEnter, false);
                    }
                    self.kb = None;
                    details::set_nav_mode(false);
                }
                details::Nav::Exit | details::Nav::FocusApps => {
                    self.kb = None;
                    details::set_nav_mode(false);
                }
            }
        }
        if let Some(rect) = self.kb.and_then(|i| self.slots.get(i)).map(|s| s.2) {
            // Focus ring on the selected app button.
            let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::new("kb-focus"));
            ctx.layer_painter(layer).rect_stroke(rect.expand(1.0), 9, egui::Stroke::new(2.0_f32, self.cfg.theme().accent), egui::StrokeKind::Outside);
        }
        // Volume keys: change the volume and show the volume popup for a few seconds, without taking
        // the focus from a game.
        let volume_keys = details::take_volume_keys();
        if !volume_keys.is_empty() {
            for vk in volume_keys {
                self.quick.volume_key(vk);
            }
            self.volosd_until = Instant::now() + Duration::from_secs(5);
            if self.popups.open != Some("volosd") {
                self.popups.open = Some("volosd");
                self.popups.anchor_x = if self.vol_x > 0.0 { self.vol_x } else { self.dock_rect.center().x };
            }
        }
        // Win+1..9 (Shift = new instance) act on the Nth button of the last frame.
        for (n, shift) in details::take_keys() {
            if let Some((path, hwnds, rect)) = self.slots.get(n as usize - 1).cloned() {
                let path = path.or_else(|| window_path(self.windows.iter().find(|w| Some(&w.hwnd) == hwnds.first())));
                let icon = self.icon_rect(rect, ppp0);
                self.app_click(path, hwnds, icon, shift, false);
            }
        }
        // "Pin to the dock" of a Start or search result.
        let asked = std::mem::take(&mut *PIN_ASKED.lock().unwrap_or_else(|e| e.into_inner()));
        for p in asked {
            self.pin_at(ctx, PathBuf::from(p), usize::MAX);
        }
        // Files dropped on an app icon open with that app; an app dropped beside the icons is pinned there.
        let mut dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        dropped.extend(elevate::take_dropped());
        let drop_at = elevate::take_drop_point();
        let dragging_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let incoming = EXTERNAL_DRAG.load(std::sync::atomic::Ordering::Relaxed) || dragging_files;
        let drop_slot = (incoming || !dropped.is_empty()).then(|| self.slot_at_cursor(ppp0, drop_at)).flatten();
        self.spring_load(ctx, incoming, drop_slot, ppp0);
        if incoming {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        let spot = (!dropped.is_empty()).then(|| self.cursor_x(ppp0, drop_at)).flatten().and_then(|x| {
            // Beside the icons (on the clock, say): at their end, not on one scrolled out of sight.
            let (l, r) = self.apps_strip;
            let x = if l < r { x.clamp(l, r) } else { x };
            let slots: Vec<(f32, f32)> = self.slots.iter().map(|s| (s.2.min.x, s.2.max.x)).collect();
            pin_spot(&slots, self.pinned.len(), x)
        });
        if let Some(at) = spot {
            let is_app = |p: &PathBuf| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("lnk"));
            let (new, files): (Vec<PathBuf>, Vec<PathBuf>) = dropped.into_iter().partition(is_app);
            dropped = files;
            for p in new.into_iter().rev() {
                let known = is_pinned(&p.to_string_lossy());
                self.pin_at(ctx, if known { p } else { own_shortcut(p) }, at);
            }
        }
        if let (Some(i), false) = (drop_slot, dropped.is_empty()) {
            let (path, hwnds, _) = self.slots[i].clone();
            if let Some(p) = path.or_else(|| window_path(self.windows.iter().find(|w| Some(&w.hwnd) == hwnds.first()))) {
                if details::open_files_with(&p, &dropped) && hwnds.is_empty() {
                    self.launching.insert(p.to_string_lossy().into_owned(), Instant::now());
                }
            }
        }
        // The dock hid itself for a fullscreen app: don't leave popups floating over it.
        // (Not the Start menu and the volume popup: those are opened on purpose over a game.)
        if FS_HIDDEN.load(std::sync::atomic::Ordering::Relaxed) && self.popups.open.is_some_and(|id| id != startmenu::ID && id != "volosd") {
            self.popups.close();
        }
        let mut theme = self.cfg.theme();
        if self.cfg.tint_from_wallpaper {
            // Acrylic (liquid glass off) grabs nothing: the wallpaper file's colour instead.
            // ponytail: read once per run, a wallpaper changed later shows after a dock restart.
            let c = if self.cfg.liquid {
                self.hwnd.and_then(liquid::backdrop_avg)
            } else {
                static LOAD: std::sync::Once = std::sync::Once::new();
                LOAD.call_once(|| settings_pages::load_wallpaper(ctx));
                settings_pages::wallpaper_avg(ctx)
            };
            if let Some(c) = c {
                theme = wallpaper_theme(theme, c, self.cfg.tint_opacity);
            }
        }
        if self.cfg.tint_follow_music {
            // While music plays the glass leans to the album art's colour (deepened like a wallpaper
            // tint so text stays readable): faded in and out over a second, and glided from one
            // track's colour to the next. Nothing playing: the normal tint.
            let (id, art) = (egui::Id::new("music-tint"), self.media.playing_color());
            if let Some(c) = art {
                ctx.data_mut(|d| d.insert_temp(id, c));
            }
            let k = ctx.animate_bool_with_time(id.with("fade"), art.is_some(), 1.0);
            if let Some(c) = ctx.data(|d| d.get_temp::<Color32>(id)).filter(|_| k > 0.0) {
                let rgb: [u8; 3] = std::array::from_fn(|i| ctx.animate_value_with_time(id.with(i), c[i] as f32, 1.0).round() as u8);
                let music = wallpaper_theme(theme, rgb, self.cfg.tint_opacity);
                theme.tint = theme.tint.lerp_to_gamma(music.tint, k);
                if k > 0.5 {
                    (theme.fg, theme.card) = (music.fg, music.card);
                }
            }
        }
        if self.cfg.accent_live && self.cfg.accent.is_none() {
            if let Some(c) = self.accent.pick(self.media.playing_color()) {
                let id = egui::Id::new("live-accent");
                let c: [u8; 3] = std::array::from_fn(|i| ctx.animate_value_with_time(id.with(i), c[i] as f32, 1.0).round() as u8);
                // Bars go with the text: light on glass that takes white text, dark on the other.
                let back = if theme.fg == Color32::WHITE { [44; 3] } else { [225; 3] };
                let c = config::ensure_contrast(c, back, 4.0);
                theme.accent = Color32::from_rgb(c[0], c[1], c[2]);
            }
        }
        // Popups keep the colours of their own (solid) glass; the dock's text follows what is
        // actually seen through it below.
        let popup_theme = theme;
        force_text(&mut theme, self.cfg.text_color);
        if self.cfg.text_color == 0 {
            // Without liquid glass the dock is painted in `opaque_tint`: nothing is seen through it.
            let lum = if self.cfg.liquid {
                self.hwnd.and_then(liquid::backdrop_avg).map(|b| seen_luma(theme.tint, b))
            } else {
                Some(seen_luma(opaque_tint(theme.tint), [0; 3]) / liquid::dock_veil(255).max(0.01))
            };
            if let Some(lum) = lum {
                // Hysteresis: no flicker while the wallpaper / window behind sits near the edge.
                self.light_bg = if lum > 150.0 { true } else if lum < 118.0 { false } else { self.light_bg };
                theme.fg = if self.light_bg { Color32::from_rgb(20, 20, 26) } else { Color32::WHITE };
                theme.card = if self.light_bg { Color32::from_black_alpha(18) } else { Color32::from_white_alpha(22) };
            }
        }
        let (fg, card, tint) = (theme.fg, theme.card, theme.tint);
        let hover = ctx.pointer_hover_pos();
        // Magnify only with the cursor over the app icons, not anywhere on the dock.
        let on_apps = hover.filter(|p| p.x >= self.apps_strip.0 && p.x <= self.apps_strip.1);
        if let Some(p) = on_apps {
            self.mag_x = p.x;
        }
        let mag_w = ctx.animate_bool_with_time_and_easing(
            egui::Id::new("magnify"),
            self.cfg.magnify && on_apps.is_some(),
            0.18,
            egui::emath::easing::cubic_out,
        );
        let peak = if self.cfg.magnify { self.cfg.magnify_amount } else { 1.0 };
        let grow = Mag {
            x: self.mag_x,
            w: mag_w,
            dir: if self.cfg.top() { -1.0 } else { 1.0 },
            peak,
            icon: self.cfg.icon_size,
            slot: self.cfg.icon_size + geometry::BUTTON_PAD + self.cfg.spacing,
            indicator: self.cfg.indicator,
        };
        let pad = self.cfg.padding;
        // A tall GIF / sticker makes the dock taller with it.
        let tallest = if self.cfg.widget_on("sticker") { self.cfg.tile_height.max(self.cfg.sticker_size) } else { self.cfg.tile_height };
        let dock_h = geometry::dock_height(self.cfg.icon_size, tallest, pad, peak);
        // Wide round corners: the first and last tiles keep clear of them.
        let round = self.cfg.corner_radius(dock_h).unwrap_or(0.0);
        let group_r = (round - pad).clamp(8.0, 16.0); // concentric with the dock's own corners
        let pad_x = pad + (round * 0.3).round();
        if let Some(r) = ctx.input(|i| i.viewport().outer_rect) {
            self.dock_rect = r;
        }
        let dock_x = self.dock_rect.min.x; // local x + dock_x = screen x for popup anchors
        ctx.style_mut(|s| {
            // Dock text is not selectable: no I-beam cursor over the CPU / RAM / clock tiles.
            s.interaction.selectable_labels = false;
            s.visuals.override_text_color = Some(fg);
            // `strong()` text takes this colour, not the override.
            s.visuals.widgets.active.fg_stroke.color = fg;
            s.visuals.extreme_bg_color = Color32::TRANSPARENT;
            s.visuals.window_fill = Color32::from_rgb(32, 32, 38);
        });

        // Liquid glass under the widgets (paused behind fullscreen apps), else the tint over acrylic.
        // Corner style: drawn by the glass itself (pill / square) or Windows' rounding.
        let radius = self.cfg.corner_radius(dock_h);
        // Glass bulge: swells under the app button the pointer is on (last frame's buttons), fades
        // out where it was when the pointer leaves.
        let over = hover.and_then(|p| self.slots.iter().find(|s| s.2.contains(p)).map(|s| s.2));
        if let Some(r) = over {
            self.bulge.0 = r.center();
        }
        let fade = ctx.animate_bool_with_time(egui::Id::new("glass-bulge"), over.is_some() && self.cfg.bulge, 0.16);
        self.bulge.1 = fade;
        if let Some(h) = self.hwnd {
            let size = over.map_or(grow.icon + geometry::BUTTON_PAD, |r| r.width());
            liquid::set_bulge(h, self.bulge.0.x * ppp0, self.bulge.0.y * ppp0, size * 0.62 * ppp0, fade);
        }
        let liquid = self.hwnd.is_some_and(|h| liquid::paint_shaped(ctx, "dock", h, self.cfg.liquid, !self.fullscreen, tint, radius));
        if let Some(h) = self.hwnd.filter(|_| !liquid) {
            liquid::dwm_corner(h, radius != Some(0.0));
        }
        let fill_radius = if liquid { 0 } else { radius.unwrap_or(0.0).min(255.0) as u8 };
        let panel = Frame::NONE
            .fill(if liquid { Color32::TRANSPARENT } else { opaque_tint(tint) })
            .corner_radius(fill_radius)
            .inner_margin(Margin::symmetric(pad_x as i8, pad as i8));
        // Primary monitor, DPI, and the dock's AppBar (reserved only with the taskbar hidden and no
        // auto-hide, so maximized windows stop at the dock; re-sent whenever size / edge / DPI change).
        let ppp = ctx.pixels_per_point();
        // Once per frame: EnumDisplayMonitors and a Vec.
        let (mon, primary_work) = monitors().into_iter().find(|m| m.2).map_or_else(|| (work_area(), work_area()), |m| (m.0, m.1));
        let gap = (self.cfg.edge_gap * ppp).round() as i32;
        let reserve = (self.hidden && !self.cfg.autohide && self.cfg.reserve_space).then(|| (mon, self.cfg.top(), (dock_h * ppp).round() as i32 + 2 * gap));
        self.reserved_px = self.hwnd.map_or(0, |h| shell::appbar_set(h, reserve));
        // The work area minus our own strip: the dock floats inside what it reserved.
        let work = shell::unreserve(primary_work, mon, self.cfg.top(), self.reserved_px);
        let avail_w = (work.right - work.left) as f32 / ppp;
        let limit = strip_limit(avail_w - 2.0 * pad_x, self.strip_fixed, self.strip_natural);
        let (mut natural_w, mut drawn_w, mut right_w) = (0.0_f32, 0.0_f32, None::<f32>);
        let content = egui::CentralPanel::default()
            .frame(panel)
            .show(ctx, |ui| {
                // Right-click on the empty dock: the dock's own menu (settings, Task Manager, …).
                let bg = ui.interact(ui.max_rect(), ui.id().with("bg"), Sense::click());
                if bg.secondary_clicked() {
                    let x = bg.interact_pointer_pos().map_or(self.dock_rect.center().x, |p| dock_x + p.x);
                    self.popups.open = None;
                    self.popups.toggle("dockmenu", x);
                }
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = self.cfg.spacing;

                    // GIF / sticker, left of the Start button (`sticker_size` tall).
                    if self.cfg.widget_on("sticker") {
                        let configured = self.cfg.paths("sticker").first().cloned();
                        let r = self.sticker.tile(ui, self.hwnd, theme, configured.as_deref(), &self.cfg.paths("sticker.rev").join(""), self.cfg.sticker_size, self.cfg.sticker_clear);
                        self.tip.feed(&r, dock_x + r.rect.center().x, || i18n::l("GIF / video / fotoğraf: Ayarlar > Widget'lar'dan değiştir", "GIF / video / photo: change it in Settings > Widgets").to_string());
                        if r.secondary_clicked() {
                            settings_app::launch();
                        }
                    }

                    // Start button: four squares; stretched (edit mode) into a pill that also says "Start".
                    let base = grow.icon + geometry::BUTTON_PAD;
                    let stretch = self.cfg.start_width;
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(base + stretch, base), Sense::click());
                    if resp.hovered() || resp.is_pointer_button_down_on() || stretch > 0.0 {
                        let a = if resp.is_pointer_button_down_on() { 1.8 } else if resp.hovered() { 1.3 } else { 0.8 };
                        ui.painter().rect_filled(r, if stretch > 0.0 { (base / 2.0) as u8 } else { 8 }, card.gamma_multiply(a));
                    }
                    let mark = Rect::from_min_size(r.min, Vec2::splat(base));
                    // Its picture and click animation as chosen in the settings (`startpic.rs`).
                    // Alive on use: grows a little under the pointer, sinks while pressed.
                    let hover = ui.ctx().animate_bool_with_time(resp.id.with("hover"), resp.hovered(), 0.14);
                    let press = ui.ctx().animate_bool_with_time(resp.id.with("press"), resp.is_pointer_button_down_on(), 0.07);
                    let hit = self.start_hit.filter(|_| config::START_ANIMS[self.cfg.start_anim] != "none").map_or(1.0, |i| (i.elapsed().as_secs_f32() / START_ANIM_S).min(1.0));
                    let size = base * 0.84 * (1.0 + 0.1 * hover - 0.2 * press);
                    // Out over the dock's edges, in a window of its own. An auto-hiding dock may
                    // still be sliding in: there it plays inside the dock.
                    let still = !self.cfg.autohide && !FS_HIDDEN.load(std::sync::atomic::Ordering::Relaxed);
                    let mut hit = hit;
                    if hit < 0.2 && still {
                        let ppp = ui.ctx().pixels_per_point();
                        let at = (self.dock_rect.min + mark.center().to_vec2()) * ppp;
                        let a = theme.accent;
                        let ctx = ui.ctx().clone();
                        let b = genie::Burst { at: (at.x, at.y), size: base * 0.84 * (1.0 + 0.1 * hover) * ppp, dir: if self.cfg.top() { 1.0 } else { -1.0 }, ring: [a.r(), a.g(), a.b()], anim: self.cfg.start_anim };
                        if genie::burst(b, START_ANIM_S * 1000.0, move || ctx.request_repaint()) {
                            (self.start_hit, hit) = (None, 1.0);
                        }
                    }
                    if hit < 1.0 {
                        ui.ctx().request_repaint();
                    }
                    if !genie::burst_shown() {
                        startpic::mark(ui.painter(), self.start_pic.id(), mark.center(), size, self.cfg.start_anim, hit, 0.0, -grow.dir, startpic::part(&self.cfg, hover), theme.accent);
                    }
                    if stretch >= 40.0 {
                        let text = i18n::l("Başlat", "Start");
                        ui.painter().text(pos2(mark.right() + 4.0, r.center().y), egui::Align2::LEFT_CENTER, text, egui::FontId::proportional(14.0), fg);
                    }
                    // Edit mode: drag the right edge to stretch it.
                    if self.editing {
                        let grip = Rect::from_center_size(pos2(r.right(), r.center().y), Vec2::new(10.0, base * 0.7));
                        let g = ui.interact(grip, ui.id().with("start-stretch"), Sense::drag());
                        ui.painter().rect_filled(grip.shrink2(Vec2::new(3.0, 0.0)), 3, theme.accent.gamma_multiply(if g.hovered() || g.dragged() { 1.0 } else { 0.6 }));
                        if g.hovered() || g.dragged() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                        }
                        if g.dragged() {
                            self.cfg.start_width = (self.cfg.start_width + g.drag_delta().x).clamp(0.0, 200.0);
                        }
                        if g.drag_stopped() {
                            // Snap tiny stretches back to the square button.
                            if self.cfg.start_width < 12.0 {
                                self.cfg.start_width = 0.0;
                            }
                            self.cfg.save();
                        }
                    }
                    // The Start menu opens over this button, also from the Windows key.
                    self.start_x = dock_x + r.center().x;
                    if resp.clicked() {
                        self.start_hit = Some(Instant::now());
                        files::refresh();
                        if self.cfg.own_start {
                            self.start_open = 2; // the burst starts with the next frame
                            ui.ctx().request_repaint();
                        } else {
                            windows_start();
                        }
                    }
                    if resp.secondary_clicked() {
                        self.popups.toggle("startlinks", self.start_x);
                    }

                    // Pinned apps first, then other open apps grouped by exe.
                    let strip_h = ui.available_height();
                    let mut clicks: Vec<(Option<PathBuf>, Vec<HWND>, Rect)> = Vec::new();
                    // Middle clicks (path, windows) and a scroll over an app (its windows, wheel delta).
                    let mut middles: Vec<(Option<PathBuf>, Vec<HWND>)> = Vec::new();
                    let mut scroll: Option<(Vec<HWND>, f32)> = None;
                    let wheel = ui.input(|i| i.raw_scroll_delta.y);
                    let ptr_x = ui.input(|i| i.pointer.interact_pos().map_or(0.0, |p| p.x));
                    let group = self.cfg.group_apps;
                    let mut menu: Option<(AppMenu, f32)> = None;
                    let mut hovered: Option<previews::Hovered> = None;
                    let mut dismiss: Option<String> = None;
                    let mut strip = (f32::INFINITY, f32::NEG_INFINITY);
                    let mut slots: Vec<Slot> = Vec::new();
                    // Drag-reorder: (from, to) in `pinned`, drag finished, running app dropped on the pins (path, index).
                    let mut reorder: Option<(usize, usize)> = None;
                    let mut dropped_end = false;
                    let mut pin_drop: Option<(PathBuf, usize)> = None;
                    let n_pins = self.pinned.len();
                    let pin_centres: Vec<f32> = self.slots.iter().take(n_pins).map(|s| s.2.center().x).collect();
                    // Running (unpinned) apps reorder among themselves too: (key, new index).
                    let run_centres: Vec<f32> = self.slots.iter().skip(n_pins).map(|s| s.2.center().x).collect();
                    let mut run_reorder: Option<(String, usize)> = None;
                    // Buttons drawn this frame: `slide` drops the rest (ungrouped keys carry an hwnd, so it would grow forever).
                    let mut drawn: Vec<String> = Vec::new();
                    let mut draw_apps = |ui: &mut egui::Ui| {
                    let mut used = vec![false; self.windows.len()];
                    for (idx, app) in self.pinned.iter().enumerate() {
                        let mut hwnds: Vec<HWND> = Vec::new();
                        for (i, w) in self.windows.iter().enumerate() {
                            // Ungrouped: the pin takes its first window, the rest get their own buttons.
                            let same_app = app.exe.as_deref() == Some(w.exe.to_lowercase().as_str())
                                || app.aumid.as_ref().is_some_and(|a| w.aumid.as_ref().is_some_and(|b| b.eq_ignore_ascii_case(a)));
                            if !used[i] && (group || hwnds.is_empty()) && same_app {
                                used[i] = true;
                                hwnds.push(w.hwnd);
                            }
                        }
                        let active = hwnds.iter().any(|h| Some(*h) == self.last_fg);
                        let letter = app.name.chars().next().unwrap_or('?');
                        let key = app.path.to_string_lossy().into_owned();
                        if !hwnds.is_empty() {
                            self.launching.remove(&key);
                        }
                        let fx = Fx {
                            ghost: (self.drag.as_deref() == Some(key.as_str())).then(|| ptr_x - self.drag_off),
                            attn: hwnds.iter().filter_map(|h| details::flashing(*h)).min(),
                            launch: self.launching.get(&key).map(|t| t.elapsed()).filter(|t| *t < LAUNCH_PULSE),
                            hot: drop_slot == Some(slots.len()),
                            pop: 1.0,
                        };
                        let b = app_button(ui, app.tex.as_ref(), letter, hwnds.len(), active, theme, grow, &fx, self.slide.entry(key.clone()).or_default(), egui::Id::new(("dock-app", key.as_str())));
                        drawn.push(key.clone());
                        strip = (strip.0.min(b.rect.left()), strip.1.max(b.rect.right()));
                        task_state(ui, b.rect, &hwnds, &mut self.badges, theme);
                        slots.push((Some(app.path.clone()), hwnds.clone(), b.rect));
                        if b.drag_started_by(egui::PointerButton::Primary) {
                            self.drag = Some(key.clone());
                            self.drag_off = ptr_x - b.rect.center().x;
                        }
                        if b.dragged_by(egui::PointerButton::Primary) {
                            // The new place counts the other pins left of the dragged icon's centre.
                            let x = ptr_x - self.drag_off;
                            let to = pin_centres.iter().enumerate().filter(|(i, c)| *i != idx && **c < x).count().min(n_pins.saturating_sub(1));
                            if to != idx && !pin_centres.is_empty() {
                                reorder = Some((idx, to));
                            }
                        }
                        if b.drag_stopped_by(egui::PointerButton::Primary) {
                            self.drag = None;
                            dropped_end = true;
                        }
                        if b.hovered() && self.drag.is_none() {
                            hovered = Some((key.clone(), hwnds.clone(), app.tex.clone(), dock_x + b.rect.center().x));
                            if hwnds.is_empty() {
                                self.tip.feed(&b, dock_x + b.rect.center().x, || app.name.clone());
                            }
                        }
                        if b.clicked() || b.secondary_clicked() {
                            dismiss = Some(key);
                        }
                        if b.secondary_clicked() {
                            let jump_key = jump_pin_key(Some(&app.path), &hwnds, &self.windows);
                            let jump = with_pins(pinned_jump(&self.cfg, &jump_key), jump_items(Some(&app.path), &hwnds, &self.windows));
                            menu = Some((AppMenu { name: app.name.clone(), path: Some(app.path.clone()), hwnds: hwnds.clone(), pinned: true, tex: app.tex.clone(), jump, jump_key }, b.rect.center().x));
                        }
                        if b.middle_clicked() {
                            middles.push((Some(app.path.clone()), hwnds.clone()));
                        }
                        if b.hovered() && wheel != 0.0 && !hwnds.is_empty() {
                            scroll = Some((hwnds.clone(), wheel));
                        }
                        if b.clicked() {
                            clicks.push((Some(app.path.clone()), hwnds, b.rect));
                        }
                    }
                    let pin_right = slots.last().map_or(r.right(), |s| s.2.right());
                    let mut groups: Vec<(String, Vec<HWND>, String)> = Vec::new();
                    for (i, w) in self.windows.iter().enumerate() {
                        if used[i] {
                            continue;
                        }
                        // Ungrouped: one button per window ('\u{1}' + hwnd keeps the keys apart).
                        let key = if group { apps::key(w) } else { format!("{}\u{1}{:x}", apps::key(w), w.hwnd.0 as usize) };
                        match groups.iter_mut().find(|g| g.0 == key) {
                            Some(g) => g.1.push(w.hwnd),
                            None => groups.push((key, vec![w.hwnd], w.title.clone())),
                        }
                    }
                    // First-seen order: focusing an app (which moves it up the z-order) never reorders the dock.
                    apps::stable_order(&mut self.launch_order, &mut groups, |g| g.0.clone());
                    // Apps that opened grow in; closed ones shrink away in their old place.
                    self.born.retain(|_, t| t.elapsed().as_secs_f32() < POP_S);
                    self.gone.retain(|g| g.2.elapsed().as_secs_f32() < GONE_S && !groups.iter().any(|n| n.0 == g.0));
                    if let Some(prev) = &self.ran {
                        for g in groups.iter().filter(|g| !prev.iter().any(|p| p.0 == g.0)) {
                            self.born.insert(g.0.clone(), Instant::now());
                        }
                        for (i, p) in prev.iter().enumerate().filter(|(_, p)| !groups.iter().any(|g| g.0 == p.0)) {
                            if let Some(tex) = &p.1 {
                                self.gone.push((p.0.clone(), tex.clone(), Instant::now(), i));
                            }
                        }
                    }
                    self.ran = Some(groups.iter().map(|g| (g.0.clone(), self.icons.get(g.0.split('\u{1}').next().unwrap_or(&g.0)).and_then(|t| t.tex.clone()))).collect());
                    let leaving = |ui: &mut egui::Ui, from: usize, to: usize| {
                        for (_, tex, at, _) in self.gone.iter().filter(|g| (from..to).contains(&g.3)) {
                            let v = 1.0 - (at.elapsed().as_secs_f32() / GONE_S).min(1.0);
                            let (r, _) = ui.allocate_exact_size(Vec2::splat(grow.icon + geometry::BUTTON_PAD), Sense::hover());
                            let icon = Rect::from_center_size(r.center() - Vec2::new(0.0, 2.0), Vec2::splat(grow.icon * v));
                            ui.painter().image(tex.id(), icon, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE.gamma_multiply(v));
                            ui.ctx().request_repaint();
                        }
                    };
                    for (gi, (key, hwnds, title)) in groups.iter().enumerate() {
                        leaving(ui, gi, gi + 1);
                        let active = hwnds.iter().any(|h| Some(*h) == self.last_fg);
                        let tex = self.icons.get(key.split('\u{1}').next().unwrap_or(key)).and_then(|t| t.tex.as_ref());
                        let letter = title.chars().next().unwrap_or('?');
                        let fx = Fx {
                            ghost: (self.drag.as_deref() == Some(key.as_str())).then(|| ptr_x - self.drag_off),
                            attn: hwnds.iter().filter_map(|h| details::flashing(*h)).min(),
                            launch: None,
                            hot: drop_slot == Some(slots.len()),
                            pop: self.born.get(key).map_or(1.0, |t| pop_in(t.elapsed().as_secs_f32() / POP_S)),
                        };
                        if fx.pop != 1.0 {
                            ui.ctx().request_repaint();
                        }
                        let b = app_button(ui, tex, letter, hwnds.len(), active, theme, grow, &fx, self.slide.entry(key.clone()).or_default(), egui::Id::new(("dock-app", key.as_str())));
                        drawn.push(key.clone());
                        strip = (strip.0.min(b.rect.left()), strip.1.max(b.rect.right()));
                        task_state(ui, b.rect, hwnds, &mut self.badges, theme);
                        slots.push((None, hwnds.clone(), b.rect));
                        if b.drag_started_by(egui::PointerButton::Primary) {
                            self.drag = Some(key.clone());
                            self.drag_off = ptr_x - b.rect.center().x;
                        }
                        if b.dragged_by(egui::PointerButton::Primary) {
                            let x = ptr_x - self.drag_off;
                            if x > pin_right && run_centres.len() == groups.len() {
                                let to = run_centres.iter().enumerate().filter(|(i, c)| *i != gi && **c < x).count();
                                if to != gi {
                                    run_reorder = Some((key.clone(), to));
                                }
                            }
                        }
                        if b.drag_stopped_by(egui::PointerButton::Primary) {
                            self.drag = None;
                            // Dropped on the pinned area: pin it there.
                            let path = window_path(self.windows.iter().find(|w| w.hwnd == hwnds[0])).filter(|p| p.exists() || apps::store_aumid(p).is_some());
                            // Half a button past the last pin still counts (the gap next to it).
                            if let Some(p) = path.filter(|_| ptr_x <= pin_right + grow.slot * 0.5) {
                                pin_drop = Some((p, pin_centres.iter().filter(|c| **c < ptr_x).count()));
                            }
                        }
                        if b.hovered() && self.drag.is_none() {
                            hovered = Some((key.clone(), hwnds.clone(), tex.cloned(), dock_x + b.rect.center().x));
                        }
                        if b.clicked() || b.secondary_clicked() {
                            dismiss = Some(key.clone());
                        }
                        if b.secondary_clicked() {
                            let w0 = self.windows.iter().find(|w| w.hwnd == hwnds[0]);
                            let name = match w0 {
                                Some(w) if !w.exe.is_empty() => Path::new(&w.exe).file_stem().map_or(title.clone(), |s| s.to_string_lossy().into_owned()),
                                _ => title.clone(),
                            };
                            let path = window_path(w0);
                            let jump_key = jump_pin_key(path.as_deref(), hwnds, &self.windows);
                            let jump = with_pins(pinned_jump(&self.cfg, &jump_key), jump_items(path.as_deref(), hwnds, &self.windows));
                            menu = Some((AppMenu { name, path, hwnds: hwnds.clone(), pinned: false, tex: tex.cloned(), jump, jump_key }, b.rect.center().x));
                        }
                        if b.middle_clicked() {
                            middles.push((window_path(self.windows.iter().find(|w| w.hwnd == hwnds[0])), hwnds.clone()));
                        }
                        if b.hovered() && wheel != 0.0 {
                            scroll = Some((hwnds.clone(), wheel));
                        }
                        if b.clicked() {
                            clicks.push((window_path(self.windows.iter().find(|w| w.hwnd == hwnds[0])), hwnds.clone(), b.rect));
                        }
                    }
                    leaving(ui, groups.len(), usize::MAX);
                    };
                    // Too wide for the work area: the strip scrolls (mouse wheel over it) instead of
                    // pushing the window off screen.
                    match limit {
                        None => {
                            draw_apps(ui);
                            natural_w = strip.1 - strip.0;
                            drawn_w = natural_w;
                        }
                        Some(max) => {
                            let pad_v = pad;
                            let out = egui::ScrollArea::horizontal()
                                .id_salt("apps")
                                .max_width(max)
                                .auto_shrink([true, false])
                                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                                .show(ui, |ui| {
                                    // Magnified / lifted icons reach past the strip: widen the clip vertically.
                                    let c = ui.clip_rect();
                                    ui.set_clip_rect(Rect::from_min_max(pos2(c.min.x, c.min.y - pad_v), pos2(c.max.x, c.max.y + pad_v)));
                                    ui.set_min_height(strip_h);
                                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| draw_apps(ui));
                                });
                            natural_w = out.content_size.x;
                            drawn_w = out.inner_rect.width();
                            strip = (strip.0.max(out.inner_rect.left()), strip.1.min(out.inner_rect.right()));
                        }
                    }
                    // Minimise animations land on the window's dock button (HSHELL_GETMINRECT).
                    let ppp = ctx.pixels_per_point();
                    let origin = self.dock_rect.min.to_vec2();
                    details::set_min_rects(
                        slots
                            .iter()
                            .flat_map(|s| {
                                let r = s.2.translate(origin) * ppp;
                                let rc = RECT { left: r.min.x as i32, top: r.min.y as i32, right: r.max.x as i32, bottom: r.max.y as i32 };
                                s.1.iter().map(move |h| (h.0 as isize, rc))
                            })
                            .collect(),
                    );
                    // The dragged button vanished mid-drag (its window closed, group key changed): no
                    // drag_stopped ever comes, and a stuck `drag` would block config reloads and previews.
                    if self.drag.is_some() && !ui.input(|i| i.pointer.primary_down()) {
                        self.drag = None;
                    }
                    self.slots = slots;
                    self.slide.retain(|k, _| drawn.contains(k));
                    self.apps_strip = strip;
                    if let Some((from, to)) = reorder {
                        let it = self.pinned.remove(from);
                        self.pinned.insert(to, it);
                    }
                    if let Some((key, to)) = run_reorder {
                        if let Some(from) = self.launch_order.iter().position(|k| *k == key) {
                            let k = self.launch_order.remove(from);
                            self.launch_order.insert(to.min(self.launch_order.len()), k);
                        }
                    }
                    if dropped_end {
                        self.save_order();
                    }
                    if let Some((p, at)) = pin_drop {
                        self.pin_at(ui.ctx(), p, at);
                    }
                    if let Some(key) = dismiss {
                        self.previews.dismiss(&mut self.popups, key);
                    }
                    if let Some((m, x)) = menu {
                        if ui.input(|i| i.modifiers.shift) {
                            // Shift+right-click: Explorer's own menu (Run as administrator, Open file location…).
                            match (&m.path, m.hwnds.first()) {
                                (Some(p), _) => ctxmenu::shell_menu(p.to_string_lossy().into_owned()),
                                (None, Some(h)) => ctxmenu::window_menu(*h),
                                _ => {}
                            }
                        } else {
                            self.menu = Some(m);
                            self.popups.open = None; // a second right-click re-opens for the new app
                            self.popups.toggle("appmenu", dock_x + x);
                        }
                    }
                    let mods = ui.input(|i| i.modifiers);
                    let ppp = ui.ctx().pixels_per_point();
                    for (path, hwnds, rect) in clicks {
                        let icon = self.icon_rect(rect, ppp);
                        self.app_click(path, hwnds, icon, mods.shift, mods.ctrl);
                    }
                    for (path, hwnds) in middles {
                        match config::MIDDLE_CLICK[self.cfg.middle_click] {
                            "new" => {
                                if let Some(p) = path {
                                    self.launch(&p.to_string_lossy(), false);
                                }
                            }
                            "close" => {
                                for h in hwnds {
                                    unsafe {
                                        let _ = PostMessageW(Some(h), WM_CLOSE, windows::Win32::Foundation::WPARAM(0), LPARAM(0));
                                    }
                                }
                            }
                            _ => {}
                        }
                        self.next_tick = Instant::now();
                    }
                    // Scroll over an app: step through its windows, one per notch.
                    // While the strip scrolls, the wheel scrolls it; Ctrl + wheel cycles windows.
                    let ctrl = ui.input(|i| i.modifiers.ctrl);
                    let louder = self.cfg.scroll_volume && ctrl != !self.cfg.scroll_cycle;
                    if let Some((hwnds, dy)) = scroll.as_ref().filter(|_| louder && (ctrl || limit.is_none())) {
                        let app = self.windows.iter().find(|w| hwnds.contains(&w.hwnd)).map(|w| w.exe.clone()).unwrap_or_default();
                        if let Some(v) = quick::nudge_app(&app, 0.05 * dy.signum()) {
                            let name = Path::new(&app).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                            let art = self.icons.get(&app.to_lowercase()).and_then(|i| i.tex.clone()).map_or(island::Art::Icon(icons::Icon::Speaker), island::Art::Picture);
                            self.island.push(island::Note { kind: "volume", art, color: theme.accent, title: format!("{name}  {}", i18n::pct(v * 100.0)), sub: String::new(), level: Some(v), secs: 1.6, open: Some("volume") });
                            ui.ctx().request_repaint();
                        }
                    }
                    let cycle_ok = !(ctrl && louder) && (limit.is_none() || ctrl);
                    if let Some((hwnds, dy)) = scroll.filter(|_| cycle_ok && self.cfg.scroll_cycle && self.scroll_at.elapsed() > Duration::from_millis(150)) {
                        let n = hwnds.len();
                        let cur = hwnds.iter().position(|h| Some(*h) == self.last_fg);
                        let next = match cur {
                            Some(i) if dy < 0.0 => (i + 1) % n,
                            Some(i) => (i + n - 1) % n,
                            None => 0,
                        };
                        shell::activate(hwnds[next], false);
                        self.last_fg = Some(hwnds[next]);
                        self.scroll_at = Instant::now();
                    }
                    let hovered = hovered.filter(|_| self.cfg.previews);
                    self.previews.track(ui.ctx(), &mut self.popups, hovered, Duration::from_millis(self.cfg.preview_delay as u64));

                    // Right-side items in the configured order; a full-width dock pushes them to the right edge.
                    // The edit (pencil) button comes first, left of the search box.
                    // While a tile is dragged in edit mode, the order it would drop into.
                    let order = self.edit_preview.clone().unwrap_or_else(|| self.cfg.order());
                    let mut tiles: Vec<(&'static str, Rect)> = Vec::new();
                    self.pin_rects.clear();
                    // Full width: a gap sized from last frame's right-side width pushes them to the edge
                    // (a right-to-left layout reported the whole free space as its width, which
                    // squeezed the app strip and piled the tiles up on the left).
                    if self.cfg.full_width && self.right_w_last > 0.0 {
                        ui.add_space((ui.available_width() - self.right_w_last - 2.0 * ui.spacing().item_spacing.x).max(0.0));
                    }
                    let x0 = ui.cursor().min.x;
                    if self.cfg.edit_auto_hide {
                        self.edit_divider(ui, theme, dock_x, ui.ctx().pointer_hover_pos().is_some());
                    } else {
                        ui.add_space(4.0);
                        ui.separator();
                        ui.add_space(4.0);
                        self.edit_button(ui, theme, dock_x);
                    }
                    // Live info grows in between the apps and the tiles.
                    if let Some((id, r)) = self.island.show(ui, self.cfg.tile_height) {
                        if id == "calendar" {
                            self.calendar = calendar::Calendar::new();
                        }
                        self.popups.toggle(id, dock_x + r.center().x);
                    }
                    // Tiles of a kind next to each other: one piece of glass behind them, no gaps.
                    // (Kind, its place under the tiles, the rect so far). Edit mode shows them apart.
                    let mut run: Option<(u8, egui::layers::ShapeIdx, Rect)> = None;
                    let sp = ui.spacing().item_spacing.x;
                    for id in &order {
                        let kind = if self.cfg.group_tiles && !self.editing { tile_group(id) } else { 0 };
                        let joins = kind != 0 && run.is_some_and(|g| g.0 == kind);
                        if joins {
                            ui.add_space(-sp);
                        }
                        let back = ui.painter().add(egui::Shape::Noop);
                        let Some(r) = self.widget_rect(ui, id, theme, dock_x, kind != 0) else {
                            if joins {
                                ui.add_space(sp);
                            }
                            continue;
                        };
                        tiles.push((id, r));
                        if kind == 0 {
                            run = None;
                            continue;
                        }
                        let seen = r.translate(Vec2::new(self.glide_offset(id), 0.0));
                        let (at, all) = run.filter(|_| joins).map_or((back, seen), |g| (g.1, g.2.union(seen)));
                        run = Some((kind, at, all));
                        let shape = if self.cfg.thick && self.cfg.liquid && !self.editing {
                            // Thick glass: no cards, a hairline before each group.
                            let x = (all.left() - sp / 2.0).round();
                            hairline(pos2(x, all.center().y), all.height() * 0.8, self.group_card.gamma_multiply(1.4))
                        } else {
                            egui::Shape::Vec(vec![egui::Shape::rect_filled(all, group_r, self.group_card), glass_edge(all, group_r)])
                        };
                        ui.painter().set(at, shape);
                    }
                    self.right_w_last = ui.cursor().min.x - x0;
                    if self.cfg.full_width {
                        right_w = Some(self.right_w_last);
                    }
                    if self.editing {
                        self.edit_overlay(ui, tiles, theme);
                    }
                    if std::mem::take(&mut self.tray.pins_changed) {
                        self.cfg.set_paths("tray.pins", &self.tray.pins);
                        self.cfg.save();
                    }

                })
                .response
                .rect
            })
            .inner;

        // Auto-hide: slide away after AUTOHIDE_DELAY without the mouse, never while a popup or the
        // search box is in use; the SLIVER left at the screen edge brings it back when hovered.
        let typing = ctx.memory(|m| m.focused().is_some()) && ctx.input(|i| i.viewport().focused == Some(true));
        // Taken every frame: a reveal asked for while the mouse was over the dock must not linger.
        let reveal = details::take_reveal();
        // Keyboard navigation (Win+T) and drags keep it shown too: the pointer may be away meanwhile.
        let busy = (self.kb.is_some() && details::nav_mode()) || self.drag.is_some() || self.edit_drag.is_some() || self.pin_drag.is_some();
        if !self.cfg.autohide || hover.is_some() || self.popups.open.is_some() || typing || reveal || busy {
            self.active_at = Instant::now();
        }
        let idle = self.active_at.elapsed();
        let autohide_delay = Duration::from_millis(self.cfg.autohide_delay as u64);
        if self.cfg.autohide && idle < autohide_delay {
            ctx.request_repaint_after(autohide_delay - idle);
        }
        let hidden = ctx.animate_bool_with_time_and_easing(
            egui::Id::new("autohide"),
            idle >= autohide_delay,
            0.2,
            egui::emath::easing::cubic_out,
        );

        // Fit the window to its content, centred on the primary monitor's work area at the chosen
        // edge. Placed in physical px and re-placed whenever the size, zoom / DPI (pixels per point),
        // work area, monitor or slide changes. ponytail: primary monitor only, see `all_monitors`.
        self.strip_natural = natural_w;
        self.strip_fixed = match right_w {
            // Full width: the right items sit apart from the strip; count start button, items, gaps.
            Some(r) => grow.icon + geometry::BUTTON_PAD + r + 3.0 * self.cfg.spacing + 8.0,
            None => content.width() - drawn_w + 8.0,
        };
        // Never wider than the work area: the strip scrolls instead.
        let width = if self.cfg.full_width { avail_w.floor() } else { (content.width() + 2.0 * pad_x).ceil().min(avail_w.floor()) };
        let size = Vec2::new(width, dock_h);
        let px = (size * ppp).round();
        let offset = if self.cfg.full_width { 0 } else { (self.cfg.offset_x * ppp).round() as i32 };
        let (x, y) = geometry::dock_pos(work, mon, (px.x as i32, px.y as i32), self.cfg.top(), gap, offset, hidden);
        // A display right past the edge: the hiding dock is cut off there instead of showing on it.
        if let Some(h) = self.hwnd {
            let screens: Vec<RECT> = if self.cfg.autohide { monitors().into_iter().map(|m| m.0).collect() } else { Vec::new() };
            let beyond = geometry::screen_beyond(mon, &screens, self.cfg.top(), x, x + px.x as i32);
            liquid::keep_on(h, beyond.then_some((mon.top, mon.bottom)));
        }
        if let Some(h) = self.hwnd {
            let on = self.cfg.shadow && hidden == 0.0 && !FS_HIDDEN.load(std::sync::atomic::Ordering::Relaxed);
            self.shadow.follow(h, on, radius.unwrap_or(8.0) * ppp, ppp);
        }
        let placed = [size.x, size.y, ppp, x as f32, y as f32];
        if placed != self.placed {
            self.placed = placed;
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(pos2(x as f32 / ppp, y as f32 / ppp)));
        }

        if let Some((text, x)) = self.tip.end(ctx, self.popups.open.is_some() || self.drag.is_some()) {
            details::show_tip(ctx, text, x, self.dock_rect, theme);
        }

        if self.cfg.media_float && self.cfg.widget_on("media") && !FS_HIDDEN.load(std::sync::atomic::Ordering::Relaxed) {
            self.media_float_window(ctx, theme);
        }

        // The player's own lyrics button was clicked.
        if self.media.lyrics != self.cfg.lyrics {
            self.cfg.lyrics = self.media.lyrics;
            self.cfg.save();
        }

        // ==== POPUPS (one match arm per popup id) ====
        let theme = popup_theme;
        if let Some(id) = self.popups.open {
            let (anchor, dock) = (self.popups.anchor_x, self.dock_rect);
            // Popup that takes this one's place.
            let mut next = None;
            let keep = match id {
                "media" => {
                    let mut detach = false;
                    let keep = popup::show(ctx, "media", anchor, dock, Vec2::new(520.0, self.media.height()), theme, |ui| {
                        self.media.popup(ui, theme);
                        detach = media_corner_button(ui, self.media.card_theme(theme), true);
                    });
                    if detach {
                        self.cfg.media_float = true;
                        self.cfg.save();
                    }
                    keep && !detach
                }
                "calendar" => popup::show(ctx, "calendar", anchor, dock, Vec2::new(306.0, 540.0), theme, |ui| {
                    self.calendar.popup(ui, theme);
                    self.timer.section(ui, theme);
                }),
                "weather" => popup::show(ctx, "weather", anchor, dock, Vec2::new(310.0, 330.0), theme, |ui| self.weather.popup(ui, theme)),
                "notifications" => {
                    let mut hit = None;
                    let keep = popup::show(ctx, "notifications", anchor, dock, Vec2::new(360.0, 530.0), theme, |ui| hit = self.notify.popup(ui, theme));
                    if let Some(n) = &hit {
                        self.open_notified(n);
                    }
                    keep && hit.is_none()
                }
                "layouts" => {
                    let mut stay = true;
                    let keep = popup::show(ctx, "layouts", anchor, dock, Vec2::new(300.0, 460.0), theme, |ui| stay = self.layouts.popup(ui, theme));
                    keep && stay
                }
                "sysmon" => popup::show(ctx, "sysmon", anchor, dock, Vec2::new(320.0, 620.0), theme, |ui| self.sysmon.popup(ui, theme)),
                "tray" => {
                    let keep = popup::show(ctx, "tray", anchor, dock, Vec2::new(340.0, 560.0), theme, |ui| self.tray.popup(ui, theme));
                    if std::mem::take(&mut self.tray.pins_changed) {
                        self.cfg.set_paths("tray.pins", &self.tray.pins);
                        self.cfg.set_paths("tray.order", &self.tray.order);
                        self.cfg.save();
                    }
                    keep
                }
                "dockmenu" => {
                    let mut act: Option<u8> = None;
                    let keep = popup::show(ctx, "dockmenu", anchor, dock, Vec2::new(250.0, 340.0), theme, |ui| {
                        // Seen on the dock while it moves, saved when let go.
                        ui.horizontal(|ui| {
                            ui.add_space(8.0);
                            ui.label(RichText::new(i18n::l("Saydamlık", "Transparency")).size(13.0).color(theme.fg.gamma_multiply(0.9)));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(8.0);
                                ui.label(RichText::new(i18n::pct(self.cfg.transparency)).size(12.0).color(theme.fg.gamma_multiply(0.6)));
                            });
                        });
                        let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.0), Sense::hover());
                        let mut v = self.cfg.transparency / 100.0;
                        // Only the liquid glass has it (`liquid` off: Windows' acrylic).
                        let s = quick::slider_at(ui, theme, r, ui.id().with("transparency"), &mut v, self.cfg.liquid);
                        if s.changed() {
                            self.cfg.transparency = (v * 100.0).round();
                            liquid::set_params(self.cfg.glass());
                            ctx.request_repaint();
                        }
                        if s.drag_stopped() || s.clicked() {
                            self.cfg.save();
                        }
                        ui.separator();
                        let rows: [(icons::Icon, &str, u8); 6] = [
                            (icons::Icon::Gear, i18n::l("LiqWin ayarları", "LiqWin settings"), 0),
                            (icons::Icon::Desktops, i18n::l("Pencere düzenleri…", "Window layouts…"), 5),
                            (icons::Icon::TaskView, i18n::l("Görev Yöneticisi", "Task Manager"), 1),
                            (icons::Icon::ChevronDown, i18n::l("Masaüstünü göster", "Show desktop"), 2),
                            (icons::Icon::Restart, i18n::l("Dock'u yeniden başlat", "Restart the dock"), 3),
                            (icons::Icon::Close, i18n::l("Dock'tan çık", "Exit the dock"), 4),
                        ];
                        for (icon, text, id) in rows {
                            if id == 3 {
                                ui.separator();
                            }
                            if icons::row(ui, theme, Some(icon), text, None, None).clicked() {
                                act = Some(id);
                            }
                        }
                    });
                    match act {
                        Some(0) => settings_app::launch(),
                        Some(1) => open("taskmgr.exe"),
                        Some(2) => show_desktop(),
                        Some(3) => restart_dock(ctx),
                        Some(4) => ctx.send_viewport_cmd(ViewportCommand::Close),
                        _ => {}
                    }
                    if act == Some(5) {
                        self.layouts.refresh();
                        next = Some("layouts");
                    }
                    keep && act.is_none()
                }
                "volume" => popup::show(ctx, "volume", anchor, dock, Vec2::new(360.0, 520.0), theme, |ui| self.quick.volume_popup(ui, theme)),
                "volosd" => {
                    let mut hovered = false;
                    let keep = popup::show(ctx, "volosd", anchor, dock, Vec2::new(360.0, 520.0), theme, |ui| {
                        hovered = ui.ctx().input(|i| i.pointer.hover_pos().is_some());
                        self.quick.volume_popup(ui, theme)
                    });
                    if hovered {
                        self.volosd_until = self.volosd_until.max(Instant::now() + Duration::from_secs(2));
                    }
                    keep && Instant::now() < self.volosd_until
                }
                "appmenu" => {
                    let mut act = None;
                    let keep = popup::show(ctx, "appmenu", anchor, dock, Vec2::new(280.0, 520.0), theme, |ui| {
                        // A long jump list or many windows: scroll, instead of cutting off "Close" and "End task".
                        popup::scroll(ui, 494.0, |ui| act = self.menu.as_mut().and_then(|m| app_menu(ui, m, &self.windows, theme)));
                    });
                    match act {
                        Some(a) => {
                            self.run_menu_action(ctx, a);
                            false
                        }
                        None => keep,
                    }
                }
                previews::ID => {
                    let size = self.previews.popup_size();
                    let mut act = None;
                    let keep = popup::show(ctx, previews::ID, anchor, dock, size, theme, |ui| {
                        act = self.previews.ui(ui, &self.windows, theme);
                    });
                    match act {
                        Some(previews::Action::Focus(h)) => {
                            shell::activate(h, false);
                            self.next_tick = Instant::now();
                            false
                        }
                        Some(previews::Action::Close(h)) => {
                            unsafe {
                                let _ = PostMessageW(Some(h), WM_CLOSE, windows::Win32::Foundation::WPARAM(0), LPARAM(0));
                            }
                            self.next_tick = Instant::now();
                            keep
                        }
                        None => keep,
                    }
                }
                "quick" => popup::show(ctx, "quick", anchor, dock, Vec2::new(360.0, 520.0), theme, |ui| self.quick.popup(ui, theme)),
                search::ID => {
                    let mut stay = true;
                    let keep = popup::show(ctx, search::ID, anchor, dock, Vec2::new(400.0, 480.0), theme, |ui| stay = self.search.popup(ui, theme));
                    keep && stay
                }
                "desktops" => {
                    let mut stay = true;
                    let keep = popup::show(ctx, "desktops", anchor, dock, Vec2::new(270.0, 470.0), theme, |ui| stay = self.desktops.popup(ui, theme));
                    keep && stay
                }
                "usb" => popup::show(ctx, "usb", anchor, dock, Vec2::new(330.0, 360.0), theme, |ui| self.usb.popup(ui, theme)),
                "recent" => {
                    let mut stay = true;
                    let keep = popup::show(ctx, "recent", anchor, dock, Vec2::new(360.0, 510.0), theme, |ui| stay = self.recent.popup(ui, theme));
                    keep && stay
                }
                "screentime" => popup::show(ctx, "screentime", anchor, dock, Vec2::new(320.0, 510.0), theme, |ui| self.screentime.popup(ui, theme)),
                "clipboard" => popup::show(ctx, "clipboard", anchor, dock, Vec2::new(360.0, 520.0), theme, |ui| self.clipboard.popup(ui, theme)),
                startmenu::ID => {
                    let mut stay = true;
                    let size = startmenu::StartMenu::size(ctx.pixels_per_point());
                    let keep = popup::show(ctx, startmenu::ID, anchor, dock, size, theme, |ui| {
                        self.startmenu.order = self.cfg.paths("start.order");
                        stay = self.startmenu.ui(ui, theme, size, &self.pinned, &self.start_menu, &self.windows, &mut self.search);
                        if std::mem::take(&mut self.startmenu.order_changed) {
                            self.cfg.set_paths("start.order", &self.startmenu.order);
                            self.cfg.save();
                        }
                    });
                    if !(keep && stay) {
                        // Closed by Esc / click outside / Win again: open fresh next time.
                        self.startmenu.closed();
                    }
                    keep && stay
                }
                // Right click on Start: what Windows' own menu there (Win+X) is used for. That one only
                // opens on a sent key, which anti-cheats drop.
                "startlinks" => {
                    use icons::Icon::*;
                    let terminal = std::env::var_os("LOCALAPPDATA").is_some_and(|d| Path::new(&d).join(r"Microsoft\WindowsApps\wt.exe").symlink_metadata().is_ok());
                    let rows: [Option<(icons::Icon, &str, &str)>; 13] = [
                        Some((File, i18n::l("Yüklü uygulamalar", "Installed apps"), "ms-settings:appsfeatures")),
                        Some((Usb, i18n::l("Aygıt Yöneticisi", "Device Manager"), "devmgmt.msc")),
                        Some((Net, i18n::l("Ağ bağlantıları", "Network connections"), "ms-settings:network")),
                        Some((Clipboard, i18n::l("Disk Yönetimi", "Disk Management"), "diskmgmt.msc")),
                        None,
                        Some((ChevronRight, i18n::l("Terminal", "Terminal"), if terminal { "wt.exe" } else { "powershell.exe" })),
                        Some((TaskView, i18n::l("Görev Yöneticisi", "Task Manager"), "taskmgr.exe")),
                        Some((Gear, i18n::l("Windows ayarları", "Windows settings"), "ms-settings:")),
                        Some((Folder, i18n::l("Dosya Gezgini", "File Explorer"), "explorer.exe")),
                        Some((Search, i18n::l("Çalıştır…", "Run…"), "run")),
                        None,
                        Some((Power, i18n::l("Kapat veya oturumu kapat…", "Shut down or sign out…"), "power")),
                        Some((ChevronDown, i18n::l("Masaüstünü göster", "Show desktop"), "desktop")),
                    ];
                    let mut act = None;
                    let keep = popup::show(ctx, "startlinks", anchor, dock, Vec2::new(290.0, 460.0), theme, |ui| {
                        for row in rows {
                            let Some((icon, text, what)) = row else {
                                ui.separator();
                                continue;
                            };
                            if icons::row(ui, theme, Some(icon), text, None, None).clicked() {
                                act = Some(what);
                            }
                        }
                    });
                    match act {
                        Some("run") => run_dialog(),
                        Some("desktop") => show_desktop(),
                        Some("power") => next = Some("power"),
                        Some(target) => open(target),
                        None => {}
                    }
                    keep && act.is_none()
                }
                "power" => {
                    let mut stay = true;
                    let keep = popup::show(ctx, "power", anchor, dock, Vec2::new(300.0, 290.0), theme, |ui| stay = self.power.popup(ui, theme));
                    keep && stay
                }
                _ => {
                    let _ = (anchor, dock, theme);
                    false
                }
            };
            if !keep {
                self.popups.close();
            }
            if next.is_some() {
                self.popups.open = next;
                ctx.request_repaint();
            }
        }
    }
}

/// wgpu (DirectX 12) by default: on some GPUs/drivers (seen on an RX 7700 XT whenever Wallpaper
/// Engine was not running) these popup-style OpenGL windows never presented a frame.
/// LGW_GLOW=1 switches back to OpenGL.
pub(crate) fn renderer() -> eframe::Renderer {
    if std::env::var_os("LGW_GLOW").is_some() { eframe::Renderer::Glow } else { eframe::Renderer::Wgpu }
}

/// Window options shared by the dock and the settings app. wgpu on DX12 only: the default also
/// creates a GL instance (the vendor's OpenGL driver, ~150 MB more); `WGPU_BACKEND` still overrides.
pub(crate) fn native_options(viewport: ViewportBuilder) -> eframe::NativeOptions {
    use eframe::egui_wgpu::{wgpu, WgpuSetup, WgpuSetupCreateNew};
    let mut setup = WgpuSetupCreateNew::default();
    setup.instance_descriptor.backends = wgpu::Backends::from_env().unwrap_or(wgpu::Backends::DX12);
    // Small GPU heaps: wgpu's default pre-reserves large blocks for a game-sized app. One frame in
    // flight: fewer swapchain buffers, and the dock draws far less than a frame's worth of work.
    let descriptor = setup.device_descriptor.clone();
    setup.device_descriptor = std::sync::Arc::new(move |adapter| wgpu::DeviceDescriptor { memory_hints: wgpu::MemoryHints::MemoryUsage, ..descriptor(adapter) });
    let wgpu_options = eframe::egui_wgpu::WgpuConfiguration { wgpu_setup: WgpuSetup::CreateNew(setup), desired_maximum_frame_latency: Some(1), ..Default::default() };
    eframe::NativeOptions { viewport, renderer: renderer(), wgpu_options, ..Default::default() }
}

/// Small always-on log of starts, exits and crashes (%TEMP%\LiqWin.log, trimmed at 64 KB).
pub(crate) fn life_log(msg: &str) {
    use std::io::Write;
    let p = std::env::temp_dir().join("LiqWin.log");
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > 64 * 1024) {
        let _ = std::fs::remove_file(&p);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let st = unsafe { GetLocalTime() };
        let _ = writeln!(f, "{:02}.{:02} {:02}:{:02}:{:02} [{}] {msg}", st.wDay, st.wMonth, st.wHour, st.wMinute, st.wSecond, std::process::id());
    }
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(elevate::OPEN_FLAG) {
        elevate::run_open(&args[2..]);
        return Ok(());
    }
    if args.get(1).map(String::as_str) == Some(elevate::MENU_FLAG) {
        ctxmenu::run_helper(&args[2..]);
        return Ok(());
    }
    life_log(&format!("start {:?}", &args[1..]));
    if args.get(1).map(String::as_str) == Some(elevate::AUTOSTART_FLAG) {
        std::process::exit(!set_autostart(args.get(2).is_some_and(|a| a == "1")) as i32);
    }
    if args.get(1).map(String::as_str) == Some(shell::GUARDIAN_FLAG) {
        if let Some(pid) = args.get(2).and_then(|p| p.parse().ok()) {
            shell::run_guardian(pid);
        }
        return Ok(());
    }
    if args.get(1).map(String::as_str) == Some(RESTART_FLAG) {
        if let Some(pid) = args.get(2).and_then(|p| p.parse::<u32>().ok()) {
            use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
            unsafe {
                if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                    let _ = WaitForSingleObject(h, 10_000);
                    let _ = windows::Win32::Foundation::CloseHandle(h);
                }
            }
        }
    }
    if args.get(1).map(String::as_str) == Some(shell::REPAIR_FLAG) {
        shell::run_login_repair();
        return Ok(());
    }
    if args.get(1).map(String::as_str) == Some(settings_app::SETTINGS_FLAG) {
        return settings_app::run();
    }
    if elevate::hand_over() {
        life_log("handed over to an elevated dock");
        return Ok(());
    }
    if !settings_app::single_instance(w!("Local\\LiqWin.Dock")) {
        life_log("another dock is running");
        // Opened by hand (shortcut, Start) while the dock already runs: show the settings
        // instead of quietly doing nothing. Restarts and autostart pass flags and stay quiet.
        if args.len() == 1 {
            return settings_app::run();
        }
        return Ok(());
    }
    // A previous crash may have left the taskbar hidden.
    // After "Restart the dock" the taskbar is still hidden: adopt that state instead of repairing.
    if !(args.get(1).map(String::as_str) == Some(RESTART_FLAG) && shell::adopt_persisted()) {
        shell::repair_from_persisted();
    }
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        life_log(&format!("panic in {:?}: {info}", std::thread::current().name()));
        // Only a crash of the UI thread ends the dock; a worker thread crash must not show the taskbar.
        if std::thread::current().name() == Some("main") {
            shell::restore_taskbar();
        }
        default_hook(info);
    }));
    shell::spawn_guardian();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let viewport = ViewportBuilder::default()
        .with_title("LiqWin")
        .with_inner_size([1400.0, DOCK_H])
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top()
        .with_taskbar(false)
        .with_resizable(false);
    let res = eframe::run_native(
        "LiqWin",
        native_options(viewport),
        Box::new(|cc| Ok(Box::new(Dock::new(cc)))),
    );
    life_log(&format!("exit {res:?}"));
    // Right after sign-in the GPU / DWM may not be ready yet: try again a few times, OpenGL last.
    let tries: u32 = std::env::var("LGW_RETRY").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    if res.is_err() && tries < 3 {
        std::thread::sleep(Duration::from_secs(3));
        if let Ok(exe) = std::env::current_exe() {
            let mut cmd = std::process::Command::new(exe);
            cmd.arg(RESTART_FLAG).arg(std::process::id().to_string()).env("LGW_RETRY", (tries + 1).to_string());
            if tries == 2 {
                cmd.env("LGW_GLOW", "1");
            }
            let _ = cmd.spawn();
        }
    }
    if res.is_err() && tries >= 3 {
        // The GPU did not come back (driver reset): exit as a crash, the guardian tries again later.
        std::process::exit(101);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dock itself on the real desktop with the settings of `LGW_CONFIG`, to take pictures of:
    /// `LGW_SECS` long, with made-up contents; from second 5 a drawn pointer passes over the apps, or
    /// clicks the tiles at `LGW_CLICKS` (x, x, …) from second 1 on, `CLICK_S` seconds each. Those
    /// settings must leave the taskbar, tray and Windows key alone (`hide_taskbar=0`, `own_tray=0`,
    /// `win_key=windows`): another dock may be running.
    #[test]
    #[ignore = "draws on the real desktop"]
    fn run_dock() {
        const CLICK_S: f32 = 2.4;
        struct Shown(Dock, Instant, bool, Vec<f32>, bool);
        impl Shown {
            /// Which click it is and the time since the pointer set off for it.
            fn click(&self) -> Option<(usize, f32)> {
                let t = self.1.elapsed().as_secs_f32() - 1.0;
                (t >= 0.0 && !self.3.is_empty()).then(|| (((t / CLICK_S) as usize).min(self.3.len() - 1), t)).map(|(i, t)| (i, t - i as f32 * CLICK_S))
            }
            fn pointer(&self) -> Option<egui::Pos2> {
                if let Some((i, t)) = self.click() {
                    let from = if i == 0 { self.3[0] - 120.0 } else { self.3[i - 1] };
                    let k = (t / 0.45).min(1.0);
                    return Some(pos2(egui::lerp(from..=self.3[i], k * k * (3.0 - 2.0 * k)), self.0.dock_rect.height() * 0.55));
                }
                if !self.3.is_empty() {
                    return None;
                }
                let t = self.1.elapsed().as_secs_f32() - 5.0;
                let (first, last) = (self.0.slots.first()?.2, self.0.slots.last()?.2);
                let k = ((t - 0.3) / 3.4).clamp(0.0, 1.0);
                let x = egui::lerp(first.left() - 60.0..=last.right() + 260.0, k * k * (3.0 - 2.0 * k));
                (0.0..4.0).contains(&t).then(|| pos2(x, first.center().y))
            }
        }
        impl eframe::App for Shown {
            fn clear_color(&self, v: &egui::Visuals) -> [f32; 4] {
                self.0.clear_color(v)
            }
            fn raw_input_hook(&mut self, _: &egui::Context, raw: &mut egui::RawInput) {
                raw.events.push(self.pointer().map_or(egui::Event::PointerGone, egui::Event::PointerMoved));
                let down = self.click().is_some_and(|(_, t)| (0.5..0.6).contains(&t));
                if let (true, Some(pos)) = (down != self.4, self.pointer()) {
                    self.4 = down;
                    raw.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: down, modifiers: Default::default() });
                }
            }
            fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
                self.0.update(ctx, frame);
                // The clock starts with the dock's picture there; says so to who takes the pictures.
                if !self.2 {
                    (self.1, self.2) = (Instant::now(), !self.0.sticker.loading());
                    if self.2 {
                        println!("ready");
                    }
                }
                if let Some(at) = self.pointer() {
                    settings_app::pointer_arrow(&ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("arrow"))), at);
                }
                ctx.request_repaint();
                // Not through `on_exit`: that shows the taskbar again.
                if self.1.elapsed().as_secs_f32() > std::env::var("LGW_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(5.0) {
                    std::process::exit(0);
                }
            }
        }
        let c = Config::load();
        assert!(!c.hide_taskbar && !c.own_tray && !c.takes_win_key() && !c.animations, "settings of a dock that keeps to itself");
        let viewport = ViewportBuilder::default().with_title("LiqWin").with_inner_size([1400.0, DOCK_H]).with_decorations(false).with_transparent(true).with_always_on_top().with_taskbar(false).with_resizable(false);
        let mut options = native_options(viewport);
        options.event_loop_builder = Some(Box::new(|b| {
            winit::platform::windows::EventLoopBuilderExtWindows::with_any_thread(b, true);
        }));
        eframe::run_native("LiqWin", options, Box::new(|cc| {
            let mut dock = Dock::new(cc);
            popup::SAMPLE.store(true, std::sync::atomic::Ordering::Relaxed);
            (dock.media, dock.quick, dock.tray, dock.notify, dock.sysmon) = (media::Media::sample(), quick::Quick::sample(), tray::Tray::sample(), notify::Notify::sample(), sysmon::SysMon::sample());
            let clicks = std::env::var("LGW_CLICKS").map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect()).unwrap_or_default();
            Ok(Box::new(Shown(dock, Instant::now(), false, clicks, false)))
        })).unwrap();
    }

    #[test]
    fn autostart_command_matches_this_exe() {
        // schtasks prints "ş" in the console code page: lossy-decoded it is U+FFFD.
        assert!(same_exe(r"C:\Users\Barış\Dock.exe", "c:\\users\\bar\u{fffd}\u{fffd}\\dock.EXE"));
        assert!(same_exe(r"C:\Users\Ali\Dock.exe", r"c:\users\ali\DOCK.exe") && !same_exe(r"C:\A\Dock.exe", r"C:\B\Dock.exe"));
    }

    #[test]
    fn a_new_icon_grows_past_its_size_and_settles() {
        assert!(pop_in(0.0).abs() < 1e-4 && pop_in(1.0) == 1.0 && pop_in(0.7) > 1.02);
    }

    #[test]
    fn edit_mode_moves_a_tile_and_keeps_hidden_ones() {
        let order = ["search", "media", "usb", "cpu", "clock"];
        // "usb" is hidden (not shown); drag "clock" before "media".
        assert_eq!(move_tile(&order, "clock", &["search", "media", "cpu"], 1), ["search", "clock", "media", "usb", "cpu"]);
        // Drag "search" past the last shown tile.
        assert_eq!(move_tile(&order, "search", &["media", "cpu", "clock"], 3), ["media", "usb", "cpu", "clock", "search"]);
        // Dropped where it was: unchanged.
        assert_eq!(move_tile(&order, "media", &["search", "cpu", "clock"], 1), ["search", "media", "usb", "cpu", "clock"]);
    }

    #[test]
    fn dropped_apps_are_pinned_beside_the_icons() {
        let s = [(0.0, 40.0), (44.0, 84.0), (88.0, 128.0)]; // two pins and a running app
        assert_eq!((pin_spot(&s, 2, 20.0), pin_spot(&s, 2, 110.0)), (None, None)); // on an icon
        assert_eq!((pin_spot(&s, 2, 2.0), pin_spot(&s, 2, 42.0), pin_spot(&s, 2, 300.0)), (Some(0), Some(1), Some(2)));
        assert_eq!(pin_spot(&[], 0, 5.0), Some(0));
        assert!(same_pin(r"C:\Desktop\Steam.lnk", r"C:\Start Menu\steam.LNK") && !same_pin(r"C:\a\x.exe", r"C:\b\x.exe") && !same_pin(r"C:\a\x.lnk", r"C:\a\x.exe"));
    }

    #[test]
    fn pin_order_found_at_any_alignment() {
        let mut blob = vec![7u8];
        blob.extend("Firefox.lnk".encode_utf16().flat_map(|u| u.to_le_bytes()));
        blob.extend("x".encode_utf16().flat_map(|u| u.to_le_bytes()));
        blob.extend("Google Chrome.lnk".encode_utf16().flat_map(|u| u.to_le_bytes()));
        assert_eq!(utf16_find(&blob, "firefox.lnk"), Some(1));
        assert!(utf16_find(&blob, "Google Chrome.lnk") > utf16_find(&blob, "Firefox.lnk"));
        assert_eq!(utf16_find(&blob, "Steam.lnk"), None);
    }

    #[test]
    fn failed_icons_are_retried_late_not_every_tick() {
        assert!(!icon_stale(true, Duration::from_secs(60)));
        assert!(!icon_stale(false, Duration::from_secs(1)));
        assert!(icon_stale(false, ICON_RETRY));
    }

    #[test]
    fn strip_scrolls_only_when_it_does_not_fit() {
        assert_eq!(strip_limit(1000.0, 400.0, 500.0), None);
        assert_eq!(strip_limit(1000.0, 400.0, 600.0), None); // exactly full
        assert_eq!(strip_limit(1000.0, 400.0, 700.0), Some(600.0));
        // Hopelessly narrow: still a usable strip.
        assert_eq!(strip_limit(300.0, 400.0, 700.0), Some(60.0));
    }

    #[test]
    fn initial_bar_matches_default_settings() {
        let c = Config::parse("");
        assert_eq!(geometry::dock_height(c.icon_size, c.tile_height, c.padding, c.magnify_amount), DOCK_H);
    }
}

#[cfg(test)]
mod spring_tests {
    use super::*;

    #[test]
    fn spring_fires_once_after_resting_on_one_target() {
        let (mut s, t0) = (None, Instant::now());
        assert!(!spring_fires(&mut s, Some(1), t0));
        assert!(!spring_fires(&mut s, Some(1), t0 + Duration::from_millis(200)));
        assert!(!spring_fires(&mut s, Some(2), t0 + Duration::from_millis(700))); // moved on: restart
        assert!(spring_fires(&mut s, Some(2), t0 + Duration::from_millis(1300)));
        assert!(!spring_fires(&mut s, Some(2), t0 + Duration::from_millis(2000))); // only once
        assert!(!spring_fires(&mut s, None, t0 + Duration::from_millis(2100)) && s.is_none());
    }
}
