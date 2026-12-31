//! Windows-taskbar details the dock was missing: attention flashing (shell hook), Win+1..9 hotkeys,
//! glass tooltips above the dock, run-as-admin and files dropped on an app icon.
//!
//! Own Start menu (`own_start`): the same low-level keyboard hook turns a lone Win press-and-release
//! (and Ctrl+Esc) into a request for the dock's Start popup, and keeps Windows' Start from opening.
//!
//! One hidden window on its own thread owns the shell hook and the hotkeys. Explorer normally owns
//! Win+digit (it handles them even with its taskbar hidden), so `RegisterHotKey` may fail; then a
//! low-level keyboard hook swallows Win+digit instead. If both fail nothing happens (no crash).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, FontId, RichText, Vec2};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SYSTEMTIME, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::i18n::l;
use crate::popup::{self, Theme};

/// Windows with a pending flash request (until activated): (window, first and last request of the burst).
static FLASHING: Mutex<Vec<(isize, Instant, Instant)>> = Mutex::new(Vec::new());
/// A request this long after the previous one is a new call for attention, not the same blinking.
const NEW_BURST: std::time::Duration = std::time::Duration::from_secs(10);
/// A window started flashing: the main loop reveals an auto-hidden dock once.
static REVEAL: AtomicBool = AtomicBool::new(false);
/// Pressed Win+digit: (1..=9, with Shift = new instance).
static KEYS: Mutex<Vec<(u8, bool)>> = Mutex::new(Vec::new());
/// Hardware volume keys (0xAF up, 0xAE down, 0xAD mute) pressed: the hook swallows them, the main
/// loop changes the volume and shows the dock's own volume popup instead of Windows' short-lived one.
static VOLUME_KEYS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// When the oldest volume key still in `VOLUME_KEYS` was queued (GetTickCount64 ms, 0 = none).
/// The UI takes them every frame; keys left there longer mean a frozen UI thread, and the hook
/// then lets Windows have them rather than eat them.
static VOLUME_PENDING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const VOLUME_STUCK_MS: u64 = 1000;
/// The dock can change the volume (quick.rs found the default output). Off: Windows handles the keys.
static VOLUME_OK: AtomicBool = AtomicBool::new(true);
/// The hook handles the lone Win key and Ctrl+Esc (`Config::takes_win_key`).
static OWN_START: AtomicBool = AtomicBool::new(false);
/// A lone Win press / Ctrl+Esc happened: the main loop toggles the Start popup.
static START: AtomicBool = AtomicBool::new(false);
/// RegisterHotKey failed: the hook also swallows Win+digit.
static DIGITS_VIA_HOOK: AtomicBool = AtomicBool::new(false);
/// `dwExtraInfo` of our own injected mask key, so the lone-Win detector ignores it.
pub(crate) const OWN_INPUT: usize = 0x4C47_5357;
static SHELL_MSG: AtomicU32 = AtomicU32::new(0);
static CTX: OnceLock<egui::Context> = OnceLock::new();

pub fn start(ctx: &egui::Context) {
    let _ = CTX.set(ctx.clone());
    let _ = std::thread::Builder::new().name("details".into()).spawn(thread_main);
}

pub(crate) fn wake() {
    if let Some(c) = CTX.get() {
        c.request_repaint();
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long the window has been asking for attention.
pub fn flashing(h: HWND) -> Option<std::time::Duration> {
    lock(&FLASHING).iter().find(|f| f.0 == h.0 as isize).map(|f| f.1.elapsed())
}

/// Note a flash request; true when it starts a new burst (a window's own blinking sends one per blink).
fn flash(list: &mut Vec<(isize, Instant, Instant)>, h: isize, now: Instant) -> bool {
    let Some(f) = list.iter_mut().find(|f| f.0 == h) else {
        list.push((h, now, now));
        return true;
    };
    let new = now.saturating_duration_since(f.2) > NEW_BURST;
    if new {
        f.1 = now;
    }
    f.2 = now;
    new
}

/// Forget flashing windows that are gone.
pub fn prune(alive: &[HWND]) {
    lock(&FLASHING).retain(|f| alive.iter().any(|a| a.0 as isize == f.0));
}

pub fn take_reveal() -> bool {
    REVEAL.swap(false, Ordering::Relaxed)
}

/// `win_key_games`: the lone Win key also works over a fullscreen app.
pub static WIN_IN_GAMES: AtomicBool = AtomicBool::new(true);

/// A lone Win press / Ctrl+Esc: told to the main loop, unless a game is to be left alone.
fn lone_win() {
    if WIN_IN_GAMES.load(Ordering::Relaxed) || !crate::FS_HIDDEN.load(Ordering::Relaxed) {
        START.store(true, Ordering::Relaxed);
        wake();
    }
}

pub fn set_take_win(on: bool) {
    OWN_START.store(on, Ordering::Relaxed);
}

/// A lone Win press or Ctrl+Esc since the last call.
pub fn take_start() -> bool {
    START.swap(false, Ordering::Relaxed)
}

/// What the hook does with a key while our Start owns the Win key.
#[derive(Debug, PartialEq, Eq)]
enum WinAct {
    /// Let Windows have it.
    Pass,
    /// A lone Win press ended: open our Start, keep Windows' shut.
    Open,
    /// The release after a dock shortcut: only keep Windows' Start shut.
    Quiet,
    /// Kept from Windows, which never saw the press.
    Swallow,
    /// `Open` for a press Windows never saw.
    Toggle,
    /// Key of a combination whose Win press Windows never saw: the dock does it (`own_combo`).
    Combo,
    /// Win+T / Win+B / Win+digit: the dock's own shortcuts.
    Dock,
}

/// Follows the Win key. Pure state, tested below.
#[derive(Debug, Default)]
struct WinKey {
    /// The Win key held down.
    held: Option<u32>,
    /// Part of a combination: Windows' business.
    combo: bool,
    /// A dock shortcut used the press: its release does not open Start.
    used: bool,
    /// Windows did not get the press (injected keys are blocked).
    hidden: bool,
    /// Key of the last `Combo` while it is down: held on, it must not open window after window.
    last: u32,
}

impl WinKey {
    /// On the desktop Windows sees every Win press (its shortcuts work untouched); a lone press's
    /// release is swallowed and replaced by Ctrl tap + release (`Open`), so Windows saw "a key in
    /// between" and keeps its Start closed. (A Ctrl tap before the real release did not do: Windows
    /// opened its Start. Replaying a swallowed press broke Win+R into Windows' search.)
    ///
    /// Where injected keys are `blocked` nothing may hang on them: the key whose release was
    /// swallowed stayed down for good. There a short lone press is kept from Windows altogether,
    /// press and release, and the dock does the usual combinations; held until it repeats, it is
    /// Windows' and so are all of them.
    fn key(&mut self, vk: u32, pressed: bool, others_held: bool, blocked: bool) -> WinAct {
        let is_win = vk == 0x5B || vk == 0x5C;
        match self.held {
            None if is_win && pressed => {
                *self = WinKey { held: Some(vk), combo: others_held, used: false, hidden: blocked && !others_held, last: 0 };
                if self.hidden { WinAct::Swallow } else { WinAct::Pass }
            }
            None => WinAct::Pass,
            Some(h) if is_win && vk == h && pressed => {
                // Held on: more than a tap, a combination is coming. Windows gets the key from here.
                self.combo |= std::mem::take(&mut self.hidden);
                WinAct::Pass
            }
            Some(h) if is_win && vk == h => {
                let act = match (self.combo, self.used, self.hidden) {
                    (true, ..) => WinAct::Pass,
                    (_, true, true) => WinAct::Swallow,
                    (_, true, false) => WinAct::Quiet,
                    (_, false, true) => WinAct::Toggle,
                    (_, false, false) => WinAct::Open,
                };
                *self = WinKey::default();
                act
            }
            Some(_) if self.combo || !pressed => {
                if vk == self.last {
                    self.last = 0;
                }
                WinAct::Pass
            }
            Some(_) if matches!(vk, 0x54 | 0x42 | 0x31..=0x39) => {
                self.used = true;
                WinAct::Dock
            }
            Some(_) if self.hidden => {
                self.used = true;
                // Shift, Ctrl, Alt: Windows has to know they are down.
                if matches!(vk, 0x10..=0x12 | 0xA0..=0xA5) {
                    WinAct::Pass
                } else if std::mem::replace(&mut self.last, vk) == vk {
                    WinAct::Swallow
                } else {
                    WinAct::Combo
                }
            }
            Some(_) => {
                self.combo = true;
                WinAct::Pass
            }
        }
    }
}

/// When the Win key last went down or repeated (`now_ms`).
static WIN_AT: AtomicU64 = AtomicU64::new(0);

/// Keys of our own the hook has seen arrive.
static OWN_SEEN: AtomicU32 = AtomicU32::new(0);

/// Taps `vk` as our own key; false when it never arrived. Anti-cheats drop injected keys on the
/// whole desktop while their game runs, not only in the game. Only for the hook's own thread:
/// there Windows calls the hook before `keybd_event` returns.
fn tap(vk: u8) -> bool {
    let before = OWN_SEEN.load(Ordering::Relaxed);
    unsafe {
        keybd_event(vk, 0, KEYBD_EVENT_FLAGS(0), OWN_INPUT);
        keybd_event(vk, 0, KEYEVENTF_KEYUP, OWN_INPUT);
    }
    OWN_SEEN.load(Ordering::Relaxed) != before
}

/// Win + `vk` where Windows cannot be given the keys: the usual ones, asked for directly.
/// ponytail: a fixed list; the rest work with Win held until it repeats.
fn own_combo(vk: u32, shift: bool) {
    // Off the hook's thread: Windows drops a hook that takes long.
    std::thread::spawn(move || {
        let open = |t: &str| crate::elevate::open(t, "");
        match (vk as u8, shift) {
            (b'S', true) => open("ms-screenclip:"),
            (b'E', false) => open("explorer.exe"),
            (b'I', false) => open("ms-settings:"),
            (b'N', false) => open("ms-actioncenter:"),
            (b'R', false) => crate::run_dialog(),
            (b'D', false) => crate::show_desktop(),
            (b'L', false) => {
                let _ = unsafe { windows::Win32::System::Shutdown::LockWorkStation() };
            }
            _ => {}
        }
    });
}

static WIN: Mutex<WinKey> = Mutex::new(WinKey { held: None, combo: false, used: false, hidden: false, last: 0 });

/// Windows does not call our low-level hook for keys going to our own windows while the process
/// takes raw keyboard input. winit asks for that and nothing here uses it, so it is given back: the
/// hook then works over our Start too. Should it still be left out, the UI thread's own keyboard
/// hook does the lone-Win trick: a Ctrl tap right after the Win press (Windows' Start stays shut),
/// our Start toggled on its release.
pub fn hook_own_thread() {
    use windows::Win32::UI::Input::{RegisterRawInputDevices, RAWINPUTDEVICE, RIDEV_REMOVE};
    unsafe {
        let keyboard = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: RIDEV_REMOVE, hwndTarget: HWND::default() };
        let _ = RegisterRawInputDevices(&[keyboard], std::mem::size_of::<RAWINPUTDEVICE>() as u32);
        let tid = windows::Win32::System::Threading::GetCurrentThreadId();
        let _ = SetWindowsHookExW(WH_KEYBOARD, Some(thread_kb), None, tid);
    }
}

/// A Win press is pending on the UI thread with nothing else in between.
static OWN_LONE: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn thread_kb(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == 0 as i32 && OWN_START.load(Ordering::Relaxed) {
        let vk = wp.0 as u32;
        let up = lp.0 as u32 & 0x8000_0000 != 0;
        let repeat = lp.0 as u32 & 0x4000_0000 != 0;
        let is_win = vk == 0x5B || vk == 0x5C;
        if is_win && !up && !repeat {
            // The low-level hook had this press a moment ago: it is handled.
            if now_ms().saturating_sub(WIN_AT.load(Ordering::Relaxed)) < 250 {
                return unsafe { CallNextHookEx(None, code, wp, lp) };
            }
            let others = unsafe { GetAsyncKeyState(0x11) < 0 || GetAsyncKeyState(0x12) < 0 || GetAsyncKeyState(0x10) < 0 };
            OWN_LONE.store(!others, Ordering::Relaxed);
            if !others {
                unsafe {
                    keybd_event(0x11, 0, KEYBD_EVENT_FLAGS(0), OWN_INPUT);
                    keybd_event(0x11, 0, KEYEVENTF_KEYUP, OWN_INPUT);
                }
            }
        } else if is_win && up {
            if OWN_LONE.swap(false, Ordering::Relaxed) {
                lone_win();
            }
        } else if !up && vk != 0x11 && vk != 0xA2 && vk != 0xA3 {
            OWN_LONE.store(false, Ordering::Relaxed);
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// Keyboard navigation of the dock (Win+T / Win+B, then arrows / Enter / Esc), like the taskbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nav {
    /// Win+T: focus the app buttons (again: next button).
    FocusApps,
    /// Win+B: the notification area (hidden icons).
    Tray,
    Left,
    Right,
    Home,
    End,
    Enter,
    /// Shift+Enter: a new instance.
    ShiftEnter,
    /// Leave navigation (Esc, or any other key).
    Exit,
}

static NAV: Mutex<Vec<Nav>> = Mutex::new(Vec::new());
static NAV_MODE: AtomicBool = AtomicBool::new(false);
/// When keyboard navigation was last used (GetTickCount64 ms): it ends by itself after a pause,
/// so a forgotten Win+T never keeps Space / arrows / Enter from the app in front (a video).
static NAV_AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const NAV_IDLE_MS: u64 = 6000;

fn now_ms() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

/// Keyboard navigation of the dock is on.
pub fn nav_mode() -> bool {
    NAV_MODE.load(Ordering::Relaxed)
}

pub fn take_nav() -> Vec<Nav> {
    std::mem::take(&mut *lock(&NAV))
}

/// While on, arrows / Home / End / Enter / Esc go to the dock instead of the focused app.
pub fn set_nav_mode(on: bool) {
    NAV_MODE.store(on, Ordering::Relaxed);
    NAV_AT.store(now_ms(), Ordering::Relaxed);
}

/// Ask the dock to slide back in (auto-hide), e.g. for keyboard navigation.
pub fn request_reveal() {
    REVEAL.store(true, Ordering::Relaxed);
}

/// Screen rect (px) of each window's dock button, for the minimise animation.
static MIN_RECTS: Mutex<Vec<(isize, RECT)>> = Mutex::new(Vec::new());

/// "LiqWin_GetMinRect" (lgw_hook.dll's question), registered by the details thread.
static GETMIN_MSG: AtomicU32 = AtomicU32::new(0);
/// Explorer taskbar window lgw_hook.dll was last loaded behind (Explorer restarts: load again).
static HOOKED_TRAY: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// A rect as four i16 (left, top, right, bottom, low to high): the reply lgw_hook.dll unpacks.
fn pack_rect(r: RECT) -> isize {
    let p = |v: i32, i: u32| ((v as i16 as u16) as u64) << (16 * i);
    (p(r.left, 0) | p(r.top, 1) | p(r.right, 2) | p(r.bottom, 3)) as isize
}

/// Load the hook DLL (next to the exe) into Explorer so that Windows' own minimize animation lands
/// on the dock: only Explorer may answer where windows minimize to, and the DLL makes its taskman
/// window ask the dock. Only that window's thread is hooked, poked once with WM_NULL (the hook runs
/// there and takes over that one window), then unhooked; the DLL pins itself. Once per Explorer
/// instance; cheap to call often.
///
/// Off unless the file `hook_on` is in the config folder: code inside Explorer is not worth the risk
/// for this alone (`minanim` flies windows into the dock without it).
///
/// Safety net: if Explorer restarts within 90 s of an injection, the injection is taken to have
/// crashed it and is never done again (marker file `hook_off` in the config folder; delete it to
/// retry).
pub fn hook_explorer_min_rects() {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    static INJECTED_AT: Mutex<Option<Instant>> = Mutex::new(None);
    let Some(tray) = crate::shell::explorer_tray() else { return };
    if HOOKED_TRAY.load(Ordering::Relaxed) == tray.0 as isize {
        return;
    }
    HOOKED_TRAY.store(tray.0 as isize, Ordering::Relaxed);
    let dir = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("LiqWin");
    if !dir.join("hook_on").exists() {
        return;
    }
    let off = dir.join("hook_off");
    if lock(&INJECTED_AT).is_some_and(|t| t.elapsed() < Duration::from_secs(90)) {
        let _ = std::fs::write(&off, "Explorer restarted right after the minimize hook was loaded\n");
        crate::life_log("explorer restarted soon after the minimize hook: hook switched off");
    }
    if off.exists() {
        return;
    }
    let Some(dll) = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join(HOOK_DLL))).filter(|p| p.exists()) else { return };
    unsafe {
        let Some(taskman) = get_taskman() else { return };
        let mut pid = 0;
        let tid = GetWindowThreadProcessId(taskman, Some(&mut pid));
        let mut tray_pid = 0;
        GetWindowThreadProcessId(tray, Some(&mut tray_pid));
        if pid != tray_pid {
            return; // not Explorer's
        }
        let path = wide(&dll.to_string_lossy());
        let Ok(module) = LoadLibraryW(PCWSTR(path.as_ptr())) else { return };
        let Some(proc) = GetProcAddress(module, windows::core::s!("CallWndHook")) else { return };
        let proc: HookProcFn = std::mem::transmute(proc);
        let Ok(hook) = SetWindowsHookExW(WH_CALLWNDPROC, Some(proc), Some(module.into()), tid) else { return };
        *lock(&INJECTED_AT) = Some(Instant::now());
        let _ = SendMessageTimeoutW(taskman, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 2000, None);
        let _ = UnhookWindowsHookEx(hook);
        crate::life_log("explorer: minimize animations ask the dock");
    }
}

/// user32's undocumented GetTaskmanWindow: the window asked where windows minimize to.
fn get_taskman() -> Option<HWND> {
    unsafe {
        let user32 = GetModuleHandleW(w!("user32.dll")).ok()?;
        let f: unsafe extern "system" fn() -> HWND = std::mem::transmute(windows::Win32::System::LibraryLoader::GetProcAddress(user32, windows::core::s!("GetTaskmanWindow"))?);
        Some(f()).filter(|h| !h.is_invalid())
    }
}

/// The hook DLL's file name, versioned: a loaded one stays pinned in Explorer and locked, so a new
/// build must load under a new name.
const HOOK_DLL: &str = "lgw_hook3.dll";

type HookProcFn = unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT;

/// Publish the dock buttons of the last frame: (window, button rect in screen px).
pub fn set_min_rects(v: Vec<(isize, RECT)>) {
    *lock(&MIN_RECTS) = v;
}

/// The dock button (screen px) of window `h`, if the dock shows it.
pub fn min_rect_of(h: HWND) -> Option<RECT> {
    lock(&MIN_RECTS).iter().find(|e| e.0 == h.0 as isize).map(|e| e.1)
}

fn push_nav(n: Nav) {
    lock(&NAV).push(n);
    wake();
}

pub fn take_volume_keys() -> Vec<u32> {
    let mut keys = lock(&VOLUME_KEYS);
    VOLUME_PENDING.store(0, Ordering::Relaxed);
    std::mem::take(&mut *keys)
}

/// Whether the dock can change the volume itself (else the hook lets the keys through).
pub fn set_volume_ok(ok: bool) {
    VOLUME_OK.store(ok, Ordering::Relaxed);
}

/// Hand a swallowed volume key back to Windows (the dock could not change the volume).
pub fn pass_volume_key(vk: u32) {
    unsafe {
        keybd_event(vk as u8, 0, KEYEVENTF_EXTENDEDKEY, OWN_INPUT);
        keybd_event(vk as u8, 0, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP, OWN_INPUT);
    }
}

/// The hook may swallow volume keys: the dock handles them and its UI thread takes them in time.
fn volume_ui_alive() -> bool {
    let pending = VOLUME_PENDING.load(Ordering::Relaxed);
    VOLUME_OK.load(Ordering::Relaxed) && (pending == 0 || now_ms().saturating_sub(pending) < VOLUME_STUCK_MS)
}

pub fn take_keys() -> Vec<(u8, bool)> {
    std::mem::take(&mut *lock(&KEYS))
}

fn push_key(n: u8, shift: bool) {
    lock(&KEYS).push((n, shift));
    wake();
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // lgw_hook.dll inside Explorer asks where window `wp` minimizes to: its dock button.
    let ask = GETMIN_MSG.load(Ordering::Relaxed);
    if m == ask && ask != 0 {
        let found = lock(&MIN_RECTS).iter().find(|e| e.0 == wp.0 as isize).map(|e| e.1);
        popup::dbg_log(&format!("hook asks {:#x} -> {found:?}", wp.0));
        return LRESULT(found.map_or(0, pack_rect));
    }
    let shell = SHELL_MSG.load(Ordering::Relaxed);
    if m == shell && shell != 0 {
        let hw = lp.0;
        match wp.0 as u32 {
            // HSHELL_FLASH = HSHELL_REDRAW | HSHELL_HIGHBIT
            0x8006 => {
                if flash(&mut lock(&FLASHING), hw, Instant::now()) {
                    REVEAL.store(true, Ordering::Relaxed);
                    wake();
                }
            }
            // HSHELL_GETMINRECT: where a minimising window shrinks to. lParam is a SHELLHOOKINFO
            // { hwnd, rc }; answer with the window's dock button so the animation lands there.
            5 => {
                #[repr(C)]
                struct ShellHookInfo {
                    hwnd: HWND,
                    rc: RECT,
                }
                let info = lp.0 as *mut ShellHookInfo;
                if !info.is_null() {
                    let target = unsafe { (*info).hwnd.0 as isize };
                    let found = lock(&MIN_RECTS).iter().find(|e| e.0 == target).map(|e| e.1);
                    crate::popup::dbg_log(&format!("getminrect {target:#x} -> {found:?}"));
                    if let Some(r) = found {
                        unsafe { (*info).rc = r };
                        return LRESULT(1);
                    }
                }
            }
            // HSHELL_WINDOWACTIVATED / HSHELL_RUDEAPPACTIVATED
            4 | 0x8004 => {
                lock(&FLASHING).retain(|f| f.0 != hw);
                wake();
            }
            _ => {}
        }
        return LRESULT(0);
    }
    if m == WM_HOTKEY {
        let id = wp.0 as u8;
        push_key(id % 10, id >= 10);
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(h, m, wp, lp) }
}

/// Low-level keyboard hook: the lone Win key / Ctrl+Esc open our Start (`own_start`); Win+digit is
/// swallowed here when Explorer owns the hotkeys.
unsafe extern "system" fn ll_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == 0 {
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let pressed = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(vk.0 as i32) } < 0;
        if k.dwExtraInfo == OWN_INPUT {
            OWN_SEEN.fetch_add(1, Ordering::Relaxed);
        }
        let mask = |extra: usize| unsafe {
            keybd_event(0xE8, 0, KEYBD_EVENT_FLAGS(0), extra);
            keybd_event(0xE8, 0, KEYEVENTF_KEYUP, extra);
        };
        // Caps Lock (on its release, the new state is in): the dock shows it.
        if k.vkCode == 0x14 && !pressed {
            wake();
        }
        if matches!(k.vkCode, 0xAD..=0xAF) && k.dwExtraInfo != OWN_INPUT && volume_ui_alive() {
            if pressed {
                lock(&VOLUME_KEYS).push(k.vkCode);
                let _ = VOLUME_PENDING.compare_exchange(0, now_ms(), Ordering::Relaxed, Ordering::Relaxed);
                wake();
            }
            return LRESULT(1);
        }
        // The Caps Lock note shows at once, not with the dock's next idle frame.
        if !pressed && k.vkCode == 0x14 {
            wake();
        }
        // Also over a fullscreen game: the lone Win key opens our Start, not Windows'.
        if OWN_START.load(Ordering::Relaxed) && k.dwExtraInfo != OWN_INPUT {
            let others = down(VK_CONTROL) || down(VK_MENU) || down(VK_SHIFT);
            // A Win release we never saw (UAC's secure desktop, a hook timeout) leaves `held` set,
            // and plain T / B / digits would then be swallowed as dock shortcuts: the key is up for
            // real, so start over. (Not on a Win release itself: that one ends the state anyway.)
            // Guard dropped before the body: it locks WIN again (an `if let` scrutinee keeps it).
            // A press kept from Windows never counts as down there: that one is over when the key has
            // not repeated for a while.
            let is_win = matches!(k.vkCode, 0x5B | 0x5C);
            let (stale, hidden) = { let w = lock(&WIN); (w.held, w.hidden) };
            if let Some(h) = stale {
                let up = if hidden { now_ms().saturating_sub(WIN_AT.load(Ordering::Relaxed)) > 1500 } else { (unsafe { GetAsyncKeyState(h as i32) }) >= 0 };
                if (pressed || !is_win) && up {
                    *lock(&WIN) = WinKey::default();
                }
            }
            if is_win && pressed {
                WIN_AT.store(now_ms(), Ordering::Relaxed);
            }
            // 0xE8 is no key: a probe nobody notices.
            let blocked = is_win && pressed && lock(&WIN).held.is_none() && !tap(0xE8);
            let act = lock(&WIN).key(k.vkCode, pressed, others, blocked);
            // Release of a Win press that must not open Windows' Start: a Ctrl tap, then the Win
            // release, both marked as ours, in place of the real release. When the tap does not
            // arrive neither would that release, and the key would stay down for good: then the
            // real one goes on (false), Windows' Start or not.
            let quiet_release = |vk: u32| {
                let ok = tap(0x11);
                if ok {
                    unsafe { keybd_event(vk as u8, 0, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP, OWN_INPUT) };
                }
                ok
            };
            match act {
                WinAct::Pass => {}
                WinAct::Open => {
                    let done = quiet_release(k.vkCode);
                    lone_win();
                    if done {
                        return LRESULT(1);
                    }
                }
                WinAct::Swallow => return LRESULT(1),
                WinAct::Toggle => {
                    lone_win();
                    return LRESULT(1);
                }
                WinAct::Combo => {
                    if !down(VK_CONTROL) && !down(VK_MENU) {
                        own_combo(k.vkCode, down(VK_SHIFT));
                    }
                    return LRESULT(1);
                }
                WinAct::Dock => {
                    match k.vkCode {
                        0x54 => push_nav(Nav::FocusApps),
                        0x42 => push_nav(Nav::Tray),
                        n => push_key((n - 0x30) as u8, down(VK_SHIFT)),
                    }
                    return LRESULT(1);
                }
                // Release after a dock shortcut (Win+T…): Windows saw no key in between either.
                WinAct::Quiet => {
                    if quiet_release(k.vkCode) {
                        return LRESULT(1);
                    }
                }
            }
            if pressed && k.vkCode == VK_ESCAPE.0 as u32 && down(VK_CONTROL) && !down(VK_MENU) && !down(VK_SHIFT) && !down(VK_LWIN) && !down(VK_RWIN) {
                lone_win();
                return LRESULT(1);
            }
        }
        let win = down(VK_LWIN) || down(VK_RWIN);
        // Our own injected mask key carries OWN_INPUT; other synthetic input (tests, AutoHotkey)
        // is treated like the keyboard.
        let injected = k.dwExtraInfo == OWN_INPUT;
        // Win+T / Win+B: Explorer's hidden taskbar would take them; the dock handles them instead.
        // Presses only, here and below: a swallowed release of a key pressed before leaves it down.
        if !injected && pressed && win && (k.vkCode == 0x54 || k.vkCode == 0x42) {
            push_nav(if k.vkCode == 0x54 { Nav::FocusApps } else { Nav::Tray });
            mask(OWN_INPUT);
            return LRESULT(1);
        }
        // Idle too long: navigation is over, the key goes to the app.
        if NAV_MODE.load(Ordering::Relaxed) && now_ms().saturating_sub(NAV_AT.load(Ordering::Relaxed)) > NAV_IDLE_MS {
            NAV_MODE.store(false, Ordering::Relaxed);
            push_nav(Nav::Exit);
        }
        if !injected && NAV_MODE.load(Ordering::Relaxed) && !win {
            let nav = match k.vkCode {
                0x25 | 0x26 => Some(Nav::Left),  // Left, Up
                0x27 | 0x28 | 0x09 => Some(Nav::Right), // Right, Down, Tab
                0x24 => Some(Nav::Home),
                0x23 => Some(Nav::End),
                0x0D | 0x20 => Some(if down(VK_SHIFT) { Nav::ShiftEnter } else { Nav::Enter }), // Enter, Space
                0x1B => Some(Nav::Exit),
                _ => None,
            };
            match nav {
                Some(n) if pressed => {
                    NAV_AT.store(now_ms(), Ordering::Relaxed);
                    push_nav(n);
                    return LRESULT(1);
                }
                // Modifiers alone keep the mode; any other key leaves it and goes to the app.
                None if pressed && !matches!(k.vkCode, 0x10..=0x12 | 0xA0..=0xA5) => {
                    NAV_MODE.store(false, Ordering::Relaxed);
                    push_nav(Nav::Exit);
                }
                _ => {}
            }
        }
        if DIGITS_VIA_HOOK.load(Ordering::Relaxed) && wp.0 as u32 == WM_KEYDOWN && k.flags.0 & 0x10 == 0 && (0x31..=0x39).contains(&k.vkCode) && down(VK_LWIN) {
            push_key((k.vkCode - 0x30) as u8, down(VK_SHIFT));
            mask(0);
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

fn thread_main() {
    unsafe {
        let Ok(hi) = GetModuleHandleW(None) else { return };
        let cls = w!("LiqWinDetails");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hi.into(), lpszClassName: cls, ..Default::default() };
        RegisterClassW(&wc);
        let Ok(h) = CreateWindowExW(WS_EX_TOOLWINDOW, cls, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(hi.into()), None) else { return };
        SHELL_MSG.store(RegisterWindowMessageW(w!("SHELLHOOK")), Ordering::Relaxed);
        GETMIN_MSG.store(RegisterWindowMessageW(w!("LiqWin_GetMinRect")), Ordering::Relaxed);
        // Explorer's process (higher integrity is not an issue: same user) may send it to us.
        let _ = ChangeWindowMessageFilterEx(h, GETMIN_MSG.load(Ordering::Relaxed), MSGFLT_ALLOW, None);
        let _ = RegisterShellHookWindow(h);
        let mut failed = false;
        for n in 1..=9u32 {
            for (id, mods) in [(n, MOD_WIN | MOD_NOREPEAT), (10 + n, MOD_WIN | MOD_SHIFT | MOD_NOREPEAT)] {
                failed |= RegisterHotKey(Some(h), id as i32, mods, 0x30 + n).is_err();
            }
        }
        DIGITS_VIA_HOOK.store(failed, Ordering::Relaxed);
        let _ = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_proc), Some(hi.into()), 0);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ---------------------------------------------------------------- launching

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Start `target` elevated (Ctrl+Shift+click).
pub fn run_as_admin(target: &str) {
    crate::elevate::open_as_admin(target);
}

/// Open `files` with the app behind `app` (an exe, or a shortcut that is resolved). False if it has no exe.
pub fn open_files_with(app: &Path, files: &[PathBuf]) -> bool {
    let exe = if app.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
        crate::shell::resolve_shortcut(app).map(PathBuf::from)
    } else {
        Some(app.to_path_buf())
    };
    let Some(exe) = exe.filter(|e| e.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")) && e.exists()) else { return false };
    let args = files.iter().map(|f| format!("\"{}\"", f.display())).collect::<Vec<_>>().join(" ");
    crate::elevate::open(&exe.to_string_lossy(), &args);
    true
}

// ---------------------------------------------------------------- tooltips

const TIP_DELAY: Duration = Duration::from_millis(500);

/// Tooltip state: widgets `feed` it while hovered, `end` says when to show the glass popup.
#[derive(Default)]
pub struct Tip {
    cand: Option<(egui::Id, f32)>,
    since: Option<(egui::Id, Instant)>,
    text: String,
    /// Clicked tile: no tooltip until the pointer leaves it (it would sit over the menu or window
    /// the click opened, e.g. a tray app's own right-click menu).
    blocked: Option<egui::Id>,
}

impl Tip {
    /// Start of a frame.
    pub fn begin(&mut self) {
        self.cand = None;
    }

    /// `r` is hovered: its tooltip is `text()` at screen x `x` (points).
    pub fn feed(&mut self, r: &egui::Response, x: f32, text: impl FnOnce() -> String) {
        if !r.hovered() {
            if self.blocked == Some(r.id) {
                self.blocked = None;
            }
            return;
        }
        if r.clicked() || r.secondary_clicked() || r.middle_clicked() || r.is_pointer_button_down_on() {
            self.blocked = Some(r.id);
        }
        if self.blocked == Some(r.id) || r.dragged() {
            return;
        }
        self.cand = Some((r.id, x));
        self.text = text();
        if self.since.as_ref().is_none_or(|s| s.0 != r.id) {
            self.since = Some((r.id, Instant::now()));
        }
    }

    /// End of a frame: the (text, x) to show, once hovered for `TIP_DELAY` and while no popup is open.
    pub fn end(&mut self, ctx: &egui::Context, busy: bool) -> Option<(&str, f32)> {
        let (id, x) = self.cand?;
        if busy {
            self.since = None;
            return None;
        }
        let t = self.since.as_ref().filter(|s| s.0 == id).map_or(Duration::ZERO, |s| s.1.elapsed());
        if t < TIP_DELAY {
            ctx.request_repaint_after(TIP_DELAY - t);
            return None;
        }
        Some((&self.text, x))
    }
}

/// The tooltip as a small glass popup above the dock (egui's own tooltip would be clipped by the 60 pt window).
pub fn show_tip(ctx: &egui::Context, text: &str, x: f32, dock: egui::Rect, theme: Theme) {
    let font = FontId::proportional(12.5);
    let p = ctx.layer_painter(egui::LayerId::background());
    let wd = text.lines().map(|s| p.layout_no_wrap(s.into(), font.clone(), Color32::WHITE).size().x).fold(0.0, f32::max);
    let lines = text.lines().count().max(1) as f32;
    popup::show(ctx, "tip", x, dock, Vec2::new(wd.ceil() + 28.0, 24.0 + lines * 18.0), theme, |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        for s in text.lines() {
            ui.label(RichText::new(s).size(12.5));
        }
    });
}

/// "4 Aralık 2026 Perşembe" / "Thursday, 4 December 2026".
pub fn full_date(st: &SYSTEMTIME) -> String {
    crate::calendar::date_header(st.wYear as i32, st.wMonth as u32, st.wDay as u32)
}

/// "%80 · şarj oluyor" or "80%\n2 sa 10 dk kaldı".
pub fn battery_tip(pct: u8, charging: bool) -> String {
    let mut s = SYSTEM_POWER_STATUS::default();
    let secs = unsafe { GetSystemPowerStatus(&mut s) }.ok().map(|_| s.BatteryLifeTime).filter(|t| *t != u32::MAX);
    match (charging, secs) {
        (true, _) => format!("{} · {}", crate::i18n::pct(pct as f32), l("şarj oluyor", "charging")),
        (false, Some(t)) => format!("{}\n{}{} {}{} {}", crate::i18n::pct(pct as f32), t / 3600, l(" sa", " h"), t % 3600 / 60, l(" dk", " min"), l("kaldı", "remaining")),
        (false, None) => crate::i18n::pct(pct as f32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blinking_window_is_one_call_for_attention() {
        let (t, mut l) = (Instant::now(), Vec::new());
        let at = |s| t + Duration::from_secs(s);
        assert!(flash(&mut l, 1, t) && !flash(&mut l, 1, at(1)) && !flash(&mut l, 1, at(9)) && !flash(&mut l, 1, at(18)));
        assert_eq!(l[0].1, t); // still the first burst
        assert!(flash(&mut l, 1, at(40)) && flash(&mut l, 2, at(40)));
        assert_eq!((l[0].1, l.len()), (at(40), 2));
    }

    #[test]
    fn lone_win_only_when_nothing_in_between() {
        let mut w = WinKey::default();
        // Lone press: Windows sees the press; the release is replaced and opens ours.
        assert_eq!(w.key(0x5B, true, false, false), WinAct::Pass);
        assert_eq!(w.key(0x5B, true, false, false), WinAct::Pass); // auto-repeat
        assert_eq!(w.key(0x5B, false, false, false), WinAct::Open);
        // Win+E: all Windows'.
        assert_eq!(w.key(0x5B, true, false, false), WinAct::Pass);
        assert_eq!(w.key(0x45, true, false, false), WinAct::Pass);
        assert_eq!(w.key(0x45, false, false, false), WinAct::Pass);
        assert_eq!(w.key(0x5B, false, false, false), WinAct::Pass);
        // Win+T: the dock's; the release is replaced (no Start), ours stays closed.
        assert_eq!(w.key(0x5B, true, false, false), WinAct::Pass);
        assert_eq!(w.key(0x54, true, false, false), WinAct::Dock);
        assert_eq!(w.key(0x54, false, false, false), WinAct::Pass);
        assert_eq!(w.key(0x5B, false, false, false), WinAct::Quiet);
        // Ctrl+Win: not ours.
        assert_eq!(w.key(0x5B, true, true, false), WinAct::Pass);
        assert_eq!(w.key(0x5B, false, false, false), WinAct::Pass);
    }

    /// Injected keys blocked (anti-cheat): Windows sees a press only together with its release.
    #[test]
    fn blocked_a_lone_win_never_reaches_windows() {
        let mut w = WinKey::default();
        let mut key = |vk, pressed| w.key(vk, pressed, false, true);
        assert_eq!([key(0x5B, true), key(0x5B, false)], [WinAct::Swallow, WinAct::Toggle]);
        // Held: from the first repeat on it is Windows' key, its real release included.
        assert_eq!([key(0x5B, true), key(0x5B, true), key(0x53, true), key(0x5B, false)], [WinAct::Swallow, WinAct::Pass, WinAct::Pass, WinAct::Pass]);
        // Win+E is the dock's; its Win release is not a lone press.
        assert_eq!([key(0x5B, true), key(0x45, true), key(0x45, false), key(0x5B, false)], [WinAct::Swallow, WinAct::Combo, WinAct::Pass, WinAct::Swallow]);
        // E held on: once. Pressed again: again.
        assert_eq!([key(0x5B, true), key(0x45, true), key(0x45, true), key(0x45, false), key(0x45, true), key(0x5B, false)], [WinAct::Swallow, WinAct::Combo, WinAct::Swallow, WinAct::Pass, WinAct::Combo, WinAct::Swallow]);
        // Win+Shift+S: Windows sees the Shift.
        assert_eq!([key(0x5B, true), key(0xA0, true), key(0x53, true), key(0x5B, false)], [WinAct::Swallow, WinAct::Pass, WinAct::Combo, WinAct::Swallow]);
        // Win+T: all the dock's.
        assert_eq!([key(0x5B, true), key(0x54, true), key(0x5B, false)], [WinAct::Swallow, WinAct::Dock, WinAct::Swallow]);
        // The game closes in between: still kept to the end.
        assert_eq!(w.key(0x5B, true, false, true), WinAct::Swallow);
        assert_eq!(w.key(0x5B, false, false, false), WinAct::Toggle);
    }

    #[test]
    fn min_rect_packs_as_lgw_hook_unpacks() {
        // Unpacking as hookdll/src/lib.rs does; negative coordinates (monitor left of the primary) too.
        let r = RECT { left: -1920, top: 1382, right: -1880, bottom: 1422 };
        let v = pack_rect(r) as usize;
        let part = |i: u32| (v >> (16 * i)) as u16 as i16 as i32;
        assert_eq!((part(0), part(1), part(2), part(3)), (-1920, 1382, -1880, 1422));
        assert_ne!(v, 0);
    }
}
