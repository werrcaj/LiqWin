//! Recent files tile ("recent"): the files and folders Windows lists in the user's Recent folder
//! (`%APPDATA%\Microsoft\Windows\Recent\*.lnk`), newest first, shortcuts resolved, missing or
//! non-local targets dropped. Click opens: folders in Explorer, documents with their default app;
//! programs and scripts are only shown selected in Explorer, never run.
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui;

use crate::i18n::l;
use crate::popup::Theme;
use crate::icons::{self, Icon};
use crate::tray::Bg;

const SCAN: usize = 60;
const SHOW: usize = 20;

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub opened: SystemTime,
}

/// Extensions never launched from the dock (they run code); revealed in Explorer instead.
pub fn runs_code(path: &str) -> bool {
    const RISKY: [&str; 34] = [
        "exe", "com", "bat", "cmd", "ps1", "psm1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "msi", "msp", "scr", "lnk", "url", "hta",
        "jar", "reg", "msc", "pif", "cpl", "appref-ms", "application", "py", "pyw", "pyz", "ws", "wsc", "sct", "chm", "inf", "settingcontent-ms",
    ];
    Path::new(path).extension().and_then(|e| e.to_str()).is_some_and(|e| RISKY.iter().any(|r| e.eq_ignore_ascii_case(r)))
}

/// `C:\…` only: a `\\server\…` share could hang on an unreachable host.
pub fn is_local_path(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'\\' || b[2] == b'/')
}

/// Newest first, one entry per target. Needs COM on the calling thread (shortcut resolution).
pub fn list(limit: usize) -> Vec<Item> {
    let dir = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join(r"Microsoft\Windows\Recent");
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut links: Vec<(PathBuf, SystemTime)> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")))
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
        .collect();
    links.sort_by(|a, b| b.1.cmp(&a.1));
    links.truncate(SCAN);
    let mut out: Vec<Item> = Vec::new();
    for (lnk, opened) in links {
        if out.len() >= limit {
            break;
        }
        let Some(target) = crate::shell::resolve_shortcut(&lnk) else { continue };
        if !is_local_path(&target) || out.iter().any(|i| i.path.eq_ignore_ascii_case(&target)) {
            continue;
        }
        let p = Path::new(&target);
        let Ok(meta) = std::fs::metadata(p) else { continue };
        let name = p.file_name().map_or(target.clone(), |n| n.to_string_lossy().into_owned());
        out.push(Item { path: target, name, is_dir: meta.is_dir(), opened });
    }
    out
}

/// Folder: Explorer there; program / script: Explorer with it selected; anything else: default app.
pub fn open_item(path: &str, is_dir: bool) {
    if is_dir {
        crate::open(path);
    } else if runs_code(path) {
        reveal(path);
    } else {
        crate::open(path);
    }
}

/// Explorer with `path` selected.
pub fn reveal(path: &str) {
    crate::elevate::reveal(path);
}

/// "5 dk" / "3 sa" / "2 g" since `t`.
fn ago(t: SystemTime) -> String {
    let s = t.elapsed().map_or(0, |d| d.as_secs());
    match s {
        0..=59 => l("şimdi", "now").to_string(),
        60..=3599 => format!("{} {}", s / 60, l("dk", "min")),
        3600..=86_399 => format!("{} {}", s / 3600, l("sa", "h")),
        _ => format!("{} {}", s / 86_400, l("g", "d")),
    }
}

pub struct Recent {
    items: Vec<Item>,
    job: Bg<Vec<Item>>,
    seen: Option<Instant>,
}

impl Recent {
    pub fn new() -> Self {
        Self { items: Vec::new(), job: Bg::new(), seen: None }
    }

    /// Clock-with-arrow tile; the caller toggles the "recent" popup on click.
    pub fn tile(&mut self, ui: &mut egui::Ui, theme: Theme) -> egui::Response {
        icons::tile(ui, theme, 36.0, Icon::Recent, None)
    }

    /// Returns false after opening an item.
    pub fn popup(&mut self, ui: &mut egui::Ui, theme: Theme) -> bool {
        // Just opened: list again in the background.
        if self.seen.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.job.run(|| list(SHOW));
        }
        self.seen = Some(Instant::now());
        if let Some(items) = self.job.take() {
            self.items = items;
        }
        ui.ctx().request_repaint_after(Duration::from_millis(300));
        icons::header(ui, theme, l("Son dosyalar", "Recent files"), None, |ui| {
            if icons::pill(ui, l("Klasörü aç", "Open folder"), theme.card, theme.fg, true).clicked() {
                crate::open("shell:recent");
            }
        });
        if self.items.is_empty() {
            icons::empty(ui, theme, Icon::Recent, l("Son dosya yok", "No recent files"), "");
            return true;
        }
        let mut keep = true;
        icons::card(ui, theme, |ui| crate::popup::scroll(ui, 400.0, |ui| {
            for it in &self.items {
                let name: String = it.name.chars().take(40).collect();
                let r = icons::row(ui, theme, Some(if it.is_dir { Icon::Folder } else { Icon::File }), &name, None, Some(&ago(it.opened)));
                let r = r.on_hover_text(&it.path);
                if r.clicked() {
                    open_item(&it.path, it.is_dir);
                    keep = false;
                }
                if r.secondary_clicked() {
                    reveal(&it.path);
                    keep = false;
                }
            }
        }));
        keep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_never_run_and_only_local_paths_count() {
        for p in [r"C:\x\setup.exe", r"C:\x\run.BAT", r"C:\x\a.ps1", r"C:\x\c.lnk", r"C:\x\i.msi"] {
            assert!(runs_code(p), "{p}");
        }
        for p in [r"C:\x\report.pdf", r"C:\x\notes.txt", r"C:\x\folder", r"C:\x\deck.pptx"] {
            assert!(!runs_code(p), "{p}");
        }
        assert!(is_local_path(r"C:\x") && is_local_path("D:") && is_local_path("e:/a"));
        assert!(!is_local_path(r"\\server\share") && !is_local_path("x") && !is_local_path("C:x"));
    }

    #[test]
    #[ignore = "reads this PC's Recent folder"]
    fn real_list() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        for i in list(10) {
            eprintln!("{} {}", i.is_dir, i.path);
            assert!(is_local_path(&i.path));
        }
    }
}
