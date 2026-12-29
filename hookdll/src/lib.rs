//! lgw_hook.dll: makes minimize animations land on LiqWin's dock buttons.
//!
//! Windows asks the shell's "taskman" window (Explorer's task band) where a minimizing window goes
//! (HSHELL_GETMINRECT) and only lets Explorer itself change which window that is. The dock loads
//! this DLL into the taskman window's thread with `SetWindowsHookEx`; on its first call there the
//! hook replaces that ONE window's procedure (classic `SetWindowLongPtrW`, no comctl32: mixing our
//! comctl32 with Explorer's v6 is what crashed the first version, which subclassed every window of
//! the thread). From then on each such question is passed to the dock (message
//! "LiqWin_GetMinRect" to its "LiqWinDetails" window, 50 ms at most). No dock, or a
//! window the dock doesn't show: Explorer answers as always.
//!
//! The DLL pins itself in Explorer (its window procedure must outlive the hook) and stays until
//! Explorer restarts; without the dock it only forwards to Explorer's own procedure.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::{GetModuleHandleExW, GetModuleHandleW, GetProcAddress, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::*;

const HSHELL_GETMINRECT: usize = 5;

static DONE: AtomicBool = AtomicBool::new(false);
/// Explorer's own window procedure of the taskman window.
static OLD_PROC: AtomicIsize = AtomicIsize::new(0);
static SHELL_MSG: AtomicU32 = AtomicU32::new(0);
static ASK_MSG: AtomicU32 = AtomicU32::new(0);

#[repr(C)]
struct ShellHookInfo {
    hwnd: HWND,
    rc: RECT,
}

/// Where the dock says `target` minimizes to: the rect packed as four i16 (left, top, right,
/// bottom, low to high), 0 = not on the dock.
fn ask_dock(target: HWND) -> Option<RECT> {
    unsafe {
        let dock = FindWindowW(w!("LiqWinDetails"), PCWSTR::null()).ok()?;
        let mut r = 0usize;
        let ok = SendMessageTimeoutW(dock, ASK_MSG.load(Ordering::Relaxed), WPARAM(target.0 as usize), LPARAM(0), SMTO_ABORTIFHUNG, 50, Some(&mut r));
        if ok.0 == 0 || r == 0 {
            return None;
        }
        let part = |i: u32| (r >> (16 * i)) as u16 as i16 as i32;
        Some(RECT { left: part(0), top: part(1), right: part(2), bottom: part(3) })
    }
}

unsafe extern "system" fn taskman_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let shell = SHELL_MSG.load(Ordering::Relaxed);
    if shell != 0 && m == shell && wp.0 == HSHELL_GETMINRECT && lp.0 != 0 {
        let info = lp.0 as *mut ShellHookInfo;
        if let Some(rc) = ask_dock(unsafe { (*info).hwnd }) {
            unsafe { (*info).rc = rc };
            return LRESULT(1);
        }
    }
    let old: WNDPROC = unsafe { std::mem::transmute(OLD_PROC.load(Ordering::Relaxed)) };
    unsafe { CallWindowProcW(old, h, m, wp, lp) }
}

/// The window Windows asks about minimize targets (user32's undocumented GetTaskmanWindow).
fn taskman() -> Option<HWND> {
    unsafe {
        let user32 = GetModuleHandleW(w!("user32.dll")).ok()?;
        let f: unsafe extern "system" fn() -> HWND = std::mem::transmute(GetProcAddress(user32, s!("GetTaskmanWindow"))?);
        Some(f()).filter(|h| !h.is_invalid())
    }
}

/// Hook procedure (WH_CALLWNDPROC on the taskman window's thread). The first call pins the DLL and
/// takes over the taskman window's procedure; later calls only pass the message on.
#[no_mangle]
pub unsafe extern "system" fn CallWndHook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if !DONE.load(Ordering::SeqCst) {
        if let Some(t) = taskman().filter(|t| unsafe { GetWindowThreadProcessId(*t, None) } == unsafe { GetCurrentThreadId() }) {
            DONE.store(true, Ordering::SeqCst);
            unsafe {
                let mut me = HMODULE::default();
                let _ = GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, PCWSTR(CallWndHook as *const u16), &mut me);
                SHELL_MSG.store(RegisterWindowMessageW(w!("SHELLHOOK")), Ordering::Relaxed);
                ASK_MSG.store(RegisterWindowMessageW(w!("LiqWin_GetMinRect")), Ordering::Relaxed);
                let old = GetWindowLongPtrW(t, GWLP_WNDPROC);
                if old != 0 {
                    OLD_PROC.store(old, Ordering::SeqCst);
                    SetWindowLongPtrW(t, GWLP_WNDPROC, taskman_proc as usize as isize);
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}
