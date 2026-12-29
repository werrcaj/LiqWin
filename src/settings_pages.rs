//! Extra pages of the settings window: look presets, pinned apps, screen time history and a live
//! music player preview. Each `pub fn` draws one page body; a `bool` result = the config changed
//! (the caller saves).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, FontId, Frame, Layout, Margin, Painter, Rect, RichText, Sense, Shape, Stroke,
    StrokeKind, TextureHandle, TextureOptions, UiBuilder, Vec2,
};

use crate::config::{Config, INDICATORS};
use crate::i18n::{l, t};
use crate::icons::{self, Icon};
use crate::media::Media;
use crate::popup::Theme;
use crate::settings_app::{button, semibold, toggle};

// ---------------------------------------------------------------- presets

/// Look keys every preset sets (to these values unless it overrides them), so switching presets
/// fully replaces the previous look. Never pins, order, widgets, position, autostart or language.
pub const LOOK_BASE: &str = "tint=0\ntint_rgb=\naccent=\nfollow_system_theme=0\ntint_from_wallpaper=0\ntint_day_night=0\ntext_color=auto\n\
dock_size=medium\ncorner=rounded\nliquid=1\nblur=4\nrefraction=26\nrim=1\nchromatic=1\ntint_opacity=1\ngloss=1\nbulge=1\nthick=0\ntransparency=50\n\
icon_size=26\ntile_height=44\nspacing=6\npadding=8\nmagnify=1\nmagnify_amount=1.3\nindicator=dots\n";

/// (Turkish name, English name, overrides of `LOOK_BASE`). Values are written the way the config
/// saves them, so "is this preset active" is a plain line comparison.
pub const PRESETS: [(&str, &str, &str); 5] = [
    (
        "Sade",
        "Minimal",
        "tint_rgb=#202024\naccent=#d0d0d8\nliquid=0\nblur=6\nrim=0.4\nchromatic=0\ngloss=0\nbulge=0\ntint_opacity=0.8\n\
dock_size=small\nicon_size=22\ntile_height=36\nspacing=4\npadding=6\nmagnify=0\nindicator=none\n",
    ),
    ("macOS", "macOS", "tint=1\naccent=#0a84ff\nblur=8\nchromatic=0\nicon_size=34\ntile_height=48\nspacing=4\nmagnify_amount=1.6\n"),
    (
        "Oyuncu RGB",
        "Gamer RGB",
        "tint_rgb=#120a24\naccent=#ff2bd6\ncorner=square\nblur=2\nrefraction=40\nrim=2\ngloss=2\ntint_opacity=1.4\nindicator=numbers\n",
    ),
    ("Şeffaf cam", "Clear glass", "tint_opacity=0.2\nblur=0\nrefraction=40\nrim=1\ngloss=0\ncorner=glass\nthick=1\n"),
    (
        "Koyu akrilik",
        "Dark acrylic",
        "tint_rgb=#141418\nliquid=0\nblur=12\ntint_opacity=1.6\nrim=0.6\nchromatic=0\ngloss=0.5\n",
    ),
];

fn pairs(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim(), v.trim()))
}

/// `LOOK_BASE` with a preset's overrides: one `key=value` line per key.
fn preset_text(body: &str) -> String {
    let mut out: Vec<(&str, &str)> = Vec::new();
    for (k, v) in pairs(LOOK_BASE).chain(pairs(body)) {
        match out.iter_mut().find(|e| e.0 == k) {
            Some(e) => e.1 = v,
            None => out.push((k, v)),
        }
    }
    out.iter().map(|(k, v)| format!("{k}={v}\n")).collect()
}

/// Puts preset `body` on top of `cfg` with `Config::import` (which replaces everything): the rest
/// of the current file goes in unchanged, so only the preset's keys change.
pub fn apply_preset(cfg: &mut Config, body: &str) {
    let look = preset_text(body);
    let keys: Vec<&str> = pairs(&look).map(|p| p.0).collect();
    let mut text: String = cfg
        .export()
        .lines()
        .filter(|line| !line.split_once('=').is_some_and(|(k, _)| keys.contains(&k.trim())))
        .map(|line| format!("{line}\n"))
        .collect();
    text.push_str(&look);
    cfg.import(&text);
}

/// Row of preset cards, each a mini dock in its look; a click applies it.
pub fn presets(ui: &mut egui::Ui, cfg: &mut Config, th: &Theme) -> bool {
    let current = cfg.export();
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = vec2(10.0, 10.0);
        let w = ((ui.available_width() - 2.0 - 10.0 * (PRESETS.len() - 1) as f32) / PRESETS.len() as f32).floor();
        ui.add_space(1.0);
        for &(tr, en, body) in PRESETS.iter() {
            let look = preset_text(body);
            let active = look.lines().all(|line| current.lines().any(|c| c == line));
            let (r, resp) = ui.allocate_exact_size(vec2(w, 98.0), Sense::click());
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            let art = Rect::from_min_size(r.min, vec2(r.width(), 74.0));
            let p = ui.painter();
            mini_dock(p, art, &Config::parse(&look));
            let ring = if active {
                Stroke::new(2.5_f32, th.accent)
            } else if resp.hovered() {
                Stroke::new(1.5_f32, th.fg.gamma_multiply(0.5))
            } else {
                Stroke::new(1.0_f32, th.fg.gamma_multiply(0.12))
            };
            p.rect_stroke(art, 8, ring, StrokeKind::Outside);
            p.text(pos2(r.center().x, r.bottom() - 10.0), Align2::CENTER_CENTER, l(tr, en), FontId::proportional(13.0), th.fg);
            if resp.clicked() {
                picked = Some(body);
            }
        }
    });
    if let Some(body) = picked {
        apply_preset(cfg, body);
    }
    picked.is_some()
}

/// Context data keys of the wallpaper's texture and of its colour behind the dock (`load_wallpaper`).
fn wall_id() -> egui::Id {
    egui::Id::new("settings-wallpaper")
}

/// Decode the desktop wallpaper off the UI thread for the previews.
pub fn load_wallpaper(ctx: &egui::Context) {
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let Some(img) = std::fs::read(crate::accent::wallpaper_file()).ok().and_then(|b| crate::media::picture(&b, 1440)) else { return };
        // The dock sits over the bottom twentieth or so.
        let strip = &img.pixels[img.pixels.len() / 20 * 19..];
        let n = strip.len().max(1) as u32;
        let avg = [0, 1, 2].map(|i| (strip.iter().map(|c| c[i] as u32).sum::<u32>() / n) as u8);
        let tex = ctx.load_texture("settings-wallpaper", img, TextureOptions::LINEAR);
        ctx.data_mut(|d| {
            d.insert_temp(wall_id(), tex);
            d.insert_temp(wall_id(), avg);
        });
        ctx.request_repaint();
    });
}

/// Colour of the wallpaper behind the dock, once `load_wallpaper` has it.
pub fn wallpaper_avg(ctx: &egui::Context) -> Option<[u8; 3]> {
    ctx.data(|d| d.get_temp(wall_id()))
}

/// The user's wallpaper filling `r` (its bottom, or its top for a dock up there); a painted
/// gradient until it is loaded, or when there is no picture.
pub fn wallpaper(p: &Painter, r: Rect, top: bool) {
    if let Some(tex) = p.ctx().data(|d| d.get_temp::<TextureHandle>(wall_id())) {
        let s = tex.size_vec2();
        let (kw, kh) = (r.width() / s.x, r.height() / s.y);
        let k = kw.max(kh);
        let uv = vec2(kw / k, kh / k);
        let min = pos2((1.0 - uv.x) / 2.0, if top { 0.0 } else { 1.0 - uv.y });
        p.add(egui::epaint::RectShape::filled(r, 8, Color32::WHITE).with_texture(tex.id(), Rect::from_min_size(min, uv)));
        return;
    }
    let mut mesh = egui::Mesh::default();
    let cols = [(38, 76, 170), (90, 70, 190), (150, 90, 170), (40, 130, 170)];
    for (corner, c) in [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()].into_iter().zip(cols) {
        mesh.colored_vertex(corner, Color32::from_rgb(c.0, c.1, c.2));
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(Shape::mesh(mesh));
}

/// Icons of the first `n` apps on the dock, for the live preview.
pub fn dock_icons(ctx: &egui::Context, cfg: &Config, n: usize) -> Vec<TextureHandle> {
    let hide = cfg.paths("pins.hide");
    pins(ctx, cfg).iter().filter(|p| !hide.iter().any(|h| same(h, p))).filter_map(|p| icon(ctx, p)).take(n).collect()
}

/// Five-app dock in `c`'s look (tint, accent, corners, glass rim, gloss, size, magnify, indicator).
fn mini_dock(p: &Painter, r: Rect, c: &Config) {
    let th = c.theme();
    let p = p.with_clip_rect(r);
    wallpaper(&p, r, false);
    let k = 0.5 * c.scale() * (r.width() / 156.0).min(1.0);
    let (icon, gap, pad) = (c.icon_size * k, c.spacing * k, c.padding * k);
    let w = (5.0 * icon + 4.0 * gap + 2.0 * pad).min(r.width() - 12.0);
    let h = icon + 2.0 * pad + 4.0;
    let dock = Rect::from_center_size(pos2(r.center().x, r.bottom() - 8.0 - h / 2.0), vec2(w, h));
    let radius = c.corner_radius(h).unwrap_or(5.0);
    p.rect_filled(dock, radius, Color32::from_white_alpha((10.0 + c.blur * 3.0) as u8));
    p.rect_filled(dock, radius, th.tint);
    if c.liquid {
        let rim = (c.rim * 90.0).min(255.0) as u8;
        p.rect_stroke(dock, radius, Stroke::new(1.0_f32, Color32::from_white_alpha(rim)), StrokeKind::Inside);
        if c.chromatic {
            p.rect_stroke(dock.shrink(1.0), radius, Stroke::new(0.8_f32, Color32::from_rgba_unmultiplied(120, 180, 255, rim / 3)), StrokeKind::Inside);
        }
    }
    if c.gloss > 0.0 {
        let y = dock.top() + 1.5;
        let inset = radius.min(dock.width() / 3.0).max(3.0);
        let a = (c.gloss * 45.0).min(255.0) as u8;
        p.line_segment([pos2(dock.left() + inset, y), pos2(dock.right() - inset, y)], Stroke::new(1.0_f32, Color32::from_white_alpha(a)));
    }
    let cols = [(230, 80, 70), (70, 160, 240), (250, 190, 60), (90, 200, 120), (160, 100, 230)];
    let mut x = dock.left() + pad;
    for (i, col) in cols.iter().enumerate() {
        // The middle icon is "hovered": magnified and lifted.
        let s = if i == 2 && c.magnify { icon * c.magnify_amount } else { icon };
        let ir = Rect::from_center_size(pos2(x + icon / 2.0, dock.center().y - (s - icon) / 2.0 - 1.0), Vec2::splat(s));
        p.rect_filled(ir, s * 0.22, Color32::from_rgb(col.0, col.1, col.2));
        let yb = dock.bottom() - 2.0;
        match INDICATORS[c.indicator] {
            "dots" if i < 2 => {
                p.rect_filled(Rect::from_center_size(pos2(ir.center().x, yb), vec2(if i == 0 { 7.0 } else { 2.0 }, 1.6)), 0.8, if i == 0 { th.accent } else { th.fg });
            }
            "numbers" if i < 2 => {
                p.text(pos2(ir.center().x, dock.bottom()), Align2::CENTER_BOTTOM, (i + 1).to_string(), FontId::proportional(6.0), if i == 0 { th.accent } else { th.fg });
            }
            _ => {}
        }
        x += icon + gap;
    }
}

// ---------------------------------------------------------------- shared bits

thread_local! {
    /// Icon textures by lower-case path (shortcut, AppsFolder name or exe); None = no icon.
    static ICONS: RefCell<HashMap<String, Option<TextureHandle>>> = RefCell::default();
    /// Friendly app names by lower-case exe path (reading version resources is slow).
    static NAMES: RefCell<HashMap<String, String>> = RefCell::default();
    /// Screen time history and the `ui.input().time` it was read at.
    static HISTORY: RefCell<Option<(f64, Rc<History>)>> = const { RefCell::new(None) };
}

/// Icon of a shortcut, exe or `shell:AppsFolder\…` item (cached).
fn icon(ctx: &egui::Context, path: &str) -> Option<TextureHandle> {
    ICONS.with_borrow_mut(|m| {
        m.entry(path.to_lowercase())
            .or_insert_with(|| {
                let p = Path::new(path);
                let img = if crate::apps::store_aumid(p).is_some() { crate::apps::shell_item_icon(path, false) } else { crate::icon_rgba(p) };
                img.map(|img| ctx.load_texture(format!("page-icon:{path}"), img, TextureOptions::LINEAR))
            })
            .clone()
    })
}

/// 28 pt icon, or a rounded square with the name's first letter.
fn paint_icon(ui: &egui::Ui, r: Rect, tex: Option<&TextureHandle>, name: &str, th: &Theme) {
    match tex {
        Some(t) => {
            ui.painter().image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        None => {
            ui.painter().rect_filled(r, 6, th.fg.gamma_multiply(0.12));
            let letter: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
            ui.painter().text(r.center(), Align2::CENTER_CENTER, letter, FontId::proportional(14.0), th.fg);
        }
    }
}

/// Card: icon (`Some(None)` = the title's first letter), title + one-line description, then `add` right to left in the last `ctrl_w` points.
fn row(ui: &mut egui::Ui, th: &Theme, pic: Option<Option<&TextureHandle>>, title: &str, desc: &str, ctrl_w: f32, add: impl FnOnce(&mut egui::Ui) -> bool) -> bool {
    let mut changed = false;
    Frame::NONE
        .fill(th.card)
        .stroke(Stroke::new(1.0_f32, th.fg.gamma_multiply(0.07)))
        .corner_radius(8)
        .inner_margin(Margin::symmetric(16, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if let Some(tex) = pic {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
                    paint_icon(ui, r, tex, title, th);
                    ui.add_space(4.0);
                }
                let text_w = (ui.available_width() - ctrl_w).max(80.0);
                ui.allocate_ui(vec2(text_w, 36.0), |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        if desc.is_empty() {
                            ui.add_space(8.0);
                        }
                        ui.add(egui::Label::new(RichText::new(title).size(14.0)).truncate());
                        if !desc.is_empty() {
                            ui.add(egui::Label::new(RichText::new(desc).size(11.5).color(th.fg.gamma_multiply(0.62))).truncate());
                        }
                    });
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| changed = add(ui));
            });
        });
    changed
}

fn caption(ui: &mut egui::Ui, th: &Theme, text: &str) {
    ui.add_space(10.0);
    ui.label(RichText::new(text).font(semibold(13.5)).color(th.fg.gamma_multiply(0.75)));
    ui.add_space(2.0);
}

fn dim(ui: &mut egui::Ui, th: &Theme, text: &str) {
    ui.label(RichText::new(text).size(12.5).color(th.fg.gamma_multiply(0.65)));
}

// ---------------------------------------------------------------- pinned apps

/// Windows' own taskbar pins (the dock shows them too, unless listed in `pins.hide`).
const SHELL_PINS: &str = r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar";

fn shortcuts(dir: &Path, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            shortcuts(&p, out);
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
            out.push(p.to_string_lossy().into_owned());
        }
    }
}

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn pin_name(path: &str) -> String {
    match crate::apps::store_aumid(Path::new(path)) {
        Some(aumid) => crate::apps::store_name(&aumid),
        None => Path::new(path).file_stem().map_or(path.to_string(), |s| s.to_string_lossy().into_owned()),
    }
}

/// Every pinned app, in the dock's order. The pin folder is read every 2 s at most.
fn pins(ctx: &egui::Context, cfg: &Config) -> Vec<String> {
    let (id, now) = (egui::Id::new("settings-shell-pins"), ctx.input(|i| i.time));
    let cached = ctx.data(|d| d.get_temp::<(f64, Vec<String>)>(id)).filter(|c| now - c.0 < 2.0);
    let mut all = cached.map(|c| c.1).unwrap_or_else(|| {
        let mut all = Vec::new();
        shortcuts(&PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join(SHELL_PINS), &mut all);
        all.sort();
        ctx.data_mut(|d| d.insert_temp(id, (now, all.clone())));
        all
    });
    for a in cfg.paths("pins.add") {
        if !all.iter().any(|x| same(x, &a)) {
            all.push(a);
        }
    }
    let order = cfg.paths("pins.order");
    all.sort_by_key(|p| order.iter().position(|o| same(o, p)).unwrap_or(usize::MAX));
    all
}

/// Dock pins (`pins.add` / `pins.hide` / `pins.order`, as `main.rs` `load_pins` reads them) and
/// pinned tray icons (`tray.pins`): show / hide, remove, reset.
pub fn pinned_apps(ui: &mut egui::Ui, cfg: &mut Config, th: &Theme) -> bool {
    let (mut add, mut hide, mut order) = (cfg.paths("pins.add"), cfg.paths("pins.hide"), cfg.paths("pins.order"));
    let all = pins(ui.ctx(), cfg);

    let mut changed = false;
    caption(ui, th, l("Dock'taki uygulamalar", "Apps on the dock"));
    dim(ui, th, l("Gizlenen sabitlemeler dock'ta görünmez; Windows görev çubuğu sabitlemeleri yalnızca gizlenebilir.", "Hidden pins are not shown on the dock; Windows taskbar pins can only be hidden."));
    if all.is_empty() {
        dim(ui, th, l("Sabitlenmiş uygulama yok", "No pinned apps"));
    }
    for path in &all {
        let user = add.iter().any(|a| same(a, path));
        let mut shown = !hide.iter().any(|h| same(h, path));
        let name = pin_name(path);
        let tex = icon(ui.ctx(), path);
        let from = if user { l("Dock'a sen ekledin", "Added to the dock by you") } else { l("Windows görev çubuğundan", "From the Windows taskbar") };
        changed |= row(ui, th, Some(tex.as_ref()), &name, from, 90.0, |ui| {
            if toggle(ui, &mut shown, th) {
                if shown {
                    hide.retain(|h| !same(h, path));
                } else {
                    hide.push(path.clone());
                }
                return true;
            }
            ui.add_space(6.0);
            if user && icons::button(ui, *th, Icon::Unpin, l("Sabitlemeyi kaldır", "Unpin")).clicked() {
                add.retain(|a| !same(a, path));
                hide.retain(|h| !same(h, path));
                order.retain(|o| !same(o, path));
                return true;
            }
            false
        });
    }
    if changed {
        cfg.set_paths("pins.add", &add);
        cfg.set_paths("pins.hide", &hide);
        cfg.set_paths("pins.order", &order);
    }

    caption(ui, th, l("Sabitlenen tepsi simgeleri", "Pinned tray icons"));
    let mut tray = cfg.paths("tray.pins");
    if tray.is_empty() {
        dim(ui, th, l("Tepsiden dock'a sabitlenmiş simge yok", "No tray icons pinned to the dock"));
    }
    let mut drop = None;
    for (i, key) in tray.iter().enumerate() {
        // Keys are "app.exe#id" (systray::norm_key): the exe name is all there is to show.
        let name = key.split('#').next().unwrap_or(key);
        if row(ui, th, Some(None), name.trim_end_matches(".exe"), "", 40.0, |ui| icons::button(ui, *th, Icon::Unpin, l("Sabitlemeyi kaldır", "Unpin")).clicked()) {
            drop = Some(i);
        }
    }
    if let Some(i) = drop {
        tray.remove(i);
        cfg.set_paths("tray.pins", &tray);
        changed = true;
    }

    ui.add_space(10.0);
    // Two clicks: the user's own pins are gone after this.
    let armed_id = ui.id().with("pins-reset-armed");
    // Armed for 4 s only, so a much later click does not wipe the pins.
    let now = ui.input(|i| i.time);
    let armed = ui.data(|d| d.get_temp::<f64>(armed_id)).is_some_and(|t| now - t < 4.0);
    if armed {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
    }
    let reset = row(ui, th, None, l("Sabitlemeleri sıfırla", "Reset pins"), l("Dock yalnızca Windows görev çubuğu sabitlemelerini gösterir", "The dock shows only the Windows taskbar pins"), 200.0, |ui| {
        button(ui, if armed { l("Emin misin? Tekrar tıkla", "Sure? Click again") } else { l("Sıfırla", "Reset") }, th, armed)
    });
    if reset {
        if armed {
            for k in ["pins.add", "pins.hide", "pins.order", "tray.pins"] {
                cfg.set_paths(k, &[]);
            }
            changed = true;
        }
        ui.data_mut(|d| d.insert_temp(armed_id, if armed { f64::MIN } else { now }));
    }
    changed
}

// ---------------------------------------------------------------- screen time

/// (ISO day, apps most used first), oldest day first: `screen_time::history()`.
type History = Vec<(String, Vec<(String, u64)>)>;

/// The saved history, re-read every 30 s (the dock flushes it about as often).
fn history(ui: &egui::Ui) -> Rc<History> {
    let now = ui.input(|i| i.time);
    HISTORY.with_borrow_mut(|h| {
        if let Some((at, v)) = h.as_ref() {
            if now - at < 30.0 {
                return v.clone();
            }
        }
        let v = Rc::new(crate::screen_time::history());
        *h = Some((now, v.clone()));
        v
    })
}

fn app_name(exe: &str) -> String {
    NAMES.with_borrow_mut(|m| m.entry(exe.to_lowercase()).or_insert_with(|| crate::screen_time::app_name(exe)).clone())
}

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// (year, month, day) of a day number from `days_from_civil`.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn iso(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Read-only: total per day for the last 14 days (click a bar) and that day's apps.
pub fn screen_time(ui: &mut egui::Ui, th: &Theme) {
    let hist = history(ui);
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let today = days_from_civil(st.wYear as i64, st.wMonth as i64, st.wDay as i64);
    let apps_of = |day: i64| -> Vec<(String, u64)> { hist.iter().find(|h| h.0 == iso(day)).map(|h| h.1.clone()).unwrap_or_default() };
    let totals: Vec<(i64, u64)> = (0..14).rev().map(|i| today - i).map(|d| (d, apps_of(d).iter().map(|a| a.1).sum())).collect();
    let sel_id = ui.id().with("screen-time-day");
    let mut sel = ui.data(|d| d.get_temp::<i64>(sel_id)).unwrap_or(today);

    // Bar chart.
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 200.0), Sense::hover());
    ui.painter().rect(rect, 8, th.card, Stroke::new(1.0_f32, th.fg.gamma_multiply(0.07)), StrokeKind::Inside);
    let area = Rect::from_min_max(rect.min + vec2(16.0, 26.0), rect.max - vec2(16.0, 36.0));
    let max = totals.iter().map(|t| t.1).max().unwrap_or(0).max(3600);
    let small = th.fg.gamma_multiply(0.6);
    ui.painter().text(rect.min + vec2(16.0, 8.0), Align2::LEFT_TOP, crate::screen_time::fmt(max), FontId::proportional(11.0), small);
    ui.painter().line_segment([pos2(area.left(), area.top()), pos2(area.right(), area.top())], Stroke::new(1.0_f32, th.fg.gamma_multiply(0.1)));
    let slot = area.width() / totals.len() as f32;
    for (i, &(day, secs)) in totals.iter().enumerate() {
        let col = Rect::from_min_size(pos2(area.left() + i as f32 * slot, area.top()), vec2(slot, rect.bottom() - area.top()));
        let resp = ui.interact(col, sel_id.with(i), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let h = if secs == 0 { 0.0 } else { (area.height() * secs as f32 / max as f32).max(3.0) };
        let bar = Rect::from_min_max(pos2(col.center().x - slot * 0.3, area.bottom() - h), pos2(col.center().x + slot * 0.3, area.bottom()));
        let fill = if day == sel { th.accent } else if resp.hovered() { th.fg.gamma_multiply(0.55) } else { th.fg.gamma_multiply(0.3) };
        ui.painter().rect_filled(bar, 4, fill);
        let (_, _, d) = civil_from_days(day);
        let wd = (day + 4).rem_euclid(7); // 1970-01-01 was a Thursday; 0 = Sunday like `day.N`
        let ink = if day == sel { th.fg } else { small };
        ui.painter().text(pos2(col.center().x, area.bottom() + 4.0), Align2::CENTER_TOP, d.to_string(), FontId::proportional(12.0), ink);
        ui.painter().text(pos2(col.center().x, area.bottom() + 18.0), Align2::CENTER_TOP, t(&format!("day.{wd}")), FontId::proportional(10.0), small);
        if resp.clicked() {
            sel = day;
        }
        resp.on_hover_text(format!("{} · {}", iso(day), crate::screen_time::fmt(secs)));
    }
    ui.data_mut(|d| d.insert_temp(sel_id, sel));

    // The selected day.
    let apps = apps_of(sel);
    let total: u64 = apps.iter().map(|a| a.1).sum();
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        let title = if sel == today { l("Bugün", "Today").to_string() } else { iso(sel) };
        ui.label(RichText::new(title).font(semibold(18.0)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.label(RichText::new(crate::screen_time::fmt(total)).font(semibold(18.0))));
    });
    if apps.is_empty() {
        dim(ui, th, l("Bu gün için veri yok. Ekran süresi kutucuğu açıkken kaydedilir.", "No data for this day. Recorded while the screen time tile is on."));
        return;
    }
    let top = apps[0].1.max(1) as f32;
    for (exe, secs) in &apps {
        let name = app_name(exe);
        let tex = icon(ui.ctx(), exe);
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
        if resp.hovered() {
            ui.painter().rect_filled(r, 8, th.card);
        }
        paint_icon(ui, Rect::from_center_size(pos2(r.left() + 20.0, r.center().y), Vec2::splat(24.0)), tex.as_ref(), &name, th);
        let (x0, right) = (r.left() + 42.0, r.right() - 10.0);
        let time = crate::screen_time::fmt(*secs);
        ui.painter().text(pos2(right, r.top() + 13.0), Align2::RIGHT_CENTER, &time, FontId::proportional(12.0), small);
        crate::media::text_left(ui, ui.painter(), pos2(x0, r.top() + 13.0), &name, 13.0, th.fg, right - x0 - 80.0);
        let track = Rect::from_min_max(pos2(x0, r.top() + 27.0), pos2(right, r.top() + 33.0));
        ui.painter().rect_filled(track, 3, th.fg.gamma_multiply(0.16));
        let w = (track.width() * (*secs as f32 / top)).max(6.0);
        ui.painter().rect_filled(Rect::from_min_size(track.min, vec2(w, track.height())), 3, th.accent);
        resp.on_hover_text(format!("{name} · {time}\n{exe}"));
    }
}

// ---------------------------------------------------------------- music

/// Width of the dock's floating music player window (`main.rs` `media_float_window`).
const PLAYER_W: f32 = 540.0;

/// The real music tile and player (live, with `music_fx`) and a reset of the
/// floating player's position. `media` is a `Media` the settings app keeps (create it once).
pub fn music_preview(ui: &mut egui::Ui, cfg: &mut Config, th: &Theme, media: &mut Media) -> bool {
    media.fx = cfg.music_fx;
    media.lyrics = cfg.lyrics;
    media.tick(ui.ctx());
    // The worker updates its snapshot about once a second; the player asks for faster frames itself.
    ui.ctx().request_repaint_after(Duration::from_millis(500));

    caption(ui, th, l("Dock kutucuğu", "Dock tile"));
    Frame::NONE.fill(th.tint).corner_radius(12).inner_margin(Margin::same(8)).show(ui, |ui| {
        ui.visuals_mut().override_text_color = Some(th.fg);
        media.tile(ui, *th);
    });

    caption(ui, th, l("Müzik çalar", "Player"));
    let (r, _) = ui.allocate_exact_size(vec2(PLAYER_W.min(ui.available_width()), if media.has_session() { media.height() } else { 140.0 }), Sense::hover());
    ui.painter().rect_filled(r, 16, th.tint);
    let mut child = ui.new_child(UiBuilder::new().max_rect(r.shrink(12.0)).layout(Layout::top_down(Align::Min)));
    child.set_clip_rect(r);
    child.visuals_mut().override_text_color = Some(media.card_theme(*th).fg);
    media.popup(&mut child, *th);
    // The player's own lyrics button.
    let flipped = std::mem::replace(&mut cfg.lyrics, media.lyrics) != media.lyrics;

    ui.add_space(8.0);
    let at_default = (cfg.media_x, cfg.media_y) == (-1.0, -1.0);
    let desc = if at_default {
        l("Varsayılan yerinde: ekranın sağ üstü", "At its default place: top right of the screen").to_string()
    } else {
        format!("{}: {:.0}, {:.0}", l("Konum", "Position"), cfg.media_x, cfg.media_y)
    };
    row(ui, th, None, l("Ayrılmış çaların konumu", "Detached player position"), &desc, 120.0, |ui| {
        if button(ui, l("Sıfırla", "Reset"), th, false) && !at_default {
            (cfg.media_x, cfg.media_y) = (-1.0, -1.0);
            return true;
        }
        false
    }) || flipped
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names kept in tables, which no `l("..", "..")` in the code shows: Japanese stands for all files.
    #[test]
    fn names_in_tables_are_translated() {
        let ja = include_str!("../lang/ja.txt");
        let names = PRESETS.iter().map(|p| p.1).chain(crate::editor::RATIOS.iter().map(|r| r.1));
        for en in names.filter(|n| *n != "macOS" && !n.contains(':')) {
            assert!(ja.lines().any(|l| l.split('\t').next() == Some(en)), "{en}");
        }
    }

    #[test]
    fn presets_only_set_known_look_keys() {
        let defaults = Config::parse("").export();
        let base: Vec<&str> = pairs(LOOK_BASE).map(|p| p.0).collect();
        for k in ["language", "autostart", "order", "edge", "offset_x", "media_x", "pins.add", "tray.pins"] {
            assert!(!base.contains(&k), "{k} is not a look key");
        }
        for (_, en, body) in PRESETS {
            assert!(pairs(body).all(|(k, _)| base.contains(&k)), "{en} sets a key outside LOOK_BASE");
            // Every line is a real key, in range, written the way the config writes it.
            for line in preset_text(body).lines() {
                let k = line.split('=').next().unwrap();
                assert!(defaults.lines().any(|d| d.starts_with(&format!("{k}="))), "{en}: unknown key {k}");
                assert!(Config::parse(line).export().lines().any(|x| x == line), "{en}: {line} does not round-trip");
            }
        }
    }

    #[test]
    fn applying_a_preset_keeps_everything_else() {
        let mut c = Config::parse("pins.add=a.lnk\ntray.pins=x.exe#1\nlanguage=en\nautostart=1\norder=clock,search\nedge=top\nblur=9\nfoo=bar\n");
        apply_preset(&mut c, PRESETS[2].2);
        let text = c.export();
        for line in ["pins.add=a.lnk", "tray.pins=x.exe#1", "language=en", "autostart=1", "order=clock,search", "edge=top", "foo=bar", "corner=square", "blur=2"] {
            assert!(text.lines().any(|x| x == line), "{line} missing");
        }
        // One line per key: the old values are gone, not shadowed.
        assert_eq!(text.lines().filter(|x| x.starts_with("blur=")).count(), 1);
        apply_preset(&mut c, PRESETS[3].2);
        assert_eq!((c.blur, c.corner, c.text_color), (0.0, 3, 0));
    }

    #[test]
    fn civil_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(days_from_civil(2024, 3, 1) - 1), (2024, 2, 29));
        assert_eq!(civil_from_days(days_from_civil(2027, 1, 1) - 1), (2026, 12, 31));
        assert_eq!(iso(days_from_civil(2026, 12, 3)), "2026-12-03");
        assert_eq!((days_from_civil(2026, 12, 3) + 4).rem_euclid(7), 4); // a Thursday
    }
}
