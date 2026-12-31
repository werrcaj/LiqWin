//! Taskbar replacement plumbing: hide / restore the native taskbar, a crash guardian, and the list
//! of open windows.
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass),
//! Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Mutex;

use windows::core::{w, Interface, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, RECT, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, SHAppBarMessage, ShellLink, ABE_BOTTOM, ABE_TOP, ABM_GETSTATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS,
    ABM_SETSTATE, ABS_ALWAYSONTOP, ABS_AUTOHIDE, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::*;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

// ------------------------------------------------------------------ native taskbar

static ORIGINAL: AtomicU32 = AtomicU32::new(u32::MAX);
static HIDDEN: AtomicBool = AtomicBool::new(false);

/// Hide / restore the secondary monitors' taskbars too (config `all_monitors`). The dock only
/// exists on the primary monitor, so by default the others keep their taskbar.
static ALL_MONITORS: AtomicBool = AtomicBool::new(false);

pub fn set_all_monitors(on: bool) {
    if ALL_MONITORS.swap(on, Ordering::SeqCst) != on && HIDDEN.load(Ordering::SeqCst) {
        for h in secondary_taskbars() {
            unsafe {
                let _ = ShowWindow(h, if on { SW_HIDE } else { SW_SHOWNA });
            }
        }
    }
}

/// Does `class` name a taskbar window we are supposed to keep hidden?
fn is_managed_class(class: &str, all_monitors: bool) -> bool {
    class == "Shell_TrayWnd" || (all_monitors && class == "Shell_SecondaryTrayWnd")
}

/// What survives a killed session: the taskbar's original AppBar state and the dock's AppBar window.
#[derive(Debug, PartialEq)]
struct Persisted {
    state: u32,
    appbar: Option<isize>,
}

fn parse_persisted(s: &str) -> Option<Persisted> {
    let mut lines = s.lines();
    let state = lines.next()?.trim().parse().ok()?;
    let appbar = lines.next().and_then(|l| l.trim().parse::<isize>().ok()).filter(|h| *h != 0);
    Some(Persisted { state, appbar })
}

fn format_persisted(p: &Persisted) -> String {
    format!("{}\n{}", p.state, p.appbar.unwrap_or(0))
}

/// Original AppBar state, mirrored to disk so a killed session is repaired on the next start.
fn state_file() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("LiqWin").join("taskbar_state.txt")
}

fn read_persisted() -> Option<Persisted> {
    parse_persisted(&std::fs::read_to_string(state_file()).ok()?)
}

fn write_persisted(appbar: Option<isize>) {
    let state = ORIGINAL.load(Ordering::SeqCst);
    if state == u32::MAX {
        return;
    }
    let p = state_file();
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    let _ = std::fs::write(p, format_persisted(&Persisted { state, appbar }));
}

fn primary_taskbar() -> Option<HWND> {
    explorer_tray()
}

/// Explorer's "Shell_TrayWnd" — skips the one our own notification area (systray.rs) registers.
pub fn explorer_tray() -> Option<HWND> {
    let own = unsafe { GetCurrentProcessId() };
    let mut after: Option<HWND> = None;
    for _ in 0..16 {
        match unsafe { FindWindowExW(None, after, w!("Shell_TrayWnd"), None) } {
            Ok(h) if !h.is_invalid() => {
                if window_pid(h) != own {
                    return Some(h);
                }
                after = Some(h);
            }
            _ => return None,
        }
    }
    None
}

fn secondary_taskbars() -> Vec<HWND> {
    let mut out = Vec::new();
    let mut after: Option<HWND> = None;
    for _ in 0..64 {
        match unsafe { FindWindowExW(None, after, w!("Shell_SecondaryTrayWnd"), None) } {
            Ok(h) if !h.is_invalid() => {
                out.push(h);
                after = Some(h);
            }
            _ => break,
        }
    }
    out
}

/// Every taskbar window (restore paths always touch all of them).
fn taskbars() -> Vec<HWND> {
    primary_taskbar().into_iter().chain(secondary_taskbars()).collect()
}

/// The taskbar windows we hide: the primary one, plus the others with `all_monitors`.
fn managed_taskbars() -> Vec<HWND> {
    let all = ALL_MONITORS.load(Ordering::SeqCst);
    primary_taskbar().into_iter().chain(if all { secondary_taskbars() } else { Vec::new() }).collect()
}

fn appbar() -> APPBARDATA {
    APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: explorer_tray().unwrap_or_default(),
        ..Default::default()
    }
}

fn get_state() -> u32 {
    let mut abd = appbar();
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut abd) as u32 }
}

fn set_state(state: u32) {
    let mut abd = appbar();
    abd.lParam = LPARAM(state as isize);
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut abd) };
}

fn show_all(cmd: SHOW_WINDOW_CMD) {
    for h in taskbars() {
        unsafe {
            let _ = ShowWindow(h, cmd);
        }
    }
}

/// Repair after a previous crash; call once before anything else (also run by the guardian).
pub fn repair_from_persisted() -> bool {
    match read_persisted() {
        Some(prev) => {
            // A dead process's AppBar is dropped by Explorer once its window is gone; ask anyway.
            if let Some(h) = prev.appbar {
                remove_appbar_of(h);
            }
            show_all(SW_SHOWNA);
            set_state(prev.state);
            let _ = std::fs::remove_file(state_file());
            true
        }
        None => false,
    }
}

/// Auto-hide (gives the work area back) and hide every taskbar window.
/// Run once at the next sign-in: repairs the taskbar if the dock did not start (crash, power loss,
/// a shutdown that killed the dock before it could restore). Harmless when the dock is running.
pub const REPAIR_FLAG: &str = "--liqwin-repair";
const RUNONCE: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\RunOnce";

fn arm_login_repair(on: bool) {
    let exe = std::env::current_exe().map(|p| format!("\"{}\" {REPAIR_FLAG}", p.display())).unwrap_or_default();
    // reg.exe takes ~50 ms: keep it off the UI thread.
    std::thread::spawn(move || {
        if on {
            crate::hidden("reg", &["add", RUNONCE, "/v", "LiqWinRepair", "/d", &exe, "/f"]);
        } else {
            crate::hidden("reg", &["delete", RUNONCE, "/v", "LiqWinRepair", "/f"]);
        }
    });
}

/// `--liqwin-repair` entry point: give an auto-started dock a few seconds, then repair if none runs.
pub fn run_login_repair() {
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    let dock_running = || unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("Local\\LiqWin.Dock")) }
        .map(|h| unsafe { CloseHandle(h) })
        .is_ok();
    for _ in 0..20 {
        if dock_running() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    repair_from_persisted();
}

pub fn hide_taskbar() {
    if ORIGINAL.load(Ordering::SeqCst) == u32::MAX {
        arm_login_repair(true);
        let original = get_state() & (ABS_AUTOHIDE | ABS_ALWAYSONTOP);
        ORIGINAL.store(original, Ordering::SeqCst);
        write_persisted(APPBAR.lock().unwrap_or_else(|e| e.into_inner()).map(|k| k.hwnd));
    }
    HIDDEN.store(true, Ordering::SeqCst);
    set_state(ABS_AUTOHIDE | (ORIGINAL.load(Ordering::SeqCst) & ABS_ALWAYSONTOP));
    for h in managed_taskbars() {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
    watch_taskbar();
    watch_session();
}

/// Windows re-shows the taskbar when Start opens, a window flashes or the dock is clicked; the
/// 1 s `enforce_hidden` poll left it visible for a moment ("something flashes on every click").
/// A WinEvent hook on EVENT_OBJECT_SHOW hides it again within the same frame.
fn watch_taskbar() {
    use std::sync::Once;
    use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
    static STARTED: Once = Once::new();

    unsafe extern "system" fn on_show(_: HWINEVENTHOOK, _: u32, hwnd: HWND, id_object: i32, _: i32, _: u32, _: u32) {
        if id_object != 0 || !HIDDEN.load(Ordering::SeqCst) {
            return; // OBJID_WINDOW only
        }
        if window_pid(hwnd) == unsafe { GetCurrentProcessId() } {
            return; // our own notification-area window
        }
        let mut cls = [0u16; 32];
        let n = unsafe { GetClassNameW(hwnd, &mut cls) } as usize;
        let cls = String::from_utf16_lossy(&cls[..n]);
        if is_managed_class(&cls, ALL_MONITORS.load(Ordering::SeqCst)) {
            unsafe {
                let _ = ShowWindowAsync(hwnd, SW_HIDE);
            }
        }
    }

    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("taskbar-watch".into()).spawn(|| unsafe {
            // Out-of-context hook: callbacks arrive through this thread's message loop.
            let _hook = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_show), 0, 0, WINEVENT_OUTOFCONTEXT);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = DispatchMessageW(&msg);
            }
        });
    });
}

/// Windows re-shows the tray when Start opens or Explorer restarts: hide it again. On a worker: these
/// calls wait for Explorer, and a stuck Explorer must not freeze the dock.
pub fn enforce_hidden() {
    static JOB: std::sync::LazyLock<crate::tray::Bg<()>> = std::sync::LazyLock::new(crate::tray::Bg::new);
    if HIDDEN.load(Ordering::SeqCst) {
        JOB.run(hide_again);
    }
}

fn hide_again() {
    let original = ORIGINAL.load(Ordering::SeqCst);
    if !HIDDEN.load(Ordering::SeqCst) {
        return;
    }
    // A restarted Explorer can come up after its "TaskbarCreated" reached us, with auto-hide off:
    // it reserves the bottom strip again and the dock floats above it. Put auto-hide back.
    if get_state() & ABS_AUTOHIDE == 0 {
        set_state(ABS_AUTOHIDE | (original & ABS_ALWAYSONTOP));
        // `restore_taskbar` ran meanwhile: undo.
        if !HIDDEN.load(Ordering::SeqCst) && original != u32::MAX {
            set_state(original);
        }
    }
    for h in managed_taskbars() {
        unsafe {
            if HIDDEN.load(Ordering::SeqCst) && IsWindowVisible(h).as_bool() {
                let _ = ShowWindow(h, SW_HIDE);
                if !HIDDEN.load(Ordering::SeqCst) {
                    let _ = ShowWindow(h, SW_SHOWNA);
                }
            }
        }
    }
}

/// Idempotent; safe from panic hooks and exit paths.
pub fn restore_taskbar() {
    appbar_remove();
    // First, so `hide_again` and the taskbar watch do not hide it once more.
    let hidden = HIDDEN.swap(false, Ordering::SeqCst);
    show_all(SW_SHOWNA);
    if hidden {
        arm_login_repair(false);
        let original = ORIGINAL.swap(u32::MAX, Ordering::SeqCst);
        if original != u32::MAX {
            set_state(original);
        }
    }
    let _ = std::fs::remove_file(state_file());
}

// ------------------------------------------------------------------ work area (AppBar)

/// The dock's reserved strip: (window, top edge?, screen rect).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Reserved {
    hwnd: isize,
    top: bool,
    rc: (i32, i32, i32, i32),
}

static APPBAR: Mutex<Option<Reserved>> = Mutex::new(None);

/// Full-width strip of `thickness` px along the top / bottom edge of `mon`.
pub fn appbar_rect(mon: RECT, top: bool, thickness: i32) -> RECT {
    if top {
        RECT { bottom: mon.top + thickness, ..mon }
    } else {
        RECT { top: mon.bottom - thickness, ..mon }
    }
}

/// `work` without our own `reserved` px (never more than the work area actually shrank by, so the
/// frame before Windows applied the reservation is not shifted).
pub fn unreserve(work: RECT, mon: RECT, top: bool, reserved: i32) -> RECT {
    if top {
        RECT { top: work.top - reserved.min((work.top - mon.top).max(0)), ..work }
    } else {
        RECT { bottom: work.bottom + reserved.min((mon.bottom - work.bottom).max(0)), ..work }
    }
}

fn appbar_data(hwnd: HWND, top: bool, rc: RECT) -> APPBARDATA {
    static MSG: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        // Never handled (ABN_* notifications are ignored); Windows just wants a message id.
        uCallbackMessage: *MSG.get_or_init(|| unsafe { RegisterWindowMessageW(w!("LiqWinAppBar")) }),
        uEdge: if top { ABE_TOP } else { ABE_BOTTOM },
        rc,
        ..Default::default()
    }
}

fn remove_appbar_of(hwnd: isize) {
    let mut abd = appbar_data(HWND(hwnd as _), false, RECT::default());
    unsafe { SHAppBarMessage(ABM_REMOVE, &mut abd) };
}

/// Reserve (`Some((monitor, top edge?, thickness px))`) or give back (`None`) the dock's strip of the
/// work area, so maximized windows stop above / below the dock. Cheap when nothing changed: call it
/// every frame. Returns the thickness now reserved (0 = none).
pub fn appbar_set(hwnd: HWND, want: Option<(RECT, bool, i32)>) -> i32 {
    let mut st = APPBAR.lock().unwrap_or_else(|e| e.into_inner());
    let Some((mon, top, thick)) = want.filter(|w| w.2 > 0) else {
        remove_locked(&mut st);
        return 0;
    };
    let rc = appbar_rect(mon, top, thick);
    let key = Reserved { hwnd: hwnd.0 as isize, top, rc: (rc.left, rc.top, rc.right, rc.bottom) };
    if *st == Some(key) {
        return thick;
    }
    if st.is_some_and(|k| k.hwnd != key.hwnd) {
        remove_locked(&mut st);
    }
    let mut abd = appbar_data(hwnd, top, rc);
    unsafe {
        if st.is_none() && SHAppBarMessage(ABM_NEW, &mut abd) == 0 {
            return 0;
        }
        // Registered before the first position: write it down so a crash can be repaired.
        let first = st.is_none();
        *st = Some(key);
        if first {
            write_persisted(Some(key.hwnd));
        }
        SHAppBarMessage(ABM_QUERYPOS, &mut abd);
        // QUERYPOS may have moved the edge for other bars; the thickness stays ours.
        if top {
            abd.rc.bottom = abd.rc.top + thick;
        } else {
            abd.rc.top = abd.rc.bottom - thick;
        }
        SHAppBarMessage(ABM_SETPOS, &mut abd);
    }
    thick
}

fn remove_locked(st: &mut Option<Reserved>) {
    if let Some(k) = st.take() {
        remove_appbar_of(k.hwnd);
        write_persisted(None);
    }
}

/// Give the work area back. Idempotent; never blocks (safe in a panic hook).
pub fn appbar_remove() {
    let mut st = match APPBAR.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    remove_locked(&mut st);
}

// ------------------------------------------------------------------ explorer restart, sign-out

/// Id of the registered "TaskbarCreated" message (Explorer broadcasts it after a restart).
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
/// The taskbar was restored for a sign-out / shutdown that may still be cancelled.
static SUSPENDED: AtomicBool = AtomicBool::new(false);
/// Explorer's tray window when "TaskbarCreated" last came: our own notification area (systray.rs)
/// broadcasts it too, and only a new tray window means Explorer really restarted.
static EXPLORER_TRAY: AtomicIsize = AtomicIsize::new(0);

fn explorer_tray_id() -> isize {
    explorer_tray().map_or(0, |h| h.0 as isize)
}

/// Explorer restarted: its AppBar registrations are gone and a fresh (visible) taskbar exists.
fn explorer_restarted() {
    if !HIDDEN.load(Ordering::SeqCst) {
        return;
    }
    // Forget our registration without telling the new Explorer; the next frame re-registers.
    *APPBAR.lock().unwrap_or_else(|e| e.into_inner()) = None;
    hide_taskbar();
}

unsafe extern "system" fn session_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_QUERYENDSESSION => {
            // Do not veto; but the process may be killed right after the answer, so put the taskbar back now.
            crate::screen_time::flush();
            if HIDDEN.load(Ordering::SeqCst) {
                SUSPENDED.store(true, Ordering::SeqCst);
                restore_taskbar();
            }
            LRESULT(1)
        }
        WM_ENDSESSION => {
            if wp.0 != 0 {
                restore_taskbar();
            } else if SUSPENDED.swap(false, Ordering::SeqCst) {
                hide_taskbar(); // another app vetoed: we keep running
            }
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::SeqCst) => {
            // Our own broadcast (same tray window) must not drop the AppBar registration: ABM_NEW
            // would then fail for good on the still-registered window.
            let now = explorer_tray_id();
            if EXPLORER_TRAY.swap(now, Ordering::SeqCst) != now {
                explorer_restarted();
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// A hidden top-level window on its own thread. It must be top-level: message-only windows get
/// neither WM_QUERYENDSESSION / WM_ENDSESSION nor the broadcast "TaskbarCreated".
fn watch_session() {
    use std::sync::Once;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("glass-session".into()).spawn(|| unsafe {
            let msg = RegisterWindowMessageW(w!("TaskbarCreated"));
            TASKBAR_CREATED.store(msg, Ordering::SeqCst);
            EXPLORER_TRAY.store(explorer_tray_id(), Ordering::SeqCst);
            let Ok(inst) = GetModuleHandleW(None) else { return };
            let class = w!("LiqWinSessionWatch");
            let wc = WNDCLASSW { lpfnWndProc: Some(session_proc), hInstance: inst.into(), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            let Ok(hwnd) = CreateWindowExW(WS_EX_TOOLWINDOW, class, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst.into()), None) else {
                return;
            };
            // Also when the dock runs elevated and Explorer does not.
            let _ = ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, None);
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                let _ = DispatchMessageW(&m);
            }
        });
    });
}

// ------------------------------------------------------------------ window styles

/// `ex` with the `set` bits on and the `clear` bits off; None when already so.
pub fn fix_ex_style(ex: u32, set: u32, clear: u32) -> Option<u32> {
    let new = (ex | set) & !clear;
    (new != ex).then_some(new)
}

/// winit rewrites the extended style on some viewport commands (window level, ...) and drops our
/// TOOLWINDOW / NOACTIVATE: put the wanted bits back. Cheap enough to call every frame.
pub fn ensure_ex_style(hwnd: HWND, set: u32, clear: u32) -> bool {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        match fix_ex_style(ex, set, clear) {
            Some(new) => {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new as isize);
                true
            }
            None => false,
        }
    }
}

// ------------------------------------------------------------------ guardian

pub const GUARDIAN_FLAG: &str = "--liqwin-guardian";

/// A windowless second copy of this exe that restores the taskbar if the dock is killed.
pub fn spawn_guardian() {
    use std::os::windows::process::CommandExt;
    if let Ok(exe) = std::env::current_exe() {
        // Run the guardian under its own image name: "End task" / taskkill on LiqWin.exe
        // must not take the guardian down with the dock (the taskbar would stay hidden).
        let guard = exe.with_file_name("LiqWinGuard.exe");
        let stale = |g: &Path| match (std::fs::metadata(&exe), std::fs::metadata(g)) {
            (Ok(a), Ok(b)) => a.len() != b.len() || a.modified().ok() > b.modified().ok(),
            _ => true,
        };
        let run = if !stale(&guard) || std::fs::copy(&exe, &guard).is_ok() { guard } else { exe };
        let _ = std::process::Command::new(run)
            .arg(GUARDIAN_FLAG)
            .arg(std::process::id().to_string())
            .creation_flags(0x0800_0000 | 0x0000_0008) // CREATE_NO_WINDOW | DETACHED_PROCESS
            .spawn();
    }
}

/// Exit code the guardian gives a dock it had to kill (counts as a crash: the dock starts again).
const HUNG_EXIT: u32 = 0xC000_0194;

/// Is the dock's window (title "LiqWin", of process `pid`) frozen? A GPU driver reset can
/// leave the UI thread stuck inside a graphics call: the process lives on, drawing nothing.
fn dock_hung(pid: u32) -> bool {
    let mut after: Option<HWND> = None;
    for _ in 0..8 {
        match unsafe { FindWindowExW(None, after, None, w!("LiqWin")) } {
            Ok(h) if !h.is_invalid() => {
                if window_pid(h) == pid {
                    return unsafe { IsHungAppWindow(h) }.as_bool();
                }
                after = Some(h);
            }
            _ => return false,
        }
    }
    false
}

/// Where every thread of a frozen dock stands, in `to`: the log alone never told
/// what it was waiting for. Stays on this PC.
fn hang_dump(process: HANDLE, pid: u32, to: &Path) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::System::Diagnostics::Debug::{MiniDumpWithThreadInfo, MiniDumpWriteDump};
    let Ok(f) = std::fs::File::create(to) else { return false };
    unsafe { MiniDumpWriteDump(process, pid, HANDLE(f.as_raw_handle()), MiniDumpWithThreadInfo, None, None, None) }.is_ok()
}

/// Where the next freeze is written in `dir`; only the last 3 are kept, this one included.
fn dump_file(dir: &Path) -> PathBuf {
    const HEAD: &str = "LiqWin-hang-";
    let mut old: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(HEAD) && n.ends_with(".dmp")))
        .map(|e| e.path())
        .collect();
    old.sort(); // by the time in the name
    for p in old.iter().rev().skip(2) {
        let _ = std::fs::remove_file(p);
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    dir.join(format!("{HEAD}{now}.dmp"))
}

pub fn run_guardian(pid: u32) {
    use windows::Win32::System::Threading::{GetExitCodeProcess, PROCESS_QUERY_INFORMATION, PROCESS_TERMINATE, PROCESS_VM_READ};
    let started = std::time::Instant::now();
    let mut code = 0u32;
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_TERMINATE, false, pid) {
            // Wake every second to look for a frozen window; killed after ~8 s of it.
            let mut frozen = 0;
            let mut waited = WaitForSingleObject(h, 1000);
            while waited == WAIT_TIMEOUT {
                frozen = if started.elapsed() > std::time::Duration::from_secs(20) && dock_hung(pid) { frozen + 1 } else { 0 };
                if frozen >= 8 {
                    let raw = h.0 as isize;
                    let to = dump_file(&std::env::temp_dir());
                    let name = to.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let (done, wait) = std::sync::mpsc::channel();
                    std::thread::spawn(move || done.send(hang_dump(HANDLE(raw as _), pid, &to)));
                    let saved = matches!(wait.recv_timeout(std::time::Duration::from_secs(10)), Ok(true));
                    crate::life_log(&format!("guardian: dock window frozen, killing it ({name}: {saved})"));
                    let _ = TerminateProcess(h, HUNG_EXIT);
                    frozen = 0;
                }
                waited = WaitForSingleObject(h, 1000);
            }
            let _ = GetExitCodeProcess(h, &mut code);
            let _ = CloseHandle(h);
            if waited != WAIT_OBJECT_0 {
                return;
            }
        }
    }
    // "Restart the dock": a new instance takes over within a moment; don't flash the taskbar back.
    std::thread::sleep(std::time::Duration::from_secs(4));
    if dock_running() {
        return;
    }
    crate::life_log(&format!("guardian: dock {pid} gone (exit {code:#x}), taskbar restored"));
    repair_from_persisted();
    // A crash (Rust panic 101, or an SEH exception) — not "Exit", settings' "Quit" (0) or End task (1):
    // start the dock again.
    let crashed = code == 101 || code >= 0xC000_0000;
    let shutting_down = unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } != 0;
    // Every restart starts a new dock and with it a new guardian: the restart times travel along in
    // LGW_CRASHES (unix seconds, comma separated), inherited by the next guardian.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let times: Vec<u64> = std::env::var("LGW_CRASHES").unwrap_or_default().split(',').filter_map(|t| t.parse().ok()).filter(|&t| now.saturating_sub(t) < 3600).collect();
    if crashed && !shutting_down {
        let Some(wait) = restart_delay(times.len()) else {
            crate::life_log("guardian: too many crashes this hour, not restarting the dock");
            return;
        };
        std::thread::sleep(std::time::Duration::from_secs(wait));
        if let Ok(exe) = std::env::current_exe() {
            let dock = exe.with_file_name("LiqWin.exe");
            crate::life_log(&format!("guardian: restarting the dock (crash {} this hour)", times.len() + 1));
            let list = times.iter().chain([&now]).map(|t| t.to_string()).collect::<Vec<_>>().join(",");
            let _ = std::process::Command::new(if dock.exists() { dock } else { exe }).env("LGW_CRASHES", list).spawn();
        }
    }
}

/// Seconds to wait before restarting the dock after `recent` restarts within the last hour; None =
/// give up. Counted per hour, not per minute: a dock that freezes a minute after every start must
/// not restart forever. A driver reset keeps the GPU away for a while: wait longer every time.
fn restart_delay(recent: usize) -> Option<u64> {
    match recent {
        0 => Some(0),
        n if n < 6 => Some(15 << (n - 1)),
        _ => None,
    }
}

/// Is a dock instance running (its single-instance mutex exists)?
pub fn dock_running() -> bool {
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("Local\\LiqWin.Dock")) }
        .map(|h| unsafe { CloseHandle(h) })
        .is_ok()
}

/// Set before a "Restart the dock" exit: leave the taskbar hidden for the next instance.
pub static RESTARTING: AtomicBool = AtomicBool::new(false);

/// The next instance after a restart: take over the persisted original state instead of
/// repairing (which would show the taskbar for a moment).
pub fn adopt_persisted() -> bool {
    match read_persisted() {
        Some(prev) => {
            ORIGINAL.store(prev.state, Ordering::SeqCst);
            true
        }
        None => false,
    }
}

// ------------------------------------------------------------------ open windows

pub struct OpenWindow {
    pub hwnd: HWND,
    pub title: String,
    pub exe: String,
    /// Application User Model ID of a packaged (Store / MSIX) app.
    pub aumid: Option<String>,
}

/// Application User Model ID of a packaged process (None for classic desktop apps).
fn process_aumid(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut len = 0u32;
        let mut out = None;
        if GetApplicationUserModelId(h, &mut len, None) == ERROR_INSUFFICIENT_BUFFER && len > 0 {
            let mut buf = vec![0u16; len as usize];
            if GetApplicationUserModelId(h, &mut len, Some(PWSTR(buf.as_mut_ptr()))).is_ok() {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                out = Some(String::from_utf16_lossy(&buf[..end]));
            }
        }
        let _ = CloseHandle(h);
        out.filter(|s| !s.is_empty())
    }
}

fn process_path(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if ok { String::from_utf16_lossy(&buf[..len as usize]) } else { String::new() }
    }
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut c: u32 = 0;
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut c as *mut u32 as _, 4).is_ok() && c != 0 }
}

/// Same rules as the Windows taskbar: visible, uncloaked, unowned (or WS_EX_APPWINDOW), titled.
fn is_taskbar_window(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || is_cloaked(hwnd) {
            return false;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let app = ex & WS_EX_APPWINDOW.0 != 0;
        if ex & WS_EX_TOOLWINDOW.0 != 0 && !app {
            return false;
        }
        let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
        if !owner.is_invalid() && !app {
            return false;
        }
        if ex & WS_EX_NOACTIVATE.0 != 0 && !app {
            return false;
        }
        GetWindowTextLengthW(hwnd) > 0
    }
}

unsafe extern "system" fn child_pid_proc(hwnd: HWND, lp: LPARAM) -> BOOL {
    let state = unsafe { &mut *(lp.0 as *mut (u32, Option<u32>)) };
    let pid = window_pid(hwnd);
    if pid != state.0 {
        state.1 = Some(pid);
        return BOOL(0);
    }
    BOOL(1)
}

unsafe extern "system" fn windows_proc(hwnd: HWND, lp: LPARAM) -> BOOL {
    let out = unsafe { &mut *(lp.0 as *mut Vec<OpenWindow>) };
    if is_taskbar_window(hwnd) {
        let mut pid = window_pid(hwnd);
        if pid != unsafe { GetCurrentProcessId() } {
            let mut exe = process_path(pid);
            // Store apps live in ApplicationFrameHost; the real process owns a child window.
            if exe.to_ascii_lowercase().ends_with("applicationframehost.exe") {
                let mut st: (u32, Option<u32>) = (pid, None);
                unsafe {
                    let _ = EnumChildWindows(Some(hwnd), Some(child_pid_proc), LPARAM(&mut st as *mut _ as isize));
                }
                if let Some(real) = st.1 {
                    pid = real;
                    exe = process_path(pid);
                }
            }
            let len = unsafe { GetWindowTextLengthW(hwnd) };
            let mut buf = vec![0u16; len as usize + 1];
            let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
            // Only packaged apps live under WindowsApps: skip the extra OpenProcess for the rest.
            let aumid = if exe.to_ascii_lowercase().contains(r"\windowsapps\") { process_aumid(pid) } else { None };
            out.push(OpenWindow { hwnd, title: String::from_utf16_lossy(&buf[..n.max(0) as usize]), exe, aumid });
        }
    }
    BOOL(1)
}

pub fn open_windows() -> Vec<OpenWindow> {
    let mut out = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(windows_proc), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

/// The window of `hwnds` used last (nearest the front). All minimized: the first one.
pub fn last_used(hwnds: &[HWND]) -> Option<HWND> {
    unsafe extern "system" fn each(h: HWND, out: LPARAM) -> windows::core::BOOL {
        unsafe { (*(out.0 as *mut Vec<HWND>)).push(h) };
        true.into()
    }
    let mut z: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut z as *mut _ as isize)); // front to back
    }
    z.retain(|h| hwnds.contains(h));
    let state: Vec<(bool, bool)> = z
        .iter()
        .map(|h| unsafe { (IsIconic(*h).as_bool(), GetWindowLongPtrW(*h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0) })
        .collect();
    front(&state).map(|i| z[i]).or(hwnds.first().copied())
}

/// Index of the front-most window of `z` = front-to-back (minimized, always on top). One that is always
/// on top (a picture-in-picture video) is in front without having been used: only when nothing else is open.
fn front(z: &[(bool, bool)]) -> Option<usize> {
    z.iter().position(|w| *w == (false, false)).or_else(|| z.iter().position(|w| !w.0))
}

/// Target exe of a .lnk (needs COM initialised on this thread).
pub fn resolve_shortcut(path: &Path) -> Option<String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let p = wide(&path.to_string_lossy());
        persist.Load(PCWSTR(p.as_ptr()), STGM_READ).ok()?;
        let mut buf = vec![0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let t = String::from_utf16_lossy(&buf[..end]);
        (!t.is_empty()).then_some(t)
    }
}

/// Where a .lnk takes its icon from: its own icon location, else its target. Lets the dock draw
/// the program's icon instead of the shell's shortcut icon (which carries the arrow overlay).
pub fn shortcut_icon_source(path: &Path) -> Option<(String, i32)> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let p = wide(&path.to_string_lossy());
        persist.Load(PCWSTR(p.as_ptr()), STGM_READ).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut idx = 0i32;
        let loc = link.GetIconLocation(&mut buf, &mut idx).ok().map(|_| {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..end])
        });
        let loc = loc.filter(|l| !l.is_empty()).map(|l| expand_env(&l));
        match loc {
            Some(l) if Path::new(&l).exists() => Some((l, idx)),
            _ => resolve_shortcut(path).filter(|t| Path::new(t).exists()).map(|t| (t, 0)),
        }
    }
}

/// %VAR% expansion for icon locations such as "%ProgramFiles%\App\app.exe".
fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(a) = rest.find('%') {
        out.push_str(&rest[..a]);
        let after = &rest[a + 1..];
        match after.find('%') {
            Some(b) => {
                let name = &after[..b];
                out.push_str(&std::env::var(name).unwrap_or_else(|_| format!("%{name}%")));
                rest = &after[b + 1..];
            }
            None => {
                out.push_str(&rest[a..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Click on a running app: restore if minimised, minimise if it was the active one, else focus.
pub fn activate(hwnd: HWND, was_foreground: bool) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
            focus(hwnd);
        } else if was_foreground {
            let _ = ShowWindowAsync(hwnd, SW_MINIMIZE);
        } else {
            focus(hwnd);
        }
    }
}

fn focus(hwnd: HWND) {
    unsafe {
        if !SetForegroundWindow(hwnd).as_bool() {
            SwitchToThisWindow(hwnd, true);
        }
    }
}

/// Foreground window if it belongs to another process (the dock itself steals focus on click).
pub fn external_foreground() -> Option<HWND> {
    let h = unsafe { GetForegroundWindow() };
    (!h.is_invalid() && window_pid(h) != unsafe { GetCurrentProcessId() }).then_some(h)
}

/// True fullscreen (game, video, kiosk): covers its whole monitor and has no window frame. With the
/// taskbar hidden a *maximized* window covers the monitor too, but keeps its caption / resize frame;
/// a maximized borderless popup (a game's windowed fullscreen) still counts. Like WinGlass `should_hide_for`.
pub fn is_fullscreen_style(covers: bool, zoomed: bool, caption: bool, thick_frame: bool) -> bool {
    covers && !caption && !(zoomed && thick_frame)
}

/// `is_fullscreen_style` for a live window; also returns whether its monitor is the primary one.
pub fn fullscreen_window(h: HWND) -> (bool, bool) {
    unsafe {
        let mut r = RECT::default();
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetWindowRect(h, &mut r).is_err() || !GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
            return (false, false);
        }
        let m = mi.rcMonitor;
        let covers = r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom;
        let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
        let fs = is_fullscreen_style(
            covers,
            IsZoomed(h).as_bool(),
            style & WS_CAPTION.0 == WS_CAPTION.0,
            style & WS_THICKFRAME.0 != 0,
        );
        (fs, mi.dwFlags & MONITORINFOF_PRIMARY != 0)
    }
}

/// A fullscreen game or video in front, on the dock's (primary) monitor; desktop excluded.
pub fn fullscreen_in_front() -> bool {
    unsafe {
        let h = GetForegroundWindow();
        if h.is_invalid() || window_pid(h) == GetCurrentProcessId() {
            return false;
        }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(h, &mut cls) as usize;
        let cls = String::from_utf16_lossy(&cls[..n]);
        if SHELL_CLASSES.contains(&cls.as_str()) {
            return false;
        }
        let (fs, primary) = fullscreen_window(h);
        if !primary {
            return false;
        }
        // Exclusive fullscreen may keep a caption style: then Windows' D3D / presentation state vouches for it.
        fs || (covers_monitor(h) && !IsZoomed(h).as_bool() && d3d_fullscreen())
    }
}

/// Shell surfaces that cover the screen but are never a "fullscreen app" (from WinGlass `should_hide_for`).
const SHELL_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "XamlExplorerHostIslandWindow",
    "MultitaskingViewFrame",
    "TaskSwitcherWnd",
    "TaskSwitcherOverlayWnd",
    "ForegroundStaging",
    "Windows.UI.Core.CoreWindow",
    "NotifyIconOverflowWindow",
    "TopLevelWindowForOverflowXamlIsland",
];

fn covers_monitor(h: HWND) -> bool {
    unsafe {
        let mut r = RECT::default();
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetWindowRect(h, &mut r).is_err() || !GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
            return false;
        }
        let m = mi.rcMonitor;
        r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
    }
}

fn d3d_fullscreen() -> bool {
    use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN};
    unsafe { SHQueryUserNotificationState() }.is_ok_and(|s| s == QUNS_RUNNING_D3D_FULL_SCREEN || s == QUNS_PRESENTATION_MODE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    #[test]
    fn a_frozen_process_leaves_a_dump() {
        use std::os::windows::io::AsRawHandle;
        let mut child = std::process::Command::new("ping").args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let to = std::env::temp_dir().join(format!("liqwin-test-{}.dmp", child.id()));
        std::thread::sleep(std::time::Duration::from_millis(500)); // a process still starting cannot be read
        let ok = hang_dump(HANDLE(child.as_raw_handle()), child.id(), &to);
        let _ = child.kill();
        let head = std::fs::read(&to).unwrap_or_default();
        let _ = std::fs::remove_file(&to);
        assert!(ok && head.starts_with(b"MDMP"));
    }

    #[test]
    fn only_the_last_three_dumps_stay() {
        let dir = std::env::temp_dir().join(format!("liqwin-dumps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["LiqWin-hang-1000000001.dmp", "LiqWin-hang-1000000002.dmp", "LiqWin-hang-1000000003.dmp", "other.dmp"] {
            std::fs::write(dir.join(n), "x").unwrap();
        }
        std::fs::write(dump_file(&dir), "x").unwrap();
        let mut left: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((left.len(), left[0].as_str(), left[1].as_str(), left[3].as_str()), (4, "LiqWin-hang-1000000002.dmp", "LiqWin-hang-1000000003.dmp", "other.dmp"));
    }

    #[test]
    fn a_click_picks_the_front_window_not_a_floating_video() {
        assert_eq!(front(&[(false, true), (true, false), (false, false)]), Some(2));
        assert_eq!(front(&[(true, false), (false, true)]), Some(1));
        assert_eq!(front(&[(true, false)]), None);
    }

    #[test]
    fn persisted_state_round_trips_and_reads_the_old_format() {
        let p = Persisted { state: 2, appbar: Some(1234) };
        assert_eq!(parse_persisted(&format_persisted(&p)), Some(p));
        assert_eq!(parse_persisted("0\n0"), Some(Persisted { state: 0, appbar: None }));
        // Files written before the AppBar existed hold just the state.
        assert_eq!(parse_persisted("2"), Some(Persisted { state: 2, appbar: None }));
        assert_eq!(parse_persisted("junk"), None);
    }

    #[test]
    fn only_the_primary_taskbar_is_managed_by_default() {
        assert!(is_managed_class("Shell_TrayWnd", false));
        assert!(!is_managed_class("Shell_SecondaryTrayWnd", false));
        assert!(is_managed_class("Shell_SecondaryTrayWnd", true));
        assert!(!is_managed_class("Notepad", true));
    }

    #[test]
    fn appbar_strip_and_work_area() {
        let mon = r(0, 0, 1920, 1080);
        assert_eq!(appbar_rect(mon, false, 76).top, 1004);
        assert_eq!(appbar_rect(mon, true, 76).bottom, 76);
        // Windows applied the reservation: add it back.
        assert_eq!(unreserve(r(0, 0, 1920, 1004), mon, false, 76).bottom, 1080);
        assert_eq!(unreserve(r(0, 76, 1920, 1080), mon, true, 76).top, 0);
        // Not applied yet: unchanged.
        assert_eq!(unreserve(mon, mon, false, 76).bottom, 1080);
        // Another bar (40 px) shares the edge: only ours is added back.
        assert_eq!(unreserve(r(0, 0, 1920, 964), mon, false, 76).bottom, 1040);
    }

    #[test]
    fn crash_restarts_back_off_then_stop() {
        assert_eq!(restart_delay(0), Some(0));
        assert_eq!(restart_delay(1), Some(15));
        assert_eq!(restart_delay(5), Some(240));
        assert_eq!(restart_delay(6), None);
    }

    #[test]
    fn ex_style_is_restored_only_when_needed() {
        let (tool, noact, app) = (WS_EX_TOOLWINDOW.0, WS_EX_NOACTIVATE.0, WS_EX_APPWINDOW.0);
        // The style seen on the live window: APPWINDOW on, TOOLWINDOW / NOACTIVATE gone.
        let fixed = fix_ex_style(0x40118, tool | noact, app).unwrap();
        assert_eq!(fixed & (tool | noact), tool | noact);
        assert_eq!(fixed & app, 0);
        assert_eq!(fix_ex_style(fixed, tool | noact, app), None);
    }

    #[test]
    fn maximized_windows_are_not_fullscreen() {
        // Maximized app (caption + resize frame) with the taskbar hidden: covers the monitor, not fullscreen.
        assert!(!is_fullscreen_style(true, true, true, true));
        // Chromium-style maximized window without WS_CAPTION but with a resize frame.
        assert!(!is_fullscreen_style(true, true, false, true));
        // Borderless game / F11 video: fullscreen, maximized or not.
        assert!(is_fullscreen_style(true, false, false, false));
        assert!(is_fullscreen_style(true, true, false, false));
        // Captioned window resized over the screen, or anything not covering it.
        assert!(!is_fullscreen_style(true, false, true, true));
        assert!(!is_fullscreen_style(false, false, false, false));
    }

    /// Throwaway windows: a captioned window stretched over the monitor is not fullscreen, a
    /// borderless popup covering it is.
    #[test]
    #[ignore = "creates real windows"]
    fn live_windows() {
        use super::*;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        unsafe {
            let inst = GetModuleHandleW(None).unwrap();
            let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let make = |style: WINDOW_STYLE| {
                CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), w!("fs-test"), style, 0, 0, w, h, None, None, Some(inst.into()), None).unwrap()
            };
            let framed = make(WS_OVERLAPPEDWINDOW);
            let popup = make(WS_POPUP);
            assert!(!fullscreen_window(framed).0);
            assert!(fullscreen_window(popup).0);
            let _ = DestroyWindow(framed);
            let _ = DestroyWindow(popup);
        }
    }
}
