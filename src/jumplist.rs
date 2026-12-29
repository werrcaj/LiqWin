//! Jump lists: an app's recent / frequent documents, as the Windows taskbar shows them on right
//! click. Windows keeps them per AppUserModelID; we find the app's ID (explicit on its window or
//! shortcut, else the implicit one Windows derives from the exe path) and read the lists through
//! IApplicationDocumentLists. Local only.

use std::path::Path;

use windows::core::{Interface, GUID, HSTRING, PWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::Common::IObjectArray;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow, SHGetPropertyStoreFromParsingName, GPS_DEFAULT};
use windows::Win32::UI::Shell::{
    ApplicationDocumentLists, IApplicationDocumentLists, IShellItem, SHGetKnownFolderPath, ADLT_FREQUENT, ADLT_RECENT,
    KF_FLAG_DEFAULT, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
};

#[derive(Clone, Debug)]
pub struct JumpItem {
    pub name: String,
    /// File-system path or shell parsing name; opened with the shell.
    pub target: String,
    /// Command-line arguments (custom jump-list tasks, e.g. Chrome's "New window").
    pub args: String,
    /// Section heading ("Görevler", "Son", an app's own category…).
    pub category: String,
}

impl JumpItem {
    /// Stable identity for pinning.
    pub fn key(&self) -> String {
        format!("{}\u{1}{}", self.target, self.args)
    }
}

fn cat_tasks() -> String {
    crate::i18n::l("Görevler", "Tasks").to_string()
}
fn cat_recent() -> String {
    crate::i18n::l("Son", "Recent").to_string()
}
fn cat_frequent() -> String {
    crate::i18n::l("Sık kullanılanlar", "Frequent").to_string()
}

unsafe fn take(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = unsafe { p.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(p.0 as _)) };
    s
}

fn aumid_of(store: &IPropertyStore) -> Option<String> {
    unsafe {
        let v = store.GetValue(&PKEY_AppUserModel_ID).ok()?;
        let s = take(PropVariantToStringAlloc(&v).ok()?);
        (!s.is_empty()).then_some(s)
    }
}

/// Explicit AppUserModelID of a window (set by the app) or of a shortcut.
fn explicit_id(hwnd: Option<HWND>, lnk: Option<&Path>) -> Option<String> {
    if let Some(h) = hwnd {
        if let Ok(store) = unsafe { SHGetPropertyStoreForWindow::<IPropertyStore>(h) } {
            if let Some(id) = aumid_of(&store) {
                return Some(id);
            }
        }
    }
    let lnk = lnk?;
    let store: IPropertyStore = unsafe { SHGetPropertyStoreFromParsingName(&HSTRING::from(lnk.as_os_str()), None, GPS_DEFAULT) }.ok()?;
    aumid_of(&store)
}

/// Implicit AppIDs Windows may use for a classic exe: the path, and the path with a known folder
/// replaced by its GUID (how the shell stores them, e.g. "{6D809377-…}\\Google\\Chrome\\…").
fn implicit_ids(exe: &str) -> Vec<String> {
    const FOLDERS: &[(u128, &str)] = &[
        (0x6D809377_6AF0_444B_8957_A3773F02200E, "{6D809377-6AF0-444B-8957-A3773F02200E}"), // ProgramFilesX64
        (0x7C5A40EF_A0FB_4BFC_874A_C0F2E0B9FA8E, "{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}"), // ProgramFilesX86
        (0x1AC14E77_02E7_4E5D_B744_2EB1AE5198B7, "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}"), // System
        (0xF38BF404_1D43_42F2_9305_67DE0B28FC23, "{F38BF404-1D43-42F2-9305-67DE0B28FC23}"), // Windows
        (0xF1B32785_6FBA_4FCF_9D55_7B8E7F157091, "{F1B32785-6FBA-4FCF-9D55-7B8E7F157091}"), // LocalAppData
        (0x3EB685DB_65F9_4CF6_A03A_E3EF65729F3D, "{3EB685DB-65F9-4CF6-A03A-E3EF65729F3D}"), // RoamingAppData
    ];
    let mut out = vec![exe.to_string()];
    let lower = exe.to_lowercase();
    // File Explorer windows carry this ID by default; its pinned shortcut doesn't say so.
    if lower.ends_with(r"\explorer.exe") {
        out.insert(0, "Microsoft.Windows.Explorer".to_string());
    }
    for (id, text) in FOLDERS {
        let Ok(p) = (unsafe { SHGetKnownFolderPath(&GUID::from_u128(*id), KF_FLAG_DEFAULT, None) }) else { continue };
        let base = unsafe { take(p) };
        if let Some(tail) = under_folder(exe, &base) {
            out.push(format!("{text}{tail}"));
        }
    }
    out
}

/// `exe` below folder `base` (case-insensitive): the rest, from its leading '\'. Slices `exe` at its
/// own char boundary: lower-casing may change byte lengths (Turkish İ / ı), which used to panic.
fn under_folder<'a>(exe: &'a str, base: &str) -> Option<&'a str> {
    if base.is_empty() || exe.get(..base.len())?.to_lowercase() != base.to_lowercase() {
        return None;
    }
    exe.get(base.len()..).filter(|t| t.starts_with('\\'))
}

fn list(docs: &IApplicationDocumentLists, kind: windows::Win32::UI::Shell::APPDOCLISTTYPE, max: u32) -> Vec<JumpItem> {
    let mut out = Vec::new();
    unsafe {
        let Ok(arr) = docs.GetList::<IObjectArray>(kind, max) else { return out };
        for i in 0..arr.GetCount().unwrap_or(0) {
            let Ok(item) = arr.GetAt::<IShellItem>(i) else { continue };
            let name = item.GetDisplayName(SIGDN_NORMALDISPLAY).map(|p| take(p)).unwrap_or_default();
            let target = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING).map(|p| take(p)).unwrap_or_default();
            if !name.is_empty() && !target.is_empty() {
                out.push(JumpItem { name, target, args: String::new(), category: String::new() });
            }
        }
    }
    out
}

/// Hash Windows names jump-list files with: CRC-64 (reflected, poly 0x92C64265D32139A4, init
/// all ones, no final xor) of the upper-cased AppID in UTF-16LE. Explorer → f01b4d95cf55d32a.
pub fn appid_hash(id: &str) -> u64 {
    let mut crc = u64::MAX;
    for b in id.to_uppercase().encode_utf16().flat_map(|u| u.to_le_bytes()) {
        crc ^= b as u64;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0x92C6_4265_D321_39A4 } else { crc >> 1 };
        }
    }
    crc
}


/// One serialized shell link at `bytes[at..]`: (item, bytes consumed).
unsafe fn read_link(bytes: &[u8], at: usize) -> Option<(Option<JumpItem>, usize)> {
    use windows::Win32::Storage::EnhancedStorage::PKEY_Title;
    use windows::Win32::System::Com::{IPersistStream, STREAM_SEEK_CUR};
    use windows::Win32::UI::Shell::{IShellLinkW, SHCreateMemStream, ShellLink};
    let stream = unsafe { SHCreateMemStream(Some(bytes.get(at..)?)) }?;
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let persist: IPersistStream = link.cast().ok()?;
    unsafe { persist.Load(&stream) }.ok()?;
    let mut pos = 0u64;
    unsafe { stream.Seek(0, STREAM_SEEK_CUR, Some(&mut pos)) }.ok()?;
    let mut path = vec![0u16; 1024];
    let _ = unsafe { link.GetPath(&mut path, std::ptr::null_mut(), 0) };
    let mut args = vec![0u16; 2048];
    let _ = unsafe { link.GetArguments(&mut args) };
    let z = |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]);
    let (target, args) = (z(&path), z(&args));
    let title = link.cast::<IPropertyStore>().ok().and_then(|ps| unsafe {
        let v = ps.GetValue(&PKEY_Title).ok()?;
        let t = take(PropVariantToStringAlloc(&v).ok()?);
        (!t.is_empty() && !t.starts_with('@')).then_some(t)
    });
    let item = (!target.is_empty()).then(|| {
        let name = title.unwrap_or_else(|| Path::new(&target).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
        JumpItem { name, target, args, category: String::new() }
    });
    Some((item.filter(|i| !i.name.is_empty()), pos as usize))
}

/// A section of the custom list: either items, or a "known" list (1 = frequent, 2 = recent)
/// Windows fills from the app's document history.
enum Section {
    Items(Vec<JumpItem>),
    Known(u32),
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

/// customDestinations-ms layout (libyal "Jump lists"): u32 version, u32 categories, u32 reserved;
/// per category u32 type — 0 custom (u16 name length, UTF-16 name, u32 count, entries), 1 known
/// (u32 id), 2 tasks (u32 count, entries) — then the 0xBABFFBAB footer. An entry is a 16-byte
/// CLSID followed by the serialized object (a shell link).
fn parse_custom(bytes: &[u8]) -> Option<Vec<Section>> {
    const FOOTER: u32 = 0xBABF_FBAB;
    let cats = u32_at(bytes, 4)?;
    let mut pos = 12usize;
    let mut out = Vec::new();
    for _ in 0..cats.min(32) {
        let kind = u32_at(bytes, pos)?;
        pos += 4;
        let (name, count) = match kind {
            0 => {
                let n = u16::from_le_bytes(bytes.get(pos..pos + 2)?.try_into().ok()?) as usize;
                pos += 2;
                let units: Vec<u16> = bytes.get(pos..pos + 2 * n)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                pos += 2 * n;
                let name = String::from_utf16_lossy(&units);
                let count = u32_at(bytes, pos)?;
                pos += 4;
                (if name.starts_with('@') { cat_tasks() } else { name }, count)
            }
            1 => {
                out.push(Section::Known(u32_at(bytes, pos)?));
                pos += 4;
                if u32_at(bytes, pos) == Some(FOOTER) {
                    pos += 4;
                }
                continue;
            }
            2 => {
                let count = u32_at(bytes, pos)?;
                pos += 4;
                (cat_tasks(), count)
            }
            _ => return None,
        };
        let mut items = Vec::new();
        for _ in 0..count.min(64) {
            pos += 16; // CLSID of the entry's object
            let (item, used) = unsafe { read_link(bytes, pos) }?;
            pos += used.max(1);
            if let Some(mut i) = item {
                i.category = name.clone();
                items.push(i);
            }
        }
        if u32_at(bytes, pos) == Some(FOOTER) {
            pos += 4;
        }
        out.push(Section::Items(items));
    }
    Some(out)
}

/// Fallback when the layout isn't understood: every embedded shell link, as tasks.
fn scan_custom(bytes: &[u8]) -> Vec<JumpItem> {
    const LNK_HEADER: [u8; 20] = [0x4C, 0, 0, 0, 0x01, 0x14, 0x02, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46];
    let mut out: Vec<JumpItem> = Vec::new();
    let mut i = 0;
    while let Some(off) = bytes[i..].windows(LNK_HEADER.len()).position(|w| w == LNK_HEADER) {
        let at = i + off;
        i = at + LNK_HEADER.len();
        if let Some((Some(mut item), _)) = unsafe { read_link(bytes, at) } {
            item.category = cat_tasks();
            if !out.iter().any(|o| o.key() == item.key()) {
                out.push(item);
            }
        }
    }
    out
}

fn custom_file(id: &str) -> Option<Vec<u8>> {
    let dir = std::path::PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join(r"Microsoft\Windows\Recent\CustomDestinations");
    std::fs::read(dir.join(format!("{:016x}.customDestinations-ms", appid_hash(id)))).ok()
}

/// Jump list of an app, up to `max` items, grouped by `category` in display order: the app's
/// custom sections (its own categories, Tasks) and its recent / frequent documents. Needs COM.
pub fn items(hwnd: Option<HWND>, lnk: Option<&Path>, exe: Option<&str>, max: usize) -> Vec<JumpItem> {
    let mut ids: Vec<String> = explicit_id(hwnd, lnk).into_iter().collect();
    if let Some(exe) = exe.filter(|e| !e.is_empty()) {
        ids.extend(implicit_ids(exe));
    }
    let docs = unsafe { CoCreateInstance::<_, IApplicationDocumentLists>(&ApplicationDocumentLists, None, CLSCTX_INPROC_SERVER) }.ok();
    for id in ids {
        let known = |kind: u32| -> Vec<JumpItem> {
            let Some(docs) = &docs else { return Vec::new() };
            if unsafe { docs.SetAppID(&HSTRING::from(id.as_str())) }.is_err() {
                return Vec::new();
            }
            let (t, cat) = if kind == 1 { (ADLT_FREQUENT, cat_frequent()) } else { (ADLT_RECENT, cat_recent()) };
            list(docs, t, max as u32).into_iter().map(|mut i| {
                i.category = cat.clone();
                i
            }).collect()
        };
        let mut out: Vec<JumpItem> = Vec::new();
        match custom_file(&id) {
            Some(bytes) => match parse_custom(&bytes) {
                Some(sections) => {
                    for sec in sections {
                        match sec {
                            Section::Items(items) => out.extend(items),
                            Section::Known(k) => out.extend(known(k)),
                        }
                    }
                }
                None => {
                    out.extend(scan_custom(&bytes));
                    out.extend(known(2));
                }
            },
            None => out.extend(known(2)),
        }
        if out.is_empty() {
            out.extend(known(1));
        }
        let mut seen = Vec::new();
        out.retain(|i| {
            let k = i.key();
            let keep = !seen.contains(&k);
            seen.push(k);
            keep
        });
        if !out.is_empty() {
            out.truncate(max);
            return out;
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appid_hash_matches_windows() {
        assert_eq!(format!("{:016x}", appid_hash("Microsoft.Windows.Explorer")), "f01b4d95cf55d32a");
        assert_eq!(format!("{:016x}", appid_hash("Chrome")), "5d696d521de238c3");
    }

    #[test]
    fn implicit_ids_substitute_known_folders() {
        let ids = implicit_ids(r"C:\Windows\notepad.exe");
        assert_eq!(ids[0], r"C:\Windows\notepad.exe");
        assert!(ids.iter().any(|i| i == r"{F38BF404-1D43-42F2-9305-67DE0B28FC23}\notepad.exe"), "{ids:?}");
    }

    #[test]
    fn known_folder_prefix_never_slices_inside_a_char() {
        assert_eq!(under_folder(r"C:\Windows\notepad.exe", r"c:\windows"), Some(r"\notepad.exe"));
        assert_eq!(under_folder(r"C:\WindowsApps\x.exe", r"C:\Windows"), None);
        // "İ" lower-cases to 3 bytes: the old byte-offset slice of `exe` panicked here.
        assert_eq!(under_folder(r"C:\Users\İsmail\AppData\Local\a.exe", r"C:\Users\i̇smail\AppData\Local"), None);
        assert_eq!(under_folder(r"C:\Users\İsmail\AppData\Local\a.exe", r"C:\Users\İsmail\AppData\Local"), Some(r"\a.exe"));
        assert_eq!(under_folder("C:\\é", "C:\\x"), None);
    }

    /// Prints the jump list of a few common apps on this PC.
    #[test]
    #[ignore = "reads this PC's jump lists"]
    fn probe_real_lists() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        for exe in [
            r"C:\Windows\explorer.exe",
            r"C:\Windows\notepad.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files\Mozilla Firefox\firefox.exe",
        ] {
            let items = items(None, None, Some(exe), 5);
            println!("JUMP {exe}: {}", items.iter().map(|i| i.name.clone()).collect::<Vec<_>>().join(" | "));
        }
        for w in crate::shell::open_windows() {
            let id = explicit_id(Some(w.hwnd), None);
            let items = items(Some(w.hwnd), None, Some(&w.exe), 4);
            println!("JUMP win {} id={id:?}: {}", w.exe, items.iter().map(|i| format!("[{}] {}", i.category, i.name)).collect::<Vec<_>>().join(" | "));
        }
        for id in ["Microsoft.Windows.Explorer", "Chrome", "308046B0AF4A39CB"] {
            let docs: IApplicationDocumentLists = unsafe { CoCreateInstance(&ApplicationDocumentLists, None, CLSCTX_INPROC_SERVER) }.unwrap();
            unsafe { docs.SetAppID(&HSTRING::from(id)).unwrap() };
            println!("JUMP id {id}: {}", list(&docs, ADLT_RECENT, 5).iter().map(|i| i.name.clone()).collect::<Vec<_>>().join(" | "));
        }
    }
}
