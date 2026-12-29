//! Clipboard history tile ("clipboard"), OFF unless `widget.clipboard=1`: the last texts and images
//! copied; click one to put it back on the clipboard, the X removes it, "Clear" forgets everything.
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.
//!
//! * Lazy: the listener (message-only window + `AddClipboardFormatListener`, own thread) starts only
//!   while the tile is on, and stops (history wiped) when it is switched off.
//! * Private: memory only, never written to disk. Content a password manager marks private
//!   (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory` = 0,
//!   `Clipboard Viewer Ignore`) is never read.
//! * Images are kept as the CF_DIB bytes Windows provides and written back unchanged.

use std::collections::HashMap;
use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, RichText, ScrollArea, TextureHandle, TextureOptions};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW, PostQuitMessage, RegisterClassW, TranslateMessage,
    HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WNDCLASSW,
};

use crate::config::Config;
use crate::i18n::l;
use crate::popup::Theme;
use crate::icons::{self, Icon};

const CF_UNICODETEXT: u32 = 13;
const CF_DIB: u32 = 8;
const MAX_ITEMS: usize = 25;
/// Images are big (a 4K screenshot is 33 MB): only the newest few are kept.
const MAX_IMAGES: usize = 5;
const MAX_TEXT_UNITS: usize = 1_000_000;
const MAX_IMAGE_PIXELS: u64 = 40_000_000;
const THUMB_PX: usize = 160;

#[derive(Clone, PartialEq)]
enum Content {
    Text(String),
    /// Shared: the popup clones the list every frame, and a 4K DIB is 33 MB.
    Image { dib: std::sync::Arc<Vec<u8>>, w: usize, h: usize },
}

#[derive(Clone)]
struct Entry {
    id: u64,
    content: Content,
}

static ENTRIES: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static LISTENER: AtomicIsize = AtomicIsize::new(0);
/// Bumped by every start and stop: a listener whose start is no longer the latest closes itself
/// (`stop` may run before the new thread stored its window in `LISTENER`).
static GEN: AtomicU64 = AtomicU64::new(0);
/// Sequence number after our own write: the listener ignores that change.
static OWN_SEQ: AtomicU32 = AtomicU32::new(0);

// ---------------------------------------------------------------- pure logic

/// Newest first. Copying something already listed moves it to the top (same id); the list keeps at
/// most `max_items` entries and `max_images` images.
fn push_entry(entries: &mut Vec<Entry>, mut e: Entry, max_items: usize, max_images: usize) {
    if let Some(pos) = entries.iter().position(|x| x.content == e.content) {
        e.id = entries.remove(pos).id;
    }
    entries.insert(0, e);
    let mut images = 0;
    entries.retain(|x| {
        if matches!(x.content, Content::Image { .. }) {
            images += 1;
            images <= max_images
        } else {
            true
        }
    });
    entries.truncate(max_items);
}

/// (width, height, top-down) of a CF_DIB, and where its pixels start; 24 / 32-bit uncompressed or
/// BI_BITFIELDS only (what screenshots and browsers put there).
fn dib_layout(dib: &[u8]) -> Option<(usize, usize, bool, usize, usize)> {
    if dib.len() < 40 {
        return None;
    }
    let u32_at = |o: usize| u32::from_le_bytes([dib[o], dib[o + 1], dib[o + 2], dib[o + 3]]);
    let header = u32_at(0) as usize;
    let w = u32_at(4) as i32;
    let h = u32_at(8) as i32;
    let bpp = u16::from_le_bytes([dib[14], dib[15]]) as usize;
    let compression = u32_at(16);
    let colors = u32_at(32) as usize;
    if w <= 0 || h == 0 || !(bpp == 24 || bpp == 32) || !(compression == 0 || compression == 3) {
        return None;
    }
    let masks = if header == 40 && compression == 3 { 12 } else { 0 };
    let offset = header + masks + colors * 4;
    let (w, top_down, h) = (w as usize, h < 0, h.unsigned_abs() as usize);
    let stride = (w * bpp).div_ceil(32) * 4;
    // Checked: a bogus header (w, h near 2^31) would wrap and pass, then index out of bounds.
    let end = stride.checked_mul(h)?.checked_add(offset)?;
    (end <= dib.len()).then_some((w, h, top_down, offset, bpp))
}

/// Nearest-neighbour RGBA thumbnail of a DIB, at most `max` px on its long side.
fn dib_thumb(dib: &[u8], max: usize) -> Option<ColorImage> {
    let (w, h, top_down, offset, bpp) = dib_layout(dib)?;
    let scale = (max as f32 / w.max(h) as f32).min(1.0);
    let (tw, th) = (((w as f32 * scale) as usize).max(1), ((h as f32 * scale) as usize).max(1));
    let stride = (w * bpp).div_ceil(32) * 4;
    let bytes = bpp / 8;
    let mut px = Vec::with_capacity(tw * th * 4);
    for ty in 0..th {
        let y = ty * h / th;
        let row = if top_down { y } else { h - 1 - y };
        for tx in 0..tw {
            let x = tx * w / tw;
            let o = offset + row * stride + x * bytes;
            let a = if bytes == 4 { dib[o + 3] } else { 255 };
            px.extend_from_slice(&[dib[o + 2], dib[o + 1], dib[o], a]);
        }
    }
    // 32-bit BI_RGB screenshots often carry an all-zero alpha channel: opaque.
    if bytes == 4 && px.chunks(4).all(|c| c[3] == 0) {
        px.chunks_mut(4).for_each(|c| c[3] = 255);
    }
    Some(ColorImage::from_rgba_unmultiplied([tw, th], &px))
}

// ---------------------------------------------------------------- Win32 side

struct Open;
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// Another app may hold the clipboard for a moment: retry briefly.
fn open_clipboard(owner: HWND) -> Option<Open> {
    for _ in 0..10 {
        if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
            return Some(Open);
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    None
}

fn format_id(name: PCWSTR) -> u32 {
    unsafe { RegisterClipboardFormatW(name) }
}

fn available(format: u32) -> bool {
    format != 0 && unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}

/// Bytes of a clipboard format (clipboard open); None when larger than `max` (checked before
/// copying, so a huge image never costs its size twice just to be dropped).
fn read_bytes(format: u32, max: usize) -> Option<Vec<u8>> {
    unsafe {
        let global = HGLOBAL(GetClipboardData(format).ok()?.0);
        let size = GlobalSize(global);
        if size == 0 || size > max {
            return None;
        }
        let ptr = GlobalLock(global) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
        let _ = GlobalUnlock(global);
        Some(bytes)
    }
}

/// Password managers flag their copies so history tools skip them.
fn is_private() -> bool {
    if available(format_id(w!("ExcludeClipboardContentFromMonitorProcessing"))) || available(format_id(w!("Clipboard Viewer Ignore"))) {
        return true;
    }
    let history = format_id(w!("CanIncludeInClipboardHistory"));
    available(history) && read_bytes(history, 64).is_some_and(|b| b.len() >= 4 && u32::from_le_bytes([b[0], b[1], b[2], b[3]]) == 0)
}

fn read_content() -> Option<Content> {
    if available(CF_UNICODETEXT) {
        let bytes = read_bytes(CF_UNICODETEXT, MAX_TEXT_UNITS * 4)?;
        let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
        if units.len() > MAX_TEXT_UNITS {
            return None;
        }
        let text = String::from_utf16_lossy(&units);
        return (!text.trim().is_empty()).then_some(Content::Text(text));
    }
    if available(CF_DIB) {
        let dib = read_bytes(CF_DIB, MAX_IMAGE_PIXELS as usize * 4 + 4096)?;
        let (w, h, ..) = dib_layout(&dib)?;
        if (w * h) as u64 <= MAX_IMAGE_PIXELS {
            return Some(Content::Image { dib: dib.into(), w, h });
        }
    }
    None
}

fn capture(owner: HWND) {
    let content = {
        let Some(_open) = open_clipboard(owner) else { return };
        if is_private() {
            return;
        }
        read_content()
    };
    if let Some(content) = content {
        let e = Entry { id: NEXT_ID.fetch_add(1, Ordering::SeqCst), content };
        push_entry(&mut ENTRIES.lock().unwrap(), e, MAX_ITEMS, MAX_IMAGES);
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            if unsafe { GetClipboardSequenceNumber() } != OWN_SEQ.load(Ordering::SeqCst) {
                capture(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Listener thread: lives until `stop` closes its window. Removing the listener is implicit in
/// destroying the window. `gen`: the `GEN` it was started with.
fn run(gen: u64) {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("LiqWinClipboard");
        let wc = WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(instance.into()), None)
        else {
            return;
        };
        if AddClipboardFormatListener(hwnd).is_err() {
            return;
        }
        // Stopped (or restarted) meanwhile, or another listener holds the slot: close again.
        if LISTENER.compare_exchange(0, hwnd.0 as isize, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            let _ = DestroyWindow(hwnd);
            return;
        }
        if GEN.load(Ordering::SeqCst) != gen {
            let _ = LISTENER.compare_exchange(hwnd.0 as isize, 0, Ordering::SeqCst, Ordering::SeqCst);
            let _ = DestroyWindow(hwnd);
            return;
        }
        capture(hwnd); // what is on the clipboard right now is the first item
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn stop() {
    GEN.fetch_add(1, Ordering::SeqCst);
    let h = LISTENER.swap(0, Ordering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    ENTRIES.lock().unwrap().clear();
}

/// On success the system owns the memory; on failure it is ours to free.
fn set_data(format: u32, bytes: &[u8]) -> bool {
    unsafe {
        let Ok(global) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) else { return false };
        let ptr = GlobalLock(global) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(global));
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(global);
        if SetClipboardData(format, Some(HANDLE(global.0))).is_err() {
            let _ = GlobalFree(Some(global));
            return false;
        }
        true
    }
}

/// Put `content` on the clipboard (blocking: call on a worker). Text also works without the listener.
fn write(content: &Content) -> bool {
    let owner = HWND(LISTENER.load(Ordering::SeqCst) as _);
    let Some(_open) = open_clipboard(owner) else { return false };
    if unsafe { EmptyClipboard() }.is_err() {
        return false;
    }
    let ok = match content {
        Content::Text(t) => {
            let mut bytes: Vec<u8> = t.encode_utf16().flat_map(u16::to_le_bytes).collect();
            bytes.extend_from_slice(&[0, 0]);
            set_data(CF_UNICODETEXT, &bytes)
        }
        Content::Image { dib, .. } => set_data(CF_DIB, dib),
    };
    OWN_SEQ.store(unsafe { GetClipboardSequenceNumber() }, Ordering::SeqCst);
    ok
}

/// Copy text to the clipboard on a worker (the search box's calculator result uses this too).
pub fn copy_text(text: String) {
    std::thread::spawn(move || write(&Content::Text(text)));
}

// ---------------------------------------------------------------- UI

pub struct Clipboard {
    on: bool,
    thumbs: HashMap<u64, TextureHandle>,
    copied: Option<(u64, Instant)>,
}

impl Clipboard {
    pub fn new() -> Self {
        Self { on: false, thumbs: HashMap::new(), copied: None }
    }

    /// Follows `widget.clipboard` (default off, unlike other widgets; `Config` parses the file, BOM
    /// and all); starts / stops the listener.
    pub fn tick(&mut self, cfg: &Config) {
        let on = cfg.widget_on("clipboard");
        if on != self.on {
            self.on = on;
            if on {
                let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
                std::thread::spawn(move || run(gen));
            } else {
                stop();
                self.thumbs.clear();
            }
        }
    }

    /// The tile is shown (only with `widget.clipboard=1`).
    pub fn enabled(&self) -> bool {
        self.on
    }

    pub fn tile(&mut self, ui: &mut egui::Ui, theme: Theme) -> egui::Response {
        icons::tile(ui, theme, 36.0, Icon::Clipboard, None)
    }

    pub fn popup(&mut self, ui: &mut egui::Ui, theme: Theme) {
        ui.ctx().request_repaint_after(Duration::from_millis(500));
        let entries = ENTRIES.lock().unwrap().clone();
        self.thumbs.retain(|id, _| entries.iter().any(|e| e.id == *id));
        let n = entries.len();
        icons::header(ui, theme, l("Pano geçmişi", "Clipboard history"), (n > 0).then(|| n.to_string()), |ui| {
            if n > 0 && icons::pill(ui, l("Temizle", "Clear"), theme.card, theme.fg, true).clicked() {
                ENTRIES.lock().unwrap().clear();
            }
        });
        if n == 0 {
            icons::empty(ui, theme, Icon::Clipboard, l("Pano boş", "Nothing copied yet"), l("Kopyaladığınız metin ve resimler burada görünür", "Text and images you copy show up here"));
            return;
        }
        let mut remove = None;
        ScrollArea::vertical().max_height(440.0).show(ui, |ui| {
            for e in &entries {
                let copied = self.copied.is_some_and(|(id, t)| id == e.id && t.elapsed() < Duration::from_secs(2));
                egui::Frame::NONE.fill(theme.card).stroke(egui::Stroke::new(1.0_f32, theme.fg.gamma_multiply(0.09))).corner_radius(12).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let body = match &e.content {
                            Content::Text(t) => {
                                let one: String = t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(90).collect();
                                ui.add(egui::Label::new(RichText::new(one).size(12.5)).sense(egui::Sense::click()).wrap())
                            }
                            Content::Image { dib, w, h } => {
                                let tex = self.thumbs.entry(e.id).or_insert_with(|| {
                                    let img = dib_thumb(dib, THUMB_PX).unwrap_or_else(|| ColorImage::new([1, 1], vec![Color32::GRAY]));
                                    ui.ctx().load_texture(format!("clip{}", e.id), img, TextureOptions::LINEAR)
                                });
                                let size = tex.size_vec2() * (90.0 / tex.size_vec2().y.max(1.0)).min(1.0);
                                ui.add(egui::Image::new(&*tex).fit_to_exact_size(size).sense(egui::Sense::click())).on_hover_text(format!("{w}×{h}"))
                            }
                        };
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icons::button(ui, theme, Icon::Close, l("Sil", "Remove")).clicked() {
                                remove = Some(e.id);
                            }
                            if copied {
                                let (r, _) = ui.allocate_exact_size(egui::Vec2::splat(16.0), egui::Sense::hover());
                                icons::paint(ui.painter(), Icon::Check, r, theme.accent);
                            }
                        });
                        if body.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            let c = e.content.clone();
                            std::thread::spawn(move || write(&c));
                            self.copied = Some((e.id, Instant::now()));
                            // Move it to the top like a fresh copy.
                            let mut list = ENTRIES.lock().unwrap();
                            push_entry(&mut list, e.clone(), MAX_ITEMS, MAX_IMAGES);
                        }
                    });
                });
                ui.add_space(4.0);
            }
        });
        if let Some(id) = remove {
            ENTRIES.lock().unwrap().retain(|e| e.id != id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(id: u64, s: &str) -> Entry {
        Entry { id, content: Content::Text(s.into()) }
    }
    fn img(id: u64) -> Entry {
        Entry { id, content: Content::Image { dib: vec![id as u8].into(), w: 1, h: 1 } }
    }
    fn ids(v: &[Entry]) -> Vec<u64> {
        v.iter().map(|e| e.id).collect()
    }

    #[test]
    fn newest_first_dedup_and_caps() {
        let mut v = Vec::new();
        for i in 1..=4 {
            push_entry(&mut v, text(i, &format!("t{i}")), 3, 2);
        }
        assert_eq!(ids(&v), vec![4, 3, 2]);
        push_entry(&mut v, text(9, "t2"), 3, 2); // copied again: top, same id
        assert_eq!(ids(&v), vec![2, 4, 3]);
        let mut v = Vec::new();
        for i in 1..=3 {
            push_entry(&mut v, img(i), 10, 2);
        }
        push_entry(&mut v, text(7, "x"), 10, 2);
        assert_eq!(ids(&v), vec![7, 3, 2]);
    }

    #[test]
    fn default_off_unless_set() {
        let on = |t: &str| Config::parse(t).widget_on("clipboard");
        assert!(!on("") && !on("widget.clipboard=0\nwidget.cpu=1"));
        assert!(on("\u{feff}tint=1\nwidget.clipboard = 1\n") && on("widget.clipboard=true"));
    }

    #[test]
    fn dib_thumbnails() {
        // 2x1 bottom-up 24-bit: blue, red pixels (BGR), row padded to 8 bytes.
        let mut dib = vec![0u8; 40];
        dib[0] = 40;
        dib[4] = 2;
        dib[8] = 1;
        dib[12] = 1;
        dib[14] = 24;
        dib.extend_from_slice(&[255, 0, 0, 0, 0, 255, 0, 0]);
        let t = dib_thumb(&dib, 160).unwrap();
        assert_eq!(t.size, [2, 1]);
        assert_eq!(t.pixels[0], Color32::from_rgb(0, 0, 255));
        assert_eq!(t.pixels[1], Color32::from_rgb(255, 0, 0));
        // Truncated data or unsupported depth.
        assert!(dib_thumb(&dib[..44], 160).is_none());
        let mut eight = dib.clone();
        eight[14] = 8;
        assert!(dib_layout(&eight).is_none());
        // Downscaled 1000x10 -> 160 wide.
        let mut big = vec![0u8; 40];
        big[0] = 40;
        big[4..8].copy_from_slice(&1000u32.to_le_bytes());
        big[8] = 10;
        big[14] = 32;
        big.extend(vec![0u8; 1000 * 10 * 4]);
        let t = dib_thumb(&big, 160).unwrap();
        assert_eq!(t.size, [160, 1]);
        assert!(t.pixels.iter().all(|p| p.a() == 255), "all-zero alpha becomes opaque");
    }
}
