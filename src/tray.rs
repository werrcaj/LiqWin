//! The dock's stand-in for the hidden taskbar's notification area: background apps' tray icons
//! behind a "^" chevron, and the keyboard-layout indicator.
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.
//!
//! Windows 11 has no public list of live tray icons. Like WinGlass we read the history Windows
//! keeps under `HKCU\Control Panel\NotifyIconSettings` and keep the entries whose executable is
//! running. Clicks act on the app itself (its main window, else a relaunch, which surfaces
//! single-instance tray apps), never on the shell: an icon's own callback message is only known
//! to Explorer.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, pos2, Align2, Color32, FontId, Rect, Sense, Stroke, TextureHandle, TextureOptions, Vec2};
use windows::core::{BOOL, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Globalization::{GetLocaleInfoW, LOCALE_SISO639LANGNAME2};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_ROUTINE_FLAGS,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    keybd_event, GetKeyboardLayout, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VK_LWIN, VK_SPACE,
};
use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::popup::Theme;

// ---------------------------------------------------------------- shared helpers (also used by quick.rs)

type Job<T> = Box<dyn FnOnce() -> T + Send>;

/// Last result of a job run on a worker thread, so slow Win32 calls never block the UI.
/// One job at a time; the UI keeps showing the previous result meanwhile. The worker is one
/// persistent thread per `Bg` (started on the first job, ends when the `Bg` is dropped) fed by a
/// channel, instead of a new thread per job. A panicking job is caught: `busy` is always reset.
pub(crate) struct Bg<T> {
    slot: Arc<Mutex<Option<T>>>,
    busy: Arc<AtomicBool>,
    tx: Mutex<Option<std::sync::mpsc::Sender<Job<T>>>>,
}

impl<T: Send + 'static> Bg<T> {
    pub(crate) fn new() -> Self {
        Self { slot: Arc::default(), busy: Arc::default(), tx: Mutex::new(None) }
    }

    /// Start `f` unless the previous job is still running.
    pub(crate) fn run(&self, f: impl FnOnce() -> T + Send + 'static) {
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let mut tx = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        let mut job: Job<T> = Box::new(f);
        if let Some(t) = tx.as_ref() {
            match t.send(job) {
                Ok(()) => return,
                Err(e) => job = e.0, // worker gone: start a new one below
            }
        }
        let (t, rx) = std::sync::mpsc::channel::<Job<T>>();
        let (slot, busy) = (self.slot.clone(), self.busy.clone());
        let spawned = std::thread::Builder::new().name("glass-bg".into()).spawn(move || {
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            while let Ok(job) = rx.recv() {
                if let Ok(v) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)) {
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
                }
                busy.store(false, Ordering::SeqCst);
            }
            if com {
                unsafe { CoUninitialize() };
            }
        });
        match spawned {
            Ok(_) => {
                let _ = t.send(job);
                *tx = Some(t);
            }
            Err(_) => self.busy.store(false, Ordering::SeqCst),
        }
    }

    pub(crate) fn take(&self) -> Option<T> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// Fire-and-forget worker thread with COM (MTA) initialised; a panic in `f` ends only that thread's job.
pub(crate) fn spawn(f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name("glass-job".into()).spawn(move || {
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        if com {
            unsafe { CoUninitialize() };
        }
    });
}

pub(crate) fn from_wide(s: &[u16]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

pub(crate) fn image_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// An exe's shell icon as a texture, loaded once per exe.
pub(crate) fn icon_for<'a>(
    cache: &'a mut HashMap<String, Option<TextureHandle>>,
    ctx: &egui::Context,
    exe: &str,
) -> Option<&'a TextureHandle> {
    let key = exe.to_lowercase();
    cache
        .entry(key.clone())
        .or_insert_with(|| crate::icon_rgba(Path::new(exe)).map(|img| ctx.load_texture(key, img, TextureOptions::LINEAR)))
        .as_ref()
}

/// A dock-height (44 pt) tile with a centred glyph; the caller paints extra on `rect` if needed.
pub(crate) fn glyph_tile(ui: &mut egui::Ui, theme: Theme, w: f32, text: &str) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, crate::icons::tile_h()), Sense::click());
    let fill = if resp.hovered() { theme.card.gamma_multiply(1.8) } else { theme.card };
    ui.painter().rect_filled(r, 8, fill);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, text, FontId::proportional(16.0), theme.fg);
    resp
}

fn win_combo(vk: u8) {
    unsafe {
        keybd_event(VK_LWIN.0 as u8, 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(vk, 0, KEYBD_EVENT_FLAGS(0), 0);
        keybd_event(vk, 0, KEYEVENTF_KEYUP, 0);
        keybd_event(VK_LWIN.0 as u8, 0, KEYEVENTF_KEYUP, 0);
    }
}

// ---------------------------------------------------------------- tray entries (registry + processes)

#[derive(Clone)]
pub struct TrayApp {
    pub name: String,
    pub exe: String,
    pids: Vec<u32>,
    /// Shown on the taskbar itself (not in the overflow) in Windows' settings.
    promoted: bool,
}

/// `{GUID}\rest` -> (GUID, rest). Plain paths -> None.
fn split_known_folder(path: &str) -> Option<(GUID, &str)> {
    let rest = path.strip_prefix('{')?;
    let end = rest.find('}')?;
    let hex: String = rest[..end].chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 {
        return None;
    }
    let value = u128::from_str_radix(&hex, 16).ok()?;
    Some((GUID::from_u128(value), rest[end + 1..].trim_start_matches('\\')))
}

fn expand_known_folder(path: &str) -> String {
    let Some((guid, rest)) = split_known_folder(path) else { return path.to_string() };
    unsafe {
        match SHGetKnownFolderPath(&guid, KF_FLAG_DEFAULT, None) {
            Ok(p) => {
                let base = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                Path::new(&base).join(rest).to_string_lossy().into_owned()
            }
            Err(_) => path.to_string(),
        }
    }
}

/// First line, without the bidi / zero-width marks shells put in tooltips.
fn clean_name(s: &str) -> String {
    s.lines()
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !matches!(*c as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFEFF))
        .collect::<String>()
        .trim()
        .to_string()
}

/// A short tooltip is the app's name; a sentence is a status, so fall back to the file stem.
fn display_name(exe: &str, tooltip: &str) -> String {
    let t = clean_name(tooltip);
    if !t.is_empty() && t.chars().count() <= 32 {
        return t;
    }
    Path::new(exe).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// System-owned entries (Explorer, the Windows Update flyout host…) are not apps.
fn is_shell_owned(exe_lower: &str) -> bool {
    exe_lower.ends_with("\\explorer.exe") || exe_lower.ends_with("\\monotificationux.exe") || exe_lower.ends_with("\\rundll32.exe")
}

fn reg_value(key: HKEY, sub: &str, name: &str, flags: REG_ROUTINE_FLAGS) -> Option<Vec<u8>> {
    let (wsub, wname) = (crate::wide(sub), crate::wide(name));
    unsafe {
        let mut size = 0u32;
        RegGetValueW(key, PCWSTR(wsub.as_ptr()), PCWSTR(wname.as_ptr()), flags, None, None, Some(&mut size)).ok().ok()?;
        let mut buf = vec![0u8; size as usize];
        RegGetValueW(key, PCWSTR(wsub.as_ptr()), PCWSTR(wname.as_ptr()), flags, None, Some(buf.as_mut_ptr() as _), Some(&mut size))
            .ok()
            .ok()?;
        buf.truncate(size as usize);
        Some(buf)
    }
}

pub(crate) fn reg_string(key: HKEY, sub: &str, name: &str) -> Option<String> {
    let bytes = reg_value(key, sub, name, RRF_RT_REG_SZ)?;
    let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(from_wide(&units))
}

/// (exe, initial tooltip, promoted) of every app that ever showed a tray icon (Windows 11).
fn notify_settings() -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    let wkey = crate::wide(r"Control Panel\NotifyIconSettings");
    let mut key = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(wkey.as_ptr()), None, KEY_READ, &mut key) }.is_err() {
        return out;
    }
    for index in 0.. {
        let mut name = [0u16; 128];
        let mut len = name.len() as u32;
        if unsafe { RegEnumKeyExW(key, index, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) }.is_err() {
            break;
        }
        let id = from_wide(&name[..len as usize]);
        let Some(exe) = reg_string(key, &id, "ExecutablePath") else { continue };
        let promoted = reg_value(key, &id, "IsPromoted", RRF_RT_REG_DWORD).is_some_and(|b| b.first().copied().unwrap_or(0) != 0);
        let tooltip = reg_string(key, &id, "InitialTooltip").unwrap_or_default();
        out.push((expand_known_folder(&exe), tooltip, promoted));
    }
    unsafe {
        let _ = RegCloseKey(key);
    }
    out
}

/// (pid, lower-case image path) of running processes whose file name is in `names` (lower-case).
fn processes_named(names: &HashSet<String>) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            if names.contains(&from_wide(&e.szExeFile).to_lowercase()) {
                if let Some(p) = image_path(e.th32ProcessID) {
                    out.push((e.th32ProcessID, p.to_lowercase()));
                }
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

fn file_name_lower(path: &str) -> String {
    Path::new(path).file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Running apps that have a tray icon: taskbar-promoted ones first, then by name.
fn list() -> Vec<TrayApp> {
    let entries = notify_settings();
    let names: HashSet<String> = entries.iter().map(|(exe, _, _)| file_name_lower(exe)).collect();
    let procs = processes_named(&names);
    let own = std::env::current_exe().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut seen = HashSet::new();
    let mut out: Vec<TrayApp> = entries
        .into_iter()
        .filter_map(|(exe, tooltip, promoted)| {
            let lower = exe.to_lowercase();
            if is_shell_owned(&lower) || lower == own || !seen.insert(lower.clone()) {
                return None;
            }
            let pids: Vec<u32> = procs.iter().filter(|(_, p)| *p == lower).map(|(pid, _)| *pid).collect();
            (!pids.is_empty()).then(|| TrayApp { name: display_name(&exe, &tooltip), exe, pids, promoted })
        })
        .collect();
    out.sort_by(|a, b| b.promoted.cmp(&a.promoted).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

// ---------------------------------------------------------------- acting on an app's windows

struct ProcWindow {
    hwnd: HWND,
    visible: bool,
    /// Unowned (by a visible window), not a tool window, titled: "the app's window".
    main_like: bool,
    /// A hidden window must look like a real frame (captioned, not tiny) to be shown.
    framed: bool,
    area: i64,
}

fn windows_of(pids: &[u32]) -> Vec<ProcWindow> {
    struct Ctx<'a> {
        pids: &'a [u32],
        out: Vec<ProcWindow>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lp.0 as *mut Ctx) };
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if ctx.pids.contains(&pid) {
                let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
                let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid() && IsWindowVisible(o).as_bool());
                let mut r = RECT::default();
                let _ = GetWindowRect(hwnd, &mut r);
                let area = i64::from(r.right - r.left) * i64::from(r.bottom - r.top);
                ctx.out.push(ProcWindow {
                    hwnd,
                    visible: IsWindowVisible(hwnd).as_bool(),
                    main_like: !owned && ex & WS_EX_TOOLWINDOW.0 == 0 && GetWindowTextLengthW(hwnd) > 0,
                    framed: style & WS_CAPTION.0 == WS_CAPTION.0 && area >= 200 * 120,
                    area,
                });
            }
        }
        BOOL(1)
    }
    let mut ctx = Ctx { pids, out: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.out
}

/// Largest main-like window, visible ones only or hidden (framed) ones only.
fn main_window(wins: &[ProcWindow], visible: bool) -> Option<HWND> {
    wins.iter()
        .filter(|w| w.main_like && w.visible == visible && (visible || w.framed))
        .max_by_key(|w| w.area)
        .map(|w| w.hwnd)
}

/// Left click: the app's window to the front; else relaunch the exe (single-instance tray apps
/// show their window); else show its hidden main window.
fn open_app(app: &TrayApp) {
    let wins = windows_of(&app.pids);
    if let Some(h) = main_window(&wins, true) {
        crate::shell::activate(h, false);
        return;
    }
    // Packaged apps (WindowsApps) cannot be started from their image path.
    if !app.exe.to_lowercase().contains("\\windowsapps\\") && Path::new(&app.exe).is_file() {
        crate::open(&app.exe);
        return;
    }
    if let Some(h) = main_window(&wins, false) {
        unsafe {
            let _ = ShowWindow(h, SW_SHOW);
        }
        crate::shell::activate(h, false);
    }
}

/// Quit: ask politely with WM_CLOSE to every window of the app. Never `TerminateProcess` (unsaved
/// data, a "save changes?" prompt, or a service that must clean up); an app that ignores the request
/// stays running and keeps its tray icon.
fn quit_app(app: &TrayApp) {
    for w in windows_of(&app.pids) {
        unsafe {
            let _ = PostMessageW(Some(w.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

// ---------------------------------------------------------------- keyboard layout

/// ISO 639-2 code of the foreground window's input language, e.g. "TUR", "ENG".
fn layout_code() -> String {
    unsafe {
        let fg = GetForegroundWindow();
        let tid = if fg.is_invalid() { 0 } else { GetWindowThreadProcessId(fg, None) };
        let langid = GetKeyboardLayout(tid).0 as usize as u32 & 0xFFFF;
        let mut buf = [0u16; 9];
        let n = GetLocaleInfoW(langid, LOCALE_SISO639LANGNAME2, Some(&mut buf));
        from_wide(&buf[..n.max(0) as usize]).to_uppercase()
    }
}

// ---------------------------------------------------------------- state + UI

pub struct Tray {
    /// Textures of live notification-area icons: id -> (gen, texture).
    live_tex: HashMap<u64, (u64, TextureHandle)>,
    apps: Vec<TrayApp>,
    job: Bg<Vec<TrayApp>>,
    ticks: u32,
    icons: HashMap<String, Option<TextureHandle>>,
    /// Exe whose action row (right click) is shown.
    menu: Option<String>,
    lang: String,
    /// Keys (`TrayIcon::key`) of icons pinned to the dock, in order (config `tray.pins`).
    pub pins: Vec<String>,
    /// Set when the user pinned / unpinned, or moved an app: the dock saves `pins` and `order`.
    pub pins_changed: bool,
    /// Apps asked to re-add a missing tray icon: exe -> (times, last time, its pids then).
    nudged: HashMap<String, (u8, std::time::Instant, Vec<u32>)>,
    /// Last time the popup was drawn (it is open while this is recent).
    seen: Option<std::time::Instant>,
    /// Order the user gave the popup's apps by dragging (`cell_keys`, config `tray.order`).
    pub order: Vec<String>,
    /// App held or dragged in the popup, and where in its cell the pointer holds it.
    drag: Option<(String, Vec2)>,
}

impl Tray {
    pub fn new() -> Self {
        let job = Bg::new();
        job.run(list);
        Self { live_tex: HashMap::new(), apps: Vec::new(), job, ticks: 0, icons: HashMap::new(), menu: None, lang: layout_code(), pins: Vec::new(), pins_changed: false, nudged: HashMap::new(), seen: None, order: Vec::new(), drag: None }
    }

    /// Running apps Windows knows a tray icon of, but missing from ours (or known without a
    /// callback): ask them to add it again (at most 3 times, 20 s apart; an app may simply have
    /// hidden its icon). The count starts over once the icon came, or the app restarted (new pids).
    fn nudge_missing(&mut self, apps: &[TrayApp]) {
        if !crate::systray::running() {
            return;
        }
        let live: HashSet<String> = crate::systray::icons().iter().filter(|i| i.clickable()).map(|i| i.exe().to_string()).collect();
        self.nudged.retain(|exe, _| !live.contains(exe));
        for app in apps {
            let name = file_name_lower(&app.exe);
            if live.contains(&name) {
                continue;
            }
            let long_ago = std::time::Instant::now() - std::time::Duration::from_secs(60);
            let (n, at, pids) = self.nudged.entry(name).or_insert((0, long_ago, app.pids.clone()));
            if *pids != app.pids {
                (*n, *at, *pids) = (0, long_ago, app.pids.clone());
            }
            if *n < 3 && at.elapsed() > std::time::Duration::from_secs(20) {
                (*n, *at) = (*n + 1, std::time::Instant::now());
                let pids = app.pids.clone();
                spawn(move || crate::systray::nudge(&windows_of(&pids).iter().map(|w| w.hwnd).collect::<Vec<_>>()));
            }
        }
    }

    fn toggle_pin(&mut self, key: String) {
        match self.pins.iter().position(|k| *k == key) {
            Some(i) => {
                self.pins.remove(i);
            }
            None => self.pins.push(key),
        }
        self.pins_changed = true;
    }

    /// The exe's own icon, sharp at the popup's size: apps give the tray one of 16 px. None when the
    /// exe has none.
    fn big_icon(&mut self, ctx: &egui::Context, exe: &str) -> Option<TextureHandle> {
        let key = format!("big:{}", exe.to_lowercase());
        let make = || {
            let img = crate::apps::dock_icon(crate::file_icon(exe, 0)?, ctx.pixels_per_point());
            Some(ctx.load_texture(key.clone(), img, TextureOptions::LINEAR))
        };
        self.icons.entry(key.clone()).or_insert_with(make).clone()
    }

    /// Texture of a live icon, refreshed when its image changes.
    fn live_texture(&mut self, ctx: &egui::Context, ic: &crate::systray::TrayIcon) -> Option<TextureHandle> {
        if self.live_tex.get(&ic.id).is_none_or(|t| t.0 != ic.gen) {
            if let Some(img) = &ic.image {
                let tex = ctx.load_texture(format!("tray-{}", ic.id), img.clone(), egui::TextureOptions::LINEAR);
                self.live_tex.insert(ic.id, (ic.gen, tex));
            }
        }
        self.live_tex.get(&ic.id).map(|t| t.1.clone())
    }

    /// One tray icon pinned to the dock, as on the Windows taskbar: clicks reach the app (left opens
    /// it, right shows its own menu).
    pub fn pin_tile(&mut self, ui: &mut egui::Ui, theme: Theme, ic: &crate::systray::TrayIcon) -> egui::Response {
        let resp = glyph_tile(ui, theme, 30.0, "");
        match self.live_texture(ui.ctx(), ic) {
            Some(tex) => {
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                ui.painter().image(tex.id(), Rect::from_center_size(resp.rect.center(), Vec2::splat(18.0)), uv, Color32::WHITE);
            }
            None => {
                let letter = ic.tip.chars().next().unwrap_or('?').to_string();
                ui.painter().text(resp.rect.center(), Align2::CENTER_CENTER, letter, FontId::proportional(14.0), theme.fg);
            }
        }
        let origin = ui.ctx().input(|i| i.viewport().outer_rect).map_or(pos2(0.0, 0.0), |r| r.min);
        let at = (origin + resp.rect.center().to_vec2()) * ui.ctx().pixels_per_point();
        let (x, y) = (at.x as i32, at.y as i32);
        if resp.double_clicked() {
            crate::systray::click(ic.id, crate::systray::Click::Double, x, y);
        } else if resp.clicked() {
            crate::systray::click(ic.id, crate::systray::Click::Left, x, y);
        } else if resp.secondary_clicked() {
            crate::systray::click(ic.id, crate::systray::Click::Right, x, y);
        }
        resp
    }

    /// Take a tray icon off the dock (edit mode's − badge).
    pub fn unpin(&mut self, key: &str) {
        self.pins.retain(|k| k != key);
        self.pins_changed = true;
    }

    /// Made-up background apps (with programs every Windows has).
    #[cfg(test)]
    pub fn sample() -> Self {
        let app = |name: &str, exe: &str| TrayApp { name: name.into(), exe: format!(r"C:\Windows\System32\{exe}"), pids: Vec::new(), promoted: false };
        let mut t = Self::new();
        t.apps = vec![app("Security", "SecurityHealthSystray.exe"), app("Task Manager", "Taskmgr.exe"), app("Remote Desktop", "mstsc.exe"), app("Magnifier", "Magnify.exe"), app("Characters", "charmap.exe"), app("Keyboard", "osk.exe")];
        t
    }

    pub fn tick(&mut self) {
        #[cfg(test)]
        if crate::popup::SAMPLE.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        if let Some(apps) = self.job.take() {
            self.nudge_missing(&apps);
            self.apps = apps;
        }
        self.ticks += 1;
        // Process snapshot + registry: every 3 s while the popup is open, every 15 s otherwise
        // (the popup lists right away when it opens).
        let open = self.seen.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(2));
        if self.ticks % if open { 3 } else { 15 } == 0 {
            self.job.run(list);
        }
        self.lang = layout_code();
    }

    /// "^" tile; the caller toggles the "tray" popup on click. It points down while that is `open`.
    pub fn chevron_tile(&self, ui: &mut egui::Ui, theme: Theme, open: bool) -> egui::Response {
        let resp = glyph_tile(ui, theme, 30.0, "");
        let c = resp.rect.center();
        let stroke = Stroke::new(1.6_f32, theme.fg);
        let dy = 2.5 * (1.0 - 2.0 * crate::icons::ease(ui, egui::Id::new("tray-chevron"), open, 0.18));
        ui.painter().line_segment([pos2(c.x - 5.0, c.y + dy), pos2(c.x, c.y - dy)], stroke);
        ui.painter().line_segment([pos2(c.x, c.y - dy), pos2(c.x + 5.0, c.y + dy)], stroke);
        resp
    }

    /// Input-language tile ("TUR"); click cycles the language like Win+Space.
    pub fn lang_tile(&mut self, ui: &mut egui::Ui, theme: Theme) {
        let text = if self.lang.is_empty() { "?" } else { self.lang.as_str() };
        if glyph_tile(ui, theme, 44.0, text).clicked() {
            win_combo(VK_SPACE.0 as u8);
        }
    }

    /// Registry apps without a live icon of their exe: listed below the live icons, with the
    /// fallback menu.
    fn fallback_apps(&self, icons: &[crate::systray::TrayIcon]) -> Vec<TrayApp> {
        let live: HashSet<&str> = icons.iter().map(|i| i.exe()).collect();
        self.apps.iter().filter(|a| !live.contains(file_name_lower(&a.exe).as_str())).cloned().collect()
    }

    pub fn popup(&mut self, ui: &mut egui::Ui, theme: Theme) {
        use crate::i18n::l;
        use crate::icons::{self, Icon};
        use crate::systray::Click;
        if self.seen.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(2)) {
            self.job.run(list); // just opened: list now
            self.menu = None;
            self.drag = None;
        }
        self.seen = Some(std::time::Instant::now());
        // Live notification-area icons (systray.rs): clicks reach the app like Explorer's tray.
        let icons = crate::systray::icons();
        // After them: the apps Windows lists that have none of their own here.
        let rest = self.fallback_apps(&icons);
        let live: Vec<crate::systray::TrayIcon> = icons.into_iter().filter(|i| !i.hidden).collect();
        let n = live.len() + rest.len();
        icons::header(ui, theme, l("Arka plan uygulamaları", "Background apps"), (n > 0).then(|| n.to_string()), |_| {});
        if n == 0 {
            icons::empty(ui, theme, Icon::Check, l("Arka planda uygulama yok", "No background apps"), "");
            return;
        }
        self.live_tex.retain(|id, _| live.iter().any(|i| i.id == *id));
        let origin = ui.ctx().input(|i| i.viewport().outer_rect).map_or(pos2(0.0, 0.0), |r| r.min);
        let ppp = ui.ctx().pixels_per_point();
        let mut action: Option<(u64, Click, i32, i32)> = None;
        let (mut pin, mut open) = (None, None);
        icons::card(ui, theme, |ui| {
            crate::popup::scroll(ui, 5.0 * CELL_H, |ui| {
                let w = (ui.available_width() / COLS as f32).floor();
                let (grid, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), n.div_ceil(COLS) as f32 * CELL_H), Sense::hover());
                let slot = |i: usize| Vec2::new((i % COLS) as f32 * w, (i / COLS) as f32 * CELL_H);
                let (pointer, down, held) = ui.input(|i| {
                    let since = i.pointer.press_start_time().map_or(0.0, |t| i.time - t);
                    (i.pointer.interact_pos(), i.pointer.primary_down(), since > HOLD_S)
                });
                let names: Vec<&str> = live.iter().map(|i| i.exe()).chain(rest.iter().map(|a| a.exe.as_str())).collect();
                let keys = cell_keys(&names);
                let mut shown = arrange(&keys, &self.order);
                // The held app takes the place it is over, the others make room.
                if let Some((key, grab)) = self.drag.clone().filter(|_| down) {
                    if let (Some(p), Some(from)) = (pointer, shown.iter().position(|i| keys[*i] == key)) {
                        let c = p - grab - grid.min + Vec2::new(w, CELL_H) / 2.0;
                        let at = |v: f32, step: f32, n: usize| ((v / step).max(0.0) as usize).min(n - 1);
                        let to = (at(c.y, CELL_H, n.div_ceil(COLS)) * COLS + at(c.x, w, COLS)).min(n - 1);
                        if to != from {
                            let i = shown.remove(from);
                            shown.insert(to, i);
                            self.order = remember(shown.iter().map(|i| keys[*i].clone()).collect(), &self.order);
                        }
                    }
                }
                let held_key = self.drag.as_ref().map(|d| d.0.clone());
                let mut places: Vec<(usize, usize)> = shown.iter().copied().enumerate().collect();
                places.sort_by_key(|(_, i)| held_key.as_ref() == Some(&keys[*i])); // the held one over the others
                for (place, i) in places {
                    let key = &keys[i];
                    let id = egui::Id::new(("tray-app", key));
                    let mine = held_key.as_ref() == Some(key);
                    let goal = slot(place);
                    let off = match (&self.drag, pointer) {
                        (Some((_, grab)), Some(p)) if mine && down => {
                            let v = p - *grab - grid.min;
                            ui.data_mut(|d| {
                                d.insert_temp(id.with("x"), v.x); // glides home from here
                                d.insert_temp(id.with("y"), v.y);
                            });
                            v
                        }
                        _ if !icons::moving() => goal,
                        _ => Vec2::new(icons::glide(ui, id.with("x"), goal.x), icons::glide(ui, id.with("y"), goal.y)),
                    };
                    if off != goal {
                        ui.ctx().request_repaint();
                    }
                    let r = Rect::from_min_size(grid.min + off, Vec2::new(w, CELL_H));
                    if mine && down {
                        ui.scroll_to_rect(r, None); // a long list follows to its ends
                    }
                    let come = icons::grow(ui, 0.05 + 0.03 * (place / COLS + place % COLS).min(8) as f32, 0.3);
                    let lift = icons::ease(ui, id.with("lift"), mine && down, 0.14);
                    let (name, tip, tex, pin_state, on) = match live.get(i) {
                        Some(ic) => {
                            // Several icons of one app (sensor values…) are told apart by their own pictures.
                            let alone = live.iter().filter(|i| i.exe() == ic.exe()).count() == 1;
                            let own = if alone { self.big_icon(ui.ctx(), &ic.path) } else { None };
                            let tex = own.or_else(|| self.live_texture(ui.ctx(), ic));
                            let name = self.apps.iter().find(|a| file_name_lower(&a.exe) == ic.exe()).map_or_else(|| display_name(ic.exe(), &ic.tip), |a| a.name.clone());
                            let tip = if ic.tip.is_empty() { name.clone() } else { ic.tip.clone() };
                            (name, tip, tex, Some(self.pins.contains(&ic.key())), false)
                        }
                        None => {
                            let app = &rest[i - live.len()];
                            let tex = self.big_icon(ui.ctx(), &app.exe).or_else(|| icon_for(&mut self.icons, ui.ctx(), &app.exe).cloned());
                            (app.name.clone(), app.name.clone(), tex, None, self.menu.as_deref() == Some(app.exe.as_str()))
                        }
                    };
                    let (resp, pinned) = app_cell(ui, theme, r, id, &name, tex.as_ref(), pin_state, on, come, lift);
                    // Held still for a moment, or moved: it comes loose.
                    if resp.is_pointer_button_down_on() && down && self.drag.is_none() {
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(40));
                        if held || resp.drag_started_by(egui::PointerButton::Primary) {
                            let from = ui.input(|i| i.pointer.press_origin()).or(pointer);
                            self.drag = from.map(|p| (key.clone(), p - r.min));
                        }
                    }
                    if self.drag.is_some() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                        continue; // letting go is not a click
                    }
                    let resp = resp.on_hover_text(tip);
                    let Some(ic) = live.get(i) else {
                        let app = &rest[i - live.len()];
                        if resp.clicked() {
                            open = Some(app.clone());
                        }
                        if resp.secondary_clicked() {
                            self.menu = if on { None } else { Some(app.exe.clone()) };
                        }
                        continue;
                    };
                    if pinned {
                        pin = Some(ic.key());
                        continue;
                    }
                    let at = (origin + resp.rect.center().to_vec2()) * ppp;
                    let (x, y) = (at.x as i32, at.y as i32);
                    if resp.double_clicked() {
                        action = Some((ic.id, Click::Double, x, y));
                    } else if resp.clicked() {
                        action = Some((ic.id, Click::Left, x, y));
                    } else if resp.secondary_clicked() {
                        action = Some((ic.id, Click::Right, x, y));
                    }
                }
                if !down && self.drag.take().is_some() {
                    self.pins_changed = true; // saved once, when let go
                }
            });
        });
        if let Some((id, kind, x, y)) = action {
            // An icon we know no callback of yet (systray asks its app to re-add it): the
            // fallback actions of its app meanwhile, when Windows lists it.
            let ic = live.iter().find(|i| i.id == id);
            let app = ic.filter(|i| !i.clickable()).and_then(|i| self.apps.iter().find(|a| file_name_lower(&a.exe) == i.exe())).cloned();
            match (app, kind) {
                (Some(app), Click::Right) => self.menu = Some(app.exe),
                (Some(app), _) => {
                    crate::systray::click(id, kind, x, y); // nudges
                    spawn(move || open_app(&app));
                }
                (None, _) => crate::systray::click(id, kind, x, y),
            }
        }
        if let Some(key) = pin {
            self.toggle_pin(key);
        }
        if let Some(app) = open {
            self.menu = None;
            spawn(move || open_app(&app));
        }
        // Right click: Windows would show the app's own menu, which only Explorer can reach; we offer
        // Open / Quit and the exe's shell menu instead.
        let Some(app) = self.menu.as_ref().and_then(|e| self.apps.iter().find(|a| &a.exe == e)).cloned() else { return };
        let tex = icon_for(&mut self.icons, ui.ctx(), &app.exe).cloned();
        ui.add_space(6.0);
        icons::card(ui, theme, |ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::hover());
            let slot = Rect::from_center_size(pos2(r.left() + 17.0, r.center().y), Vec2::splat(20.0));
            if let Some(t) = &tex {
                ui.painter().image(t.id(), slot, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            let g = icons::line(ui, &capital(&app.name), 13.5, theme.fg, 1, r.width() - 48.0);
            ui.painter().galley(pos2(slot.right() + 9.0, r.center().y - g.size().y / 2.0), g, theme.fg);
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.add_space(4.0);
                if icons::pill(ui, l("Aç", "Open"), theme.accent.gamma_multiply(0.35), theme.fg, true).clicked() {
                    self.menu = None;
                    let app = app.clone();
                    spawn(move || open_app(&app));
                }
                if icons::pill(ui, l("Kapat", "Quit"), theme.card, theme.fg, true).on_hover_text(l("Uygulamadan kapanmasını ister", "Asks the app to quit")).clicked() {
                    self.menu = None;
                    self.apps.retain(|a| a.exe != app.exe);
                    let app = app.clone();
                    spawn(move || quit_app(&app));
                }
                // Explorer's menu of the exe (Open file location, Run as administrator, Properties…).
                if icons::pill(ui, l("Diğer…", "More…"), theme.card, theme.fg, true).clicked() {
                    self.menu = None;
                    crate::ctxmenu::shell_menu(app.exe.clone());
                }
            });
            ui.add_space(4.0);
        });
    }
}

/// What each app of the popup is remembered by: its exe's file name, the second icon of one `#2`…
fn cell_keys(exes: &[&str]) -> Vec<String> {
    let mut seen: HashMap<String, u32> = HashMap::new();
    exes.iter()
        .map(|e| {
            let name = file_name_lower(e).replace('|', "");
            let n = seen.entry(name.clone()).or_default();
            *n += 1;
            if *n == 1 { name } else { format!("{name}#{n}") }
        })
        .collect()
}

/// Indexes of `keys` in the user's order; apps not in it come after, as they are.
fn arrange(keys: &[String], order: &[String]) -> Vec<usize> {
    let mut v: Vec<usize> = (0..keys.len()).collect();
    v.sort_by_key(|i| order.iter().position(|o| *o == keys[*i]).unwrap_or(usize::MAX));
    v
}

/// The order to keep: `now` as shown, and the apps of `old` that do not run, each after the one it followed.
fn remember(now: Vec<String>, old: &[String]) -> Vec<String> {
    let mut out = now;
    for (i, k) in old.iter().enumerate() {
        if !out.contains(k) {
            let at = i.checked_sub(1).and_then(|p| out.iter().position(|o| *o == old[p])).map_or(0, |p| p + 1);
            out.insert(at, k.clone());
        }
    }
    out
}

/// `steam` -> `Steam`: many apps are only known by their exe's name.
fn capital(name: &str) -> String {
    let mut c = name.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

/// One app of the popup's grid: icon over its name. With `pin`, a pin in the corner (on hover, always
/// while pinned) that puts the icon on the dock. `come`: how far it has come in as the popup opens;
/// `lift`: how far it is lifted by a drag. The response, and whether the pin was clicked.
#[allow(clippy::too_many_arguments)]
fn app_cell(ui: &mut egui::Ui, theme: Theme, r: Rect, id: egui::Id, name: &str, tex: Option<&TextureHandle>, pin: Option<bool>, on: bool, come: f32, lift: f32) -> (egui::Response, bool) {
    use crate::i18n::l;
    use crate::icons::{self, Icon};
    let w = r.width();
    let resp = ui.interact(r, id, Sense::click_and_drag());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let corner = Rect::from_min_size(pos2(r.right() - 21.0, r.top() + 3.0), Vec2::splat(18.0));
    let pin_resp = pin.map(|_| ui.interact(corner, id.with("pin"), Sense::click()));
    let on_pin = pin_resp.as_ref().is_some_and(|p| p.hovered());
    let hot = resp.hovered() || on_pin;
    let k = icons::ease(ui, id.with("hot"), (hot || on) && lift == 0.0, 0.12).max(lift);
    let press = icons::ease(ui, id.with("press"), resp.is_pointer_button_down_on() && lift == 0.0, 0.08);
    let p = ui.painter();
    if k > 0.0 {
        let down = if resp.is_pointer_button_down_on() { 0.17 } else { 0.11 };
        p.rect_filled(r.shrink(2.0), 11, theme.fg.gamma_multiply(down * k));
    }
    if lift > 0.0 {
        p.rect_stroke(r.shrink(2.0), 11, Stroke::new(1.0_f32, theme.fg.gamma_multiply(0.25 * lift)), egui::StrokeKind::Inside);
    }
    // The icon grows a little under the pointer, more when lifted, and gives way to a press.
    let c = pos2(r.center().x, r.top() + 30.0 - 3.0 * lift);
    let scale = (0.6 + 0.4 * come) * (1.0 + 0.14 * lift - 0.1 * press);
    match tex {
        // A small picture is not blown up: its own pixels, on a chip.
        Some(t) if t.size_vec2().x < 28.0 * ui.ctx().pixels_per_point() => {
            let ppp = ui.ctx().pixels_per_point();
            p.rect_filled(Rect::from_center_size(c, Vec2::splat((30.0 + 4.0 * k) * scale)), 9, theme.fg.gamma_multiply(0.1));
            let size = t.size_vec2() / ppp;
            let min = ((c - size / 2.0).to_vec2() * ppp).round() / ppp;
            p.image(t.id(), Rect::from_min_size(min.to_pos2(), size), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        Some(t) => {
            p.image(t.id(), Rect::from_center_size(c, Vec2::splat((28.0 + 4.0 * k) * scale)), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        None => {
            p.rect_filled(Rect::from_center_size(c, Vec2::splat((30.0 + 4.0 * k) * scale)), 9, theme.accent.gamma_multiply(0.3));
            p.text(c, Align2::CENTER_CENTER, capital(name).chars().next().unwrap_or('?'), FontId::proportional(16.0), theme.fg);
        }
    }
    let g = icons::line(ui, &capital(name), 11.0, theme.fg.gamma_multiply((0.75 + 0.25 * k) * come), 1, w - 10.0);
    ui.painter().galley(pos2(r.center().x - g.size().x / 2.0, r.bottom() - 21.0), g, theme.fg);
    let (Some(pinned), Some(pin_resp)) = (pin, pin_resp) else { return (resp, false) };
    if (hot || pinned) && lift == 0.0 {
        if on_pin {
            ui.painter().circle_filled(corner.center(), 9.0, theme.fg.gamma_multiply(0.18));
        }
        let col = if pinned { theme.accent } else { theme.fg.gamma_multiply(if on_pin { 1.0 } else { 0.6 }) };
        icons::paint(ui.painter(), if pinned && on_pin { Icon::Unpin } else { Icon::Pin }, corner.shrink(3.0), col);
    }
    let tip = if pinned { l("Dock'tan kaldır", "Unpin from the dock") } else { l("Dock'a sabitle", "Pin to the dock") };
    let clicked = pin_resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip).clicked();
    (resp, clicked)
}

/// Seconds an app is held down until it can be moved.
const HOLD_S: f64 = 0.3;
/// The popup's grid: apps in a row, height of one.
const COLS: usize = 4;
const CELL_H: f32 = 76.0;

#[cfg(test)]
mod tests {
    #[test]
    fn bg_reuses_one_worker_and_survives_a_panic() {
        use super::Bg;
        use std::time::{Duration, Instant};
        let bg: Bg<u32> = Bg::new();
        let wait = |bg: &Bg<u32>| {
            let end = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(v) = bg.take() {
                    return Some(v);
                }
                if Instant::now() > end {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        bg.run(|| 1);
        assert_eq!(wait(&bg), Some(1));
        // A panicking job resets `busy`, so the next job still runs (on the same worker).
        let end = Instant::now() + Duration::from_secs(5);
        while bg.busy.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        bg.run(|| panic!("job failed"));
        while bg.busy.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        bg.run(|| 2);
        assert_eq!(wait(&bg), Some(2));
    }

    use super::*;

    #[test]
    fn known_folder_prefixes_are_split() {
        let (guid, rest) = split_known_folder(r"{6D809377-6AF0-444B-8957-A3773F02200E}\AMD\CNext\RadeonSoftware.exe").unwrap();
        assert_eq!(guid, GUID::from_u128(0x6D809377_6AF0_444B_8957_A3773F02200E));
        assert_eq!(rest, r"AMD\CNext\RadeonSoftware.exe");
        assert!(split_known_folder(r"C:\Riot Games\RiotClientServices.exe").is_none());
        assert!(split_known_folder(r"{nope}\x.exe").is_none());
    }

    #[test]
    #[ignore = "draws to target/shots"]
    fn shot_tray() {
        let app = |name: &str, exe: &str| TrayApp { name: name.into(), exe: exe.into(), pids: Vec::new(), promoted: false };
        let w = r"C:\Windows\";
        let apps = vec![
            app("notepad", &format!("{w}notepad.exe")),
            app("Kayıt Defteri Düzenleyicisi", &format!("{w}regedit.exe")),
            app("explorer", &format!("{w}explorer.exe")),
            app("discord", r"C:\yok\discord.exe"),
            app("Yardım", &format!("{w}hh.exe")),
        ];
        let mut t = Tray::new();
        t.apps = apps;
        crate::popup::shot("tray", Vec2::new(340.0, 320.0), move |ui, th| {
            t.seen = Some(std::time::Instant::now());
            t.menu = Some(format!("{}regedit.exe", r"C:\Windows\"));
            t.popup(ui, th);
        });
        let mut small: Option<TextureHandle> = None;
        crate::popup::shot("tray-cell", Vec2::new(270.0, 100.0), move |ui, th| {
            ui.horizontal(|ui| {
                let mut cell = || ui.allocate_exact_size(Vec2::new(76.0, CELL_H), Sense::hover()).0;
                let (a, b, c) = (cell(), cell(), cell());
                app_cell(ui, th, a, egui::Id::new("a"), "steam", None, Some(true), false, 1.0, 0.0);
                let small = small.get_or_insert_with(|| ui.ctx().load_texture("s", egui::ColorImage::filled([16, 16], Color32::RED), TextureOptions::LINEAR));
                app_cell(ui, th, b, egui::Id::new("b"), "vgtray", Some(small), Some(false), true, 1.0, 0.0);
                app_cell(ui, th, c, egui::Id::new("c"), "held", None, Some(false), false, 1.0, 1.0);
            });
        });
        crate::popup::shot("tray-empty", Vec2::new(340.0, 200.0), move |ui, th| Tray::new().popup(ui, th));
    }

    #[test]
    fn dragged_order_is_kept_for_apps_that_do_not_run() {
        let v = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(cell_keys(&["A.exe", r"C:\x\b.exe", "a.exe"]), v("a.exe b.exe a.exe#2"));
        assert_eq!(arrange(&v("a b c d"), &v("c x a")), [2, 0, 1, 3]);
        assert_eq!(remember(v("b a c"), &v("a x b")), v("b a x c"));
        assert_eq!(remember(v("b a"), &v("x a")), v("x b a"));
    }

    /// The real popup with a pointer: hold, move, let go.
    #[test]
    #[ignore = "reads this PC's apps' icons"]
    fn holding_an_app_moves_it() {
        use std::sync::atomic::AtomicUsize;
        static OPENED: AtomicUsize = AtomicUsize::new(0);
        let state = Arc::new(Mutex::new(Tray::new()));
        let w = r"C:\Windows\";
        let app = |e: &str| TrayApp { name: e.into(), exe: format!("{w}{e}.exe"), pids: Vec::new(), promoted: false };
        state.lock().unwrap().apps = ["notepad", "regedit", "explorer", "hh", "write"].map(app).to_vec();
        let (s, theme) = (state.clone(), crate::config::Config::parse("").theme());
        let mut h = egui_kittest::Harness::builder().with_size(Vec2::new(340.0, 400.0)).build(move |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let mut t = s.lock().unwrap();
                t.seen = Some(std::time::Instant::now());
                t.popup(ui, theme);
                if t.menu.is_some() {
                    OPENED.fetch_add(1, Ordering::Relaxed);
                }
            });
        });
        h.run_steps(3);
        let press = |h: &mut egui_kittest::Harness, p: egui::Pos2, down: bool| h.input_mut().events.push(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: down, modifiers: Default::default() });
        let (a, b) = (pos2(55.0, 90.0), pos2(210.0, 90.0));
        h.input_mut().events.push(egui::Event::PointerMoved(a));
        h.run_steps(2);
        press(&mut h, a, true);
        h.run_steps(30); // held still: half a second of the harness's clock
        assert!(state.lock().unwrap().drag.is_some(), "not lifted");
        h.input_mut().events.push(egui::Event::PointerMoved(b));
        h.run_steps(3);
        press(&mut h, b, false);
        h.run_steps(3);
        let t = state.lock().unwrap();
        assert_eq!(t.order, ["regedit.exe", "explorer.exe", "notepad.exe", "hh.exe", "write.exe"]);
        assert!(t.drag.is_none() && t.pins_changed && OPENED.load(Ordering::Relaxed) == 0);
    }

    #[test]
    fn names_come_from_short_tooltips_else_the_exe() {
        assert_eq!(clean_name("\u{202a}Microsoft 365 \u{202c}\nline two"), "Microsoft 365");
        assert_eq!(display_name(r"C:\x\Discord.exe", " Discord "), "Discord");
        assert_eq!(display_name(r"C:\x\steam.exe", ""), "steam");
        assert_eq!((capital("steam"), capital("")), ("Steam".to_string(), String::new()));
        assert_eq!(display_name(r"C:\x\vgtray.exe", "Vanguard is running and protecting your games now"), "vgtray");
        assert!(is_shell_owned(r"c:\windows\explorer.exe"));
        assert!(!is_shell_owned(r"c:\apps\discord.exe"));
    }
}
