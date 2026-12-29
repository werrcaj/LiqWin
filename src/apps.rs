//! Running apps on the dock: a stable first-seen order (focusing an app never reorders the dock)
//! and icons for apps whose exe has none (Store apps, some Electron apps, protected processes).
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.

use std::path::Path;

use eframe::egui::ColorImage;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::UI::Controls::IImageList;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ExtractIconExW, ILFree, SHGetFileInfoW, SHGetImageList, SHParseDisplayName, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_PIDL,
    SHGFI_SYSICONINDEX, SHIL_EXTRALARGE, SHIL_JUMBO,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::shell::OpenWindow;

/// Sorts `items` by first appearance: keys no longer present leave `order`, new ones join at the end.
pub fn stable_order<T>(order: &mut Vec<String>, items: &mut [T], key: impl Fn(&T) -> String) {
    order.retain(|k| items.iter().any(|i| key(i) == *k));
    for i in items.iter() {
        let k = key(i);
        if !order.contains(&k) {
            order.push(k);
        }
    }
    items.sort_by_key(|i| {
        let k = key(i);
        order.iter().position(|o| *o == k)
    });
}

/// Grouping / icon key of a window: its lower-case exe, or the window itself when the exe is unknown.
pub fn key(w: &OpenWindow) -> String {
    if w.exe.is_empty() { format!("hwnd:{:x}", w.hwnd.0 as usize) } else { w.exe.to_lowercase() }
}

/// Shell parsing name that launches / describes a packaged app.
pub fn apps_folder(aumid: &str) -> String {
    format!("shell:AppsFolder\\{aumid}")
}

/// The AUMID of a Store app's AppsFolder path (`apps_folder`), None for a file path.
pub fn store_aumid(p: &Path) -> Option<String> {
    let s = p.to_string_lossy();
    let pre = "shell:appsfolder\\";
    // `get`: a non-ASCII file path may have no char boundary at `pre.len()`.
    (s.len() > pre.len() && s.get(..pre.len()).is_some_and(|h| h.eq_ignore_ascii_case(pre))).then(|| s[pre.len()..].to_string())
}

/// Readable name of a Store app from its AUMID: "Claude_pzs8…!Claude" -> "Claude"; a generic
/// entry point ("App") gives the package name instead.
pub fn store_name(aumid: &str) -> String {
    let (pkg, app) = aumid.split_once('!').unwrap_or((aumid, ""));
    let pkg = pkg.split('_').next().unwrap_or(pkg);
    let pkg = pkg.rsplit('.').next().unwrap_or(pkg);
    if app.is_empty() || app.eq_ignore_ascii_case("app") { pkg.to_string() } else { app.to_string() }
}

/// Icon of a running app: a Store app's AppsFolder icon, else its exe's own icon, else the window's.
pub fn running_icon(w: &OpenWindow) -> Option<ColorImage> {
    raw_icon(w)
}

fn raw_icon(w: &OpenWindow) -> Option<ColorImage> {
    if let Some(img) = w.aumid.as_deref().and_then(|a| shell_item_icon(&apps_folder(a), true)) {
        return Some(img);
    }
    if !w.exe.is_empty() && exe_has_icon(&w.exe) {
        if let Some(img) = crate::icon_sized(Path::new(&w.exe), true) {
            return Some(img);
        }
    }
    window_icon(w)
}

/// Icon `index` of the shell's image lists: 256 px, or 48 px for a program without a large one (the
/// shell then draws the small one in a corner of an empty 256 px picture).
pub fn system_icon(index: i32) -> Option<ColorImage> {
    let get = |list: u32| unsafe {
        let icon = SHGetImageList::<IImageList>(list as i32).ok()?.GetIcon(index, 1).ok()?;
        let img = crate::hicon_rgba(icon);
        let _ = DestroyIcon(icon);
        img
    };
    let large = |img: &ColorImage| {
        let [w, h] = img.size;
        img.pixels.iter().enumerate().any(|(i, p)| p.a() > 40 && (i % w > w * 2 / 5 && i / w > h * 2 / 5))
    };
    get(SHIL_JUMBO).filter(large).or_else(|| get(SHIL_EXTRALARGE))
}

/// A dock icon ready to draw: same visual size as the others, and about twice the size it is drawn
/// at (textures have no mipmaps: a 256 px one would come out jagged).
pub fn dock_icon(img: ColorImage, ppp: f32) -> ColorImage {
    let (img, side) = (even_icon(img), if ppp < 1.5 { 64 } else { 128 });
    let w = img.size[0];
    if w <= side || img.size[1] != w {
        return img;
    }
    const N: usize = 8; // samples per side of a pixel
    let px = (0..side * side)
        .map(|i| {
            let mut s = [0u32; 4];
            for k in 0..N * N {
                let at = |cell: usize, sub: usize| ((cell * N + sub) * 2 + 1) * w / (2 * N * side);
                let p = img.pixels[at(i / side, k / N) * w + at(i % side, k % N)].to_array();
                (0..4).for_each(|c| s[c] += p[c] as u32);
            }
            let c = s.map(|v| ((v + (N * N / 2) as u32) / (N * N) as u32) as u8);
            eframe::egui::Color32::from_rgba_premultiplied(c[0], c[1], c[2], c[3])
        })
        .collect();
    ColorImage::new([side, side], px)
}

/// The icon cropped or padded so every app looks the same size on the dock: icons come with different
/// empty margins, and a filled square looks bigger than a disc or a loose shape as wide.
pub fn even_icon(img: ColorImage) -> ColorImage {
    let [w, h] = img.size;
    let (mut x0, mut y0, mut x1, mut y1, mut n) = (w, h, 0, 0, 0usize);
    for (i, _) in img.pixels.iter().enumerate().filter(|(_, p)| p.a() > 40) {
        (x0, y0, x1, y1, n) = (x0.min(i % w), y0.min(i / w), x1.max(i % w + 1), y1.max(i / w + 1), n + 1);
    }
    if n == 0 {
        return img;
    }
    let (bw, bh) = (x1 - x0, y1 - y0);
    let long = bw.max(bh);
    // Filled share of the square around it: 1 for a square, 0.79 for a disc.
    let full = n as f32 / (long * long) as f32;
    let fill = if full > 0.88 { 0.9 } else { 0.98 };
    // A tiny picture in a big empty icon is not blown up without end.
    let side = ((long as f32 / fill).round() as usize).max(w.max(h) * 3 / 4);
    let at = |lo: usize, len: usize, i: usize| (i + lo + len / 2).checked_sub(side / 2);
    let px = (0..side * side)
        .map(|i| match (at(x0, bw, i % side), at(y0, bh, i / side)) {
            (Some(x), Some(y)) if x < w && y < h => img.pixels[y * w + x],
            _ => eframe::egui::Color32::TRANSPARENT,
        })
        .collect();
    ColorImage::new([side, side], px)
}

/// False for exes without an icon resource, where the shell would show the generic exe icon.
fn exe_has_icon(exe: &str) -> bool {
    let p = crate::wide(exe);
    unsafe { ExtractIconExW(PCWSTR(p.as_ptr()), -1, None, None, 0) > 0 }
}

/// The window's own icon (WM_GETICON, else its class icon). Shared handles: not destroyed.
fn window_icon(w: &OpenWindow) -> Option<ColorImage> {
    unsafe {
        let mut icon = 0usize;
        for kind in [ICON_BIG, ICON_SMALL2] {
            if icon == 0 {
                SendMessageTimeoutW(w.hwnd, WM_GETICON, WPARAM(kind as usize), LPARAM(0), SMTO_ABORTIFHUNG, 60, Some(&mut icon));
            }
        }
        if icon == 0 {
            icon = GetClassLongPtrW(w.hwnd, GCLP_HICON);
        }
        (icon != 0).then(|| crate::hicon_rgba(HICON(icon as _))).flatten()
    }
}

/// Icon of a shell item without a file path, e.g. `shell:AppsFolder\<AUMID>` (needs COM on this thread).
/// `big`: as large as the shell has it (for the dock), else 32 px.
pub fn shell_item_icon(name: &str, big: bool) -> Option<ColorImage> {
    let w = crate::wide(name);
    unsafe {
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None).ok()?;
        if pidl.is_null() {
            return None;
        }
        let mut fi = SHFILEINFOW::default();
        SHGetFileInfoW(
            PCWSTR(pidl as *const u16),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut fi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_PIDL | SHGFI_ICON | SHGFI_LARGEICON | SHGFI_SYSICONINDEX,
        );
        ILFree(Some(pidl as *const ITEMIDLIST));
        if fi.hIcon.is_invalid() {
            return None;
        }
        let img = big.then(|| system_icon(fi.iIcon)).flatten().or_else(|| crate::hicon_rgba(fi.hIcon));
        let _ = DestroyIcon(fi.hIcon);
        img
    }
}

#[cfg(test)]
mod tests {

    /// The installed dock's icon, as the dock draws it, to target/shots.
    #[test]
    #[ignore = "needs the installed dock"]
    fn shot_own_icon() {
        let img = crate::icon_sized(std::path::Path::new(r"C:\Program Files\LiqWin\LiqWin.exe"), true).unwrap();
        let px: Vec<u8> = img.pixels.iter().flat_map(|p| p.to_array()[..3].to_vec()).collect();
        std::fs::write("target/shots/own-icon.ppm", [format!("P6 {} {} 255\n", img.size[0], img.size[1]).into_bytes(), px].concat()).unwrap();
    }

    #[test]
    fn icons_get_the_same_visual_size() {
        use super::even_icon;
        use eframe::egui::{Color32, ColorImage};
        let make = |size: usize, on: &dyn Fn(usize, usize) -> bool| {
            ColorImage::new([size, size], (0..size * size).map(|i| if on(i % size, i / size) { Color32::RED } else { Color32::TRANSPARENT }).collect())
        };
        // Share of the icon's width its picture takes.
        let share = |img: ColorImage| {
            let w = img.size[0];
            let xs: Vec<usize> = img.pixels.iter().enumerate().filter(|(_, p)| p.a() > 0).map(|(i, _)| i % w).collect();
            (xs.iter().max().unwrap() + 1 - xs.iter().min().unwrap()) as f32 / w as f32
        };
        let disc = |r: f32| move |x: usize, y: usize| (x as f32 - 15.5).hypot(y as f32 - 15.5) < r;
        let (tight, loose) = (share(even_icon(make(32, &disc(16.0)))), share(even_icon(make(32, &disc(13.0)))));
        assert!((tight - loose).abs() < 0.05 && tight > 0.93, "{tight} {loose}");
        let square = share(even_icon(make(32, &|_, _| true)));
        assert!((0.86..0.93).contains(&square), "{square}");
        assert!(share(even_icon(make(32, &|x, y| x == 15 && y == 15))) < 0.1);
        assert_eq!(even_icon(make(8, &|_, _| false)).size, [8, 8]);
        // Shrunk to the drawn size: same share, whole colours kept.
        let big = super::dock_icon(make(256, &|x, y| (x as f32 - 127.5).hypot(y as f32 - 127.5) < 128.0), 1.0);
        assert!(big.size == [64, 64] && big.pixels[32 * 64 + 32] == Color32::RED && share(big) > 0.93);
    }

    #[test]
    fn store_app_pins_round_trip() {
        let p = std::path::PathBuf::from(super::apps_folder("Claude_pzs8sxrjxfjjc!Claude"));
        assert_eq!(super::store_aumid(&p).as_deref(), Some("Claude_pzs8sxrjxfjjc!Claude"));
        assert_eq!(super::store_aumid(std::path::Path::new(r"C:\x\app.exe")), None);
        assert_eq!(super::store_aumid(std::path::Path::new(r"C:\Users\aÇÇÇÇ\app.exe")), None);
        assert_eq!(super::store_name("Claude_pzs8sxrjxfjjc!Claude"), "Claude");
        assert_eq!(super::store_name("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"), "WindowsTerminal");
    }
    use super::stable_order;

    #[test]
    fn focus_never_reorders_and_new_apps_append() {
        let k = |s: &&str| s.to_string();
        let mut order = Vec::new();
        let mut g = ["a", "b"];
        stable_order(&mut order, &mut g, k);
        assert_eq!(g, ["a", "b"]);
        // b focused -> first in z-order; c launched.
        let mut g = ["c", "b", "a"];
        stable_order(&mut order, &mut g, k);
        assert_eq!(g, ["a", "b", "c"]);
        // a closed, then reopened -> goes to the end.
        let mut g = ["b", "c"];
        stable_order(&mut order, &mut g, k);
        let mut g = ["a", "c", "b"];
        stable_order(&mut order, &mut g, k);
        assert_eq!(g, ["b", "c", "a"]);
    }
}

#[cfg(test)]
mod live {
    /// Store apps get their AppsFolder icon; exes without an icon resource are detected.
    #[test]
    #[ignore = "uses the real shell"]
    fn store_and_exe_icons() {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        std::thread::spawn(|| {
            let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            assert!(super::shell_item_icon(&super::apps_folder("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), true).is_some());
            assert!(super::exe_has_icon(r"C:\Windows\notepad.exe"));
        })
        .join()
        .unwrap();
    }
}
