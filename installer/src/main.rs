//! LiqWin-Setup.exe: installs into Program Files (asks for administrator rights: the dock
//! runs elevated, so its exe must be out of reach of other programs), Start menu shortcut,
//! "Installed apps" entry. The same exe, copied as uninstall.exe, removes it again.
#![windows_subsystem = "windows"]

use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[path = "../../src/i18n.rs"]
#[allow(dead_code)]
mod i18n;
mod window;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::UI::WindowsAndMessaging::*;

const APP: &[u8] = include_bytes!("../../target/release/liqwin.exe");
const HOOK: &[u8] = include_bytes!("../../hookdll/target/release/lgw_hook.dll");
const LICENSES: [(&str, &[u8]); 2] = [
    ("LICENSE-WinGlass", include_bytes!("../../LICENSE-WinGlass")),
    ("LICENSE-liquid-glass-studio", include_bytes!("../../LICENSE-liquid-glass-studio")),
];
include!(concat!(env!("OUT_DIR"), "/extra.rs"));
const UNINSTALL_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\LiqWin";

/// Set on the elevated copy this program starts of itself.
const ELEVATED: &str = "--elevated";

/// Windows' own program `name`, by its full path: a bare name would first be looked for next to this
/// setup, and whatever lies in the downloads folder must not run as administrator.
fn system(name: &str) -> PathBuf {
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    PathBuf::from(String::from_utf16_lossy(&buf[..n])).join(name)
}

#[cfg(test)]
#[test]
fn windows_programs_are_found() {
    for name in ["taskkill.exe", "schtasks.exe", "reg.exe", "cmd.exe", POWERSHELL] {
        assert!(system(name).is_file(), "{name}");
    }
}

const POWERSHELL: &str = r"WindowsPowerShell\v1.0\powershell.exe";

fn run(cmd: impl AsRef<std::ffi::OsStr>, args: &[&str]) {
    let _ = Command::new(cmd).args(args).creation_flags(0x0800_0000).status(); // CREATE_NO_WINDOW
}

/// Stop a running dock. `taskkill` ends it with code 1, which its guardian does not treat as a
/// crash: it shows the taskbar again and exits.
fn stop_dock() {
    for exe in ["LiqWin.exe", "LiquidGlassWin.exe"] {
        run(system("taskkill.exe"), &["/F", "/IM", exe]);
    }
    std::thread::sleep(Duration::from_secs(7));
    for exe in ["LiqWinGuard.exe", "LiquidGlassWinGuard.exe"] {
        run(system("taskkill.exe"), &["/F", "/IM", exe]);
    }
    std::thread::sleep(Duration::from_secs(1));
}

fn env_dir(var: &str) -> io::Result<PathBuf> {
    std::env::var_os(var).map(PathBuf::from).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, var.to_string()))
}

/// Runs this exe again as administrator, with `more` arguments, and waits for it. True when it did
/// its job; false when it failed or the user said no.
fn elevate(more: &[String]) -> bool {
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::*;
    let Ok(exe) = std::env::current_exe() else { return false };
    let args = [&[ELEVATED.to_string()], more].concat().join(" ");
    let (exe, args) = (HSTRING::from(exe.as_os_str()), HSTRING::from(args));
    let verb = HSTRING::from("runas");
    let mut i = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    let mut code = 1;
    unsafe { ShellExecuteExW(&mut i).is_ok() && WaitForSingleObject(i.hProcess, INFINITE).0 == 0 && GetExitCodeProcess(i.hProcess, &mut code).is_ok() && code == 0 }
}

/// The dock was called LiquidGlassWin, its settings folder GlassDock: takes over those settings and
/// pictures (the old folder stays as a backup) and removes the old program. True when the settings
/// taken over want the dock started at sign-in.
fn take_over_old() -> io::Result<bool> {
    let (old, new) = (env_dir("APPDATA")?.join("GlassDock"), env_dir("APPDATA")?.join("LiqWin"));
    let mut autostart = false;
    if old.join("config.txt").exists() && !new.join("config.txt").exists() {
        std::fs::create_dir_all(new.join("stickers"))?;
        for sub in ["", "stickers"] {
            for f in std::fs::read_dir(old.join(sub)).into_iter().flatten().flatten().filter(|f| f.path().is_file()) {
                let to = new.join(sub).join(f.file_name());
                // The state of a running dock's taskbar is not a setting; the config goes last.
                if !to.exists() && f.file_name() != "taskbar_state.txt" && f.file_name() != "config.txt" {
                    std::fs::copy(f.path(), to)?;
                }
            }
        }
        let text = std::fs::read_to_string(old.join("config.txt"))?.replace(r"\GlassDock\", r"\LiqWin\");
        autostart = text.lines().any(|l| l.trim() == "autostart=1");
        std::fs::write(new.join("config.txt"), text)?;
    }
    Ok(autostart)
}

fn remove_old() {
    use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
    let Ok(dir) = env_dir("ProgramFiles").map(|p| p.join("LiquidGlassWin")) else { return };
    if !dir.join("LiquidGlassWin.exe").exists() {
        return;
    }
    run(system("schtasks.exe"), &["/Delete", "/TN", "LiquidGlassWin", "/F"]);
    run(system("reg.exe"), &["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "GlassDock", "/f"]);
    run(system("reg.exe"), &["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\RunOnce", "/v", "GlassDockRepair", "/f"]);
    run(system("reg.exe"), &["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\LiquidGlassWin", "/f"]);
    if let (Ok(menu), Ok(home)) = (start_menu_link(), env_dir("USERPROFILE")) {
        let _ = std::fs::remove_file(menu.with_file_name("LiquidGlassWin.lnk"));
        let _ = std::fs::remove_file(home.join(r"Desktop\LiquidGlassWin.lnk"));
    }
    // Only what that installer put there. Explorer may still hold the hook DLL: gone at the next start.
    for f in ["LiquidGlassWin.exe", "LiquidGlassWinGuard.exe", "lgw_hook3.dll", "LICENSE-WinGlass", "uninstall.exe"] {
        let f = dir.join(f);
        if f.exists() && std::fs::remove_file(&f).is_err() {
            let _ = unsafe { MoveFileExW(&HSTRING::from(f.as_os_str()), None, MOVEFILE_DELAY_UNTIL_REBOOT) };
        }
    }
    if std::fs::remove_dir(&dir).is_err() {
        let _ = unsafe { MoveFileExW(&HSTRING::from(dir.as_os_str()), None, MOVEFILE_DELAY_UNTIL_REBOOT) };
    }
}

fn start_menu_link() -> io::Result<PathBuf> {
    Ok(env_dir("APPDATA")?.join(r"Microsoft\Windows\Start Menu\Programs\LiqWin.lnk"))
}

/// The packed config with the paths of the PC it came from (its `#from` first line) turned into this
/// one's.
fn localize(text: &str, home: &str) -> String {
    match text.split_once('\n').and_then(|(first, rest)| Some((first.trim_end().strip_prefix("#from=")?, rest))) {
        Some((from, rest)) if !from.is_empty() => rest.replace(from, home),
        _ => text.to_string(),
    }
}

/// `text` with the settings chosen in the setup window: arguments `--set=key=value`.
fn choose(text: String, args: impl Iterator<Item = String>) -> String {
    args.filter_map(|a| a.strip_prefix("--set=").map(String::from)).fold(text, |text, set| {
        let key = set.split_inclusive('=').next().unwrap_or_default().to_string();
        text.lines().filter(|l| !l.starts_with(&key)).chain([set.as_str()]).map(|l| format!("{l}\n")).collect()
    })
}

/// The packed settings and pictures, the first time only: an update brings back no picture the user
/// deleted. True when the packed
/// settings went in and want the dock started at sign-in.
fn put_extra() -> io::Result<bool> {
    let mut autostart = false;
    let (base, home) = (env_dir("APPDATA")?.join("LiqWin"), env_dir("USERPROFILE")?);
    if base.join("config.txt").exists() {
        return Ok(false);
    }
    std::fs::create_dir_all(base.join("stickers"))?;
    for (name, data) in EXTRA {
        let to = base.join(name);
        if to.exists() {
            continue;
        }
        if *name == "config.txt" {
            let text = choose(localize(&String::from_utf8_lossy(data), &home.to_string_lossy()), std::env::args());
            autostart = text.lines().any(|l| l.trim() == "autostart=1");
            std::fs::write(&to, text)?;
        } else {
            std::fs::write(&to, data)?;
        }
    }
    Ok(autostart)
}

fn install(dir: &Path) -> io::Result<()> {
    stop_dock();
    let autostart = take_over_old()? | put_extra()?;
    std::fs::create_dir_all(dir)?;
    let exe = dir.join("LiqWin.exe");
    std::fs::write(&exe, APP)?;
    for (name, text) in LICENSES {
        std::fs::write(dir.join(name), text)?;
    }
    // Explorer keeps a loaded hook DLL locked until it restarts; the copy already there still works.
    let dll = dir.join("lgw_hook3.dll");
    if let Err(e) = std::fs::write(&dll, HOOK) {
        if !dll.exists() {
            return Err(e);
        }
    }
    let uninstaller = dir.join("uninstall.exe");
    std::fs::copy(std::env::current_exe()?, &uninstaller)?;
    // Paths go in through the environment: no quoting to get wrong for odd user names.
    let _ = Command::new(system(POWERSHELL))
        .args(["-NoProfile", "-NonInteractive", "-Command", "$s=(New-Object -ComObject WScript.Shell).CreateShortcut($env:LGW_LNK); $s.TargetPath=$env:LGW_EXE; $s.IconLocation=$env:LGW_EXE+',-1'; $s.Save()"])
        .env("LGW_LNK", start_menu_link()?)
        .env("LGW_EXE", &exe)
        .creation_flags(0x0800_0000)
        .status();
    let quoted = format!("\"{}\"", uninstaller.display());
    for (name, value) in [
        ("DisplayName", "LiqWin".to_string()),
        ("DisplayVersion", env!("CARGO_PKG_VERSION").to_string()),
        ("DisplayIcon", exe.display().to_string()),
        ("InstallLocation", dir.display().to_string()),
        ("UninstallString", quoted),
    ] {
        run(system("reg.exe"), &["add", UNINSTALL_KEY, "/v", name, "/d", &value, "/f"]);
    }
    remove_old();
    // The setting alone starts nothing: the dock makes its logon task.
    if autostart {
        run(&exe, &["--liqwin-autostart", "1"]);
    }
    Command::new(&exe).current_dir(dir).spawn()?;
    Ok(())
}

/// The desktop's folder: often not in the user's folder but in OneDrive's.
fn desktop() -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, SHGetKnownFolderPath, KNOWN_FOLDER_FLAG};
    // (Its few bytes are not given back: this program ends soon.)
    unsafe { SHGetKnownFolderPath(&FOLDERID_Desktop, KNOWN_FOLDER_FLAG(0), None).ok()?.to_string().ok().map(PathBuf::from) }
}

#[cfg(test)]
#[test]
fn the_desktop_is_found() {
    assert!(desktop().is_some_and(|d| d.is_dir()));
}

fn uninstall(dir: &Path) -> io::Result<()> {
    stop_dock();
    run(system("schtasks.exe"), &["/Delete", "/TN", "LiqWin", "/F"]);
    run(system("reg.exe"), &["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "LiqWin", "/f"]);
    run(system("reg.exe"), &["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run", "/v", "LiqWin", "/f"]);
    run(system("reg.exe"), &["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\RunOnce", "/v", "LiqWinRepair", "/f"]);
    run(system("reg.exe"), &["delete", UNINSTALL_KEY, "/f"]);
    // The log and the freeze dumps.
    for f in std::fs::read_dir(std::env::temp_dir()).into_iter().flatten().flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        if name == "LiqWin.log" || (name.starts_with("LiqWin-hang-") && name.ends_with(".dmp")) {
            let _ = std::fs::remove_file(f.path());
        }
    }
    let _ = std::fs::remove_file(start_menu_link()?);
    if let Some(desktop) = desktop() {
        let _ = std::fs::remove_file(desktop.join("LiqWin Settings.lnk"));
    }
    // This exe is inside `dir`: delete the folder from a shell that outlives it
    // and the window that says it is done.
    Command::new(system("cmd.exe"))
        .raw_arg(format!("/C for /L %i in (1,1,300) do @(ping -n 3 127.0.0.1 >nul & rmdir /S /Q \"{0}\" 2>nul & if not exist \"{0}\" exit)", dir.display()))
        .current_dir(std::env::temp_dir())
        .creation_flags(0x0800_0000)
        .spawn()?;
    Ok(())
}

#[cfg(test)]
#[test]
fn chosen_settings_replace_the_packed_ones() {
    let args = ["x", "--set=language=de", "--set=autostart=0"].map(String::from);
    assert_eq!(choose("language=en\ntint=2\nautostart=1\n".into(), args.into_iter()), "tint=2\nlanguage=de\nautostart=0\n");
}

#[cfg(test)]
#[test]
fn packed_paths_become_this_pcs() {
    let t = "#from=C:\\Users\\a\r\nsticker=C:\\Users\\a\\x.mp4\r\ntint=2\r\n";
    assert_eq!(localize(t, r"C:\Users\Ö b"), "sticker=C:\\Users\\Ö b\\x.mp4\r\ntint=2\r\n");
    assert_eq!(localize("tint=2\n", "x"), "tint=2\n");
}

#[cfg(test)]
#[test]
fn extras_land_once() {
    let t = std::env::temp_dir().join("lgw-new-pc");
    let _ = std::fs::remove_dir_all(&t);
    unsafe {
        std::env::set_var("APPDATA", t.join("Roaming"));
        std::env::set_var("USERPROFILE", &t);
    }
    let base = t.join("Roaming").join("LiqWin");
    // Settings and pictures of the old name come along, under the new one.
    let old = t.join("Roaming").join("GlassDock");
    std::fs::create_dir_all(old.join("stickers")).unwrap();
    std::fs::write(old.join("config.txt"), "autostart=1\nsticker=C:\\Roaming\\GlassDock\\stickers\\a.gif\n").unwrap();
    std::fs::write(old.join(r"stickers\a.gif"), "gif").unwrap();
    assert!(take_over_old().unwrap() && !take_over_old().unwrap());
    assert_eq!(std::fs::read_to_string(base.join("config.txt")).unwrap(), "autostart=1\nsticker=C:\\Roaming\\LiqWin\\stickers\\a.gif\n");
    assert_eq!(std::fs::read_to_string(base.join(r"stickers\a.gif")).unwrap(), "gif");
    // Settings are there: nothing is added, so no deleted picture comes back.
    put_extra().unwrap();
    assert_eq!(std::fs::read_dir(base.join("stickers")).unwrap().count(), 1);
    // A new PC.
    std::fs::remove_file(base.join("config.txt")).unwrap();
    put_extra().unwrap();
    for (name, data) in EXTRA.iter().filter(|e| e.0 != "config.txt") {
        assert_eq!(&std::fs::read(base.join(name)).unwrap(), data);
    }
    std::fs::write(base.join("config.txt"), "mine").unwrap();
    put_extra().unwrap();
    assert_eq!(std::fs::read_to_string(base.join("config.txt")).unwrap(), "mine");
}

fn main() {
    let removing = std::env::current_exe().ok().and_then(|p| p.file_stem().map(|s| s.eq_ignore_ascii_case("uninstall"))).unwrap_or(false);
    let has = |arg: &str| std::env::args().any(|a| a == arg);
    if !has(ELEVATED) {
        // `--quiet`: no window, the answer is yes.
        let ok = if has("--quiet") { elevate(&[]) } else { window::run(removing) };
        std::process::exit(!ok as i32);
    }
    // ponytail: with another person's administrator account the shortcut and settings go to that
    // account; pass the user along if the dock is ever installed for a standard user.
    let result = env_dir("ProgramFiles").and_then(|base| {
        let dir = base.join("LiqWin");
        if removing { uninstall(&dir) } else { install(&dir) }
    });
    if let Err(e) = result {
        let _ = std::fs::write(std::env::temp_dir().join("LiqWin-setup.log"), format!("{e}\n"));
        std::process::exit(1);
    }
}
