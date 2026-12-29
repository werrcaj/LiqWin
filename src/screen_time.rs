//! Screen time tile ("screentime"): today's total time in front, per app. A worker samples the
//! foreground window once a second (nothing while the user has been idle for 5 minutes or the
//! machine is locked) and keeps per-day totals in `%APPDATA%\LiqWin\screentime.txt`
//! (`date<TAB>exe<TAB>seconds`, last 14 days). Local only; the sampler starts only once the tile is on.
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, Align2, Color32, FontId, Rect, RichText, Sense, TextureHandle, Vec2};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetTickCount};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId};

use crate::i18n::l;
use crate::popup::Theme;
use crate::tray::{icon_for, image_path};

const IDLE_CUTOFF_MS: u32 = 5 * 60 * 1000;
const FLUSH_EVERY: Duration = Duration::from_secs(30);
const KEEP_DAYS: usize = 14;

/// day ("2026-12-03") -> exe path -> seconds.
type Days = HashMap<String, HashMap<String, u64>>;

fn file() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("LiqWin").join("screentime.txt")
}

fn today() -> String {
    let t = unsafe { GetLocalTime() };
    format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay)
}

fn parse(text: &str) -> Days {
    let mut d = Days::new();
    for line in text.lines() {
        let mut it = line.split('\t');
        if let (Some(day), Some(exe), Some(secs)) = (it.next(), it.next(), it.next().and_then(|s| s.trim().parse::<u64>().ok())) {
            let e = d.entry(day.to_string()).or_default().entry(exe.to_string()).or_default();
            *e = e.saturating_add(secs);
        }
    }
    d
}

/// Only the newest `KEEP_DAYS` days (ISO dates sort as text).
fn serialize(d: &Days) -> String {
    let mut days: Vec<&String> = d.keys().collect();
    days.sort();
    let skip = days.len().saturating_sub(KEEP_DAYS);
    let mut out = String::new();
    for day in &days[skip..] {
        let mut apps: Vec<_> = d[*day].iter().collect();
        apps.sort();
        for (exe, s) in apps {
            out.push_str(&format!("{day}\t{exe}\t{s}\n"));
        }
    }
    out
}

/// Apps of `day`, most used first.
fn ranked(d: &Days, day: &str) -> Vec<(String, u64)> {
    let mut v: Vec<(String, u64)> = d.get(day).map(|m| m.iter().map(|(k, v)| (k.clone(), *v)).collect()).unwrap_or_default();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

/// Shell hosts, the lock screen and the dock itself are not "apps you used".
fn hidden(exe: &str) -> bool {
    const SYSTEM: [&str; 14] = [
        "liqwin", "applicationframehost", "startmenuexperiencehost", "searchhost", "searchapp", "textinputhost",
        "shellexperiencehost", "lockapp", "logonui", "dwm", "sihost", "fontdrvhost", "credentialuibroker", "shellhost",
    ];
    let stem = Path::new(exe).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    SYSTEM.contains(&stem.as_str())
}

/// Process of the first child window that is not `host`'s own (the real app inside ApplicationFrameHost).
fn hosted_pid(hwnd: HWND, host: u32) -> Option<u32> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let st = unsafe { &mut *(lp.0 as *mut (u32, Option<u32>)) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if pid != 0 && pid != st.0 {
            st.1 = Some(pid);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut st = (host, None);
    unsafe {
        let _ = EnumChildWindows(Some(hwnd), Some(cb), LPARAM(&mut st as *mut _ as isize));
    }
    st.1
}

/// Explorer in front because the user clicked the desktop or the taskbar, not a folder window.
fn is_shell_surface(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    matches!(String::from_utf16_lossy(&buf[..n]).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// "Google Chrome" from the exe's version resource (file description, else product name).
fn version_string(exe: &str) -> Option<String> {
    let path = crate::wide(exe);
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR(path.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        GetFileVersionInfoW(PCWSTR(path.as_ptr()), None, size, buf.as_mut_ptr().cast()).ok()?;
        let mut langs = Vec::new();
        let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
        if VerQueryValueW(buf.as_ptr().cast(), w!("\\VarFileInfo\\Translation"), &mut p, &mut len).as_bool() && len >= 4 {
            let t = std::slice::from_raw_parts(p as *const u16, 2);
            langs.push((t[0] as u32) << 16 | t[1] as u32);
        }
        langs.extend([0x0409_04b0, 0x0409_04e4]);
        for key in ["FileDescription", "ProductName"] {
            for lang in &langs {
                let sub: Vec<u16> = format!("\\StringFileInfo\\{lang:08x}\\{key}\0").encode_utf16().collect();
                let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                if VerQueryValueW(buf.as_ptr().cast(), PCWSTR(sub.as_ptr()), &mut p, &mut len).as_bool() && len > 1 {
                    let text = String::from_utf16_lossy(std::slice::from_raw_parts(p as *const u16, len as usize));
                    let text = text.trim_end_matches('\0').trim();
                    if !text.is_empty() {
                        return Some(text.to_string());
                    }
                }
            }
        }
    }
    None
}

fn friendly_name(exe: &str) -> String {
    version_string(exe).unwrap_or_else(|| Path::new(exe).file_stem().map_or(exe.to_string(), |s| s.to_string_lossy().into_owned()))
}

/// Saved history, oldest day first: (ISO day, apps most used first, system hosts dropped).
pub fn history() -> Vec<(String, Vec<(String, u64)>)> {
    let d = parse(&std::fs::read_to_string(file()).unwrap_or_default());
    let mut days: Vec<&String> = d.keys().collect();
    days.sort();
    days.into_iter()
        .map(|day| {
            let mut v = ranked(&d, day);
            v.retain(|(e, _)| !hidden(e));
            (day.clone(), v)
        })
        .collect()
}

/// Display name of an app from its exe.
pub fn app_name(exe: &str) -> String {
    friendly_name(exe)
}

/// "2 sa 05 dk" / "12 dk" / "40 sn".
pub fn fmt(secs: u64) -> String {
    let (h, m) = (secs / 3600, secs % 3600 / 60);
    if h > 0 {
        format!("{h} {} {m:02} {}", l("sa", "h"), l("dk", "m"))
    } else if m > 0 {
        format!("{m} {}", l("dk", "min"))
    } else {
        format!("{secs} {}", l("sn", "s"))
    }
}

fn idle_ms() -> u32 {
    let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe {
        if GetLastInputInfo(&mut info).as_bool() {
            GetTickCount().wrapping_sub(info.dwTime)
        } else {
            0
        }
    }
}

/// Exe of the foreground window, unless it is ours, a system host, the desktop / taskbar, or the user is away.
fn sample() -> Option<String> {
    if idle_ms() >= IDLE_CUTOFF_MS {
        return None;
    }
    let mut pid = 0u32;
    let fg = unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return None;
        }
        GetWindowThreadProcessId(fg, Some(&mut pid));
        fg
    };
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    let mut exe = image_path(pid)?;
    if exe.to_lowercase().ends_with("applicationframehost.exe") {
        exe = image_path(hosted_pid(fg, pid)?)?; // UWP app: the real process owns a child window
    }
    if hidden(&exe) || (exe.to_lowercase().ends_with("\\explorer.exe") && is_shell_surface(fg)) {
        return None;
    }
    Some(exe)
}

/// The running sampler's totals, for `flush`.
static LIVE: std::sync::OnceLock<Arc<Mutex<Days>>> = std::sync::OnceLock::new();

/// Writes what was counted since the last write; called when the dock or Windows shuts down.
pub fn flush() {
    if let Some(days) = LIVE.get() {
        save(days, &file());
    }
}

fn save(days: &Mutex<Days>, p: &Path) {
    // One at a time: the sampler and a shutdown share the temporary file.
    static WRITE: Mutex<()> = Mutex::new(());
    let _one = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let text = serialize(&days.lock().unwrap_or_else(|e| e.into_inner()));
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, p);
    }
}

fn sampler(days: Arc<Mutex<Days>>, on: Arc<AtomicBool>) {
    let mut last_flush = Instant::now();
    let mut dirty = false;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        if on.load(Ordering::Relaxed) {
            if let Some(exe) = sample() {
                *days.lock().unwrap().entry(today()).or_default().entry(exe).or_default() += 1;
                dirty = true;
            }
        }
        if dirty && last_flush.elapsed() >= FLUSH_EVERY {
            save(&days, &file());
            last_flush = Instant::now();
            dirty = false;
        }
    }
}

pub struct ScreenTime {
    days: Arc<Mutex<Days>>,
    on: Arc<AtomicBool>,
    started: bool,
    icons: HashMap<String, Option<TextureHandle>>,
    names: HashMap<String, String>,
}

impl ScreenTime {
    pub fn new() -> Self {
        Self { days: Arc::default(), on: Arc::default(), started: false, icons: HashMap::new(), names: HashMap::new() }
    }

    /// Starts the sampler the first time the tile is on; pauses it while off.
    pub fn tick(&mut self, enabled: bool) {
        self.on.store(enabled, Ordering::Relaxed);
        if enabled && !self.started {
            self.started = true;
            *self.days.lock().unwrap() = parse(&std::fs::read_to_string(file()).unwrap_or_default());
            let (days, on) = (self.days.clone(), self.on.clone());
            let _ = LIVE.set(days.clone());
            std::thread::spawn(move || sampler(days, on));
        }
    }

    fn today_ranked(&self) -> Vec<(String, u64)> {
        let mut v = ranked(&self.days.lock().unwrap(), &today());
        v.retain(|(exe, _)| !hidden(exe));
        v
    }

    pub fn tile(&mut self, ui: &mut egui::Ui, theme: Theme) -> egui::Response {
        let total: u64 = self.today_ranked().iter().map(|a| a.1).sum();
        let (h, m) = (total / 3600, total % 3600 / 60);
        let text = if h > 0 { format!("⌛ {h}:{m:02}") } else { format!("⌛ {m}{}", l("dk", "m")) };
        crate::tray::glyph_tile(ui, theme, 62.0, &text)
    }

    pub fn popup(&mut self, ui: &mut egui::Ui, theme: Theme) {
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        let apps = self.today_ranked();
        let total: u64 = apps.iter().map(|a| a.1).sum();
        let dim = theme.fg.gamma_multiply(0.65);
        let n = apps.len();
        crate::icons::header(ui, theme, l("Ekran süresi", "Screen time"), (n > 0).then(|| format!("{n} {}", if n == 1 { l("uygulama", "app") } else { l("uygulama", "apps") })), |_| {});
        if apps.is_empty() {
            crate::icons::empty(ui, theme, crate::icons::Icon::Timer, l("Henüz veri yok", "No data yet"), l("Bugün kullandığın uygulamalar burada görünür", "The apps you use today show up here"));
            return;
        }
        ui.label(RichText::new(fmt(total)).size(30.0));
        ui.label(RichText::new(l("Bugün", "Today")).size(12.0).color(dim));
        ui.add_space(6.0);
        let max = apps[0].1.max(1) as f32;
        // Every app of the day, scrolled with the wheel (the popup has room for about seven rows).
        crate::icons::card(ui, theme, |ui| crate::popup::scroll(ui, 340.0, |ui| {
        for (exe, secs) in apps.iter() {
            let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 44.0), Sense::hover());
            if resp.hovered() {
                ui.painter().rect_filled(r, 10, theme.fg.gamma_multiply(0.08));
            }
            let icon = Rect::from_center_size(pos2(r.left() + 20.0, r.top() + 22.0), Vec2::splat(24.0));
            match icon_for(&mut self.icons, ui.ctx(), exe) {
                Some(tex) => {
                    ui.painter().image(tex.id(), icon, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                }
                None => {
                    ui.painter().rect_filled(icon, 6, theme.card);
                }
            }
            let name = self.names.entry(exe.to_lowercase()).or_insert_with(|| friendly_name(exe)).clone();
            let x0 = r.left() + 40.0;
            let right = r.right() - 10.0;
            let time = fmt(*secs);
            ui.painter().text(pos2(right, r.top() + 13.0), Align2::RIGHT_CENTER, &time, FontId::proportional(12.0), dim);
            crate::media::text_left(ui, ui.painter(), pos2(x0, r.top() + 13.0), &name, 13.0, theme.fg, right - x0 - 64.0);
            let track = Rect::from_min_max(pos2(x0, r.top() + 27.0), pos2(right, r.top() + 33.0));
            ui.painter().rect_filled(track, 3, theme.fg.gamma_multiply(0.16));
            let w = (track.width() * (*secs as f32 / max) * crate::icons::grow(ui, 0.1, 0.5)).max(6.0);
            ui.painter().rect_filled(Rect::from_min_size(track.min, Vec2::new(w, track.height())), 3, theme.accent);
            resp.on_hover_text(format!("{name} · {time}\n{exe}"));
        }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_can_be_read_back() {
        let p = std::env::temp_dir().join(format!("lgw-screentime-{}.txt", std::process::id()));
        let days = Mutex::new(parse("2026-12-22\ta.exe\t41\n"));
        *days.lock().unwrap().get_mut("2026-12-22").unwrap().get_mut("a.exe").unwrap() += 1;
        save(&days, &p);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "2026-12-22\ta.exe\t42\n");
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn round_trip_ranking_and_pruning() {
        let d = parse("2026-12-03\tC:\\a.exe\t30\n2026-12-03\tC:\\b.exe\t90\n2026-12-03\tC:\\a.exe\t5\nbad line\n2026-12-02\tC:\\a.exe\tx\n");
        assert_eq!(ranked(&d, "2026-12-03"), vec![("C:\\b.exe".into(), 90), ("C:\\a.exe".into(), 35)]);
        assert!(ranked(&d, "2026-12-02").is_empty());
        assert_eq!(parse(&serialize(&d)), d);
        let mut many = Days::new();
        for i in 1..=20 {
            many.entry(format!("2026-11-{i:02}")).or_default().insert("x".into(), 1);
        }
        let kept = parse(&serialize(&many));
        assert_eq!(kept.len(), KEEP_DAYS);
        assert!(kept.contains_key("2026-11-20") && !kept.contains_key("2026-11-06"));
        // A corrupt file never overflows the sum.
        let big = parse("d	x	18446744073709551615
d	x	5
");
        assert_eq!(big["d"]["x"], u64::MAX);
    }

    #[test]
    fn system_hosts_are_hidden() {
        assert!(hidden("C:\\Windows\\System32\\ApplicationFrameHost.exe"));
        assert!(hidden("C:\\x\\LiqWin.exe") && hidden("C:\\Windows\\SystemApps\\SearchHost.exe"));
        assert!(!hidden("C:\\Program Files\\Google\\Chrome\\chrome.exe"));
    }

    #[test]
    fn durations() {
        // Language-neutral: other tests switch the global language concurrently.
        assert!(fmt(40).starts_with("40 "));
        assert!(fmt(12 * 60 + 5).starts_with("12 "));
        let long = fmt(2 * 3600 + 5 * 60);
        assert!(long.starts_with("2 ") && long.contains(" 05 "), "{long}");
    }
}
