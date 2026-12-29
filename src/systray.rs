//! The real notification area.
//!
//! Apps add tray icons with `Shell_NotifyIcon`, which sends WM_COPYDATA to the first window of class
//! "Shell_TrayWnd" that FindWindow returns (the topmost one in z-order). We register our own
//! hidden, topmost "Shell_TrayWnd", broadcast "TaskbarCreated" so every app re-adds its icons, and
//! keep a live list of them (icon, tooltip, callback). Every message is also forwarded to Explorer's
//! own tray, so Windows keeps its state and nothing breaks when the dock quits (apps then reach
//! Explorer's window again). Clicks are delivered the way Explorer delivers them, so left click
//! opens the app and right click shows the app's OWN menu. Same technique as RetroBar/ManagedShell.

use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, Once};

use eframe::egui::ColorImage;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

/// NOTIFYICONDATAW as Explorer receives it: handles are always 32-bit values.
#[repr(C)]
#[derive(Clone, Copy)]
struct Nid32 {
    cb_size: u32,
    hwnd: u32,
    uid: u32,
    flags: u32,
    callback: u32,
    hicon: u32,
    tip: [u16; 128],
    state: u32,
    state_mask: u32,
    info: [u16; 256],
    version: u32,
    info_title: [u16; 64],
    info_flags: u32,
    guid: [u8; 16],
    balloon_icon: u32,
}

/// SHELLTRAYDATA: the WM_COPYDATA payload (dwData = 1).
#[repr(C)]
#[derive(Clone, Copy)]
struct TrayData {
    signature: u32,
    message: u32,
    nid: Nid32,
}

const SIGNATURE: u32 = 0x3475_3423;
const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETVERSION: u32 = 4;
const NIF_MESSAGE: u32 = 0x01;
const NIF_ICON: u32 = 0x02;
const NIF_TIP: u32 = 0x04;
const NIF_STATE: u32 = 0x08;
const NIF_GUID: u32 = 0x20;
const NIS_HIDDEN: u32 = 0x01;
const NIN_SELECT: u32 = 0x400;

#[derive(Clone)]
pub struct TrayIcon {
    /// Stable id for the UI (textures, clicks).
    pub id: u64,
    hwnd: isize,
    uid: u32,
    guid: Option<[u8; 16]>,
    callback: u32,
    version: u32,
    pub tip: String,
    pub hidden: bool,
    pub image: Option<ColorImage>,
    /// Bumped whenever the icon image changes (texture refresh).
    pub gen: u64,
    /// Lower-case file name of the owning app's exe.
    exe: String,
    /// Its full path.
    pub path: String,
}

/// Ask these windows (an app's top-level windows) to add their tray icons again, as Explorer does
/// after a restart: an app started while Explorer's tray sat above ours in z-order added its icon
/// there, out of our sight.
pub fn nudge(hwnds: &[HWND]) {
    unsafe {
        let msg = RegisterWindowMessageW(w!("TaskbarCreated"));
        for h in hwnds {
            let _ = PostMessageW(Some(*h), msg, WPARAM(0), LPARAM(0));
        }
    }
}

impl TrayIcon {
    /// Lower-case exe file name of the app that owns the icon.
    pub fn exe(&self) -> &str {
        &self.exe
    }

    /// Clicks reach the app: an icon adopted from a modify has no callback until the app re-adds it.
    pub fn clickable(&self) -> bool {
        self.callback != 0
    }

    /// Identity that survives restarts (pinning): the icon's GUID, else its app's exe and icon id.
    pub fn key(&self) -> String {
        match self.guid {
            Some(g) => g.iter().map(|b| format!("{b:02x}")).collect(),
            None => norm_key(&format!("{}#{}", self.exe, self.uid)),
        }
    }
}

/// `app32.exe#1` / `app64.exe#1` -> `app.exe#1`: apps that ship both builds (Wallpaper Engine) keep
/// their pin when the other one runs. GUID keys pass through.
pub fn norm_key(k: &str) -> String {
    match k.split_once(".exe#") {
        Some((stem, uid)) => format!("{}.exe#{uid}", stem.strip_suffix("32").or(stem.strip_suffix("64")).unwrap_or(stem)),
        None => k.to_string(),
    }
}

/// Exe of the process owning `hwnd`: (lower-case file name, full path).
fn exe_of(hwnd: isize) -> (String, String) {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(HWND(hwnd as _), Some(&mut pid)) };
    let path = crate::tray::image_path(pid).unwrap_or_default();
    (path.rsplit('\\').next().unwrap_or_default().to_lowercase(), path)
}

static ICONS: Mutex<Vec<TrayIcon>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);
static OUR: AtomicIsize = AtomicIsize::new(0);
static BAND: AtomicIsize = AtomicIsize::new(0);
/// Explorer's tray window last seen (0 = none): a different one means Explorer restarted.
static EXPLORER: AtomicIsize = AtomicIsize::new(0);
/// When we last broadcast "TaskbarCreated" (GetTickCount64 ms): it reaches our own window too, and
/// must not count as Explorer's (that would loop).
static SENT: AtomicU64 = AtomicU64::new(0);
/// Registered id of "TaskbarCreated".
static TB_CREATED: AtomicU32 = AtomicU32::new(0);
/// Timer of the delayed re-raise + re-broadcast after Explorer restarted.
const REBROADCAST: usize = 2;

fn now_ms() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

/// Ask every app to (re)add its icons: they reach our window first.
fn broadcast() {
    SENT.store(now_ms(), Ordering::Relaxed);
    unsafe {
        let _ = SendNotifyMessageW(HWND_BROADCAST, TB_CREATED.load(Ordering::Relaxed), WPARAM(0), LPARAM(0));
    }
}

/// Explorer restarted (or re-created its taskbar): apps re-added their icons to Explorer's new
/// tray, which sits above ours. In ~500 ms (Explorer settled), take first place again and ask
/// them once more. Re-arming just pushes the timer back.
fn arm_rebroadcast(h: HWND) {
    EXPLORER.store(explorer_tray().map_or(0, |e| e.0 as isize), Ordering::Relaxed);
    unsafe { SetTimer(Some(h), REBROADCAST, 500, None) };
}

fn lock() -> std::sync::MutexGuard<'static, Vec<TrayIcon>> {
    ICONS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Live tray icons of apps (hidden ones included; check `hidden`). Explorer's own system icons
/// (volume, network, safely remove…) are left out: the dock has its own tiles for those.
pub fn icons() -> Vec<TrayIcon> {
    let mut l = lock();
    // Apps that died without NIM_DELETE: drop their icons for good (the list would only grow).
    l.retain(|i| unsafe { IsWindow(Some(HWND(i.hwnd as _))) }.as_bool());
    l.iter().filter(|i| i.exe != "explorer.exe").cloned().collect()
}

fn wstr(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn handle(td: &TrayData) {
    let n = &td.nid;
    let hwnd = n.hwnd as i32 as isize;
    let by_guid = n.flags & NIF_GUID != 0;
    if std::env::var_os("LGW_LOG").is_some() {
        crate::popup::dbg_log(&format!("tray msg={} uid={} flags={:#x} state={:#x}/{:#x} icon={:#x} exe={}", td.message, n.uid, n.flags, n.state, n.state_mask, n.hicon, exe_of(hwnd).0));
    }
    let mut icons = lock();
    let pos = icons.iter().position(|i| if by_guid { i.guid == Some(n.guid) } else { i.hwnd == hwnd && i.uid == n.uid });
    match td.message {
        NIM_DELETE => {
            if let Some(p) = pos {
                icons.remove(p);
            }
        }
        NIM_SETVERSION => {
            if let Some(p) = pos {
                icons[p].version = n.version;
            }
        }
        NIM_ADD | NIM_MODIFY => {
            let p = match pos {
                Some(p) => p,
                // An unknown icon being modified: added before our tray existed (to Explorer's), and
                // its app never re-adds it (a message-only window misses TaskbarCreated). Adopt it.
                None if td.message == NIM_ADD || by_guid || hwnd != 0 => {
                    icons.push(TrayIcon {
                        id: NEXT.fetch_add(1, Ordering::Relaxed),
                        hwnd,
                        uid: n.uid,
                        guid: by_guid.then_some(n.guid),
                        callback: 0,
                        version: 0,
                        tip: String::new(),
                        hidden: false,
                        image: None,
                        gen: 0,
                        exe: String::new(),
                        path: String::new(),
                    });
                    // Adopted from a modify: we may lack its callback (no NIF_MESSAGE) and always
                    // lack its version (a v4 app would get old-style clicks and show no menu). Ask
                    // the app to add it again in full; until then the tray popup offers the
                    // fallback menu for it.
                    if td.message == NIM_MODIFY && hwnd != 0 {
                        nudge(&[HWND(hwnd as _)]);
                    }
                    icons.len() - 1
                }
                None => return,
            };
            let ic = &mut icons[p];
            if hwnd != 0 {
                if ic.hwnd != hwnd || ic.exe.is_empty() {
                    (ic.exe, ic.path) = exe_of(hwnd);
                }
                ic.hwnd = hwnd;
            }
            if n.flags & NIF_MESSAGE != 0 {
                ic.callback = n.callback;
            }
            if n.flags & NIF_ICON != 0 && n.hicon != 0 {
                // The handle is valid while the sender waits on this SendMessage: convert it now.
                ic.image = crate::hicon_rgba(HICON(n.hicon as i32 as isize as _));
                ic.gen += 1;
            }
            if n.flags & NIF_TIP != 0 {
                ic.tip = wstr(&n.tip);
            }
            if n.flags & NIF_STATE != 0 && n.state_mask & NIS_HIDDEN != 0 {
                ic.hidden = n.state & NIS_HIDDEN != 0;
            }
        }
        _ => {}
    }
}

/// Explorer's own tray window (not ours).
fn explorer_tray() -> Option<HWND> {
    crate::shell::explorer_tray()
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA => {
            let cds = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
            trace("tray-copydata", 0x4A, WPARAM(cds.dwData), LPARAM(cds.cbData as isize));
            let mut added = false;
            if cds.dwData == 1 && !cds.lpData.is_null() && cds.cbData as usize >= 8 + 24 {
                let mut td: TrayData = unsafe { std::mem::zeroed() };
                let n = (cds.cbData as usize).min(std::mem::size_of::<TrayData>());
                unsafe { std::ptr::copy_nonoverlapping(cds.lpData as *const u8, &mut td as *mut TrayData as *mut u8, n) };
                if td.signature == SIGNATURE {
                    handle(&td);
                    added = td.message == NIM_ADD;
                }
            }
            // Explorer keeps the real state (icons, AppBars, Shell_NotifyIconGetRect): pass it on.
            if let Some(ex) = explorer_tray() {
                let mut r = 0usize;
                unsafe {
                    let _ = SendMessageTimeoutW(ex, WM_COPYDATA, wp, lp, SMTO_ABORTIFHUNG, 2000, Some(&mut r));
                }
                // A re-add after our "TaskbarCreated" fails at Explorer (it still has the icon). We
                // took it: report success, or apps skip NIM_SETVERSION / retry the add forever.
                if added {
                    r = r.max(1);
                }
                return LRESULT(r as isize);
            }
            LRESULT(if cds.dwData == 1 { 1 } else { 0 })
        }
        WM_TIMER => {
            // Stay the first "Shell_TrayWnd" in z-order (FindWindow order).
            unsafe {
                let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            if wp.0 == REBROADCAST {
                unsafe {
                    let _ = KillTimer(Some(h), REBROADCAST);
                }
                broadcast();
            } else if explorer_tray().map_or(0, |e| e.0 as isize) != EXPLORER.load(Ordering::Relaxed) {
                // A new Explorer tray (restart) even if its "TaskbarCreated" never reached us.
                arm_rebroadcast(h);
            }
            LRESULT(0)
        }
        // "TaskbarCreated" that is not our own echo: Explorer restarted.
        m if m != 0 && m == TB_CREATED.load(Ordering::Relaxed) => {
            if now_ms().saturating_sub(SENT.load(Ordering::Relaxed)) > 2000 {
                arm_rebroadcast(h);
            }
            LRESULT(0)
        }
        _ => {
            trace("tray", msg, wp, lp);
            unsafe { DefWindowProcW(h, msg, wp, lp) }
        }
    }
}

/// LGW_LOG: log private messages reaching our taskbar windows (protocol discovery).
fn trace(who: &str, msg: u32, wp: WPARAM, lp: LPARAM) {
    let all = std::env::var_os("LGW_TRACE_ALL").is_some() && msg != WM_TIMER;
    if (msg >= WM_USER || all) && std::env::var_os("LGW_LOG").is_some() {
        crate::popup::dbg_log(&format!("{who} msg=0x{msg:X} wp=0x{:X} lp=0x{:X}", wp.0, lp.0));
    }
}

/// ITaskbarList3 → task band messages (wParam = the app's window).
const TB_SETPROGRESSVALUE: u32 = WM_USER + 64; // lParam: 0..=0xFFFE
const TB_SETPROGRESSSTATE: u32 = WM_USER + 65; // lParam: TBPF_* flags
const TB_SETOVERLAYICON: u32 = WM_USER + 79; // lParam: HICON (0 = clear)

/// Progress of a window as an app reported it: TBPF_* state and 0..1 value.
#[derive(Clone, Copy, Default)]
pub struct Progress {
    pub state: u32,
    pub value: f32,
}
pub const TBPF_INDETERMINATE: u32 = 0x1;
pub const TBPF_NORMAL: u32 = 0x2;
pub const TBPF_ERROR: u32 = 0x4;
pub const TBPF_PAUSED: u32 = 0x8;

static PROGRESS: Mutex<Vec<(isize, Progress)>> = Mutex::new(Vec::new());
/// Overlay badge per window: (generation, image).
static OVERLAY: Mutex<Vec<(isize, u64, ColorImage)>> = Mutex::new(Vec::new());

pub fn progress(hwnd: HWND) -> Option<Progress> {
    let p = PROGRESS.lock().unwrap_or_else(|e| e.into_inner());
    p.iter().find(|e| e.0 == hwnd.0 as isize).map(|e| e.1).filter(|p| p.state != 0)
}

pub fn overlay(hwnd: HWND) -> Option<(u64, ColorImage)> {
    let o = OVERLAY.lock().unwrap_or_else(|e| e.into_inner());
    o.iter().find(|e| e.0 == hwnd.0 as isize).map(|e| (e.1, e.2.clone()))
}

fn task_band(msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
    let key = wp.0 as isize;
    match msg {
        TB_SETPROGRESSVALUE | TB_SETPROGRESSSTATE => {
            let mut p = PROGRESS.lock().unwrap_or_else(|e| e.into_inner());
            p.retain(|e| unsafe { IsWindow(Some(HWND(e.0 as _))) }.as_bool());
            let i = match p.iter().position(|e| e.0 == key) {
                Some(i) => i,
                None => {
                    p.push((key, Progress::default()));
                    p.len() - 1
                }
            };
            if msg == TB_SETPROGRESSVALUE {
                p[i].1.value = (lp.0 as u32 as f32 / 65534.0).clamp(0.0, 1.0);
                if p[i].1.state == 0 {
                    p[i].1.state = TBPF_NORMAL;
                }
            } else {
                p[i].1.state = lp.0 as u32;
            }
            true
        }
        TB_SETOVERLAYICON => {
            static GEN: AtomicU64 = AtomicU64::new(1);
            let mut o = OVERLAY.lock().unwrap_or_else(|e| e.into_inner());
            o.retain(|e| e.0 != key && unsafe { IsWindow(Some(HWND(e.0 as _))) }.as_bool());
            if lp.0 != 0 {
                if let Some(img) = crate::hicon_rgba(HICON(lp.0 as _)) {
                    o.push((key, GEN.fetch_add(1, Ordering::Relaxed), img));
                }
            }
            true
        }
        _ => false,
    }
}

unsafe extern "system" fn child_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if task_band(msg, wp, lp) {
        return LRESULT(1);
    }
    let mut cls = [0u16; 32];
    let n = unsafe { GetClassNameW(h, &mut cls) } as usize;
    trace(&String::from_utf16_lossy(&cls[..n]), msg, wp, lp);
    unsafe { DefWindowProcW(h, msg, wp, lp) }
}

static STARTED: Once = Once::new();

/// The notification area was started in this process (it only stops with the process).
pub fn running() -> bool {
    STARTED.is_completed()
}

/// Start the notification area (once). Apps re-add their icons to it within a second or two.
pub fn start() {
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("systray".into()).spawn(|| unsafe {
            let inst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst.into(), lpszClassName: w!("Shell_TrayWnd"), ..Default::default() };
            RegisterClassW(&wc);
            let child = WNDCLASSW { lpfnWndProc: Some(child_proc), hInstance: inst.into(), lpszClassName: w!("TrayNotifyWnd"), ..Default::default() };
            RegisterClassW(&child);
            let Ok(h) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                w!("Shell_TrayWnd"),
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(inst.into()),
                None,
            ) else {
                return;
            };
            // Children Explorer has and some callers look for: the notify area, and the task band
            // (ReBarWindow32 > MSTaskSwWClass) that ITaskbarList talks to.
            for class in [w!("ReBarWindow32"), w!("MSTaskSwWClass")] {
                let c = WNDCLASSW { lpfnWndProc: Some(child_proc), hInstance: inst.into(), lpszClassName: class, ..Default::default() };
                RegisterClassW(&c);
            }
            let _ = CreateWindowExW(WINDOW_EX_STYLE(0), w!("TrayNotifyWnd"), w!(""), WS_CHILD, 0, 0, 0, 0, Some(h), None, Some(inst.into()), None);
            if let Ok(rebar) = CreateWindowExW(WINDOW_EX_STYLE(0), w!("ReBarWindow32"), w!(""), WS_CHILD, 0, 0, 0, 0, Some(h), None, Some(inst.into()), None) {
                if let Ok(band) = CreateWindowExW(WINDOW_EX_STYLE(0), w!("MSTaskSwWClass"), w!(""), WS_CHILD, 0, 0, 0, 0, Some(rebar), None, Some(inst.into()), None) {
                    // ITaskbarList (progress, overlay icons…) finds the task band through this
                    // property of the first "Shell_TrayWnd"; without it HrInit fails with E_NOTIMPL
                    // in every app.
                    let _ = SetPropW(h, w!("TaskbandHWND"), Some(windows::Win32::Foundation::HANDLE(band.0)));
                    BAND.store(band.0 as isize, Ordering::Relaxed);
                }
            }
            // Apps reach us through WM_COPYDATA, Explorer's restart through "TaskbarCreated": let
            // both in when the dock runs elevated (UIPI blocks them from normal apps otherwise).
            let _ = ChangeWindowMessageFilterEx(h, WM_COPYDATA, MSGFLT_ALLOW, None);
            TB_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
            let _ = ChangeWindowMessageFilterEx(h, TB_CREATED.load(Ordering::Relaxed), MSGFLT_ALLOW, None);
            OUR.store(h.0 as isize, Ordering::Relaxed);
            EXPLORER.store(explorer_tray().map_or(0, |e| e.0 as isize), Ordering::Relaxed);
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            // Explorer's taskbar (topmost too) can rise above ours; reclaim first place every second.
            SetTimer(Some(h), 1, 1000, None);
            // Ask every app to (re)add its icons: they now reach our window first.
            broadcast();
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        });
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Click {
    Left,
    Double,
    Right,
}

/// Deliver a click to the icon's app the way Explorer does; `(x, y)` = screen px of the icon.
pub fn click(id: u64, kind: Click, x: i32, y: i32) {
    let Some(ic) = lock().iter().find(|i| i.id == id).cloned() else { return };
    if ic.callback == 0 {
        // Adopted icon whose callback we never learnt: ask its app to add it again.
        nudge(&[HWND(ic.hwnd as _)]);
        return;
    }
    let hwnd = HWND(ic.hwnd as _);
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        // The app shows its window / menu in front of ours.
        let _ = AllowSetForegroundWindow(pid);
        let v4 = ic.version >= 4;
        // NIN_SELECT / WM_CONTEXTMENU: Explorer sends them from version 3 on (old wParam/lParam
        // format below 4); apps of that version open their menu on WM_CONTEXTMENU only.
        let v3 = ic.version >= 3;
        let wparam = if v4 { ((x as u16 as u32) | ((y as u16 as u32) << 16)) as usize } else { ic.uid as usize };
        let post = |event: u32| {
            let lp = if v4 { (event & 0xFFFF) | ((ic.uid & 0xFFFF) << 16) } else { event };
            let _ = PostMessageW(Some(hwnd), ic.callback, WPARAM(wparam), LPARAM(lp as isize));
        };
        match kind {
            Click::Left => {
                post(WM_LBUTTONDOWN);
                post(WM_LBUTTONUP);
                if v3 {
                    post(NIN_SELECT);
                }
            }
            Click::Double => {
                post(WM_LBUTTONDBLCLK);
                post(WM_LBUTTONUP);
            }
            // A little later, once the real button-up on the dock is over: an app that opens its
            // menu right away (Wallpaper Engine) otherwise sees that release and closes it at once.
            Click::Right => {
                let (h, cb, uid) = (ic.hwnd, ic.callback, ic.uid);
                let _ = std::thread::Builder::new().name("tray-rclick".into()).spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(60));
                    let hwnd = HWND(h as _);
                    let post = |event: u32| {
                        let lp = if v4 { (event & 0xFFFF) | ((uid & 0xFFFF) << 16) } else { event };
                        let _ = PostMessageW(Some(hwnd), cb, WPARAM(wparam), LPARAM(lp as isize));
                    };
                    post(WM_RBUTTONDOWN);
                    post(WM_RBUTTONUP);
                    if v3 {
                        post(WM_CONTEXTMENU);
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run with the dock started under LGW_LOG=1 and this test with LGW_LOG=1 too; then read
    /// %TEMP%\lgw.log to see which messages ITaskbarList3 sends to the taskbar window.
    #[test]
    #[ignore = "needs the dock running with LGW_LOG"]
    fn taskbar_list_probe() {
        use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
        use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList, TBPF_ERROR, TBPF_NORMAL};
        let pump = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                let mut m = MSG::default();
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&m);
                        DispatchMessageW(&m);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let h = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("ProgressProbe"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, -3000, -3000, 300, 200, None, None, None, None).unwrap();
            pump(1500);
            let tl: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).unwrap();
            tl.HrInit().unwrap();
            crate::popup::dbg_log(&format!("PROBE hwnd=0x{:X} state normal", h.0 as usize));
            tl.SetProgressState(h, TBPF_NORMAL).unwrap();
            pump(200);
            crate::popup::dbg_log("PROBE value 30/100");
            tl.SetProgressValue(h, 30, 100).unwrap();
            pump(200);
            crate::popup::dbg_log("PROBE state error");
            tl.SetProgressState(h, TBPF_ERROR).unwrap();
            pump(200);
            crate::popup::dbg_log("PROBE overlay");
            let icon = LoadIconW(None, IDI_WARNING).unwrap();
            tl.SetOverlayIcon(h, icon, w!("warn")).unwrap();
            pump(300);
            // LGW_PROBE_HOLD=<s>: keep a 60 % normal progress + badge on screen for a screenshot.
            if let Some(secs) = std::env::var("LGW_PROBE_HOLD").ok().and_then(|v| v.parse::<u64>().ok()) {
                tl.SetProgressState(h, TBPF_NORMAL).unwrap();
                tl.SetProgressValue(h, 60, 100).unwrap();
                pump(secs * 1000);
            }
            crate::popup::dbg_log("PROBE done");
            let _ = DestroyWindow(h);
        }
    }

    #[test]
    fn layout_matches_explorer() {
        // NOTIFYICONDATAW (V3+) with 32-bit handles is 956 bytes; SHELLTRAYDATA adds 8.
        assert_eq!(std::mem::size_of::<Nid32>(), 956);
        assert_eq!(std::mem::size_of::<TrayData>(), 964);
    }

    #[test]
    fn add_modify_delete() {
        let mut td: TrayData = unsafe { std::mem::zeroed() };
        td.signature = SIGNATURE;
        td.nid.hwnd = 0x1234;
        td.nid.uid = 7;
        td.nid.flags = NIF_MESSAGE | NIF_TIP;
        td.nid.callback = 0x8001;
        let tip: Vec<u16> = "Discord".encode_utf16().collect();
        td.nid.tip[..tip.len()].copy_from_slice(&tip);
        td.message = NIM_ADD;
        handle(&td);
        let found = |l: &Vec<TrayIcon>| l.iter().find(|i| i.hwnd == 0x1234 && i.uid == 7).cloned();
        let ic = found(&lock()).expect("added");
        assert_eq!((ic.tip.as_str(), ic.callback), ("Discord", 0x8001));
        td.message = NIM_MODIFY;
        td.nid.flags = NIF_STATE;
        td.nid.state = NIS_HIDDEN;
        td.nid.state_mask = NIS_HIDDEN;
        handle(&td);
        assert!(found(&lock()).unwrap().hidden);
        td.message = NIM_DELETE;
        handle(&td);
        assert!(found(&lock()).is_none());
        // An icon we never saw added (added to Explorer before our tray) is adopted on modify.
        td.message = NIM_MODIFY;
        td.nid.flags = NIF_TIP;
        handle(&td);
        assert_eq!(found(&lock()).expect("adopted").tip, "Discord");
        td.message = NIM_DELETE;
        handle(&td);
    }

    #[test]
    fn pin_keys_ignore_32_64_builds() {
        assert_eq!(norm_key("wallpaper32.exe#1000"), "wallpaper.exe#1000");
        assert_eq!(norm_key("wallpaper64.exe#1000"), "wallpaper.exe#1000");
        assert_eq!(norm_key("core.exe#2"), "core.exe#2");
        assert_eq!(norm_key("c61aad800c36594aa644b10371cb3cf7"), "c61aad800c36594aa644b10371cb3cf7");
    }
}
