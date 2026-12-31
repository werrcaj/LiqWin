//! The installed dock runs as administrator, so it can also act on windows of elevated apps
//! (Windows blocks that from below). What it opens must not inherit that: `open` starts things
//! with Explorer's normal rights.
//!
//! Only a copy under Program Files elevates itself. An exe the user's own programs may overwrite
//! (a dev build, a copy in the user profile) must not be started elevated without a prompt: any
//! program could replace it and become administrator.

use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::sync::Mutex;

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Ole::RevokeDragDrop;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::wide;

/// `--open <target> [args]` (hex): the helper `open` starts with Explorer's rights.
pub const OPEN_FLAG: &str = "--liqwin-open";
/// `--autostart 1|0`: the elevated helper of `set_autostart`.
pub const AUTOSTART_FLAG: &str = "--liqwin-autostart";
/// `--menu <target> <owner window> <x> <y> <extended>`: Explorer's right-click menu, shown and run with normal rights.
pub const MENU_FLAG: &str = "--liqwin-menu";

pub fn elevated() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *E.get_or_init(|| unsafe {
        let mut t = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut t).is_err() {
            return false;
        }
        let (mut e, mut n) = (TOKEN_ELEVATION::default(), 0u32);
        let ok = GetTokenInformation(t, TokenElevation, Some(&mut e as *mut _ as _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut n).is_ok();
        let _ = CloseHandle(t);
        ok && e.TokenIsElevated != 0
    })
}

/// This exe is under Program Files: only administrators can change it.
pub fn protected() -> bool {
    let (Ok(exe), Some(base)) = (std::env::current_exe(), std::env::var_os("ProgramFiles")) else { return false };
    under(&exe.to_string_lossy(), &base.to_string_lossy())
}

fn under(exe: &str, base: &str) -> bool {
    let (exe, base) = (exe.to_lowercase(), base.to_lowercase());
    !base.is_empty() && exe.strip_prefix(base.trim_end_matches('\\')).is_some_and(|r| r.starts_with('\\'))
}

/// Runs this exe elevated with `args` (Windows asks the user). With `wait`, until it ends; true
/// when it succeeded.
pub fn run_self(args: &str, wait: bool) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let (exe, args) = (wide(&exe.to_string_lossy()), wide(args));
    unsafe {
        let mut i = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        if ShellExecuteExW(&mut i).is_err() {
            return false;
        }
        let mut code = 0u32;
        if wait {
            WaitForSingleObject(i.hProcess, INFINITE);
            let _ = GetExitCodeProcess(i.hProcess, &mut code);
        }
        let _ = CloseHandle(i.hProcess);
        code == 0
    }
}

/// Starting the installed dock without rights: start it elevated instead, through its logon task
/// (no prompt) or else asking. True = the elevated one is on its way, this process can end.
pub fn hand_over() -> bool {
    if elevated() || !protected() || crate::shell::dock_running() {
        return false;
    }
    (crate::autostart_task_elevated() && crate::hidden("schtasks", &["/Run", "/TN", crate::AUTOSTART_TASK])) || run_self("", false)
}

// ---------------------------------------------------------------- opening things

pub fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<String> {
    let b: Option<Vec<u8>> = (0..s.len() / 2).map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()).collect();
    String::from_utf8(b?).ok()
}

fn shell_open(verb: PCWSTR, target: &str, args: &str) {
    let (t, a) = (wide(target), wide(args));
    unsafe { ShellExecuteW(None, verb, PCWSTR(t.as_ptr()), if args.is_empty() { PCWSTR::null() } else { PCWSTR(a.as_ptr()) }, None, SW_SHOWNORMAL) };
}

/// Opens a file, app, link or `ms-settings:` page with normal rights.
pub fn open(target: &str, args: &str) {
    // Without Explorer there is nobody to take normal rights from: better opened than not at all.
    if !elevated() || as_explorer(&format!("{OPEN_FLAG} {} {}", hex(target), hex(args))).is_none() {
        // Not a terminal: it would be an administrator's without saying so.
        let low = target.to_lowercase();
        if !(elevated() && (low.ends_with("wt.exe") || low.ends_with("powershell.exe"))) {
            shell_open(w!("open"), target, args);
        }
    }
}

/// Starts `target` as administrator. From the elevated dock Windows would not ask; the helper has
/// normal rights, so it does: `target` may be a shortcut any program can change.
pub fn open_as_admin(target: &str) {
    if !elevated() || as_explorer(&format!("{OPEN_FLAG} {} {} runas", hex(target), hex("-"))).is_none() {
        shell_open(w!("runas"), target, "");
    }
}

/// The `OPEN_FLAG` process.
pub fn run_open(args: &[String]) {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
    let get = |i: usize| args.get(i).and_then(|a| unhex(a)).unwrap_or_default();
    match args.get(2).map(String::as_str) {
        Some("runas") => shell_open(w!("runas"), &get(0), ""),
        _ => shell_open(w!("open"), &get(0), &get(1)),
    }
}

/// Starts this exe as a child of Explorer: it gets Explorer's (not elevated) token. Its process.
pub fn as_explorer(args: &str) -> Option<OwnedHandle> {
    let exe = std::env::current_exe().ok()?;
    let mut cmd = wide(&format!("\"{}\" {args}", exe.display()));
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(GetShellWindow(), Some(&mut pid));
        let mut parent = OpenProcess(PROCESS_CREATE_PROCESS, false, pid).ok()?;
        let mut size = 0usize;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        let mut buf = vec![0u64; size.div_ceil(8)];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr() as _);
        let child = InitializeProcThreadAttributeList(Some(list), 1, None, &mut size).is_ok().then(|| {
            let mut si = STARTUPINFOEXW { lpAttributeList: list, ..Default::default() };
            si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            let mut pi = PROCESS_INFORMATION::default();
            let started = UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize, Some(&mut parent as *mut _ as _), std::mem::size_of::<HANDLE>(), None, None).is_ok()
                && CreateProcessW(None, Some(PWSTR(cmd.as_mut_ptr())), None, None, false, EXTENDED_STARTUPINFO_PRESENT, None, None, &si.StartupInfo, &mut pi).is_ok();
            if started {
                // The click was ours: pass on the right to come to the front.
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = CloseHandle(pi.hThread);
            }
            DeleteProcThreadAttributeList(list);
            started.then(|| OwnedHandle::from_raw_handle(pi.hProcess.0))
        });
        let _ = CloseHandle(parent);
        child.flatten()
    }
}

/// Explorer with `path` selected.
pub fn reveal(path: &str) {
    if elevated() {
        open("explorer.exe", &format!("/select,\"{path}\""));
    } else {
        let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{path}\"")).spawn();
    }
}

// ---------------------------------------------------------------- shared with normal processes

/// A named mutex the user's normal processes can open too: by default one made by an elevated
/// process is closed to them (the settings opened from a shortcut).
pub fn create_mutex(name: PCWSTR) -> windows::core::Result<HANDLE> {
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(w!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;IU)"), SDDL_REVISION_1, &mut sd, None)?;
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
        let h = CreateMutexW(Some(&sa), false, name);
        // Before anything else touches the last error: callers ask it for ERROR_ALREADY_EXISTS.
        let err = windows::Win32::Foundation::GetLastError();
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(sd.0)));
        windows::Win32::Foundation::SetLastError(err);
        h
    }
}

static DROPPED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
/// Where the cursor was at that drop (screen px): by the next frame it may be elsewhere.
static DROPPED_AT: Mutex<Option<POINT>> = Mutex::new(None);

pub fn take_drop_point() -> Option<POINT> {
    DROPPED_AT.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Files dropped on the elevated dock since the last call.
pub fn take_dropped() -> Vec<PathBuf> {
    std::mem::take(&mut *DROPPED.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Once, on the dock window's thread. Windows blocks OLE drag and drop from Explorer onto an
/// elevated window; the old WM_DROPFILES way still works when its messages are let through. Also
/// lets the settings, opened with normal rights, close the dock.
pub fn accept_from_below(hwnd: HWND) {
    if !elevated() {
        return;
    }
    unsafe {
        const WM_COPYGLOBALDATA: u32 = 0x49;
        for m in [WM_DROPFILES, WM_COPYDATA, WM_COPYGLOBALDATA, WM_CLOSE] {
            let _ = ChangeWindowMessageFilterEx(hwnd, m, MSGFLT_ALLOW, None);
        }
        let _ = RevokeDragDrop(hwnd);
        DragAcceptFiles(hwnd, true);
        let _ = SetWindowSubclass(hwnd, Some(drop_proc), 0x1D0C, 0);
    }
}

unsafe extern "system" fn drop_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    unsafe {
        if m == WM_DROPFILES {
            let drop = HDROP(wp.0 as _);
            let mut at = POINT::default();
            *DROPPED_AT.lock().unwrap_or_else(|e| e.into_inner()) = GetCursorPos(&mut at).is_ok().then_some(at);
            let files = (0..DragQueryFileW(drop, u32::MAX, None)).map(|i| {
                let mut b = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
                let n = DragQueryFileW(drop, i, Some(&mut b)) as usize;
                PathBuf::from(String::from_utf16_lossy(&b[..n]))
            });
            DROPPED.lock().unwrap_or_else(|e| e.into_inner()).extend(files);
            DragFinish(drop);
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, false);
            return LRESULT(0);
        }
        DefSubclassProc(h, m, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_program_files_is_protected() {
        let base = r"C:\Program Files";
        assert!(under(r"c:\program files\LiqWin\a.exe", base) && under(r"C:\Program Files\a.exe", r"C:\Program Files\"));
        assert!(!under(r"C:\Program Files Fake\a.exe", base) && !under(r"C:\Users\x\a.exe", base) && !under(r"C:\a.exe", ""));
    }

    #[test]
    fn targets_survive_the_command_line() {
        for s in ["", "C:\\Türkçe klasör\\a \"b\".exe", "ms-settings:network", "/select,\"C:\\x y\\\""] {
            assert_eq!(unhex(&hex(s)).as_deref(), Some(s));
        }
    }

    /// The helper route itself: a child of Explorer runs, without this process's administrator
    /// rights. Run it elevated to mean something.
    #[test]
    #[ignore = "starts a process"]
    fn a_child_of_explorer_has_normal_rights() {
        let f = std::env::temp_dir().join("lgw_rights.txt");
        let _ = std::fs::remove_file(&f);
        assert!(as_explorer("elevate::tests::child_says_its_rights --exact --ignored").is_some());
        let said = (0..50).find_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            std::fs::read_to_string(&f).ok().filter(|s| !s.is_empty())
        });
        let _ = std::fs::write(std::env::temp_dir().join("lgw_rights_result.txt"), format!("parent elevated {}, child {said:?}", elevated()));
        assert_eq!(said.as_deref(), Some("elevated false"));
    }

    #[test]
    #[ignore = "the child of the test above"]
    fn child_says_its_rights() {
        std::fs::write(std::env::temp_dir().join("lgw_rights.txt"), format!("elevated {}", elevated())).unwrap();
    }
}
