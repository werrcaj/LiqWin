//! Search box results flyout ("search" popup): while typing, a glass list above (or below) the box
//! with an inline calculator / unit conversion, Start-menu apps (fuzzy), open windows, Windows
//! Settings pages, files and folders when the text looks like a path, power commands, and a web
//! search as the last fallback (it only opens the browser).
//! ↑ / ↓ select · Enter opens the selected row · Esc closes. Restart / shut down / sign out need a
//! second Enter (the row turns red first).
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, Align2, Color32, FontId, Key, Modifiers, Rect, Sense, TextureHandle, TextureOptions, Vec2};
use windows::Win32::Foundation::HWND;

use crate::i18n::l;
use crate::icons::{self, Icon};
use crate::popup::{Popups, Theme};
use crate::power::Action;
use crate::shell::OpenWindow;
use crate::tray::Bg;

pub const ID: &str = "search";
const MAX_APPS: usize = 6;
const MAX_PATHS: usize = 6;

// ================================================================ calculator

const UNITS: &[(&str, &str, f64)] = &[
    ("mm", "len", 0.001), ("cm", "len", 0.01), ("m", "len", 1.0), ("km", "len", 1000.0), ("in", "len", 0.0254), ("inch", "len", 0.0254),
    ("ft", "len", 0.3048), ("yd", "len", 0.9144), ("mi", "len", 1609.344),
    ("mg", "mass", 0.001), ("g", "mass", 1.0), ("kg", "mass", 1000.0), ("t", "mass", 1e6), ("oz", "mass", 28.349523125),
    ("lb", "mass", 453.59237), ("lbs", "mass", 453.59237),
    ("ml", "vol", 0.001), ("cl", "vol", 0.01), ("l", "vol", 1.0), ("gal", "vol", 3.785411784),
    ("ms", "time", 0.001), ("s", "time", 1.0), ("sec", "time", 1.0), ("min", "time", 60.0), ("h", "time", 3600.0), ("d", "time", 86400.0),
    ("day", "time", 86400.0), ("days", "time", 86400.0), ("wk", "time", 604800.0),
    ("b", "data", 1.0), ("kb", "data", 1e3), ("mb", "data", 1e6), ("gb", "data", 1e9), ("tb", "data", 1e12), ("kib", "data", 1024.0),
    ("mib", "data", 1048576.0), ("gib", "data", 1073741824.0), ("tib", "data", 1099511627776.0),
    ("m/s", "speed", 1.0), ("km/h", "speed", 1.0 / 3.6), ("kmh", "speed", 1.0 / 3.6), ("mph", "speed", 0.44704), ("kn", "speed", 0.514444),
];

/// A small recursive-descent parser (never eval): + - * / ^ % ! ( ), sqrt/abs/round/floor/ceil/
/// sin/cos/tan/ln/log/exp, pi, e. None for anything that is not a complete expression.
fn parse_expr(src: &str) -> Option<f64> {
    // "1,5" is a decimal comma when it is not a thousands group ("1,000").
    let raw: Vec<char> = src.chars().collect();
    let mut s = Vec::new();
    for (i, &c) in raw.iter().enumerate() {
        let d = |k: usize| raw.get(k).is_some_and(|c| c.is_ascii_digit());
        let c = match c {
            ',' if i > 0 && d(i - 1) && d(i + 1) && !(d(i + 2) && d(i + 3)) => '.',
            '×' => '*',
            '÷' => '/',
            c => c,
        };
        if !c.is_whitespace() {
            s.push(c.to_ascii_lowercase());
        }
    }
    struct P {
        s: Vec<char>,
        i: usize,
    }
    impl P {
        fn eat(&mut self, c: char) -> bool {
            (self.s.get(self.i) == Some(&c)).then(|| self.i += 1).is_some()
        }
        fn primary(&mut self) -> Option<f64> {
            if self.eat('(') {
                let v = self.sum()?;
                return self.eat(')').then_some(v);
            }
            let start = self.i;
            while self.s.get(self.i).is_some_and(|c| c.is_ascii_digit() || *c == '.') {
                self.i += 1;
            }
            if self.i > start {
                return self.s[start..self.i].iter().collect::<String>().parse().ok();
            }
            while self.s.get(self.i).is_some_and(|c| c.is_ascii_alphabetic()) {
                self.i += 1;
            }
            let word: String = self.s[start..self.i].iter().collect();
            match word.as_str() {
                "pi" => Some(std::f64::consts::PI),
                "e" => Some(std::f64::consts::E),
                _ if self.s.get(self.i) == Some(&'(') => {
                    let x = self.primary()?;
                    Some(match word.as_str() {
                        "sqrt" => x.sqrt(),
                        "abs" => x.abs(),
                        "round" => x.round(),
                        "floor" => x.floor(),
                        "ceil" => x.ceil(),
                        "sin" => x.sin(),
                        "cos" => x.cos(),
                        "tan" => x.tan(),
                        "ln" => x.ln(),
                        "log" => x.log10(),
                        "exp" => x.exp(),
                        _ => return None,
                    })
                }
                _ => None,
            }
        }
        fn postfix(&mut self) -> Option<f64> {
            let mut v = self.primary()?;
            while self.eat('!') {
                if !(0.0..=170.0).contains(&v) || v.fract() != 0.0 {
                    return None;
                }
                v = (2..=v as u64).fold(1.0, |f, k| f * k as f64);
            }
            Some(v)
        }
        fn unary(&mut self) -> Option<f64> {
            if self.eat('-') {
                return Some(-self.unary()?);
            }
            if self.eat('+') {
                return self.unary();
            }
            self.postfix()
        }
        /// Right-associative.
        fn power(&mut self) -> Option<f64> {
            let base = self.unary()?;
            if self.eat('^') { Some(base.powf(self.power()?)) } else { Some(base) }
        }
        fn product(&mut self) -> Option<f64> {
            let mut v = self.power()?;
            loop {
                if self.eat('*') {
                    v *= self.power()?;
                } else if self.eat('/') {
                    v /= self.power()?;
                } else if self.eat('%') {
                    v /= 100.0;
                } else {
                    return Some(v);
                }
            }
        }
        fn sum(&mut self) -> Option<f64> {
            let mut v = self.product()?;
            loop {
                if self.eat('+') {
                    v += self.product()?;
                } else if self.eat('-') {
                    v -= self.product()?;
                } else {
                    return Some(v);
                }
            }
        }
    }
    let mut p = P { s, i: 0 };
    let v = p.sum()?;
    (p.i == p.s.len()).then_some(v)
}

fn to_kelvin(v: f64, u: &str) -> f64 {
    if u.ends_with('c') { v + 273.15 } else if u.ends_with('f') { (v - 32.0) * 5.0 / 9.0 + 273.15 } else { v }
}

fn from_kelvin(k: f64, u: &str) -> f64 {
    if u.ends_with('c') { k - 273.15 } else if u.ends_with('f') { (k - 273.15) * 9.0 / 5.0 + 32.0 } else { k }
}

fn convert(v: f64, from: &str, to: &str) -> Option<f64> {
    let temp = |u: &str| matches!(u, "c" | "f" | "k" | "°c" | "°f");
    if temp(from) && temp(to) {
        return Some(from_kelvin(to_kelvin(v, from), to));
    }
    let (a, b) = (UNITS.iter().find(|u| u.0 == from)?, UNITS.iter().find(|u| u.0 == to)?);
    (a.1 == b.1).then(|| v * a.2 / b.2)
}

/// Up to 10 significant digits, no float noise (0.1+0.2 -> 0.3).
pub fn format_number(v: f64) -> String {
    if !v.is_finite() {
        return v.to_string();
    }
    let r: f64 = format!("{v:.9e}").parse().unwrap_or(v);
    if r.abs() >= 1e15 || (r != 0.0 && r.abs() < 1e-6) { format!("{r:.6e}") } else { r.to_string() }
}

/// (what was understood, result) for "12*(3+4)", "2^10", "15% of 80", "5 km to mi", "72 f in c".
pub fn evaluate(input: &str) -> Option<(String, String)> {
    let q = input.trim().to_lowercase();
    if q.is_empty() || q.len() > 200 {
        return None;
    }
    if let Some((pct, rest)) = q.split_once('%') {
        if let Some(of) = rest.trim_start().strip_prefix("of ") {
            let v = parse_expr(pct)? / 100.0 * parse_expr(of)?;
            return Some((input.trim().into(), format_number(v)));
        }
    }
    let words: Vec<&str> = q.split_whitespace().collect();
    if words.len() >= 3 && matches!(words[words.len() - 2], "to" | "in" | "->" | "=") {
        let to = words[words.len() - 1];
        let lhs = words[..words.len() - 2].join(" ");
        let unit_start = lhs.trim_end_matches(|c: char| c.is_alphabetic() || c == '°' || c == '/').len();
        let (num, from) = lhs.split_at(unit_start);
        if let (Some(n), false) = (parse_expr(num), from.is_empty()) {
            if let Some(out) = convert(n, from, to) {
                return Some((format!("{} {from} → {to}", format_number(n)), format!("{} {to}", format_number(out))));
            }
        }
    }
    // A bare number is not a calculation (probably an app name like "7zip").
    if q.chars().all(|c| c.is_ascii_digit() || c == '.' || c == ',' || c.is_whitespace()) || !q.chars().any(|c| c.is_ascii_digit() || c == ')') {
        return None;
    }
    let v = parse_expr(&q)?;
    v.is_finite().then(|| (input.trim().to_string(), format_number(v)))
}

// ================================================================ fuzzy matching

/// Lower case, accents and Turkish letters folded to ASCII.
pub fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .filter_map(|c| match c {
            '\u{307}' => None, // the dot "İ" leaves behind
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => Some('a'),
            'ç' => Some('c'),
            'è' | 'é' | 'ê' | 'ë' => Some('e'),
            'ì' | 'í' | 'î' | 'ï' | 'ı' => Some('i'),
            'ğ' => Some('g'),
            'ñ' => Some('n'),
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' => Some('o'),
            'ş' => Some('s'),
            'ù' | 'ú' | 'û' | 'ü' => Some('u'),
            'ý' | 'ÿ' => Some('y'),
            c => Some(c),
        })
        .collect()
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty())
}

/// "vlrnt" in "valorant": the number of skipped characters once matching started.
fn subsequence_gaps(hay: &str, needle: &str) -> Option<usize> {
    let (mut gaps, mut started, mut chars) = (0, false, hay.chars());
    for n in needle.chars() {
        loop {
            let c = chars.next()?;
            if c == n {
                started = true;
                break;
            }
            if started {
                gaps += 1;
            }
        }
    }
    Some(gaps)
}

/// One query token against a folded name. Higher is better; None = no match.
fn token_score(name: &str, q: &str) -> Option<u32> {
    if name == q {
        return Some(1000);
    }
    if name.starts_with(q) {
        return Some(900); // ties: launch count, then shorter name (see `rank`)
    }
    if words(name).any(|w| w.starts_with(q)) {
        return Some(760);
    }
    let initials: String = words(name).filter_map(|w| w.chars().next()).collect();
    if q.len() >= 2 && initials.starts_with(q) {
        return Some(700);
    }
    if name.contains(q) {
        return Some(620);
    }
    if q.len() >= 3 {
        if let Some(gaps) = subsequence_gaps(name, q) {
            if gaps <= q.len() * 2 {
                return Some(300u32.saturating_sub(gaps as u32 * 20).max(100));
            }
        }
    }
    None
}

/// Every token must match the (folded) name or one of the extra texts.
pub fn score(query: &str, name: &str, extra: &[&str]) -> Option<u32> {
    let tokens: Vec<String> = words(&fold(query)).map(String::from).collect();
    if tokens.is_empty() {
        return None;
    }
    let name = fold(name);
    let extra: Vec<String> = extra.iter().map(|e| fold(e)).collect();
    let mut total = 0;
    for t in &tokens {
        let best = std::iter::once(token_score(&name, t)).chain(extra.iter().map(|e| token_score(e, t).map(|s| s * 4 / 5))).flatten().max()?;
        total += best;
    }
    Some(total)
}

/// Shortcuts that are not apps.
fn is_noise(name: &str) -> bool {
    const NOISE: &[&str] = &["uninstall", "kaldir", "readme", "read me", "release notes", "license", "documentation", "help", "website", "manual", "changelog"];
    let f = fold(name);
    NOISE.iter().any(|n| f.contains(n))
}

// ================================================================ Store apps + launch counts

/// A Start-menu app from `shell:AppsFolder` (Store / UWP apps, and classic ones with an AppUserModelID).
#[derive(Clone, Debug)]
pub struct StoreApp {
    pub name: String,
    /// Parsing name; `shell:AppsFolder\<id>` launches it.
    pub id: String,
}

/// Every item of the AppsFolder (needs COM on this thread).
fn enum_apps_folder() -> Vec<StoreApp> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{
        BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, SHGetKnownFolderItem, KF_FLAG_DEFAULT, SIGDN_NORMALDISPLAY,
        SIGDN_PARENTRELATIVEPARSING,
    };
    let mut out = Vec::new();
    unsafe {
        let Ok(folder) = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) else {
            return out;
        };
        let Ok(en) = folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else { return out };
        let text = |it: &IShellItem, kind| {
            let p = it.GetDisplayName(kind).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        };
        loop {
            let mut item = [None];
            let mut got = 0u32;
            if en.Next(&mut item, Some(&mut got)).is_err() || got == 0 {
                break;
            }
            let Some(it) = item[0].take() else { break };
            if let (Some(name), Some(id)) = (text(&it, SIGDN_NORMALDISPLAY), text(&it, SIGDN_PARENTRELATIVEPARSING)) {
                if !name.is_empty() && !id.is_empty() {
                    out.push(StoreApp { name, id });
                }
            }
        }
    }
    out
}

/// AppsFolder icon of one item (needs COM on this thread).
fn store_icon(id: &str) -> Option<egui::ColorImage> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{ILFree, SHGetFileInfoW, SHParseDisplayName, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_PIDL};
    let w = crate::wide(&crate::apps::apps_folder(id));
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); // already initialised: harmless error
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None).ok()?;
        if pidl.is_null() {
            return None;
        }
        let mut fi = SHFILEINFOW::default();
        SHGetFileInfoW(PCWSTR(pidl as *const u16), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut fi), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_PIDL | SHGFI_ICON | SHGFI_LARGEICON);
        ILFree(Some(pidl as *const ITEMIDLIST));
        if fi.hIcon.is_invalid() {
            return None;
        }
        let img = crate::hicon_rgba(fi.hIcon);
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(fi.hIcon);
        img
    }
}

type StoreList = std::sync::Arc<std::sync::Mutex<Vec<StoreApp>>>;

/// Index the AppsFolder now and every 5 minutes, off the UI thread.
fn spawn_store_index() -> StoreList {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    let list = StoreList::default();
    let shared = list.clone();
    let _ = std::thread::Builder::new().name("search-index".into()).spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        loop {
            let apps = enum_apps_folder();
            if !apps.is_empty() {
                *shared.lock().unwrap_or_else(|e| e.into_inner()) = apps;
            }
            std::thread::sleep(Duration::from_secs(300));
        }
    });
    list
}

/// Launch counts per folded app name, local only: `%APPDATA%\LiqWin\search_usage.txt` (`count<TAB>name`).
fn usage_path() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("LiqWin").join("search_usage.txt")
}

fn load_usage() -> HashMap<String, u32> {
    let text = std::fs::read_to_string(usage_path()).unwrap_or_default();
    text.lines().filter_map(|l| l.split_once('\t')).filter_map(|(n, k)| Some((k.to_string(), n.parse().ok()?))).collect()
}

fn bump_usage(usage: &mut HashMap<String, u32>, name: &str) {
    *usage.entry(fold(name)).or_default() += 1;
    let text: String = usage.iter().map(|(k, n)| format!("{n}\t{k}\n")).collect();
    let p = usage_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(p, text);
}

// ================================================================ paths

/// `%VAR%` and a leading `~` expanded, `/` as `\`.
pub fn expand_path(query: &str, env: impl Fn(&str) -> Option<String>) -> String {
    let q = query.trim().trim_matches('"');
    let q = match q.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['\\', '/']) => format!("{}{rest}", env("USERPROFILE").unwrap_or_else(|| "~".into())),
        _ => q.to_string(),
    };
    let (mut out, mut rest) = (String::new(), q.as_str());
    while let Some(start) = rest.find('%') {
        let Some(len) = rest[start + 1..].find('%') else { break };
        let name = &rest[start + 1..start + 1 + len];
        out.push_str(&rest[..start]);
        match env(name) {
            Some(v) if !name.is_empty() => out.push_str(&v),
            _ => out.push_str(&rest[start..start + len + 2]),
        }
        rest = &rest[start + len + 2..];
    }
    out.push_str(rest);
    out.replace('/', "\\")
}

/// Meant as a path at all (decided before touching the file system); never a network share.
pub fn looks_like_path(query: &str) -> bool {
    let q = query.trim();
    q.starts_with('~') || q.starts_with('%') || crate::recent::is_local_path(q)
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathHit {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
}

/// The typed folder / file itself, then children of the folder being typed whose names start with
/// the last segment (folders first). Blocking (disk): run on a worker.
fn complete_path(query: &str) -> Vec<PathHit> {
    let full = expand_path(query, |k| std::env::var(k).ok());
    if !crate::recent::is_local_path(&full) {
        return Vec::new();
    }
    let full = if full.len() == 2 { format!("{full}\\") } else { full };
    let p = Path::new(&full);
    let name_of = |p: &Path| p.file_name().map_or(p.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned());
    let mut out = Vec::new();
    let (dir, prefix) = if full.ends_with('\\') {
        if p.is_dir() {
            out.push(PathHit { path: full.clone(), name: full.clone(), is_dir: true });
        }
        (p.to_path_buf(), String::new())
    } else {
        if p.exists() {
            out.push(PathHit { path: full.clone(), name: name_of(p), is_dir: p.is_dir() });
        }
        if p.is_dir() {
            return out; // children appear once a "\" is typed
        }
        (p.parent().map(Path::to_path_buf).unwrap_or_default(), p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default())
    };
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut kids: Vec<PathHit> = rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                (name.to_lowercase().starts_with(&prefix) && !name.starts_with('$'))
                    .then(|| PathHit { path: e.path().to_string_lossy().into_owned(), is_dir: e.file_type().is_ok_and(|t| t.is_dir()), name })
            })
            .filter(|h| !out.iter().any(|o| o.path.eq_ignore_ascii_case(&h.path)))
            .collect();
        kids.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        out.extend(kids);
    }
    out.truncate(MAX_PATHS);
    out
}

// ================================================================ Settings pages

/// (ms-settings URI, Türkçe, English, extra search words)
const SETTINGS: &[(&str, &str, &str, &str)] = &[
    ("ms-settings:", "Ayarlar", "Settings", "windows settings ayarlar"),
    ("ms-settings:display", "Ekran", "Display", "resolution çözünürlük scale ölçek monitor brightness parlaklık hdr"),
    ("ms-settings:nightlight", "Gece ışığı", "Night light", "blue light mavi ışık"),
    ("ms-settings:sound", "Ses", "Sound", "audio speaker hoparlör output çıkış microphone mikrofon"),
    ("ms-settings:apps-volume", "Ses karıştırıcı", "Volume mixer", "app volume uygulama sesi mixer"),
    ("ms-settings:notifications", "Bildirimler", "Notifications", "toast uyarı"),
    ("ms-settings:quiethours", "Odak / Rahatsız etme", "Focus / Do not disturb", "dnd focus assist sessiz"),
    ("ms-settings:powersleep", "Güç ve uyku", "Power & sleep", "screen timeout ekran zaman aşımı power güç"),
    ("ms-settings:batterysaver", "Pil tasarrufu", "Battery saver", "battery pil energy enerji"),
    ("ms-settings:storagesense", "Depolama", "Storage", "disk space alan storage sense temizle cleanup"),
    ("ms-settings:multitasking", "Çoklu görev", "Multitasking", "snap yasla alt tab virtual desktops sanal masaüstü"),
    ("ms-settings:clipboard", "Pano", "Clipboard", "clipboard history pano geçmişi copy kopyala"),
    ("ms-settings:about", "Hakkında", "About", "pc name bilgisayar adı specs özellikler version sürüm"),
    ("ms-settings:bluetooth", "Bluetooth ve cihazlar", "Bluetooth & devices", "pair eşleştir headphones kulaklık"),
    ("ms-settings:printers", "Yazıcılar ve tarayıcılar", "Printers & scanners", "printer yazıcı scanner tarayıcı"),
    ("ms-settings:mousetouchpad", "Fare", "Mouse", "mouse fare cursor imleç scroll"),
    ("ms-settings:devices-touchpad", "Dokunmatik yüzey", "Touchpad", "touchpad gestures hareketler"),
    ("ms-settings:typing", "Yazma", "Typing", "keyboard klavye autocorrect otomatik düzeltme"),
    ("ms-settings:autoplay", "Otomatik kullan", "AutoPlay", "usb autoplay"),
    ("ms-settings:network-status", "Ağ ve internet", "Network & internet", "network ağ internet connection bağlantı"),
    ("ms-settings:network-wifi", "Wi-Fi", "Wi-Fi", "wifi wireless kablosuz"),
    ("ms-settings:network-ethernet", "Ethernet", "Ethernet", "cable kablo lan"),
    ("ms-settings:network-vpn", "VPN", "VPN", "vpn"),
    ("ms-settings:network-airplanemode", "Uçak modu", "Airplane mode", "airplane uçak flight"),
    ("ms-settings:network-mobilehotspot", "Mobil etkin nokta", "Mobile hotspot", "hotspot etkin nokta tethering"),
    ("ms-settings:network-proxy", "Proxy", "Proxy", "proxy vekil"),
    ("ms-settings:personalization-background", "Arka plan", "Background", "wallpaper duvar kağıdı background arka plan"),
    ("ms-settings:colors", "Renkler", "Colors", "dark mode karanlık mod accent vurgu theme tema"),
    ("ms-settings:lockscreen", "Kilit ekranı", "Lock screen", "lock kilit"),
    ("ms-settings:themes", "Temalar", "Themes", "theme tema"),
    ("ms-settings:personalization-start", "Başlat", "Start", "start menu başlat menüsü"),
    ("ms-settings:taskbar", "Görev çubuğu", "Taskbar", "taskbar görev çubuğu"),
    ("ms-settings:fonts", "Yazı tipleri", "Fonts", "font yazı tipi"),
    ("ms-settings:appsfeatures", "Yüklü uygulamalar", "Installed apps", "apps uygulamalar uninstall kaldır programs programlar"),
    ("ms-settings:defaultapps", "Varsayılan uygulamalar", "Default apps", "default varsayılan browser tarayıcı"),
    ("ms-settings:startupapps", "Başlangıç uygulamaları", "Startup apps", "startup başlangıç autostart"),
    ("ms-settings:yourinfo", "Bilgileriniz", "Your info", "account hesap profile profil"),
    ("ms-settings:signinoptions", "Oturum açma seçenekleri", "Sign-in options", "password parola pin windows hello"),
    ("ms-settings:otherusers", "Diğer kullanıcılar", "Other users", "user kullanıcı family aile"),
    ("ms-settings:dateandtime", "Tarih ve saat", "Date & time", "clock saat time zone saat dilimi"),
    ("ms-settings:regionlanguage", "Dil ve bölge", "Language & region", "language dil region bölge keyboard klavye"),
    ("ms-settings:speech", "Konuşma", "Speech", "voice ses tanıma"),
    ("ms-settings:gaming-gamebar", "Game Bar", "Game Bar", "game oyun xbox"),
    ("ms-settings:gaming-gamemode", "Oyun modu", "Game mode", "game oyun"),
    ("ms-settings:easeofaccess-display", "Metin boyutu", "Text size", "accessibility erişilebilirlik text metin size boyut"),
    ("ms-settings:easeofaccess-colorfilter", "Renk filtreleri", "Color filters", "accessibility erişilebilirlik"),
    ("ms-settings:easeofaccess-narrator", "Ekran okuyucu", "Narrator", "accessibility erişilebilirlik screen reader"),
    ("ms-settings:privacy", "Gizlilik ve güvenlik", "Privacy & security", "privacy gizlilik permissions izinler"),
    ("ms-settings:privacy-location", "Konum", "Location", "location konum gps"),
    ("ms-settings:privacy-microphone", "Mikrofon izinleri", "Microphone permissions", "microphone mikrofon privacy gizlilik"),
    ("ms-settings:privacy-webcam", "Kamera izinleri", "Camera permissions", "camera kamera webcam"),
    ("ms-settings:windowsupdate", "Windows Update", "Windows Update", "update güncelleme"),
    ("ms-settings:windowsdefender", "Windows Güvenliği", "Windows Security", "antivirus defender virüs güvenlik firewall"),
    ("ms-settings:backup", "Yedekleme", "Backup", "backup yedek onedrive"),
    ("ms-settings:recovery", "Kurtarma", "Recovery", "reset sıfırla recovery kurtarma"),
    ("ms-settings:activation", "Etkinleştirme", "Activation", "license lisans product key ürün anahtarı"),
    ("ms-settings:troubleshoot", "Sorun giderme", "Troubleshoot", "troubleshoot sorun fix düzelt"),
    ("ms-settings:developers", "Geliştiriciler için", "For developers", "developer geliştirici mode mod"),
];

// ================================================================ results

#[derive(Clone)]
pub enum Item {
    Calc { expr: String, value: String },
    Path(PathHit),
    App { name: String, path: PathBuf },
    Store { name: String, id: String },
    Window { hwnd: HWND, title: String },
    Setting { uri: &'static str, name: &'static str },
    Power(Action),
    NewDesktop,
    Url(String),
    Web(String),
}

impl Item {
    fn key(&self) -> String {
        match self {
            Item::Calc { .. } => "calc".into(),
            Item::Path(p) => p.path.clone(),
            Item::App { path, .. } => path.to_string_lossy().into_owned(),
            Item::Store { id, .. } => format!("store:{id}"),
            Item::Window { hwnd, .. } => format!("w{:x}", hwnd.0 as usize),
            Item::Setting { uri, .. } => uri.to_string(),
            Item::Power(a) => format!("{a:?}"),
            Item::NewDesktop => "newdesktop".into(),
            Item::Url(u) => u.clone(),
            Item::Web(_) => "web".into(),
        }
    }
}

/// Tools of the original Start menu, found by command name whether or not a shortcut carries it:
/// (name, file under %SystemRoot%, Turkish / English words, searched from 3 letters on).
const TOOLS: &[(&str, &str, &str)] = &[
    ("cmd", r"System32\cmd.exe", "komut istemi command prompt"),
    ("powershell", r"System32\WindowsPowerShell\v1.0\powershell.exe", "windows kabuk shell"),
    ("regedit", "regedit.exe", "kayıt defteri registry editor"),
    ("taskmgr", r"System32\Taskmgr.exe", "görev yöneticisi task manager"),
    ("control", r"System32\control.exe", "denetim masası control panel"),
    ("explorer", "explorer.exe", "dosya gezgini file explorer"),
    ("notepad", r"System32\notepad.exe", "not defteri"),
    ("msconfig", r"System32\msconfig.exe", "sistem yapılandırması system configuration"),
    ("msinfo32", r"System32\msinfo32.exe", "sistem bilgisi system information"),
    ("dxdiag", r"System32\dxdiag.exe", "directx tanılama diagnostic"),
    ("winver", r"System32\winver.exe", "windows sürümü version"),
    ("resmon", r"System32\resmon.exe", "kaynak izleyicisi resource monitor"),
    ("perfmon", r"System32\perfmon.exe", "performans izleyicisi performance monitor"),
    ("cleanmgr", r"System32\cleanmgr.exe", "disk temizleme cleanup"),
    ("mstsc", r"System32\mstsc.exe", "uzak masaüstü remote desktop"),
    ("osk", r"System32\osk.exe", "ekran klavyesi on screen keyboard"),
    ("magnify", r"System32\Magnify.exe", "büyüteç magnifier"),
    ("services.msc", r"System32\services.msc", "hizmetler services"),
    ("devmgmt.msc", r"System32\devmgmt.msc", "aygıt yöneticisi device manager"),
    ("diskmgmt.msc", r"System32\diskmgmt.msc", "disk yönetimi management"),
    ("compmgmt.msc", r"System32\compmgmt.msc", "bilgisayar yönetimi computer management"),
    ("eventvwr.msc", r"System32\eventvwr.msc", "olay görüntüleyicisi event viewer"),
    ("taskschd.msc", r"System32\taskschd.msc", "görev zamanlayıcı task scheduler"),
    ("appwiz.cpl", r"System32\appwiz.cpl", "programlar ve özellikler programs features"),
    ("ncpa.cpl", r"System32\ncpa.cpl", "ağ bağlantıları network connections"),
    ("sysdm.cpl", r"System32\sysdm.cpl", "sistem özellikleri ortam değişkenleri environment variables"),
    ("firewall.cpl", r"System32\firewall.cpl", "güvenlik duvarı firewall"),
    ("mmsys.cpl", r"System32\mmsys.cpl", "ses ayarları sound"),
    ("powercfg.cpl", r"System32\powercfg.cpl", "güç seçenekleri power options"),
];

/// What Explorer's right-click menu is asked about for `item` (apps, files, folders).
fn shell_target(item: &Item) -> Option<String> {
    match item {
        Item::App { path, .. } => Some(path.to_string_lossy().into_owned()),
        Item::Store { id, .. } => Some(crate::apps::apps_folder(id)),
        Item::Path(p) => Some(p.path.clone()),
        _ => None,
    }
}

/// Right-click on a result: Explorer's own menu (Open, Run as administrator, Properties…; for
/// shortcuts also Open file location), with "Pin to the dock" for apps and the file's folder on top.
pub fn context_menu(resp: &egui::Response, item: &Item) {
    if resp.secondary_clicked() {
        if let Some(t) = shell_target(item) {
            let extra: Option<crate::ctxmenu::Extra> = match item {
                Item::App { .. } | Item::Store { .. } if !crate::is_pinned(&t) => {
                    let p = t.clone();
                    Some((l("Dock'a sabitle", "Pin to the dock").to_string(), Box::new(move || crate::ask_pin(p))))
                }
                Item::Path(p) if !p.is_dir => {
                    let p = p.path.clone();
                    Some((l("Dosya konumunu aç", "Open file location").to_string(), Box::new(move || crate::recent::reveal(&p))))
                }
                _ => None,
            };
            crate::ctxmenu::shell_menu_with(t, extra);
        }
    }
}

/// "example.com", "https://x.y/z" (no spaces).
fn looks_like_url(q: &str) -> bool {
    if q.contains(' ') || q.contains('\\') {
        return false;
    }
    let rest = q.strip_prefix("https://").or_else(|| q.strip_prefix("http://"));
    let host = rest.unwrap_or(q).split(['/', '?', '#']).next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    let labels: Vec<&str> = host.split('.').collect();
    let ok = labels.iter().all(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    if rest.is_some() {
        return ok;
    }
    // A bare "x.y" also matches file names like "setup.exe": require a letters-only TLD.
    ok && labels.len() >= 2
        && labels.last().is_some_and(|t| t.len() >= 2 && t.chars().all(|c| c.is_ascii_alphabetic()) && !["exe", "msc", "cpl"].iter().any(|x| t.eq_ignore_ascii_case(x)))
}

/// A command word matches from 3 letters on, either way round ("yeniden" / "restart now").
fn matches_command(q: &str, words: &[&str]) -> bool {
    let q = fold(q);
    q.len() >= 3 && words.iter().any(|w| {
        let w = fold(w);
        w.starts_with(&q) || q.starts_with(&w)
    })
}

/// Files found by name, after everything else and above the web search. A typed path has its own
/// completion instead.
fn with_files(mut out: Vec<Item>, query: &str) -> Vec<Item> {
    if query.contains('\\') {
        return out;
    }
    let at = out.iter().position(|i| matches!(i, Item::Url(_) | Item::Web(_))).unwrap_or(out.len());
    out.splice(at..at, crate::files::find(query, MAX_PATHS).into_iter().map(Item::Path));
    out
}

fn rank(query: &str, start_menu: &[PathBuf], store: &[StoreApp], usage: &HashMap<String, u32>, windows: &[OpenWindow], paths: &[PathHit]) -> Vec<Item> {
    let q = query.trim();
    let mut out = Vec::new();
    if q.is_empty() {
        return out;
    }
    if looks_like_path(q) {
        out.extend(paths.iter().cloned().map(Item::Path));
    }
    if let Some((expr, value)) = evaluate(q) {
        out.insert(0, Item::Calc { expr, value });
    }
    // Apps (Start-menu shortcuts, then AppsFolder items): one per name.
    let mut apps: Vec<(u32, u32, String, Item)> = Vec::new();
    let mut add = |name: String, words: &str, item: Item| {
        if is_noise(&name) || apps.iter().any(|a| a.2.eq_ignore_ascii_case(&name)) {
            return;
        }
        let extra = [words];
        let extra: &[&str] = if q.chars().count() >= 3 && !words.is_empty() { &extra } else { &[] };
        if let Some(mut s) = score(q, &name, extra) {
            // "c" means cmd and "p" PowerShell, however often other apps are launched (an exact
            // name still wins).
            s += u32::from(name == "cmd" || name == "powershell");
            let used = usage.get(&fold(&name)).copied().unwrap_or(0);
            apps.push((s, used, name, item));
        }
    };
    for p in start_menu {
        let name = crate::stem(p);
        add(name.clone(), "", Item::App { name, path: p.clone() });
    }
    for a in store {
        add(a.name.clone(), "", Item::Store { name: a.name.clone(), id: a.id.clone() });
    }
    let windir = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()));
    for (name, file, words) in TOOLS {
        add(name.to_string(), words, Item::App { name: name.to_string(), path: windir.join(file) });
    }
    apps.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then_with(|| a.2.chars().count().cmp(&b.2.chars().count())));
    out.extend(apps.into_iter().take(MAX_APPS).map(|a| a.3));
    let mut wins: Vec<(u32, &OpenWindow)> = windows
        .iter()
        .filter_map(|w| {
            let exe = Path::new(&w.exe).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            score(q, &w.title, &[&exe]).map(|s| (s, w))
        })
        .collect();
    wins.sort_by(|a, b| b.0.cmp(&a.0));
    out.extend(wins.into_iter().take(3).map(|(_, w)| Item::Window { hwnd: w.hwnd, title: w.title.clone() }));
    let mut sets: Vec<(u32, &'static str, &'static str)> = SETTINGS
        .iter()
        .filter_map(|(uri, tr, en, kw)| {
            let name = l(tr, en);
            score(q, name, &[tr, en, kw]).map(|s| (s, *uri, name))
        })
        .collect();
    sets.sort_by(|a, b| b.0.cmp(&a.0));
    out.extend(sets.into_iter().take(4).map(|(_, uri, name)| Item::Setting { uri, name }));
    for a in crate::power::ACTIONS {
        if matches_command(q, a.words()) || matches_command(q, &[a.label()]) {
            out.push(Item::Power(a));
        }
    }
    if matches_command(q, &["new desktop", "yeni masaüstü", "virtual desktop", "sanal masaüstü"]) {
        out.push(Item::NewDesktop);
    }
    if looks_like_url(q) {
        out.push(Item::Url(if q.contains("://") { q.to_string() } else { format!("https://{q}") }));
    }
    out.push(Item::Web(q.to_string()));
    out
}

// ================================================================ state + UI

/// Room for the rows in the 480 pt flyout; more of them scroll.
const POPUP_H: f32 = 456.0;

pub struct Search {
    query: String,
    items: Vec<Item>,
    selected: usize,
    /// The selection last brought into view (the pointer choosing a row does not scroll).
    in_view: usize,
    /// Key of the row waiting for its confirming second Enter / click.
    armed: Option<String>,
    paths: Vec<PathHit>,
    path_job: Bg<(String, Vec<PathHit>)>,
    /// Last moment the box or the flyout was in use (focus / hover): the flyout closes after that.
    engaged: Instant,
    icons: HashMap<PathBuf, Option<TextureHandle>>,
    store: StoreList,
    usage: HashMap<String, u32>,
    /// An item ran: the dock clears the box.
    done: bool,
}

impl Search {
    /// `n` found files, the last one chosen (for `popup::shots_cards`).
    #[cfg(test)]
    pub fn sample(n: usize) -> Self {
        let mut s = Self::new();
        s.items = (1..=n).map(|i| Item::Web(format!("sonuç {i}"))).collect();
        s.selected = n - 1;
        s
    }

    pub fn new() -> Self {
        Self {
            query: String::new(),
            items: Vec::new(),
            selected: 0,
            in_view: 0,
            armed: None,
            paths: Vec::new(),
            path_job: Bg::new(),
            engaged: Instant::now(),
            icons: HashMap::new(),
            store: spawn_store_index(),
            usage: load_usage(),
            done: false,
        }
    }

    /// Edit id of the dock's search box.
    pub fn edit_id() -> egui::Id {
        egui::Id::new("lgw-search-box")
    }

    /// Call right before drawing the box: steals ↑ / ↓ from the text edit while the flyout is open.
    pub fn keys(&mut self, ui: &mut egui::Ui, popups: &Popups) {
        if popups.open != Some(ID) || !ui.memory(|m| m.has_focus(Self::edit_id())) {
            return;
        }
        let (down, up) = ui.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::ArrowDown), i.consume_key(Modifiers::NONE, Key::ArrowUp)));
        let n = self.items.len().max(1);
        if down {
            self.selected = (self.selected + 1) % n;
            self.armed = None;
        }
        if up {
            self.selected = (self.selected + n - 1) % n;
            self.armed = None;
        }
    }

    /// Call right after drawing the box: refreshes the results, opens / closes the flyout and handles Enter / Esc.
    pub fn after_edit(
        &mut self,
        ui: &egui::Ui,
        edit: &egui::Response,
        query: &mut String,
        start_menu: &[PathBuf],
        windows: &[OpenWindow],
        popups: &mut Popups,
        anchor_x: f32,
    ) {
        if self.done {
            self.done = false;
            query.clear();
        }
        let mut rerank = false;
        // Path completions arrive from the worker.
        if let Some((q, hits)) = self.path_job.take() {
            if q == *query {
                self.paths = hits;
                rerank = true;
            } else if looks_like_path(query) {
                // Typed while the worker was busy (`Bg::run` dropped that job): complete the current text.
                let q = query.clone();
                self.path_job.run(move || {
                    let hits = complete_path(&q);
                    (q, hits)
                });
            }
        }
        if *query != self.query {
            self.query = query.clone();
            self.paths.clear();
            if looks_like_path(query) {
                let q = query.clone();
                self.path_job.run(move || {
                    let hits = complete_path(&q);
                    (q, hits)
                });
            }
            (self.selected, self.in_view) = (0, usize::MAX); // back to the top
            self.armed = None;
            rerank = true;
        }
        if rerank {
            let store = self.store.lock().unwrap_or_else(|e| e.into_inner()).clone();
            self.items = with_files(rank(query, start_menu, &store, &self.usage, windows, &self.paths), query);
        }
        if edit.has_focus() {
            self.engaged = Instant::now();
        }
        let esc = ui.input(|i| i.key_pressed(Key::Escape));
        if esc && (edit.has_focus() || edit.lost_focus()) {
            query.clear();
            self.query.clear();
            self.items.clear();
            if popups.open == Some(ID) {
                popups.close();
            }
            return;
        }
        if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            if self.activate(self.selected) {
                query.clear();
                if popups.open == Some(ID) {
                    popups.close();
                }
            } else {
                edit.request_focus(); // armed: wait for the second Enter
            }
            return;
        }
        let want = !query.trim().is_empty() && self.engaged.elapsed() < Duration::from_millis(500);
        if want && popups.open != Some(ID) && edit.has_focus() {
            popups.open = Some(ID);
            popups.anchor_x = anchor_x;
        } else if !want && popups.open == Some(ID) {
            popups.close();
        }
        if popups.open == Some(ID) {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
    }

    /// Run row `i`. False when it only armed a confirmation.
    fn activate(&mut self, i: usize) -> bool {
        match self.items.get(i).cloned() {
            Some(item) => self.run_item(&item),
            None => true,
        }
    }

    /// Run one result. False when it only armed a confirmation (power actions: a second call runs them).
    pub fn run_item(&mut self, item: &Item) -> bool {
        let key = item.key();
        match item.clone() {
            Item::Calc { value, .. } => crate::clipboard::copy_text(value),
            Item::Path(p) if p.is_dir => crate::open(&p.path),
            Item::Path(p) => crate::recent::open_item(&p.path, false),
            Item::App { name, path } => {
                bump_usage(&mut self.usage, &name);
                crate::open(&path.to_string_lossy())
            }
            Item::Store { name, id } => {
                bump_usage(&mut self.usage, &name);
                crate::open(&crate::apps::apps_folder(&id))
            }
            Item::Window { hwnd, .. } => crate::shell::activate(hwnd, false),
            Item::Setting { uri, .. } => crate::open(uri),
            Item::Power(a) if a.needs_confirm() && self.armed.as_deref() != Some(key.as_str()) => {
                self.armed = Some(key);
                return false;
            }
            Item::Power(a) => a.run(),
            Item::NewDesktop => crate::desktops::new_desktop(),
            Item::Url(u) => crate::open(&u),
            Item::Web(q) => crate::open(&format!("https://www.bing.com/search?q={}", crate::url_encode(&q))),
        }
        self.armed = None;
        true
    }

    /// Ranked results of `q` (apps, windows, settings, commands, web) for the Start menu's search box.
    pub fn ranked(&self, q: &str, start_menu: &[PathBuf], windows: &[OpenWindow]) -> Vec<Item> {
        let store = self.store.lock().unwrap_or_else(|e| e.into_inner()).clone();
        with_files(rank(q, start_menu, &store, &self.usage, windows, &[]), q)
    }

    /// Every app (Start-menu shortcuts + AppsFolder), one per name, A-Z.
    pub fn all_apps(&self, start_menu: &[PathBuf]) -> Vec<(String, Item)> {
        let store = self.store.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut out: Vec<(String, Item)> = Vec::new();
        let mut add = |name: String, item: Item| {
            if !name.is_empty() && !is_noise(&name) && !out.iter().any(|a| a.0.eq_ignore_ascii_case(&name)) {
                out.push((name, item));
            }
        };
        for p in start_menu {
            let name = crate::stem(p);
            add(name.clone(), Item::App { name, path: p.clone() });
        }
        for a in &store {
            add(a.name.clone(), Item::Store { name: a.name.clone(), id: a.id.clone() });
        }
        // README pictures: only what every Windows has, by its English name.
        #[cfg(test)]
        if crate::popup::SAMPLE.load(std::sync::atomic::Ordering::Relaxed) {
            const PLAIN: [(&str, &str); 14] = [
                ("hesap makinesi", "Calculator"), ("kamera", "Camera"), ("saat", "Clock"), ("dosya gezgini", "File Explorer"), ("medya oynatici", "Media Player"),
                ("microsoft store", "Microsoft Store"), ("not defteri", "Notepad"), ("paint", "Paint"), ("fotograflar", "Photos"), ("ayarlar", "Settings"),
                ("ekran alintisi araci", "Snipping Tool"), ("gorev yoneticisi", "Task Manager"), ("terminal", "Terminal"), ("ses kaydedici", "Sound Recorder"),
            ];
            let plain = |n: &str| PLAIN.iter().find(|p| p.0 == n || p.1.to_lowercase() == n).map(|p| p.1);
            out = out.into_iter().filter_map(|(n, i)| Some((plain(&fold(&n))?.to_string(), i))).collect();
            let mut seen = std::collections::HashSet::new();
            out.retain(|a| seen.insert(a.0.clone()));
        }
        out.sort_by_cached_key(|a| fold(&a.0));
        out
    }

    /// Up to `n` apps for the Start menu's grid when few are pinned: most launched first, then
    /// common Windows apps that are installed. Names in `skip` (pinned already) are left out.
    pub fn suggested(&self, start_menu: &[PathBuf], skip: &[String], n: usize) -> Vec<(String, Item)> {
        let all = self.all_apps(start_menu);
        // The same app under its Turkish and English names (pins keep the shortcut's language).
        const SAME: &[(&str, &str)] = &[
            ("dosya gezgini", "file explorer"), ("gorev yoneticisi", "task manager"), ("ayarlar", "settings"),
            ("hesap makinesi", "calculator"), ("not defteri", "notepad"), ("fotograflar", "photos"),
            ("saat", "clock"), ("ekran alintisi araci", "snipping tool"),
        ];
        let canon = |name: &str| {
            let f = fold(name);
            SAME.iter().find(|(tr, en)| *tr == f || *en == f).map_or(f, |(tr, _)| tr.to_string())
        };
        let mut taken: Vec<String> = skip.iter().map(|s| canon(s)).collect();
        let skipped = |name: &str, taken: &Vec<String>| taken.contains(&canon(name));
        let mut used: Vec<&(String, Item)> = all.iter().filter(|a| !skipped(&a.0, &taken) && self.usage.get(&fold(&a.0)).copied().unwrap_or(0) > 0).collect();
        used.sort_by_key(|a| std::cmp::Reverse(self.usage.get(&fold(&a.0)).copied().unwrap_or(0)));
        let mut out: Vec<(String, Item)> = Vec::new();
        for a in used {
            if out.len() < n && !skipped(&a.0, &taken) {
                taken.push(canon(&a.0));
                out.push(a.clone());
            }
        }
        const COMMON: &[&str] = &[
            "ayarlar", "settings", "dosya gezgini", "file explorer", "terminal", "hesap makinesi", "calculator",
            "not defteri", "notepad", "fotograflar", "photos", "paint", "microsoft store", "saat", "clock",
            "ekran alintisi araci", "snipping tool", "gorev yoneticisi", "task manager",
        ];
        for c in COMMON {
            if out.len() >= n {
                break;
            }
            if let Some(a) = all.iter().find(|a| fold(&a.0) == *c) {
                if !skipped(&a.0, &taken) {
                    taken.push(canon(&a.0));
                    out.push(a.clone());
                }
            }
        }
        out
    }

    /// Icon texture of an app result (loaded once; None for other kinds or when it fails).
    pub fn item_tex(&mut self, ctx: &egui::Context, item: &Item) -> Option<TextureHandle> {
        match item {
            Item::App { path, .. } => self
                .icons
                .entry(path.clone())
                .or_insert_with(|| crate::icon_rgba(path).map(|img| ctx.load_texture(path.to_string_lossy(), img, TextureOptions::LINEAR)))
                .clone(),
            Item::Store { id, .. } => self
                .icons
                .entry(PathBuf::from(format!("store:{id}")))
                .or_insert_with(|| store_icon(id).map(|img| ctx.load_texture(format!("store:{id}"), img, TextureOptions::LINEAR)))
                .clone(),
            _ => None,
        }
    }

    /// One result row (40 pt): icon, title, subtitle; `selected` paints the highlight. Armed power rows turn red.
    pub fn draw_item(&mut self, ui: &mut egui::Ui, theme: Theme, item: &Item, selected: bool) -> egui::Response {
        let armed = self.armed.as_deref() == Some(item.key().as_str());
        let (icon, title, sub) = match item {
            Item::Calc { expr, value } => (None, value.clone(), format!("{expr} · {}", l("Enter: kopyala", "Enter: copy"))),
            Item::Path(p) => (Some(if p.is_dir { Icon::Folder } else { Icon::File }), p.name.clone(), p.path.clone()),
            Item::App { name, .. } | Item::Store { name, .. } => (None, name.clone(), l("Uygulama", "App").into()),
            Item::Window { title, .. } => (Some(Icon::TaskView), title.clone(), l("Açık pencere", "Open window").into()),
            Item::Setting { name, uri } => (Some(Icon::Gear), name.to_string(), format!("{} · {uri}", l("Ayarlar", "Settings"))),
            Item::Power(a) => {
                let sub = if armed { l("Onaylamak için tekrar Enter", "Press Enter again to confirm") } else { l("Güç", "Power") };
                (Some(a.icon()), a.label().into(), sub.into())
            }
            Item::NewDesktop => (Some(Icon::Desktops), l("Yeni masaüstü", "New desktop").into(), l("Sanal masaüstü", "Virtual desktop").into()),
            Item::Url(u) => (Some(Icon::ChevronRight), u.clone(), l("Tarayıcıda aç", "Open in browser").into()),
            Item::Web(q) => (Some(Icon::Search), q.clone(), l("Web'de ara", "Search the web").into()),
        };
        let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 40.0), Sense::click());
        if selected {
            ui.painter().rect_filled(r, 8, theme.card.gamma_multiply(1.8));
        }
        let ir = Rect::from_center_size(pos2(r.left() + 18.0, r.center().y), Vec2::splat(22.0));
        if ui.is_rect_visible(r) {
            match (self.item_tex(ui.ctx(), item), icon) {
                (Some(t), _) => {
                    ui.painter().image(t.id(), ir, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                }
                (None, Some(i)) => icons::paint(ui.painter(), i, Rect::from_center_size(ir.center(), Vec2::splat(icons::ICON)), theme.fg),
                (None, None) => {
                    ui.painter().text(ir.center(), Align2::CENTER_CENTER, "=", FontId::proportional(16.0), theme.fg);
                }
            }
        }
        let color = if armed { Color32::from_rgb(255, 110, 110) } else { theme.fg };
        let clip = |s: &str, n: usize| if s.chars().count() > n { format!("{}…", s.chars().take(n).collect::<String>()) } else { s.to_string() };
        ui.painter().text(pos2(r.left() + 38.0, r.top() + 13.0), Align2::LEFT_CENTER, clip(&title, 44), FontId::proportional(13.5), color);
        ui.painter().text(pos2(r.left() + 38.0, r.top() + 29.0), Align2::LEFT_CENTER, clip(&sub, 54), FontId::proportional(11.0), theme.fg.gamma_multiply(0.6));
        resp
    }

    /// The flyout's rows. Returns false after a row ran.
    pub fn popup(&mut self, ui: &mut egui::Ui, theme: Theme) -> bool {
        if ui.ctx().input(|i| i.viewport().focused == Some(true) || i.pointer.hover_pos().is_some()) {
            self.engaged = Instant::now();
        }
        let mut run = None;
        let items = self.items.clone();
        crate::popup::scroll(ui, POPUP_H, |ui| {
            for (i, item) in items.iter().enumerate() {
                let resp = self.draw_item(ui, theme, item, i == self.selected);
                context_menu(&resp, item);
                if resp.hovered() && ui.input(|i| i.pointer.delta() != Vec2::ZERO) {
                    (self.selected, self.in_view) = (i, i);
                }
                if i == self.selected && self.in_view != i {
                    self.in_view = i;
                    resp.scroll_to_me(None);
                }
                if resp.clicked() {
                    run = Some(i);
                }
            }
        });
        if let Some(i) = run {
            self.selected = i;
            if self.activate(i) {
                self.done = true;
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calc(q: &str) -> Option<String> {
        evaluate(q).map(|r| r.1)
    }

    #[test]
    fn right_click_targets() {
        let app = Item::App { name: "a".into(), path: PathBuf::from(r"C:\a.lnk") };
        assert_eq!(shell_target(&app).as_deref(), Some(r"C:\a.lnk"));
        let store = Item::Store { name: "c".into(), id: "x!App".into() };
        assert!(shell_target(&store).is_some_and(|t| t.ends_with(r"\x!App")));
        assert_eq!(shell_target(&Item::NewDesktop), None);
    }

    #[test]
    fn one_letter_finds_the_tools() {
        let store: Vec<StoreApp> = ["Calculator", "Clock", "Paint", "Photos"].iter().map(|n| StoreApp { name: n.to_string(), id: n.to_string() }).collect();
        let usage = HashMap::from([("clock".to_string(), 9), ("paint".to_string(), 9)]);
        let first = |q: &str| match rank(q, &[], &store, &usage, &[], &[]).into_iter().next() {
            Some(Item::App { name, .. }) => name,
            _ => String::new(),
        };
        assert_eq!(first("c"), "cmd");
        assert_eq!(first("p"), "powershell");
        assert_eq!(first("komut"), "cmd");
        assert_eq!(first("aygıt"), "devmgmt.msc");
    }

    #[test]
    fn calculator() {
        assert_eq!(calc("12*(3+4)").as_deref(), Some("84"));
        assert_eq!(calc("2^10").as_deref(), Some("1024"));
        assert_eq!(calc("2^3^2").as_deref(), Some("512"));
        assert_eq!(calc("0.1+0.2").as_deref(), Some("0.3"));
        assert_eq!(calc("1,5*2").as_deref(), Some("3"));
        assert_eq!(calc("sqrt(16)+5!").as_deref(), Some("124"));
        assert_eq!(calc("-3 + 10 / 4").as_deref(), Some("-0.5"));
        assert_eq!(calc("50%*8").as_deref(), Some("4"));
        assert_eq!(calc("15% of 80").as_deref(), Some("12"));
        assert_eq!(calc("5 km to mi").as_deref(), Some("3.106855961 mi"));
        assert_eq!(calc("100 c in f").as_deref(), Some("212 f"));
        assert_eq!(calc("3gb in mb").as_deref(), Some("3000 mb"));
        // Not calculations.
        for q in ["7zip", "42", "notepad", "1,000+1", "2+", "sqrt 4", "5 km to kg", "(1"] {
            assert_eq!(calc(q), None, "{q}");
        }
        assert_eq!(format_number(1e20), "1.000000e20");
    }

    #[test]
    fn fuzzy_scores() {
        assert!(score("vlrnt", "VALORANT", &[]).is_some());
        assert!(score("vsc", "Visual Studio Code", &[]).is_some(), "initials");
        assert!(score("not", "Notepad", &[]).unwrap() > score("not", "OneNote", &[]).unwrap());
        assert_eq!(score("xyzq", "Notepad", &[]), None);
        assert!(score("ekran", "Display", &["Ekran"]).is_some(), "other language");
        assert_eq!(fold("İŞÇĞÜÖı"), "iscguoi");
        assert!(is_noise("Uninstall Foo") && !is_noise("Foo"));
    }

    #[test]
    fn paths_and_urls() {
        let env = |k: &str| match k {
            "USERPROFILE" => Some(r"C:\Users\me".to_string()),
            "APPDATA" => Some(r"C:\Users\me\AppData\Roaming".to_string()),
            _ => None,
        };
        assert_eq!(expand_path("~/Documents", env), r"C:\Users\me\Documents");
        assert_eq!(expand_path("%APPDATA%\\x", env), r"C:\Users\me\AppData\Roaming\x");
        assert_eq!(expand_path("%NOPE%\\x", env), r"%NOPE%\x");
        assert!(looks_like_path(r"C:\Win") && looks_like_path("d:") && looks_like_path("~") && looks_like_path("%TEMP%"));
        assert!(!looks_like_path(r"\\server\share") && !looks_like_path("notepad"));
        assert!(looks_like_url("example.com") && looks_like_url("https://a.b/c?d") && looks_like_url("http://localhost:8080"));
        assert!(!looks_like_url("hello world") && !looks_like_url("notepad") && !looks_like_url("setup.exe") && !looks_like_url("v1.2"));
        assert!(!looks_like_url("Setup.EXE") && !looks_like_url("devmgmt.msc") && !looks_like_url("ncpa.cpl"));
    }

    #[test]
    fn ranking_order() {
        let menu = vec![PathBuf::from(r"C:\m\Notepad.lnk"), PathBuf::from(r"C:\m\Uninstall Notepad.lnk"), PathBuf::from(r"C:\n\Notepad.lnk")];
        let items = rank("note", &menu, &[], &HashMap::new(), &[], &[]);
        let apps: Vec<_> = items.iter().filter(|i| matches!(i, Item::App { .. })).collect();
        assert_eq!(apps.len(), 1, "noise and duplicates dropped");
        assert!(matches!(items.last(), Some(Item::Web(_))), "web search is last");
        let items = rank("2+2", &menu, &[], &HashMap::new(), &[], &[]);
        assert!(matches!(&items[0], Item::Calc { value, .. } if value == "4"));
        assert!(rank("restart", &[], &[], &HashMap::new(), &[], &[]).iter().any(|i| matches!(i, Item::Power(Action::Restart))));
        assert!(rank("bluetooth", &[], &[], &HashMap::new(), &[], &[]).iter().any(|i| matches!(i, Item::Setting { uri: "ms-settings:bluetooth", .. })));
        assert!(rank("   ", &menu, &[], &HashMap::new(), &[], &[]).is_empty());
    }

    fn order(q: &str, names: &[&str], usage: &[(&str, u32)]) -> Vec<String> {
        let store: Vec<StoreApp> = names.iter().map(|n| StoreApp { name: n.to_string(), id: format!("id.{n}") }).collect();
        let usage = usage.iter().map(|(n, c)| (fold(n), *c)).collect();
        rank(q, &[], &store, &usage, &[], &[]).into_iter().filter_map(|i| if let Item::Store { name, .. } = i { Some(name) } else { None }).collect()
    }

    #[test]
    fn app_ranking() {
        let apps = ["Memory Diagnostics Tool", "Notepad++", "Not Defteri", "Visual Studio Code", "Hesap Makinesi", "Ayarlar", "Windows Notification Center", "Terminal"];
        // "not": prefix matches (equal tier: shorter name first) beat word-start / subsequence ones.
        let r = order("not", &apps, &[]);
        assert_eq!(&r[..2], ["Notepad++", "Not Defteri"]);
        assert_eq!(r.last().unwrap(), "Memory Diagnostics Tool");
        // Launch count breaks ties between equal tiers.
        assert_eq!(order("not", &apps, &[("Not Defteri", 5)])[0], "Not Defteri");
        assert_eq!(order("vsc", &apps, &[])[0], "Visual Studio Code");
        assert_eq!(order("hesap", &apps, &[])[0], "Hesap Makinesi");
        assert_eq!(order("makine", &apps, &[])[0], "Hesap Makinesi");
        assert_eq!(order("AYARLAR", &apps, &[])[0], "Ayarlar");
        assert_eq!(order("ayar", &apps, &[])[0], "Ayarlar");
        // exact > prefix > word start > acronym > substring
        assert!(score("tool", "Tool", &[]) > score("tool", "Tools X", &[]));
        assert!(score("tool", "Tools X", &[]) > score("tool", "My Tool", &[]));
        assert!(score("mt", "My Tool", &[]) > score("ol", "My Tool", &[]));
        assert!(score("ool", "My Tool", &[]) > score("mtl", "My Tool", &[]));
    }

    #[test]
    #[ignore = "uses the real shell"]
    fn real_apps_folder() {
        std::thread::spawn(|| {
            let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
            let apps = enum_apps_folder();
            eprintln!("{} apps", apps.len());
            assert!(apps.iter().any(|a| fold(&a.name).contains("not")));
        })
        .join()
        .unwrap();
    }

    #[test]
    #[ignore = "lists this PC's folders"]
    fn real_path_completion() {
        let hits = complete_path(r"C:\Win");
        eprintln!("{hits:?}");
        assert!(hits.iter().any(|h| h.path.eq_ignore_ascii_case(r"C:\Windows") && h.is_dir));
        assert!(complete_path(r"\\server\share").is_empty());
    }
}
