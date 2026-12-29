//! Small painted vector icons (egui has no icon font that covers the Windows symbols we used) plus
//! the icon tile and the icon + label menu row built on them. Everything is drawn into a rect with
//! a ~1.5 px stroke in a given colour, so it follows the theme.

use std::f32::consts::{PI, TAU};

use eframe::egui::{self, pos2, vec2, Color32, FontId, Painter, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Vec2};

use crate::popup::Theme;

pub const ICON: f32 = 16.0;
pub const GAP: f32 = 10.0;
pub const ROW_H: f32 = 30.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Search, Gear and the up/down chevrons are for other files (search box, settings).
#[allow(dead_code)]
pub enum Icon {
    Power,
    Sleep,
    Lock,
    Restart,
    SignOut,
    Desktops,
    Add,
    TaskView,
    Recent,
    Clipboard,
    Usb,
    Search,
    Gear,
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    ChevronDown,
    Folder,
    File,
    Check,
    Close,
    /// Push pin (pin to the dock); `Unpin` is the same pin struck through.
    Pin,
    Unpin,
    /// Pencil: edit the dock layout.
    Edit,
    /// Filled / hollow dot: current / other item in a list.
    Dot,
    Ring,
    Timer,
    Speaker,
    Bolt,
    Battery,
    /// Connected / not connected.
    Net,
    NoNet,
    CapsOn,
    CapsOff,
    Bell,
}

/// Points of the arc around `c` from angle `a0` to `a1` (radians, y down).
fn arc(c: Pos2, r: f32, a0: f32, a1: f32) -> Vec<Pos2> {
    let n = (((a1 - a0).abs() / TAU) * 40.0).ceil().max(4.0) as usize;
    (0..=n).map(|i| c + Vec2::angled(a0 + (a1 - a0) * i as f32 / n as f32) * r).collect()
}

/// Wraps an angle to (-PI, PI].
fn wrap(a: f32) -> f32 {
    let a = a.rem_euclid(TAU);
    if a > PI { a - TAU } else { a }
}

/// Crescent opening to the upper right, as one closed outline inside a circle of radius `r`.
fn moon(c: Pos2, r: f32) -> Vec<Pos2> {
    let (g, half_gap) = (-PI / 4.0, 55f32.to_radians());
    let mut pts = arc(c, r, g + half_gap, g + TAU - half_gap);
    let (p1, p0) = (*pts.last().unwrap(), pts[0]);
    // The inner arc: a slightly bigger circle through both end points, bulging toward the centre.
    let (r2, h) = (r * 0.9, r * half_gap.sin());
    let m = c + Vec2::angled(g) * r * half_gap.cos();
    let c2 = m + Vec2::angled(g) * (r2 * r2 - h * h).max(0.0).sqrt();
    let am = g + PI;
    let (a1, a0) = (am + wrap((p1 - c2).angle() - am), am + wrap((p0 - c2).angle() - am));
    pts.extend(arc(c2, r2, a1, a0));
    pts
}

pub fn paint(p: &Painter, icon: Icon, rect: Rect, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let st = Stroke::new(1.5_f32, color);
    let q = |x: f32, y: f32| c + vec2(x, y) * s;
    let line = |pts: &[(f32, f32)]| p.add(Shape::line(pts.iter().map(|&(x, y)| q(x, y)).collect(), st));
    let boxed = |x0: f32, y0: f32, x1: f32, y1: f32, r: f32| {
        p.rect_stroke(Rect::from_min_max(q(x0, y0), q(x1, y1)), r, st, StrokeKind::Middle);
    };
    match icon {
        Icon::Power => {
            p.add(Shape::line(arc(c + vec2(0.0, 0.04 * s), 0.36 * s, -PI / 2.0 + 0.6, -PI / 2.0 + TAU - 0.6), st));
            line(&[(0.0, -0.44), (0.0, -0.06)]);
        }
        Icon::Sleep => {
            p.add(Shape::closed_line(moon(c, 0.4 * s), st));
        }
        Icon::Lock => {
            boxed(-0.3, -0.04, 0.3, 0.4, 2.0);
            p.add(Shape::line(arc(q(0.0, -0.14), 0.18 * s, PI, TAU), st));
            line(&[(-0.18, -0.14), (-0.18, -0.04)]);
            line(&[(0.18, -0.14), (0.18, -0.04)]);
            p.circle_filled(q(0.0, 0.18), 0.04 * s + 0.5, color);
        }
        Icon::Restart => {
            let (r, a1) = (0.36 * s, -PI / 2.0 + TAU - 0.5);
            p.add(Shape::line(arc(c, r, -PI / 2.0 + 0.9, a1), st));
            // Arrow head at the start of the arc (top right), pointing along the arc.
            let tip = c + Vec2::angled(-PI / 2.0 + 0.9) * r;
            p.add(Shape::line(vec![tip + vec2(0.0, -0.2 * s), tip, tip + vec2(-0.2 * s, -0.03 * s)], st));
        }
        Icon::SignOut => {
            line(&[(-0.05, -0.38), (-0.36, -0.38), (-0.36, 0.38), (-0.05, 0.38)]);
            line(&[(-0.12, 0.0), (0.4, 0.0)]);
            line(&[(0.22, -0.18), (0.4, 0.0), (0.22, 0.18)]);
        }
        Icon::Desktops => {
            line(&[(-0.1, 0.12), (-0.4, 0.12), (-0.4, -0.38), (0.1, -0.38), (0.1, -0.1)]);
            boxed(-0.1, -0.1, 0.4, 0.4, 2.0);
        }
        Icon::Add => {
            line(&[(-0.38, 0.0), (0.38, 0.0)]);
            line(&[(0.0, -0.38), (0.0, 0.38)]);
        }
        Icon::TaskView => {
            boxed(-0.38, -0.2, 0.38, 0.38, 2.5);
            line(&[(-0.24, -0.34), (0.24, -0.34)]);
            line(&[(-0.12, -0.46), (0.12, -0.46)]);
        }
        Icon::Recent => {
            p.circle_stroke(c, 0.4 * s, st);
            line(&[(0.0, -0.22), (0.0, 0.0), (0.16, 0.1)]);
        }
        Icon::Clipboard => {
            boxed(-0.32, -0.34, 0.32, 0.44, 2.5);
            boxed(-0.14, -0.46, 0.14, -0.28, 1.5);
            line(&[(-0.16, 0.0), (0.16, 0.0)]);
            line(&[(-0.16, 0.18), (0.1, 0.18)]);
        }
        Icon::Bell => {
            line(&[(-0.4, 0.22), (-0.29, 0.06), (-0.27, -0.14), (-0.17, -0.33), (0.0, -0.4), (0.17, -0.33), (0.27, -0.14), (0.29, 0.06), (0.4, 0.22), (-0.4, 0.22)]);
            p.add(Shape::line(arc(q(0.0, 0.28), 0.13 * s, 0.2, PI - 0.2), st));
        }
        Icon::Usb => {
            p.add(Shape::closed_line(vec![q(0.0, -0.4), q(0.4, 0.1), q(-0.4, 0.1)], st));
            line(&[(-0.4, 0.4), (0.4, 0.4)]);
        }
        Icon::Search => {
            p.circle_stroke(q(-0.08, -0.08), 0.3 * s, st);
            line(&[(0.14, 0.14), (0.42, 0.42)]);
        }
        Icon::Gear => {
            let mut pts = Vec::new();
            for k in 0..8 {
                let a = k as f32 * PI / 4.0;
                for (da, r) in [(-0.3, 0.31), (-0.2, 0.44), (0.2, 0.44), (0.3, 0.31)] {
                    pts.push(c + Vec2::angled(a + da) * r * s);
                }
            }
            p.add(Shape::closed_line(pts, st));
            p.circle_stroke(c, 0.14 * s, st);
        }
        Icon::ChevronLeft => {
            line(&[(0.12, -0.3), (-0.12, 0.0), (0.12, 0.3)]);
        }
        Icon::ChevronRight => {
            line(&[(-0.12, -0.3), (0.12, 0.0), (-0.12, 0.3)]);
        }
        Icon::ChevronUp => {
            line(&[(-0.3, 0.12), (0.0, -0.12), (0.3, 0.12)]);
        }
        Icon::ChevronDown => {
            line(&[(-0.3, -0.12), (0.0, 0.12), (0.3, -0.12)]);
        }
        Icon::Folder => {
            line(&[(-0.42, 0.34), (-0.42, -0.3), (-0.12, -0.3), (0.0, -0.18), (0.42, -0.18), (0.42, 0.34)]);
            line(&[(-0.42, 0.34), (0.42, 0.34)]);
        }
        Icon::File => {
            line(&[(0.1, -0.44), (-0.3, -0.44), (-0.3, 0.44), (0.3, 0.44), (0.3, -0.24), (0.1, -0.44), (0.1, -0.24), (0.3, -0.24)]);
        }
        Icon::Check => {
            line(&[(-0.34, 0.02), (-0.1, 0.26), (0.36, -0.24)]);
        }
        Icon::Close => {
            line(&[(-0.26, -0.26), (0.26, 0.26)]);
            line(&[(0.26, -0.26), (-0.26, 0.26)]);
        }
        Icon::Pin | Icon::Unpin => {
            // Head, shoulders, needle — tilted like Windows' pin glyph.
            line(&[(-0.02, -0.38), (0.30, -0.06)]);
            line(&[(0.06, -0.30), (-0.14, -0.10), (-0.26, -0.10), (0.10, 0.26), (0.10, 0.14), (0.30, -0.06)]);
            line(&[(-0.08, 0.08), (-0.34, 0.34)]);
            if icon == Icon::Unpin {
                line(&[(-0.36, -0.36), (0.36, 0.36)]);
            }
        }
        Icon::Edit => {
            // Pencil body from bottom left to top right, its tip, and the eraser band.
            line(&[(-0.34, 0.34), (-0.30, 0.16), (0.18, -0.32), (0.32, -0.18), (-0.16, 0.30), (-0.34, 0.34)]);
            line(&[(-0.30, 0.16), (-0.16, 0.30)]);
            line(&[(0.08, -0.22), (0.22, -0.08)]);
        }
        Icon::Timer => {
            p.circle_stroke(c + vec2(0.0, 0.06) * s, 0.34 * s, st);
            line(&[(0.0, -0.12), (0.0, 0.08), (0.13, 0.16)]);
            line(&[(-0.1, -0.42), (0.1, -0.42)]);
        }
        Icon::Speaker => {
            line(&[(-0.4, -0.13), (-0.24, -0.13), (-0.02, -0.32), (-0.02, 0.32), (-0.24, 0.13), (-0.4, 0.13), (-0.4, -0.13)]);
            p.add(Shape::line(arc(c - vec2(0.02 * s, 0.0), 0.2 * s, -0.8, 0.8), st));
            p.add(Shape::line(arc(c - vec2(0.02 * s, 0.0), 0.38 * s, -0.8, 0.8), st));
        }
        Icon::Bolt => {
            line(&[(0.08, -0.42), (-0.24, 0.06), (0.0, 0.06), (-0.08, 0.42), (0.24, -0.08), (0.0, -0.08), (0.08, -0.42)]);
        }
        Icon::Battery => {
            line(&[(-0.4, -0.2), (0.3, -0.2), (0.3, 0.2), (-0.4, 0.2), (-0.4, -0.2)]);
            line(&[(0.42, -0.08), (0.42, 0.08)]);
            line(&[(-0.27, -0.06), (-0.27, 0.06)]);
        }
        Icon::Net | Icon::NoNet => {
            p.circle_stroke(c, 0.38 * s, st);
            line(&[(-0.38, 0.0), (0.38, 0.0)]);
            line(&[(0.0, -0.38), (-0.15, -0.18), (-0.15, 0.18), (0.0, 0.38), (0.15, 0.18), (0.15, -0.18), (0.0, -0.38)]);
            if icon == Icon::NoNet {
                line(&[(-0.42, -0.42), (0.42, 0.42)]);
            }
        }
        Icon::CapsOn | Icon::CapsOff => {
            let up = [(0.0, -0.4), (0.36, 0.0), (0.16, 0.0), (0.16, 0.2), (-0.16, 0.2), (-0.16, 0.0), (-0.36, 0.0), (0.0, -0.4)];
            line(&up);
            if icon == Icon::CapsOn {
                line(&[(-0.16, 0.38), (0.16, 0.38)]);
            }
        }
        Icon::Dot => {
            p.circle_filled(c, 0.22 * s, color);
        }
        Icon::Ring => {
            p.circle_stroke(c, 0.2 * s, Stroke::new(1.2_f32, color));
        }
    }
}

/// Dock-height tile (44 pt) with an icon, optionally followed by a short label (e.g. the desktop
/// number), both centred as one group. Hover look matches `tray::glyph_tile`.
static TILE_H: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(44);

/// Height of every dock tile (config `tile_height`), set by the dock each frame.
pub fn tile_h() -> f32 {
    TILE_H.load(std::sync::atomic::Ordering::Relaxed) as f32
}

/// `v` as a level bar shows it: it slides to a new value (a handful of frames at 20 fps, then nothing).
pub fn glide(ui: &egui::Ui, id: egui::Id, v: f32) -> f32 {
    let dt = ui.input(|i| i.stable_dt).min(0.06);
    let now = ui.data_mut(|d| {
        let cur = d.get_temp_mut_or_insert_with(id, || v);
        *cur = if (v - *cur).abs() < 0.01 { v } else { *cur + (v - *cur) * (1.0 - (-14.0 * dt).exp()) };
        *cur
    });
    if now != v && !crate::game_paused() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }
    now
}

/// Scale of the right-hand tiles' contents (text, icons, widths): 1 at the default 44 pt tile
/// height, so a taller dock gets proportionally bigger, still centred, contents.
pub fn tile_k() -> f32 {
    (tile_h() / 44.0).clamp(0.7, 1.5)
}

pub fn set_tile_h(h: f32) {
    TILE_H.store(h.round() as u32, std::sync::atomic::Ordering::Relaxed);
}

pub fn tile(ui: &mut egui::Ui, theme: Theme, w: f32, icon: Icon, label: Option<&str>) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, tile_h()), Sense::click());
    let fill = if resp.hovered() { theme.card.gamma_multiply(1.8) } else { theme.card };
    let p = ui.painter();
    p.rect_filled(r, 8, fill);
    let size = if label.is_some() { ICON } else { 18.0 };
    match label {
        None => paint(p, icon, Rect::from_center_size(r.center(), Vec2::splat(size)), theme.fg),
        Some(t) => {
            let g = p.layout_no_wrap(t.into(), FontId::proportional(14.0), theme.fg);
            let x0 = r.center().x - (size + 6.0 + g.size().x) / 2.0;
            paint(p, icon, Rect::from_center_size(pos2(x0 + size / 2.0, r.center().y), Vec2::splat(size)), theme.fg);
            p.galley(pos2(x0 + size + 6.0, r.center().y - g.size().y / 2.0), g, theme.fg);
        }
    }
    resp
}

/// Full-width menu row: 16 px icon, 10 px gap, label, optional right-aligned note; rounded 6 hover
/// highlight. `color` overrides the icon and label colour (confirm red, current item accent).
pub fn row(ui: &mut egui::Ui, theme: Theme, icon: Option<Icon>, text: &str, color: Option<Color32>, right: Option<&str>) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::click());
    let p = ui.painter().with_clip_rect(r);
    let k = ease(ui, resp.id.with("h"), resp.hovered(), 0.12);
    if k > 0.0 {
        p.rect_filled(r, 9, theme.fg.gamma_multiply(k * if resp.is_pointer_button_down_on() { 0.16 } else { 0.1 }));
    }
    let col = color.unwrap_or_else(|| theme.fg.gamma_multiply(if resp.hovered() { 1.0 } else { 0.9 }));
    let mut x = r.left() + 8.0 + 3.0 * k;
    if let Some(i) = icon {
        paint(&p, i, Rect::from_center_size(pos2(x + ICON / 2.0, r.center().y), Vec2::splat(ICON)), col);
        x += ICON + GAP;
    }
    let mut x_end = r.right() - 8.0;
    if let Some(t) = right {
        let g = p.layout_no_wrap(t.into(), FontId::proportional(11.0), theme.fg.gamma_multiply(0.55));
        x_end -= g.size().x;
        p.galley(pos2(x_end, r.center().y - g.size().y / 2.0), g, theme.fg);
        x_end -= GAP;
    }
    let g = p.layout_no_wrap(text.into(), FontId::proportional(13.0), col);
    p.with_clip_rect(Rect::from_min_max(r.min, pos2(x_end, r.max.y))).galley(pos2(x, r.center().y - g.size().y / 2.0), g, col);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Small square icon-only button (remove, open, ...); returns the response.
pub fn button(ui: &mut egui::Ui, theme: Theme, icon: Icon, tip: &str) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
    let k = ease(ui, resp.id.with("h"), resp.hovered(), 0.12);
    let press = ease(ui, resp.id.with("p"), resp.is_pointer_button_down_on(), 0.07);
    if k > 0.0 {
        ui.painter().rect_filled(r, 8, theme.fg.gamma_multiply(0.12 * k));
    }
    paint(ui.painter(), icon, Rect::from_center_size(r.center(), Vec2::splat(14.0 + 2.0 * k - 3.0 * press)), theme.fg.gamma_multiply(0.85));
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if tip.is_empty() { resp } else { resp.on_hover_text(tip) }
}

/// Top of a popup: its title, a small `badge` (a count), and `right` from the right edge inwards.
pub fn header(ui: &mut egui::Ui, theme: Theme, title: &str, badge: Option<String>, right: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(title).size(16.0).color(theme.fg));
        if let Some(b) = badge {
            pill(ui, &b, theme.accent.gamma_multiply(0.3), theme.fg, false);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
    });
    ui.add_space(6.0);
}

/// Rounded card as wide as the popup, around a group of rows. The cards of a popup that opens come in
/// one after the other, from the top.
pub fn card<R>(ui: &mut egui::Ui, theme: Theme, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let edge = Stroke::new(1.0_f32, theme.fg.gamma_multiply(0.09));
    let frame = egui::Frame::NONE.fill(theme.card).stroke(edge).corner_radius(14).inner_margin(egui::Margin::same(6));
    enter(ui, |ui| {
        frame
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 2.0;
                add(ui)
            })
            .inner
    })
}

/// Popups move ("none" in the settings: they do not).
pub fn moving() -> bool {
    crate::popup::anim_style() != 4
}

const OPENED: &str = "popup-opened";

/// The popup being drawn opened at `at` (`popup::show`).
pub fn set_opened(ctx: &egui::Context, at: std::time::Instant) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(OPENED), at));
}

/// Seconds since the popup being drawn opened.
pub fn since(ui: &egui::Ui) -> f32 {
    let at = ui.data(|d| d.get_temp::<std::time::Instant>(egui::Id::new(OPENED)));
    at.filter(|_| moving()).map_or(99.0, |t| t.elapsed().as_secs_f32())
}

/// 0 to 1 (ease-out) over `secs`, from `wait` seconds after the popup opened.
pub fn grow(ui: &egui::Ui, wait: f32, secs: f32) -> f32 {
    let k = ((since(ui) - wait) / secs).clamp(0.0, 1.0);
    if k < 1.0 {
        ui.ctx().request_repaint();
    }
    1.0 - (1.0 - k).powi(3)
}

/// Follows `on` between 0 and 1.
pub fn ease(ui: &egui::Ui, id: egui::Id, on: bool, secs: f32) -> f32 {
    ui.ctx().animate_bool_with_time(id, on, if moving() { secs } else { 0.0 })
}

/// A part of a popup that rises into place as it opens, later the lower it is.
pub fn enter<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let k = grow(ui, (ui.cursor().min.y / 90.0).clamp(0.0, 5.0) * 0.04, 0.24);
    ui.scope(|ui| {
        ui.multiply_opacity(k);
        ui.with_visual_transform(egui::emath::TSTransform::from_translation(vec2(0.0, 14.0 * (1.0 - k))), add).inner
    })
    .inner
}

/// Something that opens to its full height while `show`, and closes to nothing: what is under it
/// follows. `new`: seen for the first time it opens from nothing, else it is there at once. `add` gets
/// how open it is (0..=1).
pub fn fold<R>(ui: &mut egui::Ui, id: egui::Id, new: bool, show: bool, add: impl FnOnce(&mut egui::Ui, f32) -> R) -> R {
    let goal = if show { 1.0 } else { 0.0 };
    let (mut k, last) = ui.data(|d| d.get_temp::<(f32, f32)>(id)).unwrap_or((if new { 0.0 } else { 1.0 }, 0.0));
    let step = if moving() { ui.input(|i| i.stable_dt).min(0.04) / FOLD_S } else { 1.0 };
    k = if k < goal { (k + step).min(goal) } else { (k - step).max(goal) };
    if k != goal {
        ui.ctx().request_repaint();
    }
    let e = k * k * (3.0 - 2.0 * k);
    let (w, gap, at) = (ui.available_width(), ui.spacing().item_spacing.y, ui.cursor().min);
    let mut inner = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(Rect::from_min_size(at, vec2(w, last.max(1.0)))));
    if e < 1.0 {
        inner.set_clip_rect(ui.clip_rect().intersect(Rect::from_min_size(at, vec2(w, last * e))));
        inner.multiply_opacity(e);
    }
    let out = add(&mut inner, e);
    let h = inner.min_rect().height();
    ui.data_mut(|d| d.insert_temp(id, (k, h)));
    ui.allocate_space(vec2(w, h * e));
    if e < 1.0 {
        ui.add_space(-gap * (1.0 - e));
    }
    out
}

/// How long `fold` takes.
pub const FOLD_S: f32 = 0.2;

/// Something thrown out `t` seconds ago: whole, it slides to the right and fades; once it is hardly
/// seen its place closes and what is under it moves up.
pub fn leave<R>(ui: &mut egui::Ui, id: egui::Id, t: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let part = |from: f32, secs: f32| if moving() { ((t - from) / secs).clamp(0.0, 1.0) } else { 1.0 };
    let (out, shut) = (part(0.0, LEAVE_S - SHUT_S + 0.04), part(LEAVE_S - SHUT_S, SHUT_S));
    let (out, open) = (out * out * (3.0 - 2.0 * out), (1.0 - shut).powi(3));
    let (w, gap, at) = (ui.available_width(), ui.spacing().item_spacing.y, ui.cursor().min);
    let mut inner = ui.new_child(egui::UiBuilder::new().id_salt(id).max_rect(Rect::from_min_size(at, vec2(w, 1.0))));
    inner.multiply_opacity(1.0 - out);
    let r = inner.with_visual_transform(egui::emath::TSTransform::from_translation(vec2(64.0 * out, 0.0)), add).inner;
    ui.allocate_space(vec2(w, inner.min_rect().height() * open));
    ui.add_space(-gap * (1.0 - open));
    ui.ctx().request_repaint();
    r
}

/// How long `leave` takes, and the closing of the place in it.
pub const LEAVE_S: f32 = 0.46;
const SHUT_S: f32 = 0.26;

/// Nothing to show: an icon in a disc, what there is not, and why.
pub fn empty(ui: &mut egui::Ui, theme: Theme, icon: Icon, title: &str, sub: &str) {
    enter(ui, |ui| ui.vertical_centered(|ui| {
        ui.add_space(14.0);
        let (r, _) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::hover());
        ui.painter().circle_filled(r.center(), 28.0, theme.card);
        paint(ui.painter(), icon, r.shrink(16.0), theme.fg.gamma_multiply(0.7));
        ui.add_space(6.0);
        ui.label(egui::RichText::new(title).size(14.0).color(theme.fg));
        if !sub.is_empty() {
            ui.label(egui::RichText::new(sub).size(12.0).color(theme.fg.gamma_multiply(0.6)));
        }
        ui.add_space(14.0);
    }));
}

/// `text` cut with "…" after `rows` rows of `w` points.
pub fn line(ui: &egui::Ui, text: &str, size: f32, color: Color32, rows: usize, w: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), FontId::proportional(size), color, w.max(20.0));
    job.wrap.max_rows = rows;
    ui.fonts(|f| f.layout_job(job))
}

/// Small round-ended label, or button with `click`.
pub fn pill(ui: &mut egui::Ui, text: &str, fill: Color32, ink: Color32, click: bool) -> egui::Response {
    let g = line(ui, text, 11.5, ink, 1, 200.0);
    let h = if click { 24.0 } else { 18.0 };
    let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + if click { 22.0 } else { 14.0 }, h), if click { Sense::click() } else { Sense::hover() });
    let k = if click { ease(ui, resp.id.with("h"), resp.hovered(), 0.12) } else { 0.0 };
    let press = if click { ease(ui, resp.id.with("p"), resp.is_pointer_button_down_on(), 0.07) } else { 0.0 };
    ui.painter().rect_filled(r.expand(k - 2.0 * press), h / 2.0, fill.gamma_multiply(1.0 + 0.8 * k));
    ui.painter().galley(r.center() - g.size() / 2.0, g, ink);
    if click { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp }
}

/// Section caption inside a popup.
pub fn caption(ui: &mut egui::Ui, theme: Theme, text: &str) {
    ui.label(egui::RichText::new(text).size(12.0).color(theme.fg.gamma_multiply(0.7)));
    ui.add_space(4.0);
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moon_is_a_closed_crescent_inside_its_circle() {
        let c = pos2(10.0, 10.0);
        let pts = moon(c, 8.0);
        assert!(pts.len() > 20);
        assert!(pts.iter().all(|p| (*p - c).length() <= 8.01 && p.is_finite()));
    }

    #[test]
    fn every_icon_paints_without_nan() {
        let ctx = egui::Context::default();
        let p = Painter::new(ctx, egui::LayerId::background(), Rect::EVERYTHING);
        for i in [Icon::Power, Icon::Sleep, Icon::Lock, Icon::Restart, Icon::SignOut, Icon::Desktops, Icon::Add, Icon::TaskView, Icon::Recent, Icon::Clipboard, Icon::Usb, Icon::Search, Icon::Gear, Icon::ChevronLeft, Icon::ChevronRight, Icon::ChevronUp, Icon::ChevronDown, Icon::Folder, Icon::File, Icon::Check, Icon::Close, Icon::Pin, Icon::Unpin, Icon::Edit, Icon::Dot, Icon::Ring, Icon::Bell] {
            paint(&p, i, Rect::from_center_size(pos2(8.0, 8.0), Vec2::splat(16.0)), Color32::WHITE);
        }
    }
}
