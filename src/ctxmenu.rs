//! Windows' own right-click menus for dock and tray apps: a window's system menu ("Window menu")
//! and the Explorer context menu of an app's shortcut / exe / AppsFolder item ("More options":
//! Open file location, Run as administrator, Properties, Pin to Start…).
//!
//! Each menu runs on its own STA thread with a hidden owner window (the menu's modal loop pumps
//! that thread's messages), so the dock keeps painting. The owner forwards owner-drawn / submenu
//! messages ("Send to", "Open with") to the shell menu via IContextMenu2/3.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use windows::core::{w, Interface, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IContextMenu, IContextMenu2, IContextMenu3, ILFree, IShellFolder, SHBindToParent, SHParseDisplayName,
    CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX,
};
use windows::Win32::UI::WindowsAndMessaging::*;

/// `CMIC_MASK_UNICODE` (missing from the bindings): the W fields of CMINVOKECOMMANDINFOEX are valid.
const CMIC_MASK_UNICODE: u32 = 0x4000;

/// One native menu at a time: the generation of the menu being shown, 0 = none. A menu clears it
/// early (before a command that may block on a UAC prompt) and again when its thread ends; by
/// then a newer menu may own it, which only that newer menu may clear.
static BUSY: AtomicU64 = AtomicU64::new(0);
static NEXT_GEN: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// Generation of the menu this thread runs.
    static GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// This thread's menu is done: free BUSY unless a newer menu already took it.
fn release(gen: u64) {
    let _ = BUSY.compare_exchange(gen, 0, Ordering::SeqCst, Ordering::SeqCst);
}

/// How the last shell menu ended (for the popup it was opened from).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    /// A command was chosen.
    Picked,
    /// Closed without a choice, by Escape or a click on one of our own windows.
    Stayed,
    /// Closed by going somewhere else.
    Left,
}

static END: AtomicU8 = AtomicU8::new(End::Left as u8);

/// A menu is being shown.
pub fn busy() -> bool {
    BUSY.load(Ordering::SeqCst) != 0
}

/// How the last menu ended; meaningful once `busy` is false again.
pub fn end() -> End {
    match END.load(Ordering::SeqCst) {
        0 => End::Picked,
        1 => End::Stayed,
        _ => End::Left,
    }
}

fn set_end(e: End) {
    END.store(e as u8, Ordering::SeqCst);
    tell_dock(e as usize);
}

/// In the helper: how its menu ended.
fn tell_dock(how: usize) {
    if let Some((dock, _)) = HELPER.with(|h| h.get()) {
        unsafe {
            let _ = PostMessageW(Some(HWND(dock as _)), WM_MENU_ENDED, WPARAM(how), LPARAM(0));
        }
    }
}

/// Escape is down, or the cursor is over a window of this process.
fn dismissed_here() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let (mut pid, mut own) = (0, std::process::id());
        GetWindowThreadProcessId(WindowFromPoint(pt), Some(&mut pid));
        if let Some((dock, _)) = HELPER.with(|h| h.get()) {
            GetWindowThreadProcessId(HWND(dock as _), Some(&mut own));
        }
        // High bit = down now; the low bit ("pressed since the last call") is stale and unreliable.
        GetAsyncKeyState(VK_ESCAPE.0 as i32) < 0 || pid == own
    }
}

thread_local! {
    /// Shell menu being tracked on this thread, for the owner window's menu messages.
    static ACTIVE: RefCell<(Option<IContextMenu3>, Option<IContextMenu2>)> = const { RefCell::new((None, None)) };
}

/// The system menu (Restore / Move / Size / Minimize / Maximize / Close) of `hwnd`, at the cursor.
pub fn window_menu(hwnd: HWND) {
    let raw = hwnd.0 as isize;
    run(move |owner, pt| system_menu(HWND(raw as _), owner, pt));
}

/// Explorer's context menu of `target` (a path or a shell parsing name such as
/// `shell:AppsFolder\<AUMID>`), at the cursor.
pub fn shell_menu(target: String) {
    shell_menu_with(target, None);
}

/// A row of the dock's own: its text and what it does (on the menu's thread).
pub type Extra = (String, Box<dyn FnOnce() + Send>);

/// `shell_menu` with `extra` as the first row.
pub fn shell_menu_with(target: String, extra: Option<Extra>) {
    run(move |owner, pt| {
        let (label, act) = extra.unzip();
        let label = label.unwrap_or_default();
        let helped = if crate::elevate::elevated() { helper_menu(&target, &label, owner, pt) } else { None };
        let own = helped.unwrap_or_else(|| shell_context_menu(&target, &label, owner, pt).unwrap_or(false));
        if let Some(act) = act.filter(|_| own) {
            act();
        }
    });
}

/// Command id of the dock's own row: after every id the shell may use.
const OWN_ROW: u32 = 0x8000;
/// `WM_MENU_ENDED` wParam: the dock's own row was chosen.
const OWN_PICKED: usize = 3;

/// `WM_MENU_ENDED` (wParam = `End`): the helper's menu closed.
const WM_MENU_ENDED: u32 = WM_APP + 1;

/// The menu from a process with Explorer's rights, so nothing chosen in it starts as administrator
/// ("Run as administrator" still asks). Returns when the menu is closed: whether the dock's own row
/// `label` ("" = none) was chosen; None: no helper.
fn helper_menu(target: &str, label: &str, owner: HWND, pt: POINT) -> Option<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::INFINITE;
    unsafe {
        let _ = ChangeWindowMessageFilterEx(owner, WM_MENU_ENDED, MSGFLT_ALLOW, None);
        let shift = (GetKeyState(VK_SHIFT.0 as i32) < 0 || shift_down()) as u8;
        let args = format!("{} {} {} {} {} {shift} {}", crate::elevate::MENU_FLAG, crate::elevate::hex(target), owner.0 as isize, pt.x, pt.y, crate::elevate::hex(label));
        let Some(child) = crate::elevate::as_explorer(&args) else { return None };
        loop {
            let ended = MsgWaitForMultipleObjects(Some(&[HANDLE(child.as_raw_handle())]), false, INFINITE, QS_ALLINPUT).0 == 0;
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                if m.message == WM_MENU_ENDED {
                    set_end(match m.wParam.0 {
                        0 | OWN_PICKED => End::Picked,
                        1 => End::Stayed,
                        _ => End::Left,
                    });
                    return Some(m.wParam.0 == OWN_PICKED);
                }
                DispatchMessageW(&m);
            }
            if ended {
                return Some(false);
            }
        }
    }
}

fn shift_down() -> bool {
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(VK_SHIFT.0 as i32) < 0 }
}

thread_local! {
    /// In the helper: the dock's owner window to tell, and whether Shift was held.
    static HELPER: std::cell::Cell<Option<(isize, bool)>> = const { std::cell::Cell::new(None) };
}

/// The `MENU_FLAG` process.
pub fn run_helper(args: &[String]) {
    let n = |i: usize| args.get(i).and_then(|a| a.parse::<isize>().ok()).unwrap_or(0);
    let Some(target) = args.first().and_then(|a| crate::elevate::unhex(a)) else { return };
    HELPER.with(|h| h.set(Some((n(1), n(4) != 0))));
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Some(owner) = owner_window() else { return };
        let _ = SetForegroundWindow(owner);
        let label = args.get(5).and_then(|a| crate::elevate::unhex(a)).unwrap_or_default();
        let _ = shell_context_menu(&target, &label, owner, POINT { x: n(2) as i32, y: n(3) as i32 });
        // A Properties sheet lives in this process: stay while it shows a window.
        let mut idle = 0;
        while idle < 40 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            idle = if own_window_shown() { 0 } else { idle + 1 };
        }
    }
}

/// This process shows a window.
fn own_window_shown() -> bool {
    unsafe extern "system" fn each(h: HWND, found: LPARAM) -> windows::core::BOOL {
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == std::process::id() && IsWindowVisible(h).as_bool() {
                *(found.0 as *mut bool) = true;
            }
            (!*(found.0 as *const bool)).into()
        }
    }
    let mut found = false;
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut bool as isize));
    }
    found
}

fn run(job: impl FnOnce(HWND, POINT) + Send + 'static) {
    let gen = NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    if BUSY.compare_exchange(0, gen, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return;
    }
    set_end(End::Left);
    let spawned = std::thread::Builder::new().name("glass-ctxmenu".into()).spawn(move || {
        GEN.with(|g| g.set(gen));
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        if let Some(owner) = owner_window() {
            unsafe {
                // We received the last input (the click), so we may take the foreground: required for
                // the menu to close when the user clicks elsewhere.
                let _ = SetForegroundWindow(owner);
            }
            // A panicking job must not leave BUSY set (no menu would ever open again).
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(owner, pt)));
            unsafe {
                let _ = DestroyWindow(owner);
            }
        }
        if com {
            unsafe { CoUninitialize() };
        }
        release(gen);
    });
    if spawned.is_err() {
        release(gen);
    }
}

unsafe extern "system" fn owner_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        let handled = ACTIVE.with(|a| {
            let a = a.borrow();
            if let Some(cm3) = &a.0 {
                let mut r = LRESULT(0);
                return unsafe { cm3.HandleMenuMsg2(msg, wp, lp, Some(&mut r)) }.is_ok().then_some(r);
            }
            if let Some(cm2) = &a.1 {
                return unsafe { cm2.HandleMenuMsg(msg, wp, lp) }.is_ok().then_some(LRESULT(0));
            }
            None
        });
        if let Some(r) = handled {
            return r;
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// A hidden tool window on this thread that owns the menu.
fn owner_window() -> Option<HWND> {
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    let class = w!("LiqWinMenuOwner");
    unsafe {
        let inst = GetModuleHandleW(None).ok()?;
        REGISTERED.call_once(|| {
            let wc = WNDCLASSW { lpfnWndProc: Some(owner_proc), hInstance: inst.into(), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
        });
        CreateWindowExW(WS_EX_TOOLWINDOW, class, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst.into()), None).ok()
    }
}

/// Which system-menu commands apply to a window in this state (Windows updates them itself on
/// WM_INITMENU, which never reaches another process's menu): (command, enabled).
fn system_menu_states(zoomed: bool, iconic: bool, style: u32) -> [(u32, bool); 5] {
    let normal = !zoomed && !iconic;
    [
        (SC_RESTORE, zoomed || iconic),
        (SC_MOVE, normal),
        (SC_SIZE, normal && style & WS_THICKFRAME.0 != 0),
        (SC_MINIMIZE, !iconic && style & WS_MINIMIZEBOX.0 != 0),
        (SC_MAXIMIZE, !zoomed && style & WS_MAXIMIZEBOX.0 != 0),
    ]
}

fn system_menu(target: HWND, owner: HWND, pt: POINT) {
    unsafe {
        let menu = GetSystemMenu(target, false);
        if menu.is_invalid() {
            return;
        }
        let style = GetWindowLongPtrW(target, GWL_STYLE) as u32;
        for (id, on) in system_menu_states(IsZoomed(target).as_bool(), IsIconic(target).as_bool(), style) {
            let _ = EnableMenuItem(menu, id, MF_BYCOMMAND | if on { MF_ENABLED } else { MF_GRAYED });
        }
        let _ = SetMenuDefaultItem(menu, SC_CLOSE, 0);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, None, owner, None).0 as u32;
        if cmd == 0 {
            return;
        }
        // Keyboard move / size act on the foreground window.
        if cmd == SC_MOVE || cmd == SC_SIZE {
            crate::shell::activate(target, false);
        }
        let _ = PostMessageW(Some(target), WM_SYSCOMMAND, WPARAM(cmd as usize), LPARAM(0));
    }
}

/// Some(true): the dock's own first row `label` ("" = none) was chosen.
fn shell_context_menu(target: &str, label: &str, owner: HWND, pt: POINT) -> Option<bool> {
    let (cm, menu) = build_shell_menu(target, owner)?;
    unsafe {
        if !label.is_empty() {
            let text = crate::wide(label);
            let _ = InsertMenuW(menu, 0, MF_BYPOSITION | MF_STRING, OWN_ROW as usize, PCWSTR(text.as_ptr()));
            let _ = InsertMenuW(menu, 1, MF_BYPOSITION | MF_SEPARATOR, 0, PCWSTR::null());
        }
        ACTIVE.with(|a| *a.borrow_mut() = (cm.cast().ok(), cm.cast().ok()));
        let cmd = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, pt.x, pt.y, owner, None).0 as u32;
        ACTIVE.with(|a| *a.borrow_mut() = (None, None));
        if cmd == OWN_ROW {
            END.store(End::Picked as u8, Ordering::SeqCst);
            tell_dock(OWN_PICKED);
            release(GEN.with(|g| g.get()));
            let _ = DestroyMenu(menu);
            return Some(true);
        }
        set_end(if cmd > 0 {
            End::Picked
        } else if dismissed_here() {
            End::Stayed
        } else {
            End::Left
        });
        // Before the command runs: it may block (elevation prompt), and the popup closes now.
        release(GEN.with(|g| g.get()));
        if cmd > 0 {
            let verb = (cmd - 1) as usize;
            // Only without a helper (no Explorer to take rights from): "Open" run from here would
            // give the app the dock's administrator rights.
            let mut name = [0u16; 64];
            let _ = cm.GetCommandString(verb, windows::Win32::UI::Shell::GCS_VERBW, None, windows::core::PSTR(name.as_mut_ptr() as _), name.len() as u32);
            if crate::elevate::elevated() && String::from_utf16_lossy(&name).trim_end_matches('\0').eq_ignore_ascii_case("open") {
                let _ = DestroyMenu(menu);
                crate::open(target);
                return Some(false);
            }
            let info = CMINVOKECOMMANDINFOEX {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
                // No owner: the owner window is destroyed right after, which would close a
                // Properties sheet it owned.
                hwnd: HWND::default(),
                lpVerb: PCSTR(verb as *const u8),
                lpVerbW: PCWSTR(verb as *const u16),
                nShow: SW_SHOWNORMAL.0,
                ptInvoke: pt,
                ..Default::default()
            };
            let _ = cm.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO);
        }
        let _ = DestroyMenu(menu);
    }
    Some(false)
}

/// Explorer's context menu of `target`, filled (command ids from 1).
fn build_shell_menu(target: &str, owner: HWND) -> Option<(IContextMenu, HMENU)> {
    let name = crate::wide(target);
    unsafe {
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(PCWSTR(name.as_ptr()), None, &mut pidl, 0, None).ok()?;
        if pidl.is_null() {
            return None;
        }
        let out = (|| {
            let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
            let folder: IShellFolder = SHBindToParent(pidl, Some(&mut child)).ok()?;
            let cm: IContextMenu = folder.GetUIObjectOf(owner, &[child as *const ITEMIDLIST], None).ok()?;
            let menu = CreatePopupMenu().ok()?;
            // Shift held: extended verbs (Copy as path…), like Explorer.
            let extended = GetKeyState(VK_SHIFT.0 as i32) < 0 || HELPER.with(|h| h.get()).is_some_and(|h| h.1);
            let flags = CMF_NORMAL | if extended { CMF_EXTENDEDVERBS } else { 0 };
            if cm.QueryContextMenu(menu, 0, 1, 0x7FFF, flags).is_err() {
                let _ = DestroyMenu(menu);
                return None;
            }
            Some((cm, menu))
        })();
        ILFree(Some(pidl as *const ITEMIDLIST));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_menu_follows_the_window_state() {
        let all = (WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0) as u32;
        let on = |s: [(u32, bool); 5], id: u32| s.iter().find(|x| x.0 == id).unwrap().1;
        let normal = system_menu_states(false, false, all);
        assert!(!on(normal, SC_RESTORE) && on(normal, SC_MOVE) && on(normal, SC_SIZE) && on(normal, SC_MAXIMIZE));
        let max = system_menu_states(true, false, all);
        assert!(on(max, SC_RESTORE) && !on(max, SC_MOVE) && !on(max, SC_SIZE) && !on(max, SC_MAXIMIZE) && on(max, SC_MINIMIZE));
        let min = system_menu_states(false, true, all);
        assert!(on(min, SC_RESTORE) && !on(min, SC_MINIMIZE) && on(min, SC_MAXIMIZE));
        // A fixed-size dialog-like window: no size / maximize even when normal.
        let fixed = system_menu_states(false, false, 0);
        assert!(!on(fixed, SC_SIZE) && !on(fixed, SC_MAXIMIZE) && !on(fixed, SC_MINIMIZE));
    }

    /// Builds (never shows) Explorer's menu of notepad.exe on an STA thread with a throwaway owner.
    #[test]
    #[ignore = "uses the real shell"]
    fn shell_menu_has_explorer_verbs() {
        std::thread::spawn(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let owner = owner_window().unwrap();
            for target in [r"C:\Windows\notepad.exe", r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"] {
                let (_, menu) = build_shell_menu(target, owner).expect(target);
                let n = GetMenuItemCount(Some(menu));
                let _ = DestroyMenu(menu);
                assert!(n > 1, "{target}: only {n} items");
            }
            let _ = DestroyWindow(owner);
        })
        .join()
        .unwrap();
    }
}
