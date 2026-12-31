//! `LiqWin.exe --settings`: a standalone glass settings window (separate process) in the
//! style of Windows 11 Settings — icon sidebar, search, cards with a control on the right, a live
//! dock preview — plus the first-run wizard host and the single-instance / desktop-shortcut plumbing.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::f32::consts::PI;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, FontFamily, FontId, Frame, Layout, Margin, Painter, Pos2, Rect, RichText, Sense,
    Shape, Stroke, StrokeKind, UiBuilder, Vec2, ViewportBuilder, ViewportCommand,
};
use windows::core::{w, Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_NODEREFERENCELINKS, OFN_OVERWRITEPROMPT, OPENFILENAMEW,
};
use windows::Win32::UI::Shell::{FOLDERID_Desktop, IShellLinkW, SHGetKnownFolderPath, ShellLink, KNOWN_FOLDER_FLAG};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, PostMessageW, SetForegroundWindow, ShowWindow, SW_RESTORE, WM_CLOSE,
};

use crate::config::{self, Config, SECTIONS};
use crate::geometry;
use crate::i18n::{self, t, LANGS};
use crate::popup::Theme;
use crate::wizard::Wizard;

/// Window title of the settings process (unique: found by `style_window_titled` and a 2nd launch).
pub const TITLE: &str = "LiqWin Settings";
pub const SETTINGS_FLAG: &str = "--settings";
const SIZE_KEYS: [&str; 4] = ["size.small", "size.medium", "size.large", "size.xl"];
/// Width of a slider control (track + value).
const SLIDER_W: f32 = 270.0;

/// True for the first process holding `name`. The handle is kept open until the process exits.
pub fn single_instance(name: PCWSTR) -> bool {
    unsafe { crate::elevate::create_mutex(name).is_err() || GetLastError() != ERROR_ALREADY_EXISTS }
}

/// Open the settings process (it shows the wizard on first run, or raises an open window).
pub fn launch() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg(SETTINGS_FLAG).spawn();
    }
}

/// `Desktop\LiqWin Settings.lnk` -> this exe `--settings`, created when missing. Needs COM.
pub fn ensure_shortcut() {
    unsafe {
        let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Desktop, KNOWN_FOLDER_FLAG(0), None) else { return };
        let desktop = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        let lnk = PathBuf::from(desktop).join("LiqWin Settings.lnk");
        let Ok(exe) = std::env::current_exe() else { return };
        if lnk.exists() || !lnk.parent().is_some_and(|d| d.is_dir()) {
            return;
        }
        let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else { return };
        let exe = crate::wide(&exe.to_string_lossy());
        let _ = link.SetPath(PCWSTR(exe.as_ptr()));
        let _ = link.SetArguments(w!("--settings"));
        let _ = link.SetDescription(w!("LiqWin Settings"));
        if let Ok(file) = link.cast::<IPersistFile>() {
            let l = crate::wide(&lnk.to_string_lossy());
            let _ = file.Save(PCWSTR(l.as_ptr()), true);
        }
    }
}

/// The running dock's main window (winit's class name + the dock title).
fn dock_window() -> Option<HWND> {
    unsafe { FindWindowW(w!("Window Class"), w!("LiqWin")).ok() }
}

pub fn run() -> eframe::Result {
    let title = crate::wide(TITLE);
    if !single_instance(w!("Local\\LiqWin.Settings")) {
        unsafe {
            if let Ok(h) = FindWindowW(None, PCWSTR(title.as_ptr())) {
                let _ = ShowWindow(h, SW_RESTORE);
                let _ = SetForegroundWindow(h);
            }
        }
        return Ok(());
    }
    let cfg = Config::load();
    let wizard = cfg.mtime.is_none().then(Wizard::default);
    i18n::set_lang(&cfg.language);
    let viewport = ViewportBuilder::default()
        .with_title(TITLE)
        .with_inner_size([1000.0, 700.0])
        .with_min_inner_size([780.0, 540.0])
        .with_decorations(false)
        .with_transparent(true);
    let viewport = match eframe::icon_data::from_png_bytes(include_bytes!("../assets/app.png")) {
        Ok(icon) => viewport.with_icon(icon),
        Err(_) => viewport,
    };
    eframe::run_native(
        TITLE,
        crate::native_options(viewport),
        Box::new(|cc| {
            install_fonts(&cc.egui_ctx);
            if let Some(rs) = &cc.wgpu_render_state {
                crate::liquid::init_gpu(rs);
            }
            // The registry is the truth for autostart, but asking it runs two processes: do it off
            // the UI thread so the window shows at once; `update` takes the answer when it arrives.
            let ctx = cc.egui_ctx.clone();
            let job = std::thread::spawn(move || {
                let on = crate::autostart_enabled();
                ctx.request_repaint();
                on
            });
            crate::settings_pages::load_wallpaper(&cc.egui_ctx);
            Ok(Box::new(SettingsApp::new(cfg, wizard, Some(job))))
        }),
    )
}

/// Segoe UI as the main font (Windows 11 look) and Segoe UI Semibold as the "semibold" family;
/// egui's bundled fonts stay as fallbacks.
fn install_fonts(ctx: &egui::Context) {
    let mut defs = egui::FontDefinitions::default();
    let mut add = |name: &str, file: &str| {
        let ok = std::fs::read(format!(r"C:\Windows\Fonts\{file}"))
            .map(|b| defs.font_data.insert(name.into(), Arc::new(egui::FontData::from_owned(b))))
            .is_ok();
        ok.then(|| name.to_string())
    };
    let (regular, semi) = (add("segoeui", "segoeui.ttf"), add("seguisb", "seguisb.ttf"));
    let mut prop = defs.families[&FontFamily::Proportional].clone();
    if let Some(r) = regular {
        prop.insert(0, r);
    }
    let mut bold = prop.clone();
    if let Some(s) = semi {
        bold.insert(0, s);
    }
    defs.families.insert(FontFamily::Proportional, prop);
    defs.families.insert(FontFamily::Name("semibold".into()), bold);
    ctx.set_fonts(defs);
    i18n::cjk_font(ctx);
}

pub(crate) fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

struct SettingsApp {
    cfg: Config,
    section: usize,
    wizard: Option<Wizard>,
    query: String,
    x: Extras,
    /// `cfg` as text when it was last loaded / saved: becomes `prev` on the next save.
    saved: String,
    /// The settings before the last save / reset / import (Undo restores them).
    prev: Option<String>,
    /// The Undo button shows until this time (`ctx` seconds).
    undo_until: f64,
    accent: crate::accent::Live,
    /// The section changed: restart the page fade-in.
    fade_reset: bool,
    /// Last save in the middle of a drag, and what it wrote (see `content`).
    live: (f64, String),
}

/// Page state that lives longer than a frame but is not a setting.
struct Extras {
    /// Result of the last import / export, and when it was set (cleared after 5 s).
    status: String,
    status_t: f64,
    /// GIF library listing; None = read the folder again (after an add / delete). Reading it
    /// every frame would hit the disk ~60 times a second.
    gifs: Option<Vec<PathBuf>>,
    /// First-frame thumbnails of library pictures; None while decoding (or undecodable).
    thumbs: HashMap<PathBuf, Option<egui::TextureHandle>>,
    thumb_tx: Sender<(PathBuf, Option<egui::ColorImage>)>,
    thumb_rx: Receiver<(PathBuf, Option<egui::ColorImage>)>,
    /// Registry autostart check started at launch; dropped once the user sets autostart himself,
    /// so a late answer cannot undo his choice.
    autostart_job: Option<JoinHandle<bool>>,
    /// The music page's live player; made on its first visit (it starts the media thread).
    media: Option<crate::media::Media>,
    /// The picture being edited; it takes the whole window.
    editor: Option<crate::editor::Editor>,
}

impl Extras {
    fn set_status(&mut self, ui: &egui::Ui, s: String) {
        (self.status, self.status_t) = (s, ui.input(|i| i.time));
    }

    /// Writes autostart to the registry and forgets the pending startup check.
    fn set_autostart(&mut self, on: bool) {
        self.autostart_job = None;
        // schtasks takes a few hundred ms: not on the UI thread.
        std::thread::spawn(move || crate::set_autostart(on));
    }
}

thread_local! {
    /// `l()` result (pointer, length) -> its other-language half, so search finds a row whatever
    /// the UI language.
    static OTHER: RefCell<HashMap<(usize, usize), &'static str>> = RefCell::default();
}

/// `i18n::l` that also remembers the other half for search.
fn l(tr: &'static str, en: &'static str) -> &'static str {
    let s = i18n::l(tr, en);
    let o = if s == en { tr } else { en };
    OTHER.with(|m| m.borrow_mut().insert((s.as_ptr() as usize, s.len()), o));
    s
}

/// The other-language half of `s` when it came from `l()`.
fn other(s: &str) -> Option<&'static str> {
    OTHER.with(|m| m.borrow().get(&(s.as_ptr() as usize, s.len())).copied()).or_else(|| i18n::other(s))
}

/// Lower case for search, with Turkish İ / I / ı all folded to i (so "ilk", "İlk" and "Ilk" meet).
fn fold(s: &str) -> String {
    s.chars().flat_map(|c| if matches!(c, 'İ' | 'I' | 'ı') { 'i'.to_lowercase() } else { c.to_lowercase() }).collect()
}

/// Colour swatches with names; true when the choice changed.
pub fn tint_picker(ui: &mut egui::Ui, tint: &mut usize, size: f32, fg: Color32) -> bool {
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(if size > 32.0 { 14.0 } else { 6.0 }, 10.0);
        for (i, (key, c, _)) in crate::TINTS.iter().enumerate() {
            ui.vertical(|ui| {
                ui.set_width(size + 28.0);
                let (r, resp) = ui.allocate_exact_size(Vec2::new(size + 28.0, size), Sense::click());
                let p = ui.painter();
                p.circle_filled(r.center(), size / 2.0, Color32::from_rgb(c[0], c[1], c[2]));
                if *tint == i {
                    // The accent (settings window and wizard both set it as the selection colour).
                    p.circle_stroke(r.center(), size / 2.0 + 3.0, Stroke::new(2.5_f32, ui.visuals().selection.bg_fill));
                } else if resp.hovered() {
                    p.circle_stroke(r.center(), size / 2.0 + 3.0, Stroke::new(1.5_f32, fg.gamma_multiply(0.5)));
                }
                ui.vertical_centered(|ui| ui.label(RichText::new(t(key)).size(12.0)));
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && *tint != i {
                    *tint = i;
                    changed = true;
                }
            });
        }
    });
    changed
}

/// One button per language; switches `i18n` at once. True when the choice changed.
pub fn lang_picker(ui: &mut egui::Ui, language: &mut String, size: Vec2, text: f32) -> bool {
    let mut changed = false;
    i18n::names_font(ui.ctx());
    ui.horizontal_wrapped(|ui| {
        for (code, name) in LANGS {
            let b = egui::Button::selectable(*language == code, RichText::new(name).size(text));
            if ui.add_sized(size, b).clicked() && *language != code {
                *language = code.to_string();
                i18n::set_lang(code);
                i18n::cjk_font(ui.ctx());
                changed = true;
            }
        }
    });
    changed
}

// ---------------------------------------------------------------- controls

/// Text colour readable on `c`.
pub(crate) fn ink_on(c: Color32) -> Color32 {
    let luma = 0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32;
    if luma > 165.0 { Color32::from_rgb(20, 20, 24) } else { Color32::WHITE }
}

/// Windows 11 toggle switch. True when flipped.
pub(crate) fn toggle(ui: &mut egui::Ui, on: &mut bool, th: &Theme) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(40.0, 20.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        *on = !*on;
    }
    let k = ui.ctx().animate_bool_with_time(resp.id, *on, 0.12);
    let p = ui.painter();
    let (fill, stroke) = if *on { (th.accent, th.accent) } else { (Color32::TRANSPARENT, th.fg.gamma_multiply(0.65)) };
    let fill = if resp.hovered() && *on { th.accent.gamma_multiply(0.9) } else { fill };
    p.rect(r, 10, fill, Stroke::new(1.0_f32, stroke), StrokeKind::Inside);
    let x = egui::lerp(r.left() + 10.0..=r.right() - 10.0, k);
    let knob = if *on { ink_on(th.accent) } else { th.fg.gamma_multiply(0.8) };
    p.circle_filled(pos2(x, r.center().y), if resp.hovered() { 6.0 } else { 5.0 }, knob);
    resp.clicked()
}

/// Default of numeric setting `key`.
fn default_num(key: &str) -> f32 {
    static DEFAULTS: std::sync::OnceLock<HashMap<String, f32>> = std::sync::OnceLock::new();
    let all = DEFAULTS.get_or_init(|| Config::parse("").export().lines().filter_map(|l| l.split_once('=')).filter_map(|(k, v)| Some((k.trim().to_string(), v.trim().parse().ok()?))).collect());
    all.get(key).copied().unwrap_or(0.0)
}

/// Slider for numeric setting `key` with its value as text, and a reset arrow while it is not at
/// its default. True when a change is complete (released, or a click / keyboard step), so dragging
/// does not rewrite the file every frame.
fn slider(ui: &mut egui::Ui, v: &mut f32, key: &str, step: f64, th: &Theme, fmt: impl Fn(f32) -> String) -> bool {
    let (lo, hi) = Config::range(key);
    let (r, _) = ui.allocate_exact_size(vec2(56.0, 20.0), Sense::hover());
    ui.painter().text(r.right_center(), Align2::RIGHT_CENTER, fmt(*v), FontId::proportional(13.0), th.fg);
    ui.spacing_mut().slider_width = SLIDER_W - 102.0;
    ui.spacing_mut().slider_rail_height = 4.0;
    let s = ui.add(egui::Slider::new(v, lo..=hi).show_value(false).step_by(step).handle_shape(egui::style::HandleShape::Circle));
    // A solid knob over egui's see-through one.
    let (rad, k) = (s.rect.height() / 2.5, (*v - lo) / (hi - lo));
    let c = pos2(egui::lerp(s.rect.left() + rad..=s.rect.right() - rad, k), s.rect.center().y);
    ui.painter().circle(c, 8.5, if th.fg.r() > 128 { Color32::from_rgb(70, 73, 82) } else { Color32::WHITE }, Stroke::new(1.0_f32, th.fg.gamma_multiply(0.25)));
    ui.painter().circle_filled(c, if s.hovered() || s.dragged() { 5.5 } else { 4.5 }, th.accent);
    let mut done = s.drag_stopped() || (s.changed() && !s.dragged());
    let def = default_num(key);
    // While dragging the arrow stays away: it would flicker past the default.
    if (*v - def).abs() > step as f32 / 2.0 && !s.dragged() {
        let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
        let col = th.fg.gamma_multiply(if resp.hovered() { 1.0 } else { 0.5 });
        crate::icons::paint(ui.painter(), crate::icons::Icon::Restart, r.shrink(4.0), col);
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(format!("{}: {}", l("Varsayılan", "Default"), fmt(def)));
        if resp.clicked() {
            *v = def;
            done = true;
        }
    }
    done
}

fn text_w(ui: &egui::Ui, s: &str, size: f32) -> f32 {
    ui.fonts(|f| f.layout_no_wrap(s.to_string(), FontId::proportional(size), Color32::WHITE).size().x)
}

fn seg_width(ui: &egui::Ui, labels: &[&str]) -> f32 {
    labels.iter().map(|s| text_w(ui, s, 13.0) + 24.0).sum::<f32>() + 4.0
}

/// Segmented control (one of `labels`). True when the choice changed.
fn segmented(ui: &mut egui::Ui, v: &mut usize, labels: &[&str], th: &Theme) -> bool {
    let (r, _) = ui.allocate_exact_size(vec2(seg_width(ui, labels), 30.0), Sense::hover());
    let p = ui.painter().clone();
    p.rect(r, 8, th.card, Stroke::new(1.0_f32, th.fg.gamma_multiply(0.12)), StrokeKind::Inside);
    let mut x = r.left() + 2.0;
    let mut changed = false;
    for (i, label) in labels.iter().enumerate() {
        let w = text_w(ui, label, 13.0) + 24.0;
        let seg = Rect::from_min_size(pos2(x, r.top() + 2.0), vec2(w, 26.0));
        let resp = ui.interact(seg, ui.id().with(("seg", label, i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.clicked() && *v != i {
            *v = i;
            changed = true;
        }
        let ink = if *v == i {
            p.rect_filled(seg, 6, th.accent);
            ink_on(th.accent)
        } else {
            if resp.hovered() {
                p.rect_filled(seg, 6, th.card);
            }
            th.fg
        };
        p.text(seg.center(), Align2::CENTER_CENTER, *label, FontId::proportional(13.0), ink);
        x += w;
    }
    changed
}

/// Round colour swatch (`size` pt, laid out like a `tint_picker` swatch) that opens a colour
/// picker; `custom` adds a rainbow ring. Returns (changed this frame, edit finished): `rgb` follows
/// the picker live for the preview, but saving waits for the popup to close, so dragging in the
/// picker does not rewrite the file every frame.
fn color_swatch(ui: &mut egui::Ui, rgb: &mut [u8; 3], size: f32, selected: bool, custom: bool, th: &Theme) -> (bool, bool) {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(size + 28.0, size), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let p = ui.painter();
    let c = r.center();
    if custom {
        let ring = [(255, 80, 80), (255, 200, 60), (90, 220, 100), (60, 200, 255), (110, 110, 255), (230, 90, 220)];
        for (i, col) in ring.iter().enumerate() {
            let a = i as f32 / 6.0 * 2.0 * PI;
            p.add(Shape::line(arc(c, size / 2.0 - 1.5, a, a + PI / 3.0 + 0.05), Stroke::new(3.0_f32, Color32::from_rgb(col.0, col.1, col.2))));
        }
        p.circle_filled(c, size / 2.0 - 4.0, Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
    } else {
        p.circle_filled(c, size / 2.0, Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
        p.circle_stroke(c, size / 2.0, Stroke::new(1.0_f32, th.fg.gamma_multiply(0.25)));
    }
    if selected {
        p.circle_stroke(c, size / 2.0 + 3.0, Stroke::new(2.5_f32, th.accent));
    } else if resp.hovered() {
        p.circle_stroke(c, size / 2.0 + 3.0, Stroke::new(1.5_f32, th.fg.gamma_multiply(0.5)));
    }
    let mut changed = false;
    let open = egui::Popup::from_toggle_button_response(&resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            let mut col = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
            if egui::color_picker::color_picker_color32(ui, &mut col, egui::color_picker::Alpha::Opaque) {
                *rgb = [col.r(), col.g(), col.b()];
                changed = true;
            }
        })
        .is_some();
    // "Edited since the popup opened", kept across frames until it closes.
    let dirty = resp.id.with("dirty");
    let was = ui.data(|d| d.get_temp::<bool>(dirty).unwrap_or(false));
    let finished = was && !open;
    ui.data_mut(|d| d.insert_temp(dirty, (was || changed) && open));
    (changed, finished)
}

/// Small rounded button with text.
pub(crate) fn button(ui: &mut egui::Ui, text: &str, th: &Theme, primary: bool) -> bool {
    let (fill, ink) = if primary { (th.accent, ink_on(th.accent)) } else { (th.card, th.fg) };
    let b = egui::Button::new(RichText::new(text).size(13.0).color(ink))
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, th.fg.gamma_multiply(0.14)))
        .corner_radius(6)
        .min_size(vec2(0.0, 28.0));
    ui.spacing_mut().button_padding.x = 12.0;
    ui.add(b).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Up / down arrow button (painted chevron). True when clicked.
fn arrow(ui: &mut egui::Ui, up: bool, enabled: bool, th: &Theme) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(26.0, 26.0), if enabled { Sense::click() } else { Sense::hover() });
    let c = if !enabled {
        th.fg.gamma_multiply(0.2)
    } else if resp.hovered() {
        ui.painter().rect_filled(r, 6, th.card);
        th.fg
    } else {
        th.fg.gamma_multiply(0.75)
    };
    let (m, d) = (r.center(), if up { -1.0 } else { 1.0 });
    let pts = vec![m + vec2(-5.0, -2.5 * d), m + vec2(0.0, 2.5 * d), m + vec2(5.0, -2.5 * d)];
    ui.painter().add(Shape::line(pts, Stroke::new(1.6_f32, c)));
    enabled && resp.clicked()
}

/// Card with a centred icon, a message and an optional action button (no search hits, empty
/// GIF library…). True when the action was clicked.
fn empty_state(ui: &mut egui::Ui, th: &Theme, icon: crate::icons::Icon, msg: &str, action: Option<&str>) -> bool {
    let mut clicked = false;
    Frame::NONE.fill(th.card).corner_radius(8).inner_margin(Margin::same(22)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.vertical_centered(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
            crate::icons::paint(ui.painter(), icon, r, th.fg.gamma_multiply(0.6));
            ui.label(RichText::new(msg).size(13.5).color(th.fg.gamma_multiply(0.75)));
            if let Some(a) = action {
                ui.add_space(4.0);
                clicked = button(ui, a, th, true);
            }
        });
    });
    clicked
}

/// One-line description of dock widget `id` for the widgets list.
fn widget_desc(id: &str) -> &'static str {
    match id {
        "search" => l("Uygulama ve dosya araması", "Search apps and files"),
        "media" => l("Çalan müzik ve kontrolleri", "Now playing and its controls"),
        "cpu" => l("İşlemci kullanımı", "Processor load"),
        "ram" => l("Bellek kullanımı", "Memory in use"),
        "gpu" => l("Ekran kartı kullanımı", "Graphics card load"),
        "battery" => l("Pil düzeyi ve şarj", "Battery level and charging"),
        "volume" => l("Ses düzeyi; tekerlekle değişir", "Volume; change it with the wheel"),
        "quick" => l("Wi-Fi, Bluetooth, parlaklık", "Wi-Fi, Bluetooth, brightness"),
        "desktops" => l("Sanal masaüstleri arasında geçiş", "Switch virtual desktops"),
        "usb" => l("Takılı sürücüleri güvenle çıkar", "Safely remove plugged-in drives"),
        "screentime" => l("Bugün hangi uygulamada ne kadar", "How long you used each app today"),
        "recent" => l("Son açılan dosyalar", "Recently opened files"),
        "clipboard" => l("Kopyalanan son öğeler", "Recently copied items"),
        "power" => l("Kilitle, uyku, yeniden başlat, kapat", "Lock, sleep, restart, shut down"),
        "tray" => l("Gizli bildirim alanı simgeleri", "Hidden notification area icons"),
        "pins" => l("Hep görünen tepsi simgeleri", "Tray icons that always show"),
        "weather" => l("Sıcaklık ve gökyüzü; önce aşağıya şehrini yaz", "Temperature and sky; type your city below first"),
        "notifications" => l("Gelen bildirimler ve okunmamış sayısı", "Incoming notifications and how many are unread"),
        "clock" => l("Saat, zamanlayıcı ve kronometre", "Clock, timer and stopwatch"),
        "desktop" => l("Köşeye tıklayınca masaüstünü göster", "Click the corner to show the desktop"),
        _ => "",
    }
}

fn speaker(p: &Painter, c: Pos2, col: Color32) {
    let s = Stroke::new(1.5_f32, col);
    let pts = [(-8.0, -2.5), (-5.0, -2.5), (-1.0, -6.0), (-1.0, 6.0), (-5.0, 2.5), (-8.0, 2.5)];
    p.add(Shape::closed_line(pts.iter().map(|&(x, y)| c + vec2(x, y)).collect(), s));
    p.add(Shape::line(arc(c + vec2(-1.0, 0.0), 5.0, -0.8, 0.8), s));
    p.add(Shape::line(arc(c + vec2(-1.0, 0.0), 8.5, -0.8, 0.8), s));
}

/// Icon of dock widget `id` (the icon set's closest match; nav icons where it has none).
fn widget_icon(p: &Painter, r: Rect, id: &str, col: Color32) {
    use crate::icons::Icon;
    let icon = match id {
        "search" => Icon::Search,
        "quick" => Icon::Gear,
        "desktops" => Icon::Desktops,
        "usb" => Icon::Usb,
        "notifications" => Icon::Bell,
        "recent" | "screentime" => Icon::Recent,
        "clipboard" => Icon::Clipboard,
        "power" => Icon::Power,
        "tray" => Icon::ChevronUp,
        "pins" => Icon::Pin,
        "desktop" => Icon::TaskView,
        "weather" => return crate::weather::icon(p, r.center(), col),
        "clock" => return nav_icon(p, r.center(), "clock", col),
        "media" => return nav_icon(p, r.center(), "music", col),
        "cpu" | "ram" | "gpu" => return nav_icon(p, r.center(), "screentime", col),
        "volume" => return speaker(p, r.center(), col),
        "battery" => {
            let b = Rect::from_center_size(r.center() - vec2(1.0, 0.0), vec2(16.0, 9.0));
            p.rect_stroke(b, 2, Stroke::new(1.5_f32, col), StrokeKind::Middle);
            p.rect_filled(Rect::from_min_size(b.min + vec2(2.5, 2.5), vec2(7.0, 4.0)), 0.5, col);
            p.line_segment([b.right_center() + vec2(2.5, -2.0), b.right_center() + vec2(2.5, 2.0)], Stroke::new(1.5_f32, col));
            return;
        }
        _ => return nav_icon(p, r.center(), "widgets", col),
    };
    crate::icons::paint(p, icon, r, col);
}

// ---------------------------------------------------------------- page layout

/// Draws the rows of one section (or every section's matches while searching).
struct Page {
    /// Search text (`fold`ed); empty = show everything.
    q: String,
    /// Section heading not yet drawn (search mode: drawn above its first match).
    heading: Option<String>,
    th: Theme,
    /// A setting changed: save.
    changed: bool,
    /// Rows / blocks drawn so far.
    shown: usize,
    /// Caption of the current group: a search for it finds the group's rows too.
    caption: Option<&'static str>,
    /// The next rows apply (their switch is on); off = drawn dim and locked.
    on: bool,
    /// The next row is one big button; `tapped` = it was clicked outside its control.
    tap: bool,
    tapped: bool,
    /// A search hit asked for this section.
    goto: Option<usize>,
    /// Extra left space in a row's card for a picture painted by the caller (widget icons, GIF
    /// thumbnails).
    indent: f32,
}

impl Page {
    fn new(query: &str, th: Theme) -> Self {
        Page { q: fold(query.trim()), heading: None, th, changed: false, shown: 0, caption: None, on: true, tap: false, tapped: false, goto: None, indent: 0.0 }
    }

    fn searching(&self) -> bool {
        !self.q.is_empty()
    }

    /// Any of `texts` (or the group caption), in either language, contains the search text.
    fn matches(&self, texts: &[&str]) -> bool {
        let hit = |s: &str| fold(s).contains(&self.q) || other(s).is_some_and(|o| fold(o).contains(&self.q));
        self.q.is_empty() || texts.iter().chain(&self.caption).any(|s| !s.is_empty() && hit(s))
    }

    fn flush_heading(&mut self, ui: &mut egui::Ui) {
        if let Some(h) = self.heading.take() {
            ui.add_space(10.0);
            ui.label(RichText::new(h).font(semibold(15.0)).color(self.th.fg.gamma_multiply(0.85)));
            ui.add_space(2.0);
        }
    }

    /// Caption between groups of cards (hidden while searching).
    fn group(&mut self, ui: &mut egui::Ui, text: &'static str) {
        self.caption = Some(text);
        if !self.searching() {
            ui.add_space(14.0);
            ui.label(RichText::new(text).font(semibold(13.5)).color(self.th.fg.gamma_multiply(0.75)));
            ui.add_space(2.0);
        }
    }

    /// Card: title + description on the left, `add` (laid out right to left, `ctrl_w` wide) on the right.
    /// The card's rect, None when the search hides it.
    fn row(&mut self, ui: &mut egui::Ui, title: &str, desc: &str, ctrl_w: f32, add: impl FnOnce(&mut egui::Ui) -> bool) -> Option<Rect> {
        self.row_with(ui, title, desc, &[], ctrl_w, add)
    }

    /// `row` that a search for one of `extra` (segment labels…) also finds.
    fn row_with(&mut self, ui: &mut egui::Ui, title: &str, desc: &str, extra: &[&str], ctrl_w: f32, add: impl FnOnce(&mut egui::Ui) -> bool) -> Option<Rect> {
        if !self.matches(&[title, desc]) && !(self.searching() && self.matches(extra)) {
            return None;
        }
        self.flush_heading(ui);
        self.shown += 1;
        let mut th = self.th;
        if !self.on {
            th.fg = th.fg.gamma_multiply(0.45);
        }
        let w = ui.available_width();
        let left = 18.0 + self.indent;
        // Too narrow for text and control side by side (wide segmented controls at the minimum
        // window width): the control gets its own line under the text.
        let stacked = w - ctrl_w - left - 34.0 < 120.0;
        let text_w = if stacked { w - left - 18.0 } else { w - ctrl_w - left - 34.0 };
        let tg = ui.painter().layout(title.to_string(), FontId::proportional(14.5), th.fg, text_w);
        let dg = (!desc.is_empty()).then(|| ui.painter().layout(desc.to_string(), FontId::proportional(12.5), th.fg.gamma_multiply(0.68), text_w));
        let text_h = tg.size().y + dg.as_ref().map_or(0.0, |g| g.size().y + 2.0);
        let h = if stacked { text_h + 30.0 + 34.0 } else { text_h.max(26.0) + 20.0 };
        let tap = self.tap && self.on;
        let (rect, resp) = ui.allocate_exact_size(vec2(w, h), if tap { Sense::click() } else { Sense::hover() });
        self.tapped = tap && resp.clicked();
        let fill = if tap && ui.rect_contains_pointer(rect) { th.card.gamma_multiply(1.6) } else { th.card };
        ui.painter().rect(rect, 8, fill, Stroke::new(1.0_f32, th.fg.gamma_multiply(0.07)), StrokeKind::Inside);
        let mut y = if stacked { rect.top() + 13.0 } else { rect.center().y - text_h / 2.0 };
        let th_h = tg.size().y;
        ui.painter().galley(pos2(rect.left() + left, y), tg, th.fg);
        y += th_h + 2.0;
        if let Some(g) = dg {
            ui.painter().galley(pos2(rect.left() + left, y), g, th.fg);
        }
        let ctrl_top = if stacked { rect.bottom() - 13.0 - 34.0 } else { rect.top() };
        let ctrl_left = (rect.right() - 18.0 - ctrl_w).max(rect.left() + 18.0);
        let ctrl = Rect::from_min_max(pos2(ctrl_left, ctrl_top), pos2(rect.right() - 18.0, if stacked { rect.bottom() - 13.0 } else { rect.bottom() }));
        // Salted with the title: unsalted children all share the parent's id, so a segmented
        // control's `ui.id()`-based segments clashed across rows with the same labels.
        let mut child = ui.new_child(UiBuilder::new().id_salt(title).max_rect(ctrl).layout(Layout::right_to_left(Align::Center)));
        if !self.on {
            child.disable();
        }
        self.changed |= add(&mut child);
        Some(rect)
    }

    /// Card with `add` below its title (swatch rows, language buttons…).
    fn block(&mut self, ui: &mut egui::Ui, title: &str, desc: &str, add: impl FnOnce(&mut egui::Ui) -> bool) {
        if !self.matches(&[title, desc]) {
            return;
        }
        self.flush_heading(ui);
        self.shown += 1;
        let th = self.th;
        Frame::NONE
            .fill(th.card)
            .stroke(Stroke::new(1.0_f32, th.fg.gamma_multiply(0.07)))
            .corner_radius(8)
            .inner_margin(Margin::symmetric(17, 13))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(title).size(14.5));
                if !desc.is_empty() {
                    ui.label(RichText::new(desc).size(12.5).color(th.fg.gamma_multiply(0.68)));
                }
                ui.add_space(8.0);
                self.changed |= add(ui);
            });
    }

    /// A switch; the whole card flips it.
    fn toggle_row(&mut self, ui: &mut egui::Ui, title: &str, desc: &str, v: &mut bool) {
        let th = self.th;
        self.tap = true;
        self.tapped = false;
        self.row(ui, title, desc, 44.0, |ui| toggle(ui, v, &th));
        self.tap = false;
        if std::mem::take(&mut self.tapped) {
            *v = !*v;
            self.changed = true;
        }
    }

    fn slider_row(&mut self, ui: &mut egui::Ui, title: &str, desc: &str, v: &mut f32, key: &str, step: f64, fmt: impl Fn(f32) -> String) {
        let th = self.th;
        self.row(ui, title, desc, SLIDER_W, |ui| slider(ui, v, key, step, &th, fmt));
    }

    /// Search only: a card that opens page `i` when its name matches.
    fn page_link(&mut self, ui: &mut egui::Ui, i: usize) {
        let th = self.th;
        let title = t(&format!("sec.{}", SECTIONS[i])).to_string();
        (self.tap, self.tapped, self.indent) = (true, false, 28.0);
        let r = self.row(ui, &title, "", 20.0, |ui| {
            let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
            crate::icons::paint(ui.painter(), crate::icons::Icon::ChevronRight, r, th.fg.gamma_multiply(0.7));
            false
        });
        (self.tap, self.indent) = (false, 0.0);
        if let Some(r) = r {
            nav_icon(ui.painter(), pos2(r.left() + 26.0, r.center().y), SECTIONS[i], th.accent);
        }
        if std::mem::take(&mut self.tapped) {
            self.goto = Some(i);
        }
    }

    fn seg_row(&mut self, ui: &mut egui::Ui, title: &str, desc: &str, v: &mut usize, labels: &[&str]) {
        let (th, w) = (self.th, seg_width(ui, labels));
        self.row_with(ui, title, desc, labels, w, |ui| segmented(ui, v, labels, &th));
    }
}

fn pt(v: f32) -> String {
    format!("{v:.0} pt")
}
fn ms(v: f32) -> String {
    format!("{v:.0} ms")
}
fn pct(v: f32) -> String {
    i18n::pct(v * 100.0)
}

// ---------------------------------------------------------------- sections

/// Content of section `sec` (a `SECTIONS` id).
fn section(cfg: &mut Config, p: &mut Page, ui: &mut egui::Ui, sec: &str, x: &mut Extras) {
    let th = p.th;
    match sec {
        "appearance" => {
            if !p.searching() {
                p.group(ui, l("Hazır görünümler", "Ready-made looks"));
                p.changed |= crate::settings_pages::presets(ui, cfg, &th);
            }
            p.group(ui, l("Cam rengi", "Glass colour"));
            // One source at a time: they used to be switches painting over each other.
            let was = if cfg.tint_from_wallpaper { 1 } else if cfg.follow_system_theme { 2 } else if cfg.tint_day_night { 3 } else { 0 };
            let mut src = was;
            p.seg_row(
                ui,
                l("Rengin kaynağı", "Colour from"),
                [
                    l("Aşağıda seçtiğin renk", "The colour picked below"),
                    l("Dock'un arkasındaki duvar kâğıdı", "The wallpaper behind the dock"),
                    l("Windows açık moddayken açık, koyu moddayken seçtiğin renk", "Light in Windows' light mode, your colour in dark mode"),
                    l("07:00-19:00 arası açık, gece seçtiğin renk", "Light from 07:00 to 19:00, your colour at night"),
                ][was],
                &mut src,
                &[l("Seçtiğim", "My pick"), l("Duvar kâğıdı", "Wallpaper"), l("Windows", "Windows"), l("Gündüz/gece", "Day/night")],
            );
            if src != was {
                (cfg.tint_from_wallpaper, cfg.follow_system_theme, cfg.tint_day_night) = (src == 1, src == 2, src == 3);
            }
            p.block(ui, l("Renk", "Colour"), if src == 1 { l("Birini seçersen duvar kâğıdı rengi kapanır", "Picking one turns the wallpaper colour off") } else { l("Hazır tonlardan biri ya da kendi rengin", "A preset or your own colour") }, |ui| {
                let mut changed = false;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 10.0);
                    let mut preset = if cfg.tint_rgb.is_some() || src == 1 { usize::MAX } else { cfg.tint };
                    if tint_picker(ui, &mut preset, 30.0, th.fg) {
                        // A new glass colour picks its own readable text colour.
                        (cfg.tint, cfg.tint_rgb, cfg.text_color) = (preset, None, 0);
                        changed = true;
                    }
                    ui.vertical(|ui| {
                        ui.set_width(58.0);
                        let (_, c, _) = crate::TINTS[cfg.tint];
                        let mut rgb = cfg.tint_rgb.unwrap_or([c[0], c[1], c[2]]);
                        let (live, done) = color_swatch(ui, &mut rgb, 30.0, cfg.tint_rgb.is_some() && src != 1, true, &th);
                        if live {
                            cfg.tint_rgb = Some(rgb);
                            cfg.tint_from_wallpaper = false;
                        }
                        changed |= done;
                        ui.vertical_centered(|ui| ui.label(RichText::new(l("Özel", "Custom")).size(12.0)));
                    });
                });
                // A colour picked by hand wins over the wallpaper, which would paint over it.
                if changed {
                    cfg.tint_from_wallpaper = false;
                }
                changed
            });
            p.toggle_row(ui, l("Müzik çalarken kapağın rengi", "Album art colour while music plays"), l("Müzik durunca eski rengine döner", "Back to the usual colour when it stops"), &mut cfg.tint_follow_music);
            p.group(ui, l("Vurgu ve yazı", "Accent and text"));
            let was = if cfg.accent.is_some() { 2 } else if cfg.accent_live { 0 } else if cfg.follow_system_accent { 1 } else { usize::MAX };
            let mut src = was;
            p.seg_row(
                ui,
                l("Vurgu rengi", "Accent colour"),
                match was {
                    0 => l("Duvar kâğıdından, müzik çalarken kapaktan", "From the wallpaper, or the cover while music plays"),
                    1 => l("Windows'un vurgu rengi", "Windows' accent colour"),
                    _ => l("Kendi seçtiğin renk", "Your own colour"),
                },
                &mut src,
                &[l("Canlı", "Lively"), l("Windows", "Windows"), l("Özel", "Custom")],
            );
            if src != was {
                cfg.accent = (src == 2).then(|| [th.accent.r(), th.accent.g(), th.accent.b()]);
                if src < 2 {
                    (cfg.accent_live, cfg.follow_system_accent) = (src == 0, true);
                }
            }
            if let Some(mut c) = cfg.accent {
                p.row(ui, l("Özel vurgu rengi", "Custom accent"), l("Değiştirmek için renge tıkla", "Click the colour to change it"), 60.0, |ui| {
                    let (live, done) = color_swatch(ui, &mut c, 24.0, false, true, &th);
                    if live {
                        cfg.accent = Some(c);
                    }
                    done
                });
            }
            p.seg_row(ui, l("Yazı rengi", "Text colour"), l("Dock'un yazıları. Otomatik: arkasına göre okunur olanı seçer", "The dock's text. Auto: whichever is readable on the glass"), &mut cfg.text_color, &[l("Otomatik", "Auto"), l("Açık", "Light"), l("Koyu", "Dark")]);
            p.group(ui, l("Başlat düğmesi", "Start button"));
            p.seg_row(ui, l("Düğmenin resmi", "Picture on the button"), l("Dock'un başındaki Windows düğmesi", "The Windows button at the start of the dock"), &mut cfg.start_look, &[l("Hazır", "Built in"), l("Renk", "Colour"), l("Fotoğraf", "Photo")]);
            if config::START_LOOKS[cfg.start_look] == "color" || p.searching() {
                let mut c = cfg.start_rgb.unwrap_or(config::DEFAULT_ACCENT);
                p.row(ui, l("Düğmenin rengi", "Button colour"), l("Değiştirmek için renge tıkla", "Click the colour to change it"), 60.0, |ui| {
                    let (live, done) = color_swatch(ui, &mut c, 24.0, false, true, &th);
                    if live {
                        cfg.start_rgb = Some(c);
                    }
                    done
                });
            }
            if config::START_LOOKS[cfg.start_look] == "photo" || p.searching() {
                let desc = match crate::startpic::photo_path(cfg) {
                    None => l("Henüz seçilmedi", "None chosen yet"),
                    Some(_) if config::START_LOOKS[cfg.start_look] == "photo" && !start_picture(ui.ctx(), cfg).1 => l("Bu resim okunamadı, başka birini seç", "This picture cannot be read, choose another"),
                    Some(_) => l("Ortasındaki kare görünür", "The square in its middle is shown"),
                };
                p.row(ui, l("Düğmedeki fotoğraf", "Photo on the button"), desc, 110.0, |ui| {
                    let picked = ui.button(l("Seç…", "Choose…")).clicked().then(|| open_dialog(l("Fotoğraf", "Photo"), crate::startpic::KINDS)).flatten();
                    let took = picked.is_some_and(|f| crate::startpic::set_photo(cfg, &f).is_ok());
                    if took {
                        cfg.start_look = 2;
                    }
                    took
                });
            }
            p.seg_row(ui, l("Tıklama animasyonu", "Click animation"), l("Windows tuşuna basınca da oynar", "Plays for the Windows key too"), &mut cfg.start_anim, &[l("Patlama", "Burst"), l("Dönme", "Spin"), l("Zıplama", "Hop"), l("Kapalı", "Off")]);
        }
        "glass" => {
            p.toggle_row(ui, t("set.liquid"), l("Arkadaki masaüstünü kıran canlı cam; kapalıyken akrilik", "Live glass refracting the desktop; acrylic when off"), &mut cfg.liquid);
            p.slider_row(ui, l("Renk yoğunluğu", "Tint opacity"), l("Cam renginin ne kadar baskın olduğu", "How strongly the tint colours the glass"), &mut cfg.tint_opacity, "tint_opacity", 0.05, pct);
            p.on = cfg.liquid;
            p.slider_row(ui, l("Bulanıklık", "Blur strength"), l("Camın buzluluğu; 0 = tamamen net cam", "How frosted the glass is; 0 = perfectly clear glass"), &mut cfg.blur, "blur", 1.0, |v| format!("{v:.0}"));
            p.slider_row(ui, l("Saydamlık", "Transparency"), l("%0 = dolu renk, %50 = normal cam, %100 = tamamen saydam; dock'a sağ tıklayınca da var", "0% = solid colour, 50% = normal glass, 100% = fully clear; also on the dock's right-click menu"), &mut cfg.transparency, "transparency", 1.0, |v| format!("{v:.0}%"));
            p.slider_row(ui, l("Parlaklık", "Gloss"), l("Üstteki yansıma bandı ve parlamalar; %300 = ultra parlak", "Top reflection band and highlights; 300% = ultra glossy"), &mut cfg.gloss, "gloss", 0.05, pct);
            p.slider_row(ui, l("Kırılma", "Refraction"), l("Kenarda masaüstünün ne kadar büküldüğü", "How far the rim bends the desktop"), &mut cfg.refraction, "refraction", 1.0, pt);
            p.slider_row(ui, l("Kenar parlaklığı", "Rim brightness"), l("Kenardaki ışık yansıması", "Specular highlight on the rim"), &mut cfg.rim, "rim", 0.05, pct);
            p.toggle_row(ui, l("Renk sapması", "Chromatic aberration"), l("Kenarda kırmızı / mavi prizma ayrışması", "Red / blue prism split at the edge"), &mut cfg.chromatic);
            p.toggle_row(ui, l("Kalın cam", "Thick glass"), l("Dock geniş pahlı kenarı olan kalın bir cam parçası gibi görünür", "The dock looks like a thick slab of glass with a wide bevel"), &mut cfg.thick);
            p.toggle_row(ui, l("Parlak renkleri yumuşat", "Calm bright colours"), l("Camın arkası renkliyken yazılar okunur kalsın diye", "Keeps text readable over colourful windows"), &mut cfg.calm);
            p.toggle_row(ui, l("Cam kabarması", "Glass bulge"), l("Üzerine gelinen simgenin altında cam bir mercek gibi kabarır", "The glass swells like a lens under the hovered icon"), &mut cfg.bulge);
            p.on = true;
        }
        "dock" => {
            p.group(ui, l("Boyut ve şekil", "Size and shape"));
            let sizes: Vec<&str> = SIZE_KEYS.iter().map(|k| t(k)).collect();
            p.seg_row(ui, t("set.size"), l("Dock ve açılır pencerelerin ölçeği", "Scale of the dock and its popups"), &mut cfg.dock_size, &sizes);
            p.seg_row(ui, l("Köşe stili", "Corner style"), "", &mut cfg.corner, &[l("Hap", "Pill"), l("Yuvarlak", "Rounded"), l("Köşeli", "Square"), l("Cam", "Glass")]);
            p.toggle_row(ui, l("Gölge", "Shadow"), l("Dock'un çevresinde yumuşak bir gölge", "A soft shadow around the dock"), &mut cfg.shadow);
            p.slider_row(ui, l("Simge boyutu", "Icon size"), "", &mut cfg.icon_size, "icon_size", 1.0, pt);
            p.slider_row(ui, l("Kutucuk yüksekliği", "Tile height"), l("Saat, CPU, RAM, ses kutucukları", "Clock, CPU, RAM and volume tiles"), &mut cfg.tile_height, "tile_height", 1.0, pt);
            p.slider_row(ui, l("Öğe aralığı", "Spacing"), l("Öğeler arasındaki boşluk", "Gap between items"), &mut cfg.spacing, "spacing", 1.0, pt);
            p.slider_row(ui, l("İç boşluk", "Padding"), l("Camın kenarı ile öğeler arası", "Between the glass edge and the items"), &mut cfg.padding, "padding", 1.0, pt);
            p.slider_row(ui, l("Başlat düğmesi genişliği", "Start button width"), l("Genişleyince \"Başlat\" yazar", "Shows \"Start\" when wide"), &mut cfg.start_width, "start_width", 1.0, pt);
            p.group(ui, l("Konum", "Position"));
            p.seg_row(ui, t("set.edge"), "", &mut cfg.edge, &[t("edge.bottom"), t("edge.top")]);
            p.slider_row(ui, l("Kenar boşluğu", "Edge gap"), l("Ekran kenarına uzaklık", "Distance from the screen edge"), &mut cfg.edge_gap, "edge_gap", 1.0, pt);
            p.toggle_row(ui, l("Tam genişlik", "Full width"), l("Görev çubuğu gibi tüm ekran boyunca uzanır", "Spans the whole screen like a taskbar"), &mut cfg.full_width);
            p.on = !cfg.full_width;
            p.slider_row(ui, l("Yatay kaydırma", "Horizontal offset"), l("Ortadan sola (-) veya sağa (+)", "Left (-) or right (+) of centre"), &mut cfg.offset_x, "offset_x", 10.0, pt);
            p.on = true;
            p.group(ui, l("Simgeler", "Icons"));
            p.toggle_row(ui, t("set.magnify"), "", &mut cfg.magnify);
            p.on = cfg.magnify;
            p.slider_row(ui, l("Büyütme miktarı", "Magnification"), "", &mut cfg.magnify_amount, "magnify_amount", 0.05, pct);
            p.on = true;
            p.seg_row(ui, l("Pencere göstergesi", "Window indicator"), l("Açık pencere sayısı nasıl gösterilsin", "How open windows are shown"), &mut cfg.indicator, &[l("Noktalar", "Dots"), l("Sayı", "Number"), l("Yok", "None")]);
        }
        "animation" => {
            p.group(ui, l("Dock", "Dock"));
            p.seg_row(ui, l("Açılır pencereler", "Popups"), l("Başlat menüsü ve kartlar açılırken", "When the Start menu and cards open"), &mut cfg.popup_anim, &[l("Yüksel", "Rise"), l("Yaylan", "Spring"), l("Büyü", "Zoom"), l("Sön", "Fade"), l("Kapalı", "Off")]);
            p.seg_row(ui, l("Kutucuğun üstüne gelince", "Hovering a tile"), "", &mut cfg.hover_anim, &[l("Yüksel", "Lift"), l("Parla", "Glow"), l("Zıpla", "Bounce"), l("Kapalı", "Off")]);
            p.group(ui, l("Pencereler", "Windows"));
            p.toggle_row(ui, t("set.animations"), l("Kapalıyken aşağıdakilerin hiçbiri çalışmaz", "None of the ones below run when off"), &mut cfg.animations);
            p.on = cfg.animations;
            p.slider_row(ui, l("Süre", "Duration"), "", &mut cfg.anim_ms, "anim_ms", 10.0, ms);
            p.seg_row(ui, l("Açılırken", "Opening"), "", &mut cfg.open_anim, &[l("Büyü", "Zoom"), l("Yüksel", "Rise"), l("Sön", "Fade"), l("Kapalı", "Off")]);
            p.seg_row(ui, l("Kapanırken", "Closing"), "", &mut cfg.close_anim, &[l("Sön", "Fade"), l("Küçül", "Shrink"), l("Düş", "Fall"), l("Kapalı", "Off")]);
            p.seg_row(ui, l("Küçültülürken", "Minimizing"), l("Dock'taki simgesine uçar", "Flies into its dock icon"), &mut cfg.min_anim, &[l("Genie", "Genie"), l("Küçül", "Scale"), l("Sön", "Fade"), l("Kapalı", "Off")]);
            p.seg_row(ui, l("Büyütülürken", "Maximizing"), "", &mut cfg.max_anim, &[l("Akıcı", "Smooth"), l("Yaylı", "Spring"), l("Kapalı", "Off")]);
            p.seg_row(ui, l("Sürüklenirken", "Dragging"), "", &mut cfg.drag_anim, &[l("Mendil", "Wobbly"), l("Jöle", "Jelly"), l("Esnek", "Elastic"), l("Kapalı", "Off")]);
            p.on = true;
        }
        "behaviour" => {
            p.group(ui, l("Tıklama ve tekerlek", "Clicks and wheel"));
            p.seg_row(ui, l("Etkin uygulamaya tıklama", "Click on the active app"), "", &mut cfg.click_active, &[l("Küçült", "Minimize"), l("Hiçbir şey", "Nothing")]);
            p.seg_row(ui, l("Orta tık", "Middle click"), "", &mut cfg.middle_click, &[l("Hiçbir şey", "Nothing"), l("Yeni pencere", "New window"), l("Kapat", "Close")]);
            p.toggle_row(ui, l("Tekerlekle pencere değiştir", "Scroll to cycle windows"), l("Simgenin üstünde tekerlek, uygulamanın pencerelerini sırayla açar", "The wheel over an icon steps through the app's windows"), &mut cfg.scroll_cycle);
            p.toggle_row(ui, l("Tekerlekle uygulama sesi", "Scroll to change an app's volume"), l("Simgenin üstünde tekerlek yalnız o uygulamayı kısar; yukarıdaki açıksa Ctrl ile", "The wheel over an icon turns only that app up or down; with Ctrl when the one above is on"), &mut cfg.scroll_volume);
            p.toggle_row(ui, l("Canlı bilgi", "Live info"), l("Bildirim gelince; şarkı, USB, şarj, internet ve Caps Lock değişince dock kısa süre genişler", "The dock widens for a moment on a notification, a new song, USB, charging, internet and Caps Lock"), &mut cfg.island);
            p.group(ui, l("Windows tuşu", "Windows key"));
            p.seg_row(ui, l("Tek başına basınca", "Pressed alone"), l("Win+E gibi kısayollar aynı kalır", "Shortcuts such as Win+E stay the same"), &mut cfg.win_key, &[l("Başlat", "Start"), l("Windows Başlat", "Windows Start"), l("Masaüstü", "Desktop"), l("Görev görünümü", "Task view"), l("Uygulama aç", "Open an app"), l("Hiçbir şey", "Nothing")]);
            if config::WIN_KEYS[cfg.win_key] == "app" || p.searching() {
                let app = cfg.paths("win.app").first().cloned().unwrap_or_default();
                let name = std::path::Path::new(&app).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| l("Henüz seçilmedi", "None chosen yet").into());
                p.row(ui, l("Açılacak uygulama", "App to open"), &name, 110.0, |ui| {
                    let picked = ui.button(l("Seç…", "Choose…")).clicked().then(|| open_dialog(l("Uygulama", "App"), "*.exe;*.lnk")).flatten();
                    if let Some(f) = &picked {
                        cfg.set_paths("win.app", &[f.to_string_lossy().into_owned()]);
                    }
                    picked.is_some()
                });
            }
            p.toggle_row(ui, l("Oyunda da çalışsın", "Also works in games"), l("Kapalıyken tam ekran oyunda tek başına Windows tuşu bir şey yapmaz", "When off, the Windows key alone does nothing over a fullscreen game"), &mut cfg.win_key_games);
            p.group(ui, l("Pencereler", "Windows"));
            p.toggle_row(ui, l("Pencereleri grupla", "Group windows"), l("Kapalıyken her pencere kendi simgesini alır", "When off every window gets its own icon"), &mut cfg.group_apps);
            p.toggle_row(ui, l("Pencere önizlemeleri", "Window previews"), l("Simgenin üzerinde durunca", "When hovering an icon"), &mut cfg.previews);
            p.on = cfg.previews;
            p.slider_row(ui, l("Önizleme gecikmesi", "Preview delay"), "", &mut cfg.preview_delay, "preview_delay", 50.0, ms);
            p.on = true;
            p.group(ui, l("Gizlenme", "Hiding"));
            p.toggle_row(ui, t("set.autohide"), l("Fare ekran kenarına gelince geri çıkar", "Comes back when the pointer reaches the edge"), &mut cfg.autohide);
            p.on = cfg.autohide;
            p.slider_row(ui, l("Gizleme gecikmesi", "Auto-hide delay"), "", &mut cfg.autohide_delay, "autohide_delay", 100.0, ms);
            p.on = true;
        }
        "widgets" => {
            if !p.searching() {
                ui.label(RichText::new(l("Dock'un sağındaki kutucuklar. Sırayı değiştirmek için soldaki noktalardan sürükle.", "The tiles on the right of the dock. Drag the dots on the left to reorder.")).color(th.fg.gamma_multiply(0.7)));
                ui.add_space(4.0);
            }
            let order = cfg.order();
            let n = order.len();
            let searching = p.searching();
            let mut moved: Option<(usize, usize)> = None;
            // Drag by the grip at a row's left; the arrows stay as a keyboard-free fallback.
            let mut rects: Vec<(usize, Rect)> = Vec::new();
            let mut dragging: Option<(usize, bool)> = None;
            p.indent = 46.0;
            for (i, id) in order.iter().enumerate() {
                // Right to left: toggle at the far right, then (reading left to right) up, down.
                let Some(r) = p.row(ui, t(&format!("widget.{id}")), widget_desc(id), 124.0, |ui| {
                    let mut on = cfg.widget_on(id);
                    let flip = toggle(ui, &mut on, &th);
                    if flip {
                        cfg.set_widget(id, on);
                    }
                    if searching {
                        return flip;
                    }
                    ui.add_space(8.0);
                    if arrow(ui, false, i + 1 < n, &th) {
                        moved = Some((i, i + 1));
                    }
                    if arrow(ui, true, i > 0, &th) {
                        moved = Some((i, i - 1));
                    }
                    flip
                }) else { continue };
                widget_icon(ui.painter(), Rect::from_center_size(pos2(r.left() + 42.0, r.center().y), Vec2::splat(20.0)), id, th.fg.gamma_multiply(0.85));
                if p.searching() {
                    continue; // only the full list can be reordered
                }
                let grip = Rect::from_center_size(pos2(r.left() + 16.0, r.center().y), vec2(14.0, 26.0));
                let g = ui.interact(grip, ui.id().with(("grip", id)), Sense::drag()).on_hover_cursor(egui::CursorIcon::Grab);
                let ink = th.fg.gamma_multiply(if g.hovered() || g.dragged() { 0.9 } else { 0.45 });
                for (dx, dy) in [(-2.5, -5.0), (2.5, -5.0), (-2.5, 0.0), (2.5, 0.0), (-2.5, 5.0), (2.5, 5.0)] {
                    ui.painter().circle_filled(grip.center() + vec2(dx, dy), 1.3, ink);
                }
                if g.dragged() || g.drag_stopped() {
                    dragging = Some((i, g.drag_stopped()));
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                }
                rects.push((i, r));
            }
            p.indent = 0.0;
            // Drop slot = how many other rows sit above the pointer, then the same remove + insert
            // the dock's edit mode does with its tiles.
            if let (Some((from, released)), Some(py)) = (dragging, ui.ctx().pointer_latest_pos().map(|p| p.y)) {
                let to = rects.iter().filter(|(j, r)| *j != from && r.center().y < py).count();
                let others: Vec<&Rect> = rects.iter().filter(|(j, _)| *j != from).map(|(_, r)| r).collect();
                let line_y = match (to.checked_sub(1).and_then(|k| others.get(k)), others.get(to)) {
                    (_, Some(below)) => below.top() - 2.0,
                    (Some(above), None) => above.bottom() + 2.0,
                    _ => py,
                };
                if let Some((_, r)) = rects.first() {
                    ui.painter().line_segment([pos2(r.left() + 8.0, line_y), pos2(r.right() - 8.0, line_y)], Stroke::new(2.5_f32, th.accent));
                }
                // Near an edge of the page the list scrolls along.
                let view = ui.clip_rect();
                let pull = if py < view.top() + 40.0 { 8.0 } else if py > view.bottom() - 40.0 { -8.0 } else { 0.0 };
                if pull != 0.0 && !released {
                    ui.scroll_with_delta(vec2(0.0, pull));
                    ui.ctx().request_repaint();
                }
                if released && to != from {
                    moved = Some((from, to));
                }
            }
            if let Some((a, b)) = moved {
                let mut o = order.clone();
                let id = o.remove(a);
                o.insert(b, id);
                cfg.set_order(&o);
                p.changed = true;
            }
            // The GIF / sticker left of the Start button: on / off, picture, size.
            p.group(ui, l("Görünüm", "Look"));
            p.toggle_row(ui, l("Kutucukları grupla", "Group tiles"), l("Aynı türden komşu kutucuklar tek cam zeminde durur", "Neighbouring tiles of a kind share one piece of glass"), &mut cfg.group_tiles);
            p.toggle_row(ui, l("Doluluk çubukları", "Level bars"), l("CPU, RAM ve GPU için; kapalıyken son dakikanın grafiği", "For CPU, RAM and GPU; the last minute's graph when off"), &mut cfg.load_bars);
            p.group(ui, l("Düzenleme", "Editing"));
            p.toggle_row(ui, l("Kalem butonunu gizle", "Hide the pencil button"), l("Yalnızca fare dock'un üstündeyken görünür", "Shown only while the pointer is on the dock"), &mut cfg.edit_auto_hide);
            p.group(ui, l("Hava durumu", "Weather"));
            p.row(ui, l("Şehir", "City"), l("Yalnız bu ad open-meteo.com'a gönderilir; boşsa hiçbir şey gönderilmez", "Only this name is sent to open-meteo.com; nothing when empty"), 180.0, |ui| {
                let (id, saved) = (egui::Id::new("weather-city"), cfg.paths("weather.city").first().cloned().unwrap_or_default());
                let mut text = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_else(|| saved.clone());
                let e = ui.add(egui::TextEdit::singleline(&mut text).hint_text(l("Örn. Ankara", "E.g. London")).desired_width(160.0).margin(vec2(8.0, 6.0)));
                if e.has_focus() {
                    ui.data_mut(|d| d.insert_temp(id, text));
                    return false;
                }
                ui.data_mut(|d| d.remove::<String>(id));
                let text = text.replace('|', " ").trim().to_string();
                if !e.lost_focus() || text == saved {
                    return false;
                }
                cfg.set_paths("weather.city", &[text]);
                true
            });
            p.group(ui, l("GIF / video / fotoğraf", "GIF / video / photo"));
            let was = cfg.widget_on("sticker");
            let mut on = was;
            p.toggle_row(ui, l("Başlat'ın solunda göster", "Show left of Start"), l("GIF, sessiz video (en çok 20 saniye) ya da fotoğraf", "A GIF, a silent video (20 seconds at most) or a photo"), &mut on);
            if on != was {
                cfg.set_widget("sticker", on);
            }
            p.on = on;
            p.slider_row(ui, l("Boyut", "Size"), l("Yükseklik; dock'tan büyükse dock da büyür", "Height; a taller one makes the dock taller"), &mut cfg.sticker_size, "sticker_size", 1.0, pt);
            p.on = true;
            // The app's own GIF library: added once, kept even if the original is deleted.
            let gifs = x.gifs.get_or_insert_with(crate::sticker::library).clone();
            // Same rule as `sticker::path`, on the cached listing.
            let configured = cfg.paths("sticker").first().map(PathBuf::from).filter(|f| f.exists());
            let in_use = configured.or_else(|| gifs.first().cloned());
            p.on = cfg.widget_on("sticker");
            p.toggle_row(ui, l("Siyah zemini kaldır", "Remove black background"), l("Kapalıyken görsel olduğu gibi görünür", "Off: the picture is shown as it is"), &mut cfg.sticker_clear);
            p.on = true;
            // Picking a picture means "show it": turn the sticker on as well.
            let add_gif = |cfg: &mut Config, x: &mut Extras| match image_dialog().and_then(|f| crate::sticker::add_to_library(&f)) {
                Some(f) => {
                    cfg.set_paths("sticker", &[f.to_string_lossy().into_owned()]);
                    cfg.set_widget("sticker", true);
                    x.gifs = None;
                    true
                }
                None => false,
            };
            p.row(ui, l("Kütüphane", "Library"), l("Eklenenler uygulamada saklanır; orijinali silsen de kalır", "What you add is kept by the app, even if you delete the original"), 120.0, |ui| {
                button(ui, l("Ekle…", "Add…"), &th, false) && add_gif(cfg, x)
            });
            if gifs.is_empty() && !p.searching() {
                p.changed |= empty_state(ui, &th, crate::icons::Icon::Folder, l("Kütüphane henüz boş", "The library is empty"), Some(l("Ekle…", "Add…"))) && add_gif(cfg, x);
            }
            // Thumbnails decoded off the UI thread (a long GIF takes a while); textures cached.
            while let Ok((f, img)) = x.thumb_rx.try_recv() {
                let tex = img.map(|img| ui.ctx().load_texture(f.to_string_lossy(), img, egui::TextureOptions::LINEAR));
                x.thumbs.insert(f, tex);
            }
            p.indent = 40.0;
            for item in gifs {
                let name = crate::sticker::shown_name(&item);
                let selected = in_use.as_deref() == Some(item.as_path());
                let desc = if selected { l("Kullanılıyor", "In use") } else { "" };
                let Some(r) = p.row(ui, &name, desc, 250.0, |ui| {
                    let mut changed = false;
                    if button(ui, l("Sil", "Delete"), &th, false) && crate::sticker::remove_from_library(&item) {
                        if selected {
                            cfg.set_paths("sticker", &[]);
                        }
                        x.gifs = None;
                        changed = true;
                    }
                    if button(ui, l("Düzenle", "Edit"), &th, false) {
                        x.editor = Some(crate::editor::Editor::open(item.clone(), cfg.sticker_size, ui.ctx()));
                    }
                    if !selected && button(ui, l("Kullan", "Use"), &th, false) {
                        cfg.set_paths("sticker", &[item.to_string_lossy().into_owned()]);
                        cfg.set_widget("sticker", true);
                        changed = true;
                    }
                    changed
                }) else { continue };
                let slot = Rect::from_center_size(pos2(r.left() + 34.0, r.center().y), Vec2::splat(32.0));
                match x.thumbs.get(&item) {
                    Some(Some(tex)) => {
                        let s = tex.size_vec2();
                        let fit = slot.size().x / s.x.max(s.y).max(1.0);
                        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                        ui.painter().image(tex.id(), Rect::from_center_size(slot.center(), s * fit), uv, Color32::WHITE);
                    }
                    Some(None) => {
                        ui.painter().rect_filled(slot, 4, th.fg.gamma_multiply(0.08));
                    }
                    None => {
                        x.thumbs.insert(item.clone(), None);
                        let (tx, ctx, f) = (x.thumb_tx.clone(), ui.ctx().clone(), item.clone());
                        std::thread::spawn(move || {
                            let img = crate::sticker::decode(&f, 96, 1).and_then(|v| v.into_iter().next()).map(|fr| fr.image);
                            let _ = tx.send((f, img));
                            ctx.request_repaint();
                        });
                    }
                }
            }
            p.indent = 0.0;
            p.group(ui, l("Açılır pencereler", "Popups"));
            // Widgets that are not dock items (popups); "keyboard" is no longer drawn.
            for id in config::WIDGETS.iter().filter(|w| !config::ORDER.contains(w) && !["keyboard", "sticker"].contains(w)) {
                let desc = match *id {
                    "calendar" => l("Saate tıklayınca", "When clicking the clock"),
                    "sysmon" => l("CPU / RAM'e tıklayınca", "When clicking CPU / RAM"),
                    _ => "",
                };
                let mut on = cfg.widget_on(id);
                let was = on;
                p.toggle_row(ui, t(&format!("widget.{id}")), desc, &mut on);
                if on != was {
                    cfg.set_widget(id, on);
                }
            }
        }
        "clock" => {
            if !p.searching() {
                // Keep the preview ticking (egui repaints only on input).
                ui.ctx().request_repaint_after(Duration::from_millis(500));
                let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
                let (time, caption) = cfg.clock_text(&st);
                Frame::NONE.fill(th.card).corner_radius(8).inner_margin(Margin::symmetric(18, 12)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new(time).font(semibold(26.0)));
                        ui.label(RichText::new(caption).size(13.0).color(th.fg.gamma_multiply(0.7)));
                    });
                });
                ui.add_space(4.0);
            }
            p.toggle_row(ui, l("24 saat biçimi", "24-hour clock"), l("Kapalıyken ÖÖ / ÖS", "AM / PM when off"), &mut cfg.clock_24h);
            p.toggle_row(ui, l("Saniyeleri göster", "Show seconds"), "", &mut cfg.clock_seconds);
            p.toggle_row(ui, l("Tarihi göster", "Show date"), "", &mut cfg.clock_date);
            p.toggle_row(ui, l("Haftanın gününü göster", "Show weekday"), "", &mut cfg.clock_weekday);
            p.on = cfg.clock_date;
            p.seg_row(ui, l("Tarih biçimi", "Date format"), "", &mut cfg.date_format, &["03.12.2026", l("3 Ara", "3 Dec"), l("Gün adı", "Weekday")]);
            p.on = true;
        }
        "system" => {
            p.group(ui, l("Çalışma", "Running"));
            // Notice the dock starting / quitting without waiting for input.
            ui.ctx().request_repaint_after(Duration::from_millis(500));
            let (label, running) = match dock_window() {
                Some(_) => (t("set.dock_quit"), true),
                None => (t("set.dock_start"), false),
            };
            p.row(ui, l("Dock", "Dock"), if running { l("Çalışıyor", "Running") } else { l("Çalışmıyor", "Not running") }, 160.0, |ui| {
                if button(ui, label, &th, !running) {
                    match dock_window() {
                        Some(h) => unsafe {
                            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                        },
                        None => {
                            if let Ok(exe) = std::env::current_exe() {
                                let _ = std::process::Command::new(exe).spawn();
                            }
                        }
                    }
                }
                false
            });
            let before = cfg.autostart;
            p.toggle_row(ui, t("set.autostart"), l("Oturum açınca dock otomatik başlar", "The dock starts when you sign in"), &mut cfg.autostart);
            if cfg.autostart != before {
                x.set_autostart(cfg.autostart);
            }
            p.toggle_row(ui, l("Oyun modu", "Game mode"), l("Tam ekran oyun ya da uygulama öndeyken arka plan işleri duraklar", "Background work pauses while a fullscreen app or game is in front"), &mut cfg.game_mode);
            // ponytail: extra docks on other monitors are not rendered yet; offer `all_monitors` only once they are.
            p.group(ui, l("Windows'un yerine", "In place of Windows"));
            p.toggle_row(ui, t("set.hide_taskbar"), t("set.hide_taskbar_hint"), &mut cfg.hide_taskbar);
            p.toggle_row(ui, l("Kendi Başlat menüsü", "Own Start menu"), l("Başlat düğmesi Windows'unki yerine dock'un menüsünü açar", "The Start button opens the dock's menu instead of Windows' own"), &mut cfg.own_start);
            p.toggle_row(ui, l("Kendi bildirim alanı", "Own notification area"), l("Tepsi simgelerini dock tutar; kapalıyken Windows'unkiler okunur", "The dock hosts the tray icons; when off it reads Windows' own"), &mut cfg.own_tray);
            p.group(ui, l("Ekran ve ses", "Screen and sound"));
            // The dock reserves nothing next to Windows' own taskbar or while it hides itself.
            p.on = cfg.hide_taskbar && !cfg.autohide;
            p.toggle_row(ui, l("Pencereler için yer ayır", "Reserve space for windows"), if p.on { l("Büyütülen pencereler dock'un üstünde biter", "Maximized windows stop above the dock") } else { l("Görev çubuğu gizliyken ve otomatik gizleme kapalıyken çalışır", "Works with the taskbar hidden and auto-hide off") }, &mut cfg.reserve_space);
            p.on = true;
            p.toggle_row(ui, l("Ekran görüntülerinde görünsün", "Show in screenshots"), l("Kapalıyken dock ekran görüntüsü ve kayıtlarda çıkmaz", "When off the dock is left out of screenshots and recordings"), &mut cfg.capturable);
            p.toggle_row(ui, l("Ses değişince bip sesi", "Beep when volume changes"), "", &mut cfg.volume_feedback);
            p.group(ui, l("Dil", "Language"));
            let mut lang = LANGS.iter().position(|(c, _)| *c == cfg.language).unwrap_or(0);
            let was = lang;
            p.row(ui, l("Görüntüleme dili", "Display language"), "", 170.0, |ui| {
                egui::ComboBox::from_id_salt("lang").width(150.0).selected_text(LANGS[lang].1).show_ui(ui, |ui| {
                    i18n::names_font(ui.ctx());
                    for (i, (_, name)) in LANGS.iter().enumerate() {
                        ui.selectable_value(&mut lang, i, *name);
                    }
                });
                lang != was
            });
            if lang != was {
                cfg.language = LANGS[lang].0.to_string();
                i18n::set_lang(&cfg.language);
                i18n::cjk_font(ui.ctx());
            }
        }
        "pins" if !p.searching() => p.changed |= crate::settings_pages::pinned_apps(ui, cfg, &th),
        "music" => {
            p.toggle_row(ui, l("Müzik efektleri", "Music effects"), l("Dalgalar, dönen ışıklar ve ritimle atan kapak", "Waves, circling lights and a cover pulsing to the beat"), &mut cfg.music_fx);
            p.toggle_row(ui, l("Şarkı sözleri", "Lyrics"), l("Çaların altında şarkıyla akar; şarkının adı ve sanatçısı lrclib.net ve music.163.com'da (NetEase) aranır", "Flow with the song under the player; its title and artist are looked up on lrclib.net and music.163.com (NetEase)"), &mut cfg.lyrics);
            p.toggle_row(ui, l("Müzik çaları ayır", "Detach the music player"), l("İstediğin yere taşıyabildiğin ayrı bir pencere olur", "Becomes its own window you can move anywhere"), &mut cfg.media_float);
            if !p.searching() {
                let media = x.media.get_or_insert_with(crate::media::Media::new);
                p.changed |= crate::settings_pages::music_preview(ui, cfg, &th, media);
            }
        }
        "screentime" if !p.searching() => {
            let was = cfg.widget_on("screentime");
            let mut on = was;
            p.toggle_row(ui, l("Ekran süresini kaydet", "Record screen time"), l("Dock'a ekran süresi kutucuğunu ekler; kapalıyken kayıt tutulmaz", "Adds the screen time tile to the dock; nothing is recorded when off"), &mut on);
            if on != was {
                cfg.set_widget("screentime", on);
            }
            ui.add_space(6.0);
            crate::settings_pages::screen_time(ui, &th);
        }
        "pins" | "screentime" => {}
        _ => {
            if !p.searching() {
                Frame::NONE.fill(th.card).corner_radius(8).inner_margin(Margin::same(18)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
                        logo(ui.painter(), r);
                        ui.add_space(8.0);
                        ui.vertical(|ui| {
                            ui.label(RichText::new("LiqWin").font(semibold(22.0)));
                            ui.label(format!("{} {}", t("about.version"), env!("CARGO_PKG_VERSION")));
                            ui.label(RichText::new(t("about.desc")).color(th.fg.gamma_multiply(0.75)));
                        });
                    });
                    ui.add_space(10.0);
                    ui.label(RichText::new(t("about.credit")).size(12.5).color(th.fg.gamma_multiply(0.7)));
                    if ui.link("github.com/Ayoub-Yone/WinGlass").clicked() {
                        crate::open("https://github.com/Ayoub-Yone/WinGlass"); // the browser with normal rights
                    }
                });
            }
            p.row(ui, l("Ayarlar dosyası", "Settings file"), &config::path().display().to_string(), 300.0, |ui| {
                let mut changed = false;
                if button(ui, l("Klasörü aç", "Open folder"), &th, false) {
                    if let Some(d) = config::path().parent() {
                        crate::open(&d.to_string_lossy());
                    }
                }
                if button(ui, l("Dışa aktar", "Export"), &th, false) {
                    if let Some(f) = file_dialog(true) {
                        let s = match std::fs::write(&f, cfg.export()) {
                            Ok(()) => format!("{} {}", l("Kaydedildi:", "Saved:"), f.display()),
                            Err(e) => format!("{} {e}", l("Kaydedilemedi:", "Could not save:")),
                        };
                        x.set_status(ui, s);
                    }
                }
                if button(ui, l("İçe aktar", "Import"), &th, true) {
                    if let Some(f) = file_dialog(false) {
                        // Decoded like the config file itself: Notepad may save it as UTF-16.
                        let s = match std::fs::read(&f).map(|b| config::decode(&b)) {
                            // Any other file would silently reset every setting to its default.
                            Ok(text) if !has_known_keys(&text) => format!("{} {}", l("Ayar dosyası değil:", "Not a settings file:"), f.display()),
                            Ok(text) => {
                                let before = cfg.autostart;
                                cfg.import(&text);
                                // Only a file that says otherwise touches the registry.
                                cfg.autostart = imported_autostart(&text).unwrap_or(before);
                                if cfg.autostart != before {
                                    x.set_autostart(cfg.autostart);
                                }
                                i18n::set_lang(&cfg.language);
                                changed = true;
                                format!("{} {}", l("Yüklendi:", "Loaded:"), f.display())
                            }
                            Err(e) => format!("{} {e}", l("Okunamadı:", "Could not read:")),
                        };
                        x.set_status(ui, s);
                    }
                }
                changed
            });
        }
    }
}

/// True when `text` sets at least one key a config has (typed settings, widgets, order).
fn has_known_keys(text: &str) -> bool {
    let known = Config::parse("").export();
    let known: HashSet<&str> = known.lines().filter_map(|l| l.split_once('=')).map(|(k, _)| k.trim()).collect();
    text.trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, _)| k.trim())
        .any(|k| known.contains(k) || k == "order" || k.starts_with("widget."))
}

/// The `autostart=` value in an imported file, None when it has none.
fn imported_autostart(text: &str) -> Option<bool> {
    text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == "autostart").and_then(|(_, v)| match v.trim() {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    })
}

/// Win32 open dialog for a picture (GIF, PNG, JPEG, WebP, BMP).
fn image_dialog() -> Option<PathBuf> {
    let all: Vec<String> = crate::sticker::PICTURES.iter().chain(&crate::sticker::VIDEOS).map(|e| format!("*.{e}")).collect();
    open_dialog(l("GIF, video, fotoğraf", "GIF, video, photo"), &all.join(";"))
}

/// Win32 open dialog for files matching `kinds` ("*.a;*.b"), called `name`. A shortcut stays one.
fn open_dialog(name: &str, kinds: &str) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let filter = crate::wide(&format!("{name}\0{kinds}\0*.*\0*.*\0"));
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: crate::find_window(TITLE).unwrap_or_default(),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        Flags: OFN_NOCHANGEDIR | OFN_FILEMUSTEXIST | OFN_NODEREFERENCELINKS,
        ..Default::default()
    };
    let ok = unsafe { GetOpenFileNameW(&mut ofn) }.as_bool();
    let len = buf.iter().position(|c| *c == 0).unwrap_or(0);
    (ok && len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

/// Win32 open / save dialog for a .txt file.
fn file_dialog(save: bool) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    if save {
        for (i, c) in "LiqWin-config.txt".encode_utf16().enumerate() {
            buf[i] = c;
        }
    }
    let filter = crate::wide("Text (*.txt)\0*.txt\0*.*\0*.*\0");
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: crate::find_window(TITLE).unwrap_or_default(),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrDefExt: w!("txt"),
        Flags: OFN_NOCHANGEDIR | if save { OFN_OVERWRITEPROMPT } else { OFN_FILEMUSTEXIST },
        ..Default::default()
    };
    let ok = unsafe { if save { GetSaveFileNameW(&mut ofn) } else { GetOpenFileNameW(&mut ofn) } }.as_bool();
    let len = buf.iter().position(|c| *c == 0).unwrap_or(0);
    (ok && len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

// ---------------------------------------------------------------- painted art

/// App logo: rounded accent square with the dock's four-square start mark.
fn logo(p: &Painter, r: Rect) {
    let id = egui::Id::new("app-logo");
    let tex = p.ctx().data(|d| d.get_temp::<egui::TextureHandle>(id)).or_else(|| {
        let i = eframe::icon_data::from_png_bytes(include_bytes!("../assets/app.png")).ok()?;
        let img = egui::ColorImage::from_rgba_unmultiplied([i.width as usize, i.height as usize], &i.rgba);
        let tex = p.ctx().load_texture("app-logo", img, egui::TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear)));
        p.ctx().data_mut(|d| d.insert_temp(id, tex.clone()));
        Some(tex)
    });
    if let Some(tex) = tex {
        p.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
}

fn arc(c: Pos2, r: f32, from: f32, to: f32) -> Vec<Pos2> {
    (0..=24).map(|i| from + (to - from) * i as f32 / 24.0).map(|a| c + vec2(a.cos(), a.sin()) * r).collect()
}

/// Line icon of section `sec`, 20 pt, centred on `c`.
fn nav_icon(p: &Painter, c: Pos2, sec: &str, col: Color32) {
    let s = Stroke::new(1.5_f32, col);
    let sq = |center: Pos2, size: f32| Rect::from_center_size(center, Vec2::splat(size));
    match sec {
        "appearance" => {
            p.circle_stroke(c, 8.0, s);
            for a in [-2.4f32, -1.2, 0.0] {
                p.circle_filled(c + vec2(a.cos(), a.sin()) * 4.2, 1.6, col);
            }
            p.circle_filled(c + vec2(-1.5, 4.5), 1.6, col);
        }
        "glass" => {
            let mut pts = vec![c + vec2(0.0, -9.0)];
            pts.extend(arc(c + vec2(0.0, 2.5), 6.0, -PI / 5.0, PI + PI / 5.0));
            pts.push(c + vec2(0.0, -9.0));
            p.add(Shape::line(pts, s));
            p.add(Shape::line(arc(c + vec2(0.0, 2.5), 3.2, PI * 0.55, PI * 0.95), Stroke::new(1.2_f32, col)));
        }
        "dock" => {
            p.rect_stroke(Rect::from_center_size(c + vec2(0.0, 4.0), vec2(18.0, 8.0)), 3, s, StrokeKind::Middle);
            for dx in [-5.0, 0.0, 5.0] {
                p.rect_filled(sq(c + vec2(dx, 4.0), 3.0), 0.5, col);
            }
            p.rect_stroke(Rect::from_center_size(c + vec2(0.0, -5.0), vec2(12.0, 6.0)), 1, Stroke::new(1.2_f32, col.gamma_multiply(0.6)), StrokeKind::Middle);
        }
        "behaviour" => {
            for (i, kx) in [(-1.0, 3.0), (0.0, -4.0), (1.0, 1.0)] {
                let y = c.y + i * 5.5;
                p.line_segment([pos2(c.x - 8.0, y), pos2(c.x + 8.0, y)], s);
                p.circle_filled(pos2(c.x + kx, y), 2.4, col);
            }
        }
        "widgets" => {
            for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                p.rect_stroke(sq(c + vec2(dx, dy) * 4.5, 6.5), 1.5, s, StrokeKind::Middle);
            }
        }
        "clock" => {
            p.circle_stroke(c, 8.0, s);
            p.line_segment([c, c + vec2(0.0, -5.0)], s);
            p.line_segment([c, c + vec2(3.5, 2.0)], s);
        }
        "system" => crate::icons::paint(p, crate::icons::Icon::Gear, sq(c, 20.0), col),
        // A window flying along: a card with two trailing edges.
        "animation" => {
            p.rect_stroke(Rect::from_center_size(c + vec2(3.0, 0.0), vec2(11.0, 13.0)), 2.5, s, StrokeKind::Middle);
            p.line_segment([c + vec2(-5.5, -4.5), c + vec2(-5.5, 4.5)], Stroke::new(1.5_f32, col.gamma_multiply(0.7)));
            p.line_segment([c + vec2(-8.5, -2.5), c + vec2(-8.5, 2.5)], Stroke::new(1.5_f32, col.gamma_multiply(0.45)));
        }
        "pins" => {
            p.circle_stroke(c + vec2(0.0, -3.0), 4.5, s);
            p.line_segment([c + vec2(0.0, 1.5), c + vec2(0.0, 9.0)], s);
            p.line_segment([c + vec2(-6.0, 1.5), c + vec2(6.0, 1.5)], s);
        }
        "music" => {
            p.circle_filled(c + vec2(-4.0, 5.0), 2.6, col);
            p.circle_filled(c + vec2(5.0, 3.0), 2.6, col);
            p.line_segment([c + vec2(-1.6, 5.0), c + vec2(-1.6, -7.0)], s);
            p.line_segment([c + vec2(7.4, 3.0), c + vec2(7.4, -9.0)], s);
            p.line_segment([c + vec2(-1.6, -7.0), c + vec2(7.4, -9.0)], s);
        }
        "screentime" => {
            for (i, h) in [6.0_f32, 11.0, 8.0, 14.0].into_iter().enumerate() {
                let x = c.x - 7.5 + i as f32 * 5.0;
                p.line_segment([pos2(x, c.y + 7.0), pos2(x, c.y + 7.0 - h)], Stroke::new(2.2_f32, col));
            }
        }
        _ => {
            p.circle_stroke(c, 8.0, s);
            p.circle_filled(c + vec2(0.0, -3.8), 1.2, col);
            p.line_segment([c + vec2(0.0, -1.0), c + vec2(0.0, 4.5)], s);
        }
    }
}

/// A pointer drawn at `at`, for the README's films.
#[cfg(test)]
pub fn pointer_arrow(p: &Painter, at: Pos2) {
    let arrow = [(0.0, 0.0), (0.0, 16.0), (3.7, 12.6), (6.2, 18.2), (8.7, 17.1), (6.2, 11.6), (11.2, 11.4)].map(|(x, y)| at + vec2(x, y) * 0.8);
    for tri in [[0, 1, 2], [0, 2, 5], [0, 5, 6], [2, 3, 4], [2, 4, 5]] {
        p.add(Shape::convex_polygon(tri.map(|i| arrow[i]).to_vec(), Color32::WHITE, Stroke::new(0.4_f32, Color32::WHITE)));
    }
    p.add(Shape::closed_line(arrow.to_vec(), Stroke::new(1.0_f32, Color32::BLACK)));
}

/// The Start button's picture as set, and whether its photo could be read; made anew when that changes.
fn start_picture(ctx: &egui::Context, cfg: &Config) -> (egui::TextureHandle, bool) {
    let (id, key) = (egui::Id::new("start-picture"), crate::startpic::key(cfg));
    if let Some((k, tex, ok)) = ctx.data(|d| d.get_temp::<(String, egui::TextureHandle, bool)>(id)) {
        if k == key {
            return (tex, ok);
        }
    }
    let (img, ok) = crate::startpic::image(cfg);
    let tex = ctx.load_texture("start-picture", img, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, (key, tex.clone(), ok)));
    (tex, ok)
}

/// Live mini dock over the wallpaper: tint, accent, text colour, size, icon / tile size,
/// spacing, padding, corner style, edge and gap, full width, indicator style and the clock format;
/// the glass gets painted stand-ins for gloss, refraction and the bulge / magnification under the
/// hovered icon.
fn preview(ui: &mut egui::Ui, cfg: &Config, th: &Theme, high: f32) -> Vec<Rect> {
    let icons = crate::settings_pages::dock_icons(ui.ctx(), cfg, 6);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), high), Sense::hover());
    let mut buttons = Vec::new();
    let hover = resp.hover_pos();
    let p = ui.painter_at(rect);
    crate::settings_pages::wallpaper(&p, rect, cfg.top());
    p.rect_stroke(rect, 8, Stroke::new(1.0_f32, th.fg.gamma_multiply(0.12)), StrokeKind::Inside);

    // Dock at 80 % of its real size.
    let k = cfg.scale() * 0.8;
    let peak = if cfg.magnify { cfg.magnify_amount } else { 1.0 };
    let h = geometry::dock_height(cfg.icon_size, cfg.tile_height, cfg.padding, peak) * k;
    let (icon, pad, gap) = (cfg.icon_size * k, cfg.padding * k, cfg.spacing * k);
    let btn = icon + geometry::BUTTON_PAD * k;
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let (time, caption) = cfg.clock_text(&st);
    let tile_font = FontId::proportional(14.0 * k);
    let cap_font = FontId::proportional(10.5 * k);
    let clock_w = (p.layout_no_wrap(time.clone(), tile_font.clone(), th.fg).size().x.max(p.layout_no_wrap(caption.clone(), cap_font.clone(), th.fg).size().x) + 20.0 * k).max(72.0 * k);
    let cpu_w = 54.0 * k + 20.0 * k;
    let apps = if icons.is_empty() { 6 } else { icons.len() };
    let content = (apps + 1) as f32 * btn + apps as f32 * gap + 10.0 * k + cpu_w + clock_w + 2.0 * gap;
    let w = if cfg.full_width { rect.width() } else { (content + 2.0 * pad).min(rect.width() - 16.0) };
    let edge_gap = cfg.edge_gap * k;
    let y = if cfg.top() { rect.top() + edge_gap } else { rect.bottom() - edge_gap - h };
    let x = if cfg.full_width { rect.left() } else { (rect.center().x - w / 2.0 + cfg.offset_x * k * 0.3).clamp(rect.left(), rect.right() - w) };
    let dock = Rect::from_min_size(pos2(x, y), vec2(w, h));
    let radius = cfg.corner_radius(h).unwrap_or(8.0 * k);
    // Glass: a frosted lift of the wallpaper, the tint, then the rim.
    p.rect_filled(dock, radius, Color32::from_white_alpha((10.0 + cfg.blur * 3.0) as u8));
    p.rect_filled(dock, radius, th.tint);
    // Refraction hint: the rim bends the bright wallpaper inwards, a light inner band as wide as
    // the bend.
    if cfg.liquid && cfg.refraction > 0.0 {
        let bend = (cfg.refraction * k * 0.12).min(h / 4.0);
        p.rect_stroke(dock.shrink(1.0), radius, Stroke::new(bend, Color32::from_white_alpha(14)), StrokeKind::Inside);
    }
    // Gloss: a soft reflection band over the top half, stronger with `gloss`.
    if cfg.gloss > 0.0 {
        let a = (cfg.gloss * 22.0).min(80.0);
        let band = Rect::from_min_max(dock.min + vec2(radius * 0.5, 1.5), pos2(dock.right() - radius * 0.5, dock.top() + h * 0.42));
        let mut mesh = egui::Mesh::default();
        let (top, bottom) = (Color32::from_white_alpha(a as u8), Color32::from_white_alpha(0));
        for (pt, c) in [(band.left_top(), top), (band.right_top(), top), (band.right_bottom(), bottom), (band.left_bottom(), bottom)] {
            mesh.colored_vertex(pt, c);
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        p.add(Shape::mesh(mesh));
    }
    if cfg.liquid {
        let rim = (cfg.rim * 90.0).min(255.0) as u8;
        p.rect_stroke(dock, radius, Stroke::new(1.2_f32, Color32::from_white_alpha(rim)), StrokeKind::Inside);
        if cfg.chromatic {
            p.rect_stroke(dock.shrink(1.2), radius, Stroke::new(0.8_f32, Color32::from_rgba_unmultiplied(120, 180, 255, rim / 3)), StrokeKind::Inside);
        }
    }
    // Start, apps, separator, CPU and clock tiles.
    let mut cx = dock.left() + pad;
    let cy = dock.center().y;
    let start = Rect::from_min_size(pos2(cx, cy - btn / 2.0), Vec2::splat(btn));
    let click = ui.interact(start, resp.id.with("start"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let lit = ui.ctx().animate_bool_with_time(click.id, click.hovered(), 0.14);
    let (tex, _) = start_picture(ui.ctx(), cfg);
    // Plays on a click, and when another animation is picked.
    let now = ui.input(|i| i.time);
    let t = ui.data_mut(|d| {
        let last: &mut (usize, f64) = d.get_temp_mut_or(click.id, (cfg.start_anim, f64::MIN));
        if click.clicked() || last.0 != cfg.start_anim {
            *last = (cfg.start_anim, now);
        }
        ((now - last.1) as f32 / crate::START_ANIM_S).min(1.0)
    });
    if t < 1.0 {
        ui.ctx().request_repaint();
    }
    let dir = if cfg.top() { 1.0 } else { -1.0 };
    crate::startpic::mark(&p, tex.id(), start.center(), btn * 0.84 * (1.0 + 0.1 * lit), cfg.start_anim, t, 1.0, dir, crate::startpic::part(cfg, lit), th.accent);
    cx += btn + gap;
    // As in the dock: the icons near the pointer grow, smoothly in and out.
    let over = hover.filter(|h| cfg.magnify && dock.contains(*h));
    let near = ui.ctx().animate_bool_with_time(resp.id.with("near"), over.is_some(), 0.16);
    let at = ui.data_mut(|d| {
        let x = d.get_temp_mut_or(resp.id.with("x"), f32::NAN);
        *x = over.map_or(*x, |h| h.x);
        *x
    });
    let app_cols = [(230, 80, 70), (70, 160, 240), (250, 190, 60), (90, 200, 120), (160, 100, 230), (240, 240, 245)];
    for (i, c) in app_cols.iter().enumerate().take(apps) {
        let b = Rect::from_min_size(pos2(cx, cy - btn / 2.0), Vec2::splat(btn));
        if i == 1 {
            p.rect_filled(b, 8.0 * k, th.card);
        }
        buttons.push(b);
        let hovered = hover.is_some_and(|h| b.contains(h));
        let glow = ui.ctx().animate_bool_with_time(resp.id.with(i), hovered, 0.12);
        // Bulge: the glass swells like a lens under the hovered icon: a bright disc with a rim.
        if glow > 0.0 && cfg.bulge && cfg.liquid {
            p.circle_filled(b.center(), btn * 0.62, Color32::from_white_alpha((22.0 * glow) as u8));
            p.circle_stroke(b.center(), btn * 0.62, Stroke::new(1.0_f32, Color32::from_white_alpha((60.0 * glow) as u8)));
        }
        let size = icon * (1.0 + (geometry::magnify_scale((at - b.center().x) / (btn + gap), cfg.magnify_amount) - 1.0) * near);
        let ir = Rect::from_center_size(b.center() - vec2(0.0, 2.0 * k + (size - icon) / 2.0), Vec2::splat(size));
        match icons.get(i) {
            Some(tex) => {
                p.image(tex.id(), ir, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            None => {
                p.rect_filled(ir, size * 0.22, Color32::from_rgb(c.0, c.1, c.2));
            }
        }
        let open = [1usize, 2, 0, 3, 0, 1][i];
        let yb = b.bottom() - 2.5 * k;
        match config::INDICATORS[cfg.indicator] {
            "dots" if open > 0 => {
                if i == 1 {
                    p.rect_filled(Rect::from_center_size(pos2(b.center().x, yb), vec2(14.0 * k, 3.0 * k)), 1.5, th.accent);
                } else {
                    for d in 0..open.min(3) {
                        let dx = (d as f32 - (open.min(3) - 1) as f32 / 2.0) * 5.0 * k;
                        p.circle_filled(pos2(b.center().x + dx, yb), 1.5 * k, th.fg.gamma_multiply(0.7));
                    }
                }
            }
            "numbers" if open > 0 => {
                let c = if i == 1 { th.accent } else { th.fg.gamma_multiply(0.8) };
                p.text(pos2(b.center().x, b.bottom()), Align2::CENTER_BOTTOM, open.to_string(), FontId::proportional(9.5 * k), c);
            }
            _ => {}
        }
        cx += btn + gap;
    }
    let tile_h = (cfg.tile_height - 8.0) * k + 8.0 * k;
    let tile = |x: f32, w: f32, v: &str, c: &str| {
        let r = Rect::from_min_size(pos2(x, cy - tile_h / 2.0), vec2(w, tile_h));
        p.rect_filled(r, 8.0 * k, th.card);
        let tv = p.layout_no_wrap(v.to_string(), tile_font.clone(), th.fg);
        let tc = p.layout_no_wrap(c.to_string(), cap_font.clone(), th.fg.gamma_multiply(0.65));
        let top = r.center().y - (tv.size().y + if c.is_empty() { 0.0 } else { tc.size().y }) / 2.0;
        let vh = tv.size().y;
        p.galley(pos2(r.center().x - tv.size().x / 2.0, top), tv, th.fg);
        p.galley(pos2(r.center().x - tc.size().x / 2.0, top + vh), tc, th.fg);
    };
    let load = i18n::pct(12.0);
    if cfg.full_width {
        tile(dock.right() - pad - clock_w, clock_w, &time, &caption);
        tile(dock.right() - pad - clock_w - gap - cpu_w, cpu_w, &load, "CPU");
    } else {
        let sep = cx + 5.0 * k - gap / 2.0;
        p.line_segment([pos2(sep, cy - tile_h / 2.5), pos2(sep, cy + tile_h / 2.5)], Stroke::new(1.0_f32, th.fg.gamma_multiply(0.3)));
        cx += 10.0 * k;
        tile(cx, cpu_w, &load, "CPU");
        tile(cx + cpu_w + gap, clock_w, &time, &caption);
    }
    buttons
}

// ---------------------------------------------------------------- window

impl eframe::App for SettingsApp {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        crate::style_app_window_titled(TITLE);
        // The registry's autostart answer arrived (see `run`); it was never saved meanwhile.
        if self.x.autostart_job.as_ref().is_some_and(|j| j.is_finished()) {
            if let Some(Ok(on)) = self.x.autostart_job.take().map(|j| j.join()) {
                self.cfg.autostart = on;
                self.saved = self.cfg.export();
            }
        }
        // The dock (edit mode, widget order…) wrote the file: show its edits, so a later save here
        // does not write a stale copy back. Not mid-edit: a drag or an open colour picker keeps
        // its unsaved value.
        // Not after a failed save either (its changes wait for the next save, which merges the
        // file), and not on a read error: that would show defaults in place of the real settings.
        let reload = self.wizard.is_none() && ctx.dragged_id().is_none() && !egui::Popup::is_any_open(ctx) && !self.cfg.unsaved() && self.cfg.changed();
        if let Some(cfg) = reload.then(Config::try_load).and_then(Result::ok) {
            let autostart = self.cfg.autostart;
            self.cfg = cfg;
            self.cfg.autostart = autostart;
            i18n::set_lang(&self.cfg.language);
            self.saved = self.cfg.export();
            (self.prev, self.undo_until) = (None, 0.0);
        }
        // Checks the file's time once a second even without input.
        ctx.request_repaint_after(Duration::from_secs(1));
        let (window, dock) = self.themes(ctx);
        // The wizard shows the glass being picked on the window itself.
        let th = if self.wizard.is_some() { self.cfg.theme() } else { window };
        style(ctx, &th);
        // The window is glass like the dock: liquid (with this config's look) or acrylic + tint.
        crate::liquid::set_params(if self.wizard.is_some() { self.cfg.glass() } else { crate::liquid::Params { blur: 10, refract: 14.0, rim: 0.5, prism: false, gloss: 0.0, calm: true, thick: false, clear: 0.0 } });
        let liquid = crate::find_window(TITLE).is_some_and(|h| crate::liquid::paint(ctx, "settings", h, self.cfg.liquid, true, th.tint));
        if !liquid {
            ctx.layer_painter(egui::LayerId::background()).rect_filled(ctx.screen_rect(), 0, th.tint);
        }

        title_bar(ctx, &th);
        resize_edges(ctx);

        if let Some(w) = &mut self.wizard {
            // Finish, or closed with X / Alt+F4: keep the choices made so far, else the wizard
            // would come back on every start.
            if w.show(ctx, &mut self.cfg, th.fg, th.card, th.tint) {
                self.cfg.save();
                ctx.send_viewport_cmd(ViewportCommand::Close);
            } else if ctx.input(|i| i.viewport().close_requested()) {
                self.cfg.save();
            }
            return;
        }

        self.pages(ctx, &th, &dock);
    }
}

/// Fonts and widget style, for the editor's test.
#[cfg(test)]
pub(crate) fn prepare(ctx: &egui::Context, th: &Theme) {
    install_fonts(ctx);
    style(ctx, th);
}

/// egui's own widgets (search box, sliders, buttons, colour picker) in `th`.
fn style(ctx: &egui::Context, th: &Theme) {
    let dark = th.fg.r() > 128;
    ctx.style_mut(|s| {
        s.visuals = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        s.visuals.override_text_color = Some(th.fg);
        s.visuals.panel_fill = Color32::TRANSPARENT;
        s.visuals.extreme_bg_color = th.card;
        s.visuals.selection.bg_fill = th.accent;
        s.visuals.selection.stroke = Stroke::new(1.0_f32, ink_on(th.accent));
        s.visuals.slider_trailing_fill = true;
        s.visuals.widgets.inactive.bg_fill = th.fg.gamma_multiply(0.22); // slider rail
        // Slider handles: the text colour, plain.
        for w in [&mut s.visuals.widgets.inactive, &mut s.visuals.widgets.hovered, &mut s.visuals.widgets.active] {
            w.fg_stroke = Stroke::new(1.0_f32, th.fg);
        }
        s.visuals.hyperlink_color = th.accent;
        s.spacing.item_spacing = vec2(8.0, 6.0);
        // A thin bar beside the cards, never over them.
        s.spacing.scroll = egui::style::ScrollStyle { bar_width: 6.0, bar_inner_margin: 6.0, bar_outer_margin: 0.0, floating: false, ..egui::style::ScrollStyle::thin() };
    });
}

/// Borderless window's own title bar: drag to move, double-click to maximize; minimize, maximize and close buttons.
fn title_bar(ctx: &egui::Context, th: &Theme) {
    egui::TopBottomPanel::top("titlebar").exact_height(32.0).show_separator_line(false).frame(Frame::NONE).show(ctx, |ui| {
        let bar = ui.max_rect();
        let drag = ui.interact(bar, ui.id().with("drag"), Sense::click_and_drag());
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        if drag.double_clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
        } else if drag.drag_started() {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        let mut x = bar.right();
        for (close, max) in [(true, false), (false, true), (false, false)] {
            let r = Rect::from_min_max(pos2(x - 46.0, bar.top()), pos2(x, bar.bottom()));
            x -= 46.0;
            let resp = ui.interact(r, ui.id().with(("caption", close, max)), Sense::click());
            let ink = if resp.hovered() && close { Color32::WHITE } else { th.fg };
            if resp.hovered() {
                ui.painter().rect_filled(r, 0, if close { Color32::from_rgb(196, 43, 28) } else { th.card });
            }
            let c = r.center();
            if close {
                ui.painter().line_segment([c + vec2(-5.0, -5.0), c + vec2(5.0, 5.0)], Stroke::new(1.0_f32, ink));
                ui.painter().line_segment([c + vec2(-5.0, 5.0), c + vec2(5.0, -5.0)], Stroke::new(1.0_f32, ink));
            } else if max {
                let sq = |o: f32, s: f32| Rect::from_center_size(c + vec2(-o, o), Vec2::splat(s));
                ui.painter().rect_stroke(sq(if maximized { 1.0 } else { 0.0 }, if maximized { 8.0 } else { 10.0 }), 1.5, Stroke::new(1.0_f32, ink), StrokeKind::Middle);
                if maximized {
                    ui.painter().add(Shape::line(vec![c + vec2(-3.0, -5.0), c + vec2(5.0, -5.0), c + vec2(5.0, 3.0)], Stroke::new(1.0_f32, ink)));
                }
            } else {
                ui.painter().line_segment([c + vec2(-5.0, 0.0), c + vec2(5.0, 0.0)], Stroke::new(1.0_f32, ink));
            }
            if resp.clicked() {
                ctx.send_viewport_cmd(match (close, max) {
                    (true, _) => ViewportCommand::Close,
                    (_, true) => ViewportCommand::Maximized(!maximized),
                    _ => ViewportCommand::Minimized(true),
                });
            }
        }
    });
}

/// Colours of the settings window itself: a calm, nearly solid dark or light ground whatever the
/// dock's glass is set to (a clear or black dock made this window unreadable).
fn window_theme(dock: &Theme, accent: Color32) -> Theme {
    let dark = dock.fg == Color32::WHITE;
    let bg = if dark { [27, 29, 36] } else { [242, 243, 247] };
    let a = config::ensure_contrast([accent.r(), accent.g(), accent.b()], bg, 3.0);
    Theme {
        fg: if dark { Color32::from_rgb(240, 241, 245) } else { Color32::from_rgb(26, 27, 32) },
        card: if dark { Color32::from_white_alpha(12) } else { Color32::from_black_alpha(10) },
        tint: Color32::from_rgba_unmultiplied(bg[0], bg[1], bg[2], 238),
        accent: Color32::from_rgb(a[0], a[1], a[2]),
        liquid: dock.liquid,
    }
}

/// The window has no frame of its own: its edges resize it.
fn resize_edges(ctx: &egui::Context) {
    use egui::viewport::ResizeDirection as D;
    let (r, maximized) = ctx.input(|i| (i.screen_rect(), i.viewport().maximized.unwrap_or(false)));
    let Some(p) = ctx.pointer_hover_pos().filter(|p| !maximized && r.contains(*p) && ctx.dragged_id().is_none()) else { return };
    const E: f32 = 5.0;
    let (w, e, n, s) = (p.x < r.left() + E, p.x > r.right() - E, p.y < r.top() + E, p.y > r.bottom() - E);
    let (dir, cur) = match (n, s, w, e) {
        (true, _, true, _) => (D::NorthWest, egui::CursorIcon::ResizeNwSe),
        (true, _, _, true) => (D::NorthEast, egui::CursorIcon::ResizeNeSw),
        (_, true, true, _) => (D::SouthWest, egui::CursorIcon::ResizeNeSw),
        (_, true, _, true) => (D::SouthEast, egui::CursorIcon::ResizeNwSe),
        (true, ..) => (D::North, egui::CursorIcon::ResizeVertical),
        (_, true, ..) => (D::South, egui::CursorIcon::ResizeVertical),
        (_, _, true, _) => (D::West, egui::CursorIcon::ResizeHorizontal),
        (_, _, _, true) => (D::East, egui::CursorIcon::ResizeHorizontal),
        _ => return,
    };
    ctx.set_cursor_icon(cur);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
    }
}

impl SettingsApp {
    fn new(mut cfg: Config, wizard: Option<Wizard>, autostart_job: Option<JoinHandle<bool>>) -> Self {
        let saved = cfg.export();
        let (thumb_tx, thumb_rx) = channel();
        let x = Extras { status: String::new(), status_t: 0.0, gifs: None, thumbs: HashMap::new(), thumb_tx, thumb_rx, autostart_job, media: None, editor: None };
        SettingsApp { cfg, section: 0, wizard, query: String::new(), x, saved, prev: None, undo_until: 0.0, accent: Default::default(), fade_reset: false, live: Default::default() }
    }

    /// (window colours, the dock's own colours for its preview)
    fn themes(&mut self, ctx: &egui::Context) -> (Theme, Theme) {
        let mut dock = self.cfg.theme();
        if self.cfg.tint_from_wallpaper {
            if let Some(c) = crate::settings_pages::wallpaper_avg(ctx) {
                dock = crate::wallpaper_theme(dock, c, self.cfg.tint_opacity);
            }
        }
        if self.cfg.accent_live && self.cfg.accent.is_none() {
            self.accent.tick(None);
            if let Some(c) = self.accent.pick(None) {
                dock.accent = Color32::from_rgb(c[0], c[1], c[2]);
            }
        }
        crate::force_text(&mut dock, self.cfg.text_color);
        // The dock's text may follow a bright wallpaper; the window goes by the chosen glass.
        let window = window_theme(&Theme { fg: self.cfg.theme().fg, ..dock }, dock.accent);
        (window, dock)
    }

    /// Everything but the wizard and the window's own frame.
    fn pages(&mut self, ctx: &egui::Context, th: &Theme, dock: &Theme) {
        if let Some(ed) = &mut self.x.editor {
            let frame = Frame::NONE.inner_margin(Margin { left: 18, right: 14, top: 2, bottom: 0 });
            let done = egui::CentralPanel::default().frame(frame).show(ctx, |ui| ed.show(ui, th)).inner;
            if let Some(done) = done {
                self.x.editor = None;
                self.fade_reset = true;
                if let crate::editor::Done::Use(file, size) = done {
                    self.x.thumbs.remove(&file);
                    self.x.gifs = None;
                    self.cfg.sticker_size = size;
                    self.cfg.set_paths("sticker", &[file.to_string_lossy().into_owned()]);
                    self.cfg.set_widget("sticker", true);
                    // Tells the dock to read the picture's edit again.
                    let rev = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
                    self.cfg.set_paths("sticker.rev", &[rev.to_string()]);
                    self.save(ctx.input(|i| i.time));
                }
            }
            return;
        }
        // Ctrl+F: to the search box. Esc: out of the search.
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("settings-search")));
        }
        if !self.query.is_empty() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.query.clear();
        }
        egui::SidePanel::left("nav")
            .exact_width(236.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::NONE.inner_margin(Margin { left: 14, right: 10, top: 0, bottom: 10 }))
            .show(ctx, |ui| self.sidebar(ui, th));
        // Maximized: a centred column, so a switch stays near its label.
        let side = ((ctx.screen_rect().width() - 236.0 - 1100.0) / 2.0).max(0.0);
        egui::CentralPanel::default()
            .frame(Frame::NONE.inner_margin(Margin { left: 18, right: 14, top: 0, bottom: 0 }))
            .show(ctx, |ui| {
                let r = ui.max_rect().shrink2(vec2(side, 0.0));
                self.content(&mut ui.new_child(UiBuilder::new().max_rect(r)), th, dock)
            });
        self.toast(ctx, th);
    }

    /// Result of the last import / export / failed save: a note over the page for 5 s.
    fn toast(&mut self, ctx: &egui::Context, th: &Theme) {
        if self.x.status.is_empty() {
            return;
        }
        let left = self.x.status_t + 5.0 - ctx.input(|i| i.time);
        if left <= 0.0 {
            self.x.status.clear();
            return;
        }
        ctx.request_repaint_after(Duration::from_secs_f64(left));
        egui::Area::new(egui::Id::new("toast")).order(egui::Order::Foreground).anchor(Align2::CENTER_BOTTOM, vec2(118.0, -18.0)).interactable(false).show(ctx, |ui| {
            Frame::NONE.fill(th.accent).corner_radius(8).inner_margin(Margin::symmetric(16, 10)).show(ui, |ui| {
                ui.set_max_width(560.0);
                ui.label(RichText::new(&self.x.status).size(13.0).color(ink_on(th.accent)));
            });
        });
    }

    fn open(&mut self, i: usize) {
        self.fade_reset |= self.section != i;
        self.section = i;
        self.query.clear();
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, th: &Theme) {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
            logo(ui.painter(), r);
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(RichText::new("LiqWin").font(semibold(15.0)));
                ui.label(RichText::new(t("set.title")).size(12.0).color(th.fg.gamma_multiply(0.7)));
            });
        });
        ui.add_space(14.0);
        // Search box.
        Frame::NONE
            .fill(th.card)
            .stroke(Stroke::new(1.0_f32, th.fg.gamma_multiply(0.14)))
            .corner_radius(6)
            .inner_margin(Margin { left: 30, right: 8, top: 7, bottom: 7 })
            .show(ui, |ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .id(egui::Id::new("settings-search"))
                        .hint_text(RichText::new(l("Ayar bul", "Find a setting")).color(th.fg.gamma_multiply(0.55)))
                        .frame(false)
                        .desired_width(ui.available_width()),
                );
                let c = edit.rect.left_center() + vec2(-16.0, -1.0);
                ui.painter().circle_stroke(c, 5.0, Stroke::new(1.4_f32, th.fg.gamma_multiply(0.7)));
                ui.painter().line_segment([c + vec2(3.6, 3.6), c + vec2(7.0, 7.0)], Stroke::new(1.6_f32, th.fg.gamma_multiply(0.7)));
            });
        ui.add_space(12.0);
        let mut open = None;
        egui::ScrollArea::vertical().id_salt("nav").auto_shrink([false, false]).scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(ui, |ui| {
            for (i, sec) in SECTIONS.iter().enumerate() {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                let selected = self.section == i && self.query.trim().is_empty();
                if selected {
                    ui.painter().rect_filled(r, 6, th.card.gamma_multiply(1.8));
                    let bar = Rect::from_center_size(pos2(r.left() + 2.0, r.center().y), vec2(3.0, 16.0));
                    ui.painter().rect_filled(bar, 1.5, th.accent);
                } else if resp.hovered() {
                    ui.painter().rect_filled(r, 6, th.card);
                }
                nav_icon(ui.painter(), pos2(r.left() + 22.0, r.center().y), sec, if selected { th.accent } else { th.fg.gamma_multiply(0.85) });
                ui.painter().text(pos2(r.left() + 44.0, r.center().y), Align2::LEFT_CENTER, t(&format!("sec.{sec}")), FontId::proportional(14.0), th.fg);
                if resp.clicked() {
                    open = Some(i);
                }
                ui.add_space(-2.0);
            }
        });
        if let Some(i) = open {
            self.open(i);
        }
    }

    /// Saves `cfg`, keeping the state before it for Undo (shown for 8 s).
    fn save(&mut self, now: f64) {
        self.prev = Some(std::mem::take(&mut self.saved));
        self.cfg.save();
        if let Some(e) = config::last_save_error() {
            self.x.status = format!("{}: {e}", l("Kaydedilemedi", "Could not save"));
            self.x.status_t = now;
        }
        self.saved = self.cfg.export();
        self.undo_until = now + 8.0;
    }

    fn content(&mut self, ui: &mut egui::Ui, th: &Theme, dock: &Theme) {
        let sec = SECTIONS[self.section];
        let searching = !self.query.trim().is_empty();
        let now = ui.input(|i| i.time);
        ui.horizontal(|ui| {
            let title = if searching { l("Arama sonuçları", "Search results").to_string() } else { t(&format!("sec.{sec}")).to_string() };
            ui.label(RichText::new(title).font(semibold(24.0)));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(8.0);
                if !searching && !config::TOOL_SECTIONS.contains(&sec) && button(ui, l("Varsayılana sıfırla", "Reset to defaults"), th, false) {
                    let autostart = self.cfg.autostart;
                    self.cfg.reset_section(sec);
                    if self.cfg.autostart != autostart {
                        self.x.set_autostart(self.cfg.autostart);
                    }
                    i18n::set_lang(&self.cfg.language);
                    self.save(now);
                }
                if now < self.undo_until && self.prev.is_some() {
                    ui.ctx().request_repaint_after(Duration::from_secs_f64(self.undo_until - now));
                    if button(ui, l("Geri al", "Undo"), th, true) {
                        let autostart = self.cfg.autostart;
                        if let Some(prev) = self.prev.take() {
                            self.cfg.import(&prev);
                        }
                        if self.cfg.autostart != autostart {
                            self.x.set_autostart(self.cfg.autostart);
                        }
                        i18n::set_lang(&self.cfg.language);
                        self.cfg.save();
                        self.saved = self.cfg.export();
                        self.undo_until = 0.0;
                    }
                }
            });
        });
        ui.add_space(8.0);
        // Short fade + slide-up of the page after a section change.
        let fade = egui::Id::new("page_fade");
        if std::mem::take(&mut self.fade_reset) {
            ui.ctx().animate_value_with_time(fade, 0.0, 0.0);
        }
        let k = ui.ctx().animate_value_with_time(fade, 1.0, 0.18);
        ui.multiply_opacity(k);
        ui.add_space((1.0 - k) * 14.0);
        // The live dock stays above the scrolling cards on the pages that change its look.
        if !searching && ["appearance", "glass", "dock"].contains(&sec) {
            preview(ui, &self.cfg, dock, 128.0);
            ui.add_space(8.0);
        }
        let mut page = Page::new(&self.query, *th);
        // Each page keeps its own scroll position.
        egui::ScrollArea::vertical().id_salt(if searching { "search" } else { sec }).auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            if searching {
                for i in 0..SECTIONS.len() {
                    page.page_link(ui, i);
                }
                for s in SECTIONS {
                    page.heading = Some(t(&format!("sec.{s}")).to_string());
                    page.caption = None;
                    section(&mut self.cfg, &mut page, ui, s, &mut self.x);
                }
                if page.shown == 0 {
                    empty_state(ui, th, crate::icons::Icon::Search, l("Eşleşen ayar yok", "No matching settings"), None);
                }
            } else {
                section(&mut self.cfg, &mut page, ui, sec, &mut self.x);
            }
            ui.add_space(18.0);
        });
        if let Some(i) = page.goto {
            self.open(i);
        }
        if page.changed {
            self.save(now);
        } else if ui.ctx().dragged_id().is_some() && now - self.live.0 > 0.1 {
            // A slider or colour being dragged shows on the dock right away. `saved` stays what it
            // was before the drag, so Undo goes back there and not to a step in between.
            let text = self.cfg.export();
            if text != self.saved && text != self.live.1 {
                self.live = (now, text);
                self.cfg.save();
            }
        }
    }
}

const _: () = assert!(config::SIZES.len() == SIZE_KEYS.len());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_folds_turkish_i_and_finds_both_languages() {
        assert_eq!(fold("İlk IŞIK ılık"), "ilk işik ilik");
        let _lock = i18n::TEST_LOCK.lock();
        i18n::set_lang("en");
        let s = l("Kapalı", "Off");
        assert_eq!(other(s), Some("Kapalı"));
        let p = Page::new("kapali", Config::parse("").theme());
        assert!(p.matches(&[s]) && !p.matches(&["Off-ish", ""]));
        i18n::set_lang("tr");
    }

    #[test]
    fn import_needs_known_keys_and_reads_autostart() {
        assert!(!has_known_keys("hello=1\nfoo bar\n"));
        assert!(has_known_keys("\u{feff}blur=3\n") && has_known_keys("widget.cpu=0") && has_known_keys("order=clock"));
        assert_eq!(imported_autostart("blur=3\n autostart = 1\n"), Some(true));
        assert_eq!(imported_autostart("autostart=0"), Some(false));
        assert_eq!(imported_autostart("blur=3"), None);
    }

    /// Every page to `target/shots/set-*.png`: `cargo test shots_settings -- --ignored`. Reads this
    /// PC's settings, writes none.
    #[test]
    #[ignore]
    fn shots_settings() {
        let _ = std::fs::create_dir_all("target/shots");
        let shot = |name: &str, sec: usize, query: &str, size: Vec2, tweak: &str| {
            let mut cfg = Config::load();
            if !tweak.is_empty() {
                crate::settings_pages::apply_preset(&mut cfg, tweak);
            }
            i18n::set_lang(&cfg.language);
            let mut app = SettingsApp::new(cfg, None, None);
            (app.section, app.query) = (sec, query.to_string());
            if name == "editor" {
                // The library's first picture.
                app.x.editor = crate::sticker::library().into_iter().next().map(|f| crate::editor::Editor::open(f, 50.0, &egui::Context::default()));
            }
            let mut started = false;
            let mut h = egui_kittest::Harness::builder().with_size(size).with_pixels_per_point(1.0).wgpu().build(move |ctx| {
                if !std::mem::replace(&mut started, true) {
                    install_fonts(ctx);
                    crate::settings_pages::load_wallpaper(ctx);
                    return; // the fonts are there from the next frame on
                }
                let (th, dock) = app.themes(ctx);
                style(ctx, &th);
                ctx.layer_painter(egui::LayerId::background()).rect_filled(ctx.screen_rect(), 0, th.tint.to_opaque());
                title_bar(ctx, &th);
                app.pages(ctx, &th, &dock);
            });
            h.run_steps(2);
            std::thread::sleep(Duration::from_millis(1500)); // wallpaper, accent, thumbnails
            h.run_steps(30);
            h.render().unwrap().save(format!("target/shots/set-{name}.png")).unwrap();
        };
        let tall = vec2(1000.0, 1500.0);
        std::thread::scope(|s| {
            for part in 0..4 {
                s.spawn(move || (0..SECTIONS.len()).filter(|i| i % 4 == part).for_each(|i| {
                    // A thread each: the icon cache is per thread, and its textures belong to one window.
                    std::thread::scope(|s| s.spawn(|| shot(SECTIONS[i], i, "", tall, "")).join().unwrap());
                }));
            }
        });
        std::thread::scope(|s| {
            s.spawn(|| shot("small", 0, "", vec2(780.0, 540.0), ""));
            s.spawn(|| shot("editor", 3, "", vec2(780.0, 540.0), ""));
            s.spawn(|| shot("library", 3, ".mp4", vec2(1000.0, 700.0), ""));
            s.spawn(|| shot("start", 0, "Start button", vec2(1000.0, 700.0), "start_look=color\nstart_rgb=#ff4f8b\nstart_anim=spin\n"));
            s.spawn(|| shot("search", 0, "müzik", vec2(1000.0, 700.0), ""));
            s.spawn(|| shot("light", 2, "", vec2(1000.0, 700.0), "tint=1\ntint_from_wallpaper=0\nmagnify=0\nfull_width=1\n"));
        });
    }

    /// The mini dock alone, large, for the README: target/shots/hero.png.
    #[test]
    #[ignore]
    fn shot_hero() {
        let cfg = Config::load();
        i18n::set_lang(&cfg.language);
        let mut started = false;
        let mut h = egui_kittest::Harness::builder().with_size(vec2(560.0, 128.0)).with_pixels_per_point(3.0).wgpu().build(move |ctx| {
            if !std::mem::replace(&mut started, true) {
                install_fonts(ctx);
                return crate::settings_pages::load_wallpaper(ctx);
            }
            let th = cfg.theme();
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| preview(ui, &cfg, &th, 128.0));
        });
        h.run_steps(2);
        std::thread::sleep(Duration::from_millis(1500));
        h.run_steps(30);
        h.render().unwrap().save("target/shots/hero.png").unwrap();
    }

    /// Films for the README, 25 fps, `target/film/<name>/000.png` and on: the pointer over the dock,
    /// a window into its button and back, a window dragged. `LGW_WINDOW`: a picture of a window.
    #[test]
    #[ignore]
    fn film_dock() {
        let cfg = Config::load();
        i18n::set_lang(&cfg.language);
        let scene = vec2(800.0, 450.0);
        let win = Rect::from_min_size(pos2(205.0, 24.0), vec2(390.0, 300.0));
        let shot = std::env::var_os("LGW_WINDOW").and_then(|f| crate::media::picture(&std::fs::read(f).unwrap(), 1000)).unwrap();
        const PPP: f32 = 2.0;
        let smooth = |t: f32| { let t = t.clamp(0.0, 1.0); t * t * (3.0 - 2.0 * t) };
        for (name, size, secs) in [("hover", vec2(560.0, 128.0), 4.4_f32), ("genie", scene, 3.6), ("drag", scene, 4.0), ("start", vec2(560.0, 128.0), 4.6)] {
            // One film per run (`LGW_FILM`): the icon cache belongs to one window.
            if std::env::var("LGW_FILM").is_ok_and(|f| f != name) {
                continue;
            }
            let mut cfg = Config::load();
            let shot = shot.clone();
            // Filmed step by step, not in real time: every frame is 40 ms.
            let clock = std::rc::Rc::new(std::cell::Cell::new(-1.0_f32));
            let now = clock.clone();
            let (mut started, mut tex, mut fly, mut flown) = (false, None, None::<egui::TextureHandle>, None::<crate::genie::Film>);
            let (mut pos, mut vel) = (Vec::new(), Vec::new());
            let pointer = move |t: f32| match name {
                // In from the left, along the icons, out over the top.
                "hover" => {
                    let k = smooth((t - 0.5) / 2.9);
                    let out = smooth((t - 3.5) / 0.5);
                    pos2(100.0 + 285.0 * k, 104.0 - 70.0 * out + 30.0 * (1.0 - smooth(t / 0.5)))
                }
                "drag" => {
                    let a = smooth((t - 0.3) / 0.45) * 150.0 - smooth((t - 1.0) / 0.5) * 300.0 + smooth((t - 1.8) / 0.55) * 150.0;
                    let b = smooth((t - 0.9) / 0.5) * 60.0 - smooth((t - 1.9) / 0.5) * 60.0;
                    win.min + vec2(200.0 + a, 14.0 + b)
                }
                _ => pos2(-50.0, -50.0),
            };
            let mut h = egui_kittest::Harness::builder().with_size(size).with_pixels_per_point(PPP).with_step_dt(0.04).wgpu().build(move |ctx| {
                if !std::mem::replace(&mut started, true) {
                    install_fonts(ctx);
                    tex = Some(ctx.load_texture("window", shot.clone(), Default::default()));
                    return crate::settings_pages::load_wallpaper(ctx);
                }
                let (t, th, tex) = (now.get(), cfg.theme(), tex.as_ref().unwrap());
                if name == "start" {
                    // Another animation picked plays it: the panes, a colour, a photo.
                    let step = ((t - 0.5) / 1.4).floor();
                    cfg.start_anim = if step < 0.0 { 3 } else { (step as usize).min(2) };
                    cfg.start_look = cfg.start_anim % 3;
                    cfg.start_rgb = Some([0, 214, 170]);
                    cfg.set_paths("start.pic", &[std::env::var("LGW_PHOTO").unwrap_or_default()]);
                }
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| {
                    let buttons = preview(ui, &cfg, &th, size.y);
                    let p = ui.painter();
                    let shadow = |r: Rect| egui::epaint::Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(110) }.as_shape(r, 8);
                    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                    match name {
                        "genie" => {
                            let film = flown.get_or_insert_with(|| {
                                let px = |r: Rect| [r.left(), r.top(), r.right(), r.bottom()].map(|v| v * PPP);
                                crate::genie::Film::new(px(win), px(buttons[1].shrink(6.0)), &shot)
                            });
                            // Down at 0.6 s, up again at 1.9 s, at half speed to be seen.
                            let k = if t < 1.9 { ((t - 0.6) / 0.8).clamp(0.0, 1.0) } else { 1.0 - crate::genie::restore_ease(((t - 1.9) / 0.8).min(1.0)) };
                            if k == 0.0 {
                                p.add(shadow(win));
                                p.image(tex.id(), win, uv, Color32::WHITE);
                            } else if k < 1.0 {
                                let (img, at) = film.frame(k);
                                let r = Rect::from_min_size(pos2(at.0, at.1) / PPP, vec2(img.width() as f32, img.height() as f32) / PPP);
                                let f = fly.get_or_insert_with(|| ctx.load_texture("fly", img.clone(), Default::default()));
                                f.set(img, Default::default());
                                p.image(f.id(), r, uv, Color32::WHITE);
                            }
                        }
                        "drag" => {
                            let at = pointer(t);
                            let r = win.translate(at - pointer(0.0));
                            let rest = crate::cloth::grid(r.left(), r.top(), r.width(), r.height());
                            if pos.is_empty() || t <= 0.0 {
                                (pos, vel) = (rest.clone(), vec![(0.0, 0.0); rest.len()]);
                            }
                            for _ in 0..5 {
                                crate::minanim::mesh_step(&mut pos, &mut vel, &rest, (at.x, at.y), (r.width() * 0.45, r.height()), crate::minanim::drag_params(0), 0.008);
                            }
                            p.add(shadow(Rect::from_min_max(pos2(pos[0].0.max(pos[(crate::cloth::GX + 1) * crate::cloth::GY].0), pos[0].1), { let q = pos[pos.len() - 1]; pos2(q.0.min(pos[crate::cloth::GX].0), q.1) })));
                            let (gx, gy) = (crate::cloth::GX, crate::cloth::GY);
                            let mut m = egui::Mesh::with_texture(tex.id());
                            for (i, q) in pos.iter().enumerate() {
                                let uv = pos2((i % (gx + 1)) as f32 / gx as f32, (i / (gx + 1)) as f32 / gy as f32);
                                m.vertices.push(egui::epaint::Vertex { pos: pos2(q.0, q.1), uv, color: Color32::WHITE });
                            }
                            for j in 0..gy as u32 {
                                for i in 0..gx as u32 {
                                    let a = j * (gx as u32 + 1) + i;
                                    let b = a + gx as u32 + 1;
                                    m.add_triangle(a, a + 1, b);
                                    m.add_triangle(a + 1, b + 1, b);
                                }
                            }
                            p.add(m);
                        }
                        _ => {}
                    }
                    // The pointer.
                    let at = pointer(t);
                    if at.x > 0.0 && t >= 0.0 {
                        pointer_arrow(p, at);
                    }
                });
            });
            h.run_steps(2);
            std::thread::sleep(Duration::from_millis(1500));
            h.run_steps(10);
            let dir = format!("target/film/{name}");
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            for i in 0..(secs * 25.0) as u32 {
                let t = i as f32 * 0.04;
                clock.set(t);
                if name == "hover" {
                    h.input_mut().events.push(egui::Event::PointerMoved(pointer(t)));
                }
                h.step();
                h.render().unwrap().save(format!("{dir}/{i:03}.png")).unwrap();
            }
        }
    }

    /// Real clicks and drags on the pages, on a copy of this PC's settings:
    /// `cargo test clicks_settings -- --ignored` (alone: it points LGW_CONFIG at the copy).
    #[test]
    #[ignore]
    fn clicks_settings() {
        let copy = std::env::temp_dir().join("lgw-clicks-config.txt");
        let mut cfg = Config::load();
        std::fs::write(&copy, cfg.export()).unwrap();
        unsafe { std::env::set_var("LGW_CONFIG", &copy) };
        cfg = Config::load();
        i18n::set_lang("tr");
        cfg.language = "tr".into();
        (cfg.group_apps, cfg.previews, cfg.preview_delay, cfg.blur, cfg.tint_from_wallpaper, cfg.accent) = (true, true, 400.0, 5.0, true, None);
        let mut app = SettingsApp::new(cfg, None, None);
        app.section = SECTIONS.iter().position(|s| *s == "behaviour").unwrap();
        let mut started = false;
        let ui = move |ctx: &egui::Context, app: &mut SettingsApp| {
            if !std::mem::replace(&mut started, true) {
                return install_fonts(ctx);
            }
            let (th, dock) = app.themes(ctx);
            style(ctx, &th);
            title_bar(ctx, &th);
            app.pages(ctx, &th, &dock);
        };
        let mut h = egui_kittest::Harness::builder().with_size(vec2(1000.0, 1500.0)).with_step_dt(1.0 / 60.0).build_state(ui, app);
        let press = |h: &mut egui_kittest::Harness<SettingsApp>, p: Pos2, pressed: bool| {
            h.input_mut().events.push(egui::Event::PointerMoved(p));
            h.input_mut().events.push(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
            h.run_steps(2);
        };
        let drag = |h: &mut egui_kittest::Harness<SettingsApp>, a: Pos2, b: Pos2| {
            h.input_mut().events.push(egui::Event::PointerMoved(a));
            h.run_steps(2);
            press(h, a, true);
            h.input_mut().events.push(egui::Event::PointerMoved(b));
            h.run_steps(2);
            press(h, b, false);
            h.run_steps(20);
        };
        let click = |h: &mut egui_kittest::Harness<SettingsApp>, x: f32, y: f32| drag(h, pos2(x, y), pos2(x, y));
        let nav = |h: &mut egui_kittest::Harness<SettingsApp>, sec: &str| click(h, 100.0, 162.0 + 40.0 * SECTIONS.iter().position(|s| *s == sec).unwrap() as f32);
        h.run_steps(20);

        click(&mut h, 300.0, 467.0); // the card
        assert!(!h.state().cfg.group_apps);
        click(&mut h, 948.0, 467.0); // its switch
        assert!(h.state().cfg.group_apps);
        click(&mut h, 300.0, 528.0);
        assert!(!h.state().cfg.previews);
        drag(&mut h, pos2(770.0, 586.0), pos2(850.0, 586.0)); // locked while previews are off
        assert_eq!(h.state().cfg.preview_delay, 400.0);

        nav(&mut h, "glass");
        assert_eq!(SECTIONS[h.state().section], "glass");
        drag(&mut h, pos2(807.0, 373.0), pos2(860.0, 373.0)); // blur
        let blur = h.state().cfg.blur;
        assert!(blur > 7.0, "{blur}");
        assert_eq!(Config::load().blur, blur, "saved on release");
        click(&mut h, 717.0, 373.0); // back to its default
        assert_eq!(h.state().cfg.blur, 4.0);

        nav(&mut h, "appearance");
        click(&mut h, 658.0, 428.0); // colour source: my pick
        assert!(!h.state().cfg.tint_from_wallpaper);
        click(&mut h, 940.0, 730.0); // accent: custom
        assert!(h.state().cfg.accent.is_some());
        click(&mut h, 814.0, 730.0); // accent: lively again
        assert!(h.state().cfg.accent.is_none() && Config::load().accent_live);

        h.state_mut().query = "müzik".into();
        h.run_steps(5);
        click(&mut h, 500.0, 100.0); // the page's own card
        assert!(SECTIONS[h.state().section] == "music" && h.state().query.is_empty());

        nav(&mut h, "clock");
        let seconds = h.state().cfg.clock_seconds;
        click(&mut h, 300.0, 252.0);
        assert_ne!(h.state().cfg.clock_seconds, seconds);
        click(&mut h, 830.0, 48.0); // undo, left of the reset button
        assert_eq!(h.state().cfg.clock_seconds, seconds);
        assert_eq!(h.state().cfg.language, "tr");
        h.state_mut().cfg.reset_section("system");
        assert_eq!(h.state().cfg.language, "tr");
        let _ = std::fs::remove_file(copy);
    }
}
