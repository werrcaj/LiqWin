//! The picture editor of the settings window: crop, cut, turn, size, speed and colour of a library
//! GIF / video / photo, with the result in dock size next to it. It only writes the picture's
//! `sticker::Edit`; the file stays as it is.

use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use eframe::egui::{self, pos2, vec2, Align2, Color32, ColorImage, CursorIcon, FontId, Key, Modifiers, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2};

use crate::i18n::l;
use crate::icons::Icon;
use crate::popup::Theme;
use crate::settings_app::button;
use crate::sticker::{self, Clip, Edit, LEAST};

/// Height of the frames worked on, px.
const ROWS: usize = 300;
const PANEL: f32 = 272.0;

pub enum Done {
    /// Show this picture; its edit is written. The dock's picture height.
    Use(PathBuf, f32),
    Close,
}

/// What a drag on the picture moves: the left / top (-1), right / bottom (1) edge or neither, or all.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Grab {
    Edge(i8, i8),
    Move,
}

#[derive(Clone, Copy, PartialEq)]
enum Slide {
    From,
    To,
    Head,
}

pub struct Editor {
    file: PathBuf,
    edit: Edit,
    /// As on disk.
    saved: Edit,
    /// Before the change going on; older and undone ones.
    steady: Edit,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    /// Picture height in the dock, points.
    size: f32,
    size_was: f32,
    job: Option<Receiver<Option<Clip>>>,
    clip: Option<Clip>,
    /// The empty rows left out, for the turn and mirrors it was worked out at.
    auto: Option<((u32, bool, bool), [f32; 4])>,
    /// Frame shown, and what it was made for.
    tex: Option<(TextureHandle, usize, Edit)>,
    strip: Option<TextureHandle>,
    /// Playhead, s.
    at: f32,
    back: bool,
    playing: bool,
    /// Index in `RATIOS`.
    ratio: usize,
    grab: Option<(Grab, [f32; 4], Pos2)>,
    slide: Option<Slide>,
    /// Asked once whether to drop the changes, until this time.
    sure: f64,
    error: Option<String>,
}

/// Width : height; 0 = free, -1 = the picture's own.
pub const RATIOS: [(&str, &str, f32); 8] = [("Serbest", "Free", 0.0), ("Orijinal", "Original", -1.0), ("1:1", "1:1", 1.0), ("4:3", "4:3", 4.0 / 3.0), ("16:9", "16:9", 16.0 / 9.0), ("2:1", "2:1", 2.0), ("3:1", "3:1", 3.0), ("4:1", "4:1", 4.0)];

/// Crop `c` with `grab` dragged by `d` (0..1 units). `ratio`: width / height to keep, in those units.
fn dragged(c: [f32; 4], grab: Grab, d: Vec2, ratio: Option<f32>) -> [f32; 4] {
    let Grab::Edge(ex, ey) = grab else {
        return sticker::inside([c[0] + d.x, c[1] + d.y, c[2], c[3]]);
    };
    let axis = |at: f32, len: f32, e: i8, d: f32| match e {
        -1 => {
            let a = (at + d).clamp(0.0, at + len - LEAST);
            (a, at + len - a)
        }
        1 => (at, (len + d).clamp(LEAST, 1.0 - at)),
        _ => (at, len),
    };
    let ((mut x, mut w), (mut y, mut h)) = (axis(c[0], c[2], ex, d.x), axis(c[1], c[3], ey, d.y));
    if let Some(k) = ratio {
        // Room from the side that stays put; an edge dragged alone grows the other way about its middle.
        let room = |at: f32, len: f32, e: i8| match e {
            -1 => at + len,
            1 => 1.0 - at,
            _ => 2.0 * (at + len / 2.0).min(1.0 - at - len / 2.0),
        };
        let (rw, rh) = (room(c[0], c[2], ex), room(c[1], c[3], ey));
        w = if ex == 0 { h * k } else if ey == 0 { w } else { w.max(h * k) };
        w = w.min(rw).min(rh * k).max(LEAST.max(LEAST * k)).min(1.0);
        h = w / k;
        let place = |at: f32, len: f32, e: i8, n: f32| match e {
            -1 => at + len - n,
            1 => at,
            _ => at + (len - n) / 2.0,
        };
        (x, y) = (place(c[0], c[2], ex, w), place(c[1], c[3], ey, h));
    }
    sticker::inside([x, y, w, h])
}

/// The biggest crop of width / height `k` (0..1 units) inside `c`, around its middle.
fn of_ratio(c: [f32; 4], k: f32) -> [f32; 4] {
    let (w, h) = if c[2] > c[3] * k { (c[3] * k, c[3]) } else { (c[2], c[2] / k) };
    sticker::inside([c[0] + (c[2] - w) / 2.0, c[1] + (c[3] - h) / 2.0, w, h])
}

/// The crop after the picture was turned a quarter clockwise.
fn turned(c: [f32; 4]) -> [f32; 4] {
    [1.0 - c[1] - c[3], c[0], c[3], c[2]]
}

fn secs(t: f32) -> String {
    format!("{}:{:04.1}", (t / 60.0) as u32, t % 60.0)
}

impl Editor {
    pub fn open(file: PathBuf, size: f32, ctx: &egui::Context) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let (f, c) = (file.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(sticker::clip(&f, ROWS));
            c.request_repaint();
        });
        let edit = Edit::load(&file);
        Editor {
            file,
            saved: edit.clone(),
            steady: edit.clone(),
            at: edit.from,
            edit,
            undo: Vec::new(),
            redo: Vec::new(),
            size,
            size_was: size,
            job: Some(rx),
            clip: None,
            auto: None,
            tex: None,
            strip: None,
            back: false,
            playing: true,
            ratio: 0,
            grab: None,
            slide: None,
            sure: 0.0,
            error: None,
        }
    }

    fn moving(&self) -> bool {
        self.clip.as_ref().is_some_and(|c| c.frames.len() > 1)
    }

    /// The part played, s.
    fn span(&self) -> (f32, f32) {
        let total = self.clip.as_ref().map_or(0.0, |c| c.total);
        let from = self.edit.from.min((total - 0.1).max(0.0));
        let longest = self.clip.as_ref().map_or(f32::MAX, |c| c.longest);
        let to = if self.edit.to > 0.0 { self.edit.to.min(total) } else { total };
        (from, to.min(from + longest).max(from + 0.05))
    }

    fn set_span(&mut self, from: f32, to: f32) {
        let Some(c) = &self.clip else { return };
        self.edit.from = if from < 0.05 { 0.0 } else { from };
        self.edit.to = if to > c.total - 0.05 && c.total - from <= c.longest { 0.0 } else { to };
    }

    /// Full size of the turned picture, px.
    fn full(&self) -> Vec2 {
        let [w, h] = self.clip.as_ref().map_or([1, 1], |c| c.size);
        if self.edit.turn % 2 == 1 { vec2(h as f32, w as f32) } else { vec2(w as f32, h as f32) }
    }

    /// The crop in force: the user's, else what is shown without one.
    fn crop(&mut self) -> [f32; 4] {
        if let Some(c) = self.edit.crop {
            return c;
        }
        let key = (self.edit.turn, self.edit.flip_x, self.edit.flip_y);
        if self.auto.as_ref().is_none_or(|a| a.0 != key) {
            let Some(c) = self.clip.as_ref().filter(|c| c.frames.len() > 1) else { return [0.0, 0.0, 1.0, 1.0] };
            let small: Vec<ColorImage> = c.frames.iter().map(|f| self.upright(sticker::boxed(f.clone(), 3))).collect();
            self.auto = Some((key, sticker::busy_rows(small.iter())));
        }
        self.auto.as_ref().map_or([0.0, 0.0, 1.0, 1.0], |a| a.1)
    }

    fn upright(&self, img: ColorImage) -> ColorImage {
        let mut img = if self.edit.turn == 0 { img } else { sticker::rotate(&img, self.edit.turn * 90) };
        sticker::mirror(&mut img, self.edit.flip_x, self.edit.flip_y);
        img
    }

    /// Width / height to keep, in 0..1 units.
    fn keep(&self) -> Option<f32> {
        let full = self.full();
        match RATIOS[self.ratio].2 {
            0.0 => None,
            r if r < 0.0 => Some(1.0),
            r => Some(r * full.y / full.x),
        }
    }

    fn turn(&mut self, right: bool) {
        for _ in 0..if right { 1 } else { 3 } {
            let e = &mut self.edit;
            e.turn = (e.turn + 1) % 4;
            std::mem::swap(&mut e.flip_x, &mut e.flip_y);
            e.crop = e.crop.map(turned);
        }
        self.ratio = 0;
    }

    fn flip(&mut self, x: bool) {
        let e = &mut self.edit;
        let i = if x { 0 } else { 1 };
        if x { e.flip_x = !e.flip_x } else { e.flip_y = !e.flip_y }
        if let Some(c) = &mut e.crop {
            c[i] = 1.0 - c[i] - c[i + 2];
        }
    }

    fn step_back(&mut self, forward: bool) {
        let (from, to) = if forward { (&mut self.redo, &mut self.undo) } else { (&mut self.undo, &mut self.redo) };
        if let Some(e) = from.pop() {
            to.push(std::mem::replace(&mut self.edit, e));
            self.steady = self.edit.clone();
        }
    }

    fn frame_at(&self, t: f32) -> usize {
        self.clip.as_ref().map_or(0, |c| c.starts.partition_point(|s| *s <= t + 0.0005).saturating_sub(1))
    }

    fn advance(&mut self, ctx: &egui::Context) {
        if !self.playing || !self.moving() || self.slide.is_some() {
            return;
        }
        let (from, to) = self.span();
        let dt = ctx.input(|i| i.stable_dt).min(0.1) * self.edit.speed;
        self.at += if self.back { -dt } else { dt };
        if self.at >= to || self.at < from {
            self.back = self.edit.bounce && !self.back && self.at >= to;
            self.at = if self.back { to - 0.001 } else { from };
        }
        ctx.request_repaint_after(Duration::from_millis(16));
    }

    /// The texture of the frame at the playhead, turned and coloured.
    fn texture(&mut self, ctx: &egui::Context) -> Option<egui::TextureId> {
        let i = self.frame_at(self.at);
        let look = Edit { crop: None, from: 0.0, to: 0.0, speed: 1.0, bounce: false, stretch: 1.0, round: 0.0, ..self.edit.clone() };
        if self.tex.as_ref().is_none_or(|t| t.1 != i || t.2 != look) {
            let mut img = self.upright(self.clip.as_ref()?.frames.get(i)?.clone());
            look.paint(&mut img);
            let opts = TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));
            match &mut self.tex {
                Some(t) if t.0.size() == img.size => {
                    t.0.set(img, opts);
                    (t.1, t.2) = (i, look);
                }
                _ => self.tex = Some((ctx.load_texture("editor", img, opts), i, look)),
            }
        }
        self.tex.as_ref().map(|t| t.0.id())
    }

    pub fn show(&mut self, ui: &mut egui::Ui, th: &Theme) -> Option<Done> {
        let ctx = ui.ctx().clone();
        if let Some(Ok(c)) = self.job.as_ref().map(|j| j.try_recv()) {
            self.job = None;
            self.error = c.is_none().then(|| l("Bu dosya açılamadı", "This file could not be opened").to_string());
            self.clip = c;
            self.make_strip(&ctx);
        }
        self.advance(&ctx);
        let mut done = self.keys(&ctx);
        done = self.header(ui, th).or(done);
        ui.add_space(8.0);
        let all = ui.available_rect_before_wrap();
        let mut side = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(pos2(all.right() - PANEL, all.top()), all.max)));
        egui::ScrollArea::vertical().id_salt("editor-panel").auto_shrink(false).show(&mut side, |ui| self.panel(ui, th));
        let left = Rect::from_min_max(all.min, pos2(all.right() - PANEL - 14.0, all.bottom() - 10.0));
        let dock_h = self.size + 44.0;
        let time_h = if self.moving() { 92.0 } else { 0.0 };
        let canvas = Rect::from_min_max(left.min, pos2(left.right(), left.bottom() - dock_h - time_h));
        self.canvas(ui, th, canvas);
        if time_h > 0.0 {
            self.timeline(ui, th, Rect::from_min_size(pos2(left.left(), canvas.bottom() + 8.0), vec2(left.width(), time_h - 12.0)));
        }
        self.dock(ui, th, Rect::from_min_max(pos2(left.left(), left.bottom() - dock_h + 4.0), left.max));
        // One undo step per finished change.
        if self.edit != self.steady && ctx.dragged_id().is_none() {
            self.undo.push(std::mem::replace(&mut self.steady, self.edit.clone()));
            self.redo.clear();
        }
        done
    }

    fn keys(&mut self, ctx: &egui::Context) -> Option<Done> {
        // Typing a number: the keys are the field's.
        if ctx.wants_keyboard_input() {
            return None;
        }
        let hit = |m, k| ctx.input_mut(|i| i.consume_key(m, k));
        if hit(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z) || hit(Modifiers::COMMAND, Key::Y) {
            self.step_back(true);
        } else if hit(Modifiers::COMMAND, Key::Z) {
            self.step_back(false);
        }
        if hit(Modifiers::NONE, Key::Space) {
            self.playing = !self.playing;
        }
        for (k, d) in [(Key::ArrowLeft, -1i32), (Key::ArrowRight, 1)] {
            if hit(Modifiers::NONE, k) {
                self.step(d);
            }
        }
        if hit(Modifiers::NONE, Key::Escape) { self.leave(ctx) } else { None }
    }

    /// One frame on or back, paused.
    fn step(&mut self, d: i32) {
        self.playing = false;
        let i = self.frame_at(self.at) as i32 + d;
        if let Some(t) = self.clip.as_ref().and_then(|c| c.starts.get(i.max(0) as usize)) {
            self.at = *t;
        }
    }

    fn changed(&self) -> bool {
        self.edit != self.saved || self.size != self.size_was
    }

    /// Closing with changes asks first: the button turns into the question.
    fn leave(&mut self, ctx: &egui::Context) -> Option<Done> {
        let now = ctx.input(|i| i.time);
        if !self.changed() || now < self.sure {
            return Some(Done::Close);
        }
        self.sure = now + 4.0;
        ctx.request_repaint_after(Duration::from_secs(4));
        None
    }

    fn header(&mut self, ui: &mut egui::Ui, th: &Theme) -> Option<Done> {
        let mut done = None;
        ui.horizontal(|ui| {
            let asking = ui.input(|i| i.time) < self.sure;
            if button(ui, if asking { l("Değişiklikler silinsin mi?", "Drop the changes?") } else { l("Vazgeç", "Cancel") }, th, asking) {
                done = self.leave(ui.ctx());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(4.0);
                ui.add_enabled_ui(self.clip.is_some(), |ui| {
                    if button(ui, l("Kaydet ve kullan", "Save and use"), th, true) {
                        done = self.store(self.file.clone());
                    }
                    if button(ui, l("Kopya olarak kaydet", "Save as a copy"), th, false) {
                        match sticker::add_to_library(&self.file) {
                            Some(copy) => done = self.store(copy),
                            None => self.error = Some(l("Kopyalanamadı", "Could not copy").into()),
                        }
                    }
                });
                ui.add_space(6.0);
                ui.add_enabled_ui(self.edit != Edit::default(), |ui| {
                    if button(ui, l("Sıfırla", "Reset"), th, false) {
                        (self.edit, self.ratio) = (Edit::default(), 0);
                    }
                });
                ui.add_enabled_ui(!self.redo.is_empty(), |ui| {
                    if button(ui, l("Yinele", "Redo"), th, false) {
                        self.step_back(true);
                    }
                });
                ui.add_enabled_ui(!self.undo.is_empty(), |ui| {
                    if button(ui, l("Geri al", "Undo"), th, false) {
                        self.step_back(false);
                    }
                });
                // What is left in the middle: the name.
                let name = crate::sticker::shown_name(&self.file);
                let (text, col) = self.error.as_ref().map_or((name, th.fg.gamma_multiply(0.8)), |e| (e.clone(), Color32::from_rgb(255, 110, 100)));
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| ui.add(egui::Label::new(RichText::new(text).size(13.0).color(col)).truncate()));
            });
        });
        done
    }

    fn store(&mut self, to: PathBuf) -> Option<Done> {
        match self.edit.save(&to) {
            Ok(()) => Some(Done::Use(to, self.size)),
            Err(e) => {
                self.error = Some(format!("{}: {e}", l("Kaydedilemedi", "Could not save")));
                None
            }
        }
    }

    fn canvas(&mut self, ui: &mut egui::Ui, th: &Theme, area: Rect) {
        let p = ui.painter_at(area);
        p.rect_filled(area, 10, Color32::from_black_alpha(if th.fg.r() > 128 { 90 } else { 40 }));
        let Some(tex) = self.texture(ui.ctx()) else {
            if self.error.is_none() {
                ui.put(Rect::from_center_size(area.center(), Vec2::splat(28.0)), egui::Spinner::new().color(th.fg));
            }
            return;
        };
        let full = self.full();
        let room = area.shrink(18.0);
        let pic = Rect::from_center_size(room.center(), full * (room.width() / full.x).min(room.height() / full.y).max(0.0001));
        p.image(tex, pic, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        let crop = self.crop();
        let place = |c: [f32; 4]| Rect::from_min_size(pic.min + vec2(c[0], c[1]) * pic.size(), vec2(c[2], c[3]) * pic.size());
        let r = place(crop);

        let resp = ui.interact(area, ui.id().with("crop"), Sense::click_and_drag());
        let what = |m: Pos2| -> Option<Grab> {
            const NEAR: f32 = 11.0;
            if !r.expand(NEAR).contains(m) {
                return None;
            }
            // On a small crop the edges win only outside of it, so that it can still be moved.
            let edge = |v: f32, a: f32, b: f32| {
                let reach = NEAR.min((b - a) / 4.0);
                if v < a + reach { -1 } else if v > b - reach { 1 } else { 0 }
            };
            match (edge(m.x, r.left(), r.right()), edge(m.y, r.top(), r.bottom())) {
                (0, 0) => Some(Grab::Move),
                (x, y) => Some(Grab::Edge(x, y)),
            }
        };
        if resp.drag_started() {
            let from = ui.input(|i| i.pointer.press_origin());
            self.grab = from.and_then(|m| Some((what(m)?, crop, m)));
        }
        if let (Some((g, start, from)), Some(m)) = (self.grab, resp.interact_pointer_pos()) {
            let keep = self.keep();
            self.edit.crop = Some(dragged(start, g, (m - from) / pic.size(), keep));
        }
        if resp.drag_stopped() || !resp.dragged() {
            self.grab = None;
        }
        let shape = self.grab.map(|g| g.0).or_else(|| resp.hover_pos().and_then(what));
        if let Some(g) = shape {
            ui.ctx().set_cursor_icon(match g {
                Grab::Move => CursorIcon::Move,
                Grab::Edge(0, _) => CursorIcon::ResizeVertical,
                Grab::Edge(_, 0) => CursorIcon::ResizeHorizontal,
                Grab::Edge(x, y) if x == y => CursorIcon::ResizeNwSe,
                _ => CursorIcon::ResizeNeSw,
            });
        }

        let r = place(self.crop());
        let dim = Color32::from_black_alpha(150);
        for cover in [
            Rect::from_min_max(pic.min, pos2(pic.right(), r.top())),
            Rect::from_min_max(pos2(pic.left(), r.bottom()), pic.max),
            Rect::from_min_max(pos2(pic.left(), r.top()), pos2(r.left(), r.bottom())),
            Rect::from_min_max(pos2(r.right(), r.top()), pos2(pic.right(), r.bottom())),
        ] {
            p.rect_filled(cover, 0, dim);
        }
        let thin = Stroke::new(1.0_f32, Color32::from_white_alpha(if self.grab.is_some() { 120 } else { 45 }));
        for k in [1.0 / 3.0, 2.0 / 3.0] {
            p.vline(egui::lerp(r.x_range().min..=r.x_range().max, k), r.y_range(), thin);
            p.hline(r.x_range(), egui::lerp(r.y_range().min..=r.y_range().max, k), thin);
        }
        p.rect_stroke(r, 0, Stroke::new(1.0_f32, Color32::from_white_alpha(220)), StrokeKind::Outside);
        // Corner brackets and edge bars.
        let len = 16f32.min(r.width() / 3.0).min(r.height() / 3.0);
        let bold = Stroke::new(3.5_f32, Color32::WHITE);
        for (c, x, y) in [(r.left_top(), 1.0, 1.0), (r.right_top(), -1.0, 1.0), (r.left_bottom(), 1.0, -1.0), (r.right_bottom(), -1.0, -1.0)] {
            p.line(vec![c + vec2(x * len, 0.0), c, c + vec2(0.0, y * len)], bold);
        }
        for (c, d) in [(r.center_top(), vec2(len / 2.0, 0.0)), (r.center_bottom(), vec2(len / 2.0, 0.0)), (r.left_center(), vec2(0.0, len / 2.0)), (r.right_center(), vec2(0.0, len / 2.0))] {
            p.line_segment([c - d, c + d], bold);
        }
        if self.grab.is_some() {
            let c = self.crop();
            let text = format!("{:.0} × {:.0}", c[2] * full.x, c[3] * full.y);
            let at = pos2(r.center().x, (r.bottom() + 16.0).min(area.bottom() - 12.0));
            let g = p.layout_no_wrap(text, FontId::proportional(12.0), Color32::WHITE);
            let b = Rect::from_center_size(at, g.size() + vec2(14.0, 6.0));
            p.rect_filled(b, 9, Color32::from_black_alpha(190));
            p.galley(b.min + vec2(7.0, 3.0), g, Color32::WHITE);
        }
    }

    /// Small frames side by side, as one texture.
    fn make_strip(&mut self, ctx: &egui::Context) {
        const N: usize = 14;
        const H: usize = 44;
        let Some(c) = self.clip.as_ref().filter(|c| c.frames.len() > 1) else { return };
        let w = 70;
        let mut out = ColorImage::filled([w * N, H], Color32::BLACK);
        for k in 0..N {
            let f = &c.frames[self.frame_at((k as f32 + 0.5) / N as f32 * c.total)];
            let [fw, fh] = f.size;
            // Fills its cell, middle part.
            let s = (fw as f32 / w as f32).min(fh as f32 / H as f32);
            for y in 0..H {
                for x in 0..w {
                    let sx = (fw as f32 / 2.0 + (x as f32 - w as f32 / 2.0) * s).clamp(0.0, fw as f32 - 1.0) as usize;
                    let sy = (fh as f32 / 2.0 + (y as f32 - H as f32 / 2.0) * s).clamp(0.0, fh as f32 - 1.0) as usize;
                    out.pixels[y * w * N + k * w + x] = f.pixels[sy * fw + sx];
                }
            }
        }
        self.strip = Some(ctx.load_texture("editor-strip", out, TextureOptions::LINEAR));
    }

    fn timeline(&mut self, ui: &mut egui::Ui, th: &Theme, area: Rect) {
        let Some((total, longest)) = self.clip.as_ref().map(|c| (c.total, c.longest)) else { return };
        let p = ui.painter().clone();
        // Play / pause, left of the strip.
        let b = Rect::from_min_size(area.min, vec2(40.0, 48.0));
        let resp = ui.interact(b, ui.id().with("play"), Sense::click()).on_hover_cursor(CursorIcon::PointingHand).on_hover_text(l("Oynat / duraklat (boşluk)", "Play / pause (space)"));
        if resp.clicked() {
            self.playing = !self.playing;
        }
        p.rect_filled(b, 8, th.fg.gamma_multiply(if resp.hovered() { 0.18 } else { 0.10 }));
        let c = b.center();
        if self.playing {
            for x in [-4.5, 4.5] {
                p.rect_filled(Rect::from_center_size(c + vec2(x, 0.0), vec2(4.0, 15.0)), 1, th.fg);
            }
        } else {
            p.add(egui::Shape::convex_polygon(vec![c + vec2(-5.0, -8.5), c + vec2(9.0, 0.0), c + vec2(-5.0, 8.5)], th.fg, Stroke::NONE));
        }
        let bar = Rect::from_min_max(pos2(b.right() + 16.0, area.top()), pos2(area.right() - 10.0, area.top() + 48.0));
        let x_of = |t: f32| bar.left() + bar.width() * (t / total).clamp(0.0, 1.0);
        let resp = ui.interact(bar.expand2(vec2(10.0, 0.0)), ui.id().with("time"), Sense::click_and_drag());
        let (from, to) = self.span();
        let what = |x: f32| {
            let (a, b) = ((x - x_of(from)).abs(), (x - x_of(to)).abs());
            // The handles stand outside the part they hold.
            if x < x_of(from) + 4.0 && a < 14.0 || a < b.min(6.0) {
                Slide::From
            } else if x > x_of(to) - 4.0 && b < 14.0 || b < 6.0 {
                Slide::To
            } else {
                Slide::Head
            }
        };
        if resp.drag_started() || resp.clicked() {
            self.slide = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos()).map(|m| what(m.x));
        }
        if let (Some(s), Some(m)) = (self.slide, resp.interact_pointer_pos()) {
            let t = ((m.x - bar.left()) / bar.width()).clamp(0.0, 1.0) * total;
            const SHORT: f32 = 0.2;
            match s {
                Slide::Head => self.at = t.clamp(0.0, (total - 0.001).max(0.0)),
                Slide::From => {
                    let t = t.min(to - SHORT).max(0.0);
                    self.set_span(t, to.min(t + longest));
                    self.at = t;
                }
                Slide::To => {
                    let t = t.max(from + SHORT).min(total);
                    self.set_span(from.max(t - longest), t);
                    self.at = (t - 0.03).max(0.0);
                }
            }
        }
        if !resp.dragged() {
            self.slide = None;
        }
        if let Some(m) = resp.hover_pos() {
            ui.ctx().set_cursor_icon(if what(m.x) == Slide::Head { CursorIcon::PointingHand } else { CursorIcon::ResizeHorizontal });
        }
        let (from, to) = self.span();
        if let Some(s) = &self.strip {
            p.add(egui::epaint::RectShape::filled(bar, 6, Color32::WHITE).with_texture(s.id(), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))));
        }
        let (a, z) = (x_of(from), x_of(to));
        let dim = Color32::from_black_alpha(165);
        p.rect_filled(Rect::from_min_max(bar.min, pos2(a, bar.bottom())), 6, dim);
        p.rect_filled(Rect::from_min_max(pos2(z, bar.top()), bar.max), 6, dim);
        let held = Rect::from_min_max(pos2(a - 9.0, bar.top() - 2.0), pos2(z + 9.0, bar.bottom() + 2.0));
        for (x, l) in [(a - 9.0, true), (z, false)] {
            let r = Rect::from_min_size(pos2(x, held.top()), vec2(9.0, held.height()));
            p.rect_filled(r, if l { egui::CornerRadius { nw: 5, sw: 5, ne: 0, se: 0 } } else { egui::CornerRadius { ne: 5, se: 5, nw: 0, sw: 0 } }, th.accent);
            p.rect_filled(Rect::from_center_size(r.center(), vec2(2.0, 14.0)), 1, Color32::from_white_alpha(220));
        }
        for y in [held.top(), held.bottom() - 2.5] {
            p.rect_filled(Rect::from_min_size(pos2(a, y), vec2(z - a, 2.5)), 0, th.accent);
        }
        let x = x_of(self.at);
        p.rect_filled(Rect::from_center_size(pos2(x, bar.center().y), vec2(4.5, 58.0)), 2, Color32::from_black_alpha(130));
        p.rect_filled(Rect::from_center_size(pos2(x, bar.center().y), vec2(2.5, 56.0)), 1, Color32::WHITE);

        let small = FontId::proportional(12.0);
        let ink = th.fg.gamma_multiply(0.75);
        let y = bar.bottom() + 16.0;
        p.text(pos2(bar.left(), y), Align2::LEFT_CENTER, format!("{} – {}", secs(from), secs(to)), small.clone(), ink);
        p.text(pos2(bar.center().x, y), Align2::CENTER_CENTER, secs(self.at), small.clone(), th.fg);
        let long = (to - from) / self.edit.speed * if self.edit.bounce { 2.0 } else { 1.0 };
        let mut note = format!("{} {long:.1} {}", l("Döngü", "Loop"), l("sn", "s"));
        if to - from > longest - 0.01 {
            note += l(" (en uzunu)", " (the longest)");
        }
        p.text(pos2(bar.right(), y), Align2::RIGHT_CENTER, note, small, ink);
    }

    /// The result as the dock shows it, in its size.
    fn dock(&mut self, ui: &mut egui::Ui, th: &Theme, area: Rect) {
        let p = ui.painter_at(area);
        p.text(pos2(area.left() + 2.0, area.top() + 8.0), Align2::LEFT_CENTER, l("Dock'ta böyle görünecek", "In the dock"), FontId::proportional(12.0), th.fg.gamma_multiply(0.7));
        let Some(tex) = self.texture(ui.ctx()) else { return };
        let (c, full, h) = (self.crop(), self.full(), self.size);
        let widest = if self.edit == Edit::default() { 4.0 } else { sticker::WIDEST_EDITED };
        let w = (h * c[2] * full.x / (c[3] * full.y) * self.edit.stretch).clamp(24.0, h * widest);
        let bar = Rect::from_min_size(pos2(area.left(), area.top() + 20.0), vec2((w + 14.0 + 3.0 * (h + 8.0)).min(area.width()), h + 12.0));
        p.rect(bar, 14, th.fg.gamma_multiply(0.10), Stroke::new(1.0_f32, th.fg.gamma_multiply(0.25)), StrokeKind::Inside);
        let r = Rect::from_min_size(bar.min + vec2(7.0, 6.0), vec2(w, h));
        let uv = Rect::from_min_size(pos2(c[0], c[1]), vec2(c[2], c[3]));
        p.add(egui::epaint::RectShape::filled(r, self.edit.round.min(h / 2.0), Color32::WHITE).with_texture(tex, uv));
        for i in 0..3 {
            let s = Rect::from_center_size(pos2(r.right() + 8.0 + (i as f32 + 0.5) * (h + 8.0), r.center().y), Vec2::splat((h * 0.62).min(34.0)));
            p.rect_filled(s, 8, th.fg.gamma_multiply(0.16));
        }
    }

    fn panel(&mut self, ui: &mut egui::Ui, th: &Theme) {
        ui.set_width(PANEL - 14.0);
        ui.add_enabled_ui(self.clip.is_some(), |ui| {
            group(ui, th, l("Kırpma", "Crop"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    for (i, (tr, en, _)) in RATIOS.iter().enumerate() {
                        if chip(ui, th, l(tr, en), self.ratio == i) {
                            self.ratio = i;
                            if let Some(k) = self.keep() {
                                // From everything, so that trying one after another does not shrink it.
                                self.edit.crop = Some(of_ratio([0.0, 0.0, 1.0, 1.0], k));
                            }
                        }
                    }
                });
                ui.add_space(4.0);
                let (full, c) = (self.full(), self.crop());
                let mut px = [c[0] * full.x, c[1] * full.y, c[2] * full.x, c[3] * full.y].map(|v| v.round());
                let was = px;
                egui::Grid::new("crop-px").num_columns(4).spacing(vec2(6.0, 6.0)).show(ui, |ui| {
                    for (i, name) in ["X", "Y", l("En", "W"), l("Boy", "H")].into_iter().enumerate() {
                        ui.label(RichText::new(name).size(12.0).color(th.fg.gamma_multiply(0.7)));
                        let end = if i % 2 == 0 { full.x } else { full.y };
                        ui.add_sized([72.0, 24.0], egui::DragValue::new(&mut px[i]).range(0.0..=end).suffix(" px").max_decimals(0));
                        if i == 1 {
                            ui.end_row();
                        }
                    }
                });
                if px != was {
                    let n = [px[0] / full.x, px[1] / full.y, px[2] / full.x, px[3] / full.y];
                    // A new size keeps the chosen shape.
                    let d = vec2(n[2] - c[2], n[3] - c[3]);
                    self.edit.crop = Some(match self.keep() {
                        Some(_) if px[2] != was[2] => dragged(c, Grab::Edge(1, 0), d, self.keep()),
                        Some(_) if px[3] != was[3] => dragged(c, Grab::Edge(0, 1), d, self.keep()),
                        _ => sticker::inside(n),
                    });
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if chip(ui, th, l("Otomatik", "Automatic"), self.edit.crop.is_none()) {
                        (self.edit.crop, self.ratio) = (None, 0);
                    }
                    if chip(ui, th, l("Tamamı", "All"), self.edit.crop == Some([0.0, 0.0, 1.0, 1.0])) {
                        (self.edit.crop, self.ratio) = (Some([0.0, 0.0, 1.0, 1.0]), 0);
                    }
                    if chip(ui, th, l("Ortala", "Centre"), false) {
                        let c = self.crop();
                        self.edit.crop = Some([(1.0 - c[2]) / 2.0, (1.0 - c[3]) / 2.0, c[2], c[3]]);
                    }
                });
            });
            group(ui, th, l("Döndür ve çevir", "Turn and mirror"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    if chip(ui, th, l("Sola", "Left"), false) {
                        self.turn(false);
                    }
                    if chip(ui, th, l("Sağa", "Right"), false) {
                        self.turn(true);
                    }
                    if chip(ui, th, l("Yatay", "Horizontal"), self.edit.flip_x) {
                        self.flip(true);
                    }
                    if chip(ui, th, l("Dikey", "Vertical"), self.edit.flip_y) {
                        self.flip(false);
                    }
                });
            });
            group(ui, th, l("Boyut", "Size"), |ui| {
                let (lo, hi) = crate::config::Config::range("sticker_size");
                let was = self.size_was;
                bar(ui, th, l("Dock'taki yükseklik", "Height in the dock"), &mut self.size, lo..=hi, was, |v| format!("{v:.0} pt"));
                bar(ui, th, l("Genişlik", "Width"), &mut self.edit.stretch, 0.5..=2.0, 1.0, percent);
                bar(ui, th, l("Köşe yuvarlaklığı", "Corner radius"), &mut self.edit.round, 0.0..=40.0, 8.0, |v| format!("{v:.0} pt"));
            });
            if self.moving() {
                group(ui, th, l("Oynatma", "Playback"), |ui| {
                    bar(ui, th, l("Hız", "Speed"), &mut self.edit.speed, 0.25..=4.0, 1.0, |v| format!("{v:.2}×"));
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if chip(ui, th, l("İleri", "Forwards"), !self.edit.bounce) {
                            self.edit.bounce = false;
                        }
                        if chip(ui, th, l("İleri geri", "Back and forth"), self.edit.bounce) {
                            self.edit.bounce = true;
                        }
                    });
                });
            }
            group(ui, th, l("Renk", "Colour"), |ui| {
                let signed = |v: f32| format!("{:+.0}", v * 100.0);
                bar(ui, th, l("Parlaklık", "Brightness"), &mut self.edit.light, -1.0..=1.0, 0.0, signed);
                bar(ui, th, l("Kontrast", "Contrast"), &mut self.edit.contrast, -1.0..=1.0, 0.0, signed);
                bar(ui, th, l("Canlılık", "Saturation"), &mut self.edit.color, -1.0..=1.0, 0.0, signed);
            });
        });
    }
}

fn percent(v: f32) -> String {
    crate::i18n::pct(v * 100.0)
}

fn group(ui: &mut egui::Ui, th: &Theme, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE.fill(th.card).corner_radius(10).inner_margin(12).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).size(13.0).strong().color(th.fg));
        ui.add_space(4.0);
        add(ui);
    });
    ui.add_space(8.0);
}

fn chip(ui: &mut egui::Ui, th: &Theme, text: &str, on: bool) -> bool {
    let (fill, ink) = if on { (th.accent, crate::settings_app::ink_on(th.accent)) } else { (th.fg.gamma_multiply(0.08), th.fg) };
    ui.spacing_mut().button_padding.x = 9.0;
    ui.add(egui::Button::new(RichText::new(text).size(12.0).color(ink)).fill(fill).stroke(Stroke::NONE).corner_radius(7).min_size(vec2(0.0, 25.0))).on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// Name, value and slider; an arrow brings `def` back.
fn bar(ui: &mut egui::Ui, th: &Theme, name: &str, v: &mut f32, range: std::ops::RangeInclusive<f32>, def: f32, text: impl Fn(f32) -> String) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(name).size(12.0).color(th.fg.gamma_multiply(0.75)));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(text(*v)).size(12.0).color(th.fg));
            // Always there, so nothing moves while sliding.
            let away = (*v - def).abs() > 0.004;
            let (r, resp) = ui.allocate_exact_size(Vec2::splat(16.0), if away { Sense::click() } else { Sense::hover() });
            if away {
                crate::icons::paint(ui.painter(), Icon::Restart, r.shrink(2.0), th.fg.gamma_multiply(if resp.hovered() { 1.0 } else { 0.5 }));
                if resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(l("Varsayılan", "Default")).clicked() {
                    *v = def;
                }
            }
        });
    });
    ui.spacing_mut().slider_width = ui.available_width();
    ui.spacing_mut().slider_rail_height = 4.0;
    let (lo, hi) = (*range.start(), *range.end());
    let step = if hi - lo > 10.0 { 1.0 } else { 0.01 };
    let s = ui.add(egui::Slider::new(v, range).show_value(false).step_by(step).handle_shape(egui::style::HandleShape::Circle));
    let (rad, k) = (s.rect.height() / 2.5, (*v - lo) / (hi - lo));
    let c = pos2(egui::lerp(s.rect.left() + rad..=s.rect.right() - rad, k), s.rect.center().y);
    ui.painter().circle(c, 7.5, if th.fg.r() > 128 { Color32::from_rgb(70, 73, 82) } else { Color32::WHITE }, Stroke::new(1.0_f32, th.fg.gamma_multiply(0.25)));
    ui.painter().circle_filled(c, if s.hovered() || s.dragged() { 5.0 } else { 4.0 }, th.accent);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: [f32; 4], b: [f32; 4]) {
        assert!(a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4), "{a:?} {b:?}");
    }

    #[test]
    fn dragging_a_crop() {
        let c = [0.2, 0.2, 0.4, 0.4];
        near(dragged(c, Grab::Move, vec2(0.9, -0.9), None), [0.6, 0.0, 0.4, 0.4]);
        near(dragged(c, Grab::Edge(1, 0), vec2(0.1, 0.3), None), [0.2, 0.2, 0.5, 0.4]);
        near(dragged(c, Grab::Edge(-1, -1), vec2(-0.1, 0.1), None), [0.1, 0.3, 0.5, 0.3]);
        // Past the other side: stops at the least size.
        near(dragged(c, Grab::Edge(-1, 0), vec2(0.9, 0.0), None), [0.6 - LEAST, 0.2, LEAST, 0.4]);
        // The shape stays, whatever is dragged how far; the other corner too.
        for g in [Grab::Edge(1, 1), Grab::Edge(-1, 1), Grab::Edge(1, 0), Grab::Edge(0, -1)] {
            for d in [vec2(0.7, 0.2), vec2(-0.2, -0.9), vec2(0.05, -0.05)] {
                let r = dragged([0.2, 0.3, 0.4, 0.2], g, d, Some(2.0));
                assert!((r[2] / r[3] - 2.0).abs() < 1e-3 && r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[2] <= 1.0001 && r[1] + r[3] <= 1.0001, "{g:?} {d:?} {r:?}");
                if g == Grab::Edge(1, 1) {
                    near([r[0], r[1], 0.0, 0.0], [0.2, 0.3, 0.0, 0.0]);
                }
            }
        }
        near(of_ratio([0.0, 0.0, 1.0, 1.0], 2.0), [0.0, 0.25, 1.0, 0.5]);
        // Four quarter turns bring it back.
        near(turned(turned(turned(turned([0.1, 0.2, 0.3, 0.4])))), [0.1, 0.2, 0.3, 0.4]);
    }

    /// Real clicks and drags on a copy of a picture, then what the dock makes of it; also draws the
    /// editor to target/shots. `LGW_MEDIA`=a GIF or video.
    #[test]
    #[ignore = "needs a picture; draws to target/shots"]
    fn edits_a_real_picture() {
        let src = PathBuf::from(std::env::var("LGW_MEDIA").unwrap());
        let file = std::env::temp_dir().join(format!("lgw-editor.{}", src.extension().unwrap().to_string_lossy()));
        std::fs::copy(&src, &file).unwrap();
        let _ = Edit::default().save(&file);
        crate::i18n::set_lang("tr");
        let th = Theme { fg: Color32::from_gray(240), card: Color32::from_white_alpha(14), tint: Color32::from_rgb(30, 32, 42), accent: Color32::from_rgb(90, 150, 255), liquid: false };
        let mut started = false;
        let ui = move |ctx: &egui::Context, x: &mut (Option<Editor>, Option<Done>)| {
            if !std::mem::replace(&mut started, true) {
                return crate::settings_app::prepare(ctx, &th);
            }
            egui::CentralPanel::default().frame(egui::Frame::NONE.fill(th.tint).inner_margin(16)).show(ctx, |ui| {
                if let Some(d) = x.0.as_mut().and_then(|e| e.show(ui, &th)) {
                    x.1 = Some(d);
                }
            });
        };
        let opened = Editor::open(file.clone(), 50.0, &egui::Context::default());
        let mut h = egui_kittest::Harness::builder().with_size(vec2(1000.0, 700.0)).with_step_dt(1.0 / 60.0).wgpu().build_state(ui, (Some(opened), None));
        let t = std::time::Instant::now();
        while h.state().0.as_ref().unwrap().clip.is_none() && t.elapsed().as_secs() < 50 {
            std::thread::sleep(Duration::from_millis(100));
            h.run_steps(1);
        }
        println!("opened in {:?}", t.elapsed());
        h.run_steps(5);
        let snap = |h: &mut egui_kittest::Harness<_>, n: &str| {
            let _ = std::fs::create_dir_all("target/shots");
            h.render().unwrap().save(format!("target/shots/editor-{n}.png")).unwrap();
        };
        snap(&mut h, "1");
        fn drag(h: &mut egui_kittest::Harness<(Option<Editor>, Option<Done>)>, a: Pos2, b: Pos2) {
            for (p, down) in [(a, None), (a, Some(true)), ((a + b.to_vec2()) / 2.0, None), (b, None), (b, Some(false))] {
                h.input_mut().events.push(egui::Event::PointerMoved(p));
                if let Some(pressed) = down {
                    h.input_mut().events.push(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
                }
                h.run_steps(2);
            }
        }
        fn ed<'a>(h: &'a egui_kittest::Harness<'_, (Option<Editor>, Option<Done>)>) -> &'a Editor {
            h.state().0.as_ref().unwrap()
        }
        // Where the picture is: same sums as `canvas`.
        let canvas = Rect::from_min_max(pos2(16.0, 52.0), pos2(1000.0 - 16.0 - PANEL - 14.0, 700.0 - 16.0 - 10.0 - 94.0 - if ed(&h).moving() { 92.0 } else { 0.0 }));
        let full = ed(&h).full();
        let room = canvas.shrink(18.0);
        let pic = Rect::from_center_size(room.center(), full * (room.width() / full.x).min(room.height() / full.y));
        h.state_mut().0.as_mut().unwrap().edit.crop = Some([0.0, 0.0, 1.0, 1.0]);
        h.run_steps(2);
        drag(&mut h, pic.right_bottom(), pic.right_bottom() - pic.size() * 0.4);
        let c = ed(&h).edit.crop.unwrap();
        assert!((c[2] - 0.6).abs() < 0.03 && (c[3] - 0.6).abs() < 0.03 && c[0] == 0.0, "{c:?}");
        drag(&mut h, pic.min + pic.size() * 0.3, pic.min + pic.size() * 0.4);
        let c = ed(&h).edit.crop.unwrap();
        assert!((c[0] - 0.1).abs() < 0.03 && (c[2] - 0.6).abs() < 0.03, "{c:?}");
        // Undo takes back one drag, redo brings it again.
        h.state_mut().0.as_mut().unwrap().step_back(false);
        assert!(ed(&h).edit.crop.unwrap()[0] == 0.0);
        h.state_mut().0.as_mut().unwrap().step_back(true);
        assert_eq!(ed(&h).edit.crop, Some(c));
        if ed(&h).moving() {
            let y = canvas.bottom() + 8.0 + 24.0;
            let (l, r) = (canvas.left() + 56.0, canvas.right() - 10.0);
            let total = ed(&h).clip.as_ref().unwrap().total;
            drag(&mut h, pos2(l - 4.0, y), pos2(l + (r - l) * 0.25, y));
            drag(&mut h, pos2(r + 4.0, y), pos2(l + (r - l) * 0.5, y));
            let (a, b) = ed(&h).span();
            assert!((a / total - 0.25).abs() < 0.03 && (b / total - 0.5).abs() < 0.03, "{a} {b} {total}");
        }
        {
            let e = &mut h.state_mut().0.as_mut().unwrap().edit;
            (e.color, e.round, e.speed) = (0.4, 16.0, 2.0);
        }
        h.run_steps(5);
        snap(&mut h, "2");
        let want = ed(&h).edit.clone();
        // "Save and use", top right.
        drag(&mut h, pos2(930.0, 30.0), pos2(930.0, 30.0));
        assert!(matches!(&h.state().1, Some(Done::Use(f, s)) if *f == file && *s == 50.0));
        assert_eq!(Edit::load(&file), want);
        let t = std::time::Instant::now();
        let v = sticker::decode(&file, 50, usize::MAX).unwrap();
        let play: f32 = v.iter().map(|f| f.delay.as_secs_f32()).sum();
        println!("{} frames of {:?}, {play:.2} s, in {:?}", v.len(), v[0].image.size, t.elapsed());
        let k = v[0].image.size[0] as f32 / v[0].image.size[1] as f32;
        assert!((k - c[2] * full.x / (c[3] * full.y)).abs() < 0.1, "{k}");
        let (a, b) = ed(&h).span();
        assert!(!ed(&h).moving() || (play - (b - a) / 2.0).abs() < 0.2, "{play} {a} {b}");
        let _ = std::fs::remove_file(&file);
        let _ = Edit::default().save(&file);
    }
}
