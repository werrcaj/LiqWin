//! Own liquid-glass Start menu ("start" popup, opened by the dock's Start button, a lone Win key
//! press and Ctrl+Esc, see details.rs): search box on top (same ranking as the dock's search),
//! the dock's pinned apps as a 6-column grid, an A-Z "All apps" list, recent files and a bottom bar
//! with the user and the power actions. Esc / click outside / Win again closes it.
//! Arrow keys + Enter work in every list; typing always goes to the search box.
//!
//! ponytail: pins are the dock's pins, not Windows' binary Start layout (start2.bin).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Key, Modifiers, Rect, Sense, Vec2};

use crate::i18n::l;
use crate::icons::{self, Icon};
use crate::popup::Theme;
use crate::recent;
use crate::search::{self, Item, Search};
use crate::shell::OpenWindow;
use crate::tray::Bg;
use crate::Pinned;

pub const ID: &str = "start";
const W: f32 = 640.0;
const H: f32 = 720.0;
const COLS: usize = 6;
const CELL_H: f32 = 84.0;
const LIST_ROW: f32 = 32.0;
const BAR_H: f32 = 52.0;
const SEARCH_H: f32 = 36.0;
const GAP: f32 = 8.0;
const HEAD_H: f32 = 28.0;
const REC_ROWS: usize = 3;
const REC_H: f32 = 38.0;
/// Margin of the popup frame (popup.rs) on each side.
const FRAME: f32 = 12.0;

#[derive(PartialEq, Clone, Copy)]
enum View {
    Pinned,
    All,
}

/// One row of the A-Z list.
enum Row {
    Letter(char),
    App(usize),
}

pub struct StartMenu {
    /// Suggested apps for the pinned grid, computed once per opening (not every frame).
    suggested: Option<Vec<(String, Item)>>,
    query: String,
    last_q: String,
    results: Vec<Item>,
    view: View,
    /// Selected row / pin; only shown in the lists after the first arrow key (`navigated`).
    sel: usize,
    navigated: bool,
    scroll_to_sel: bool,
    /// Last frame drawn: a gap means the menu was closed and is now freshly opened.
    seen: Option<Instant>,
    apps: Vec<(String, Item)>,
    rows: Vec<Row>,
    recent: Vec<recent::Item>,
    recent_job: Bg<Vec<recent::Item>>,
    power_open: bool,
    /// When the power menu was opened (its animation).
    power_at: Instant,
    /// Profile (avatar) menu open, and since when.
    profile_open: bool,
    profile_at: Instant,
    power: crate::power::Power,
    user: String,
    /// Pinned-grid order the user dragged (app names, config `start.order`).
    pub order: Vec<String>,
    /// `order` changed by a drag: the dock saves it.
    pub order_changed: bool,
    /// Grid cell being dragged.
    drag: Option<usize>,
}

/// Where grid place `i` shows while place `from` is dragged over place `to`.
fn shifted(i: usize, from: usize, to: usize) -> usize {
    if i == from {
        to
    } else if from < to && i > from && i <= to {
        i - 1
    } else if to < from && i >= to && i < from {
        i + 1
    } else {
        i
    }
}

/// `names` rearranged by the saved `order`: listed ones first, in that order; the rest keep
/// their places after them. Returns indices into `names`.
fn arrange(names: &[&str], order: &[String]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..names.len()).collect();
    idx.sort_by_key(|&i| order.iter().position(|o| o.eq_ignore_ascii_case(names[i])).unwrap_or(usize::MAX));
    idx
}

impl StartMenu {
    /// The menu closed (any way): the next opening starts from a clean state.
    pub fn closed(&mut self) {
        self.seen = None;
    }

    pub fn new() -> Self {
        Self {
            suggested: None,
            query: String::new(),
            last_q: String::new(),
            results: Vec::new(),
            view: View::Pinned,
            sel: 0,
            navigated: false,
            scroll_to_sel: false,
            seen: None,
            apps: Vec::new(),
            rows: Vec::new(),
            recent: Vec::new(),
            recent_job: Bg::new(),
            power_open: false,
            power_at: Instant::now(),
            profile_open: false,
            profile_at: Instant::now(),
            power: crate::power::Power::default(),
            user: user_name(),
            order: Vec::new(),
            order_changed: false,
            drag: None,
        }
    }

    /// Popup size (points): 640 x 720, shorter on a small work area.
    pub fn size(ppp: f32) -> Vec2 {
        let wa = crate::work_area();
        vec2(W, ((wa.bottom - wa.top) as f32 / ppp - 90.0).clamp(440.0, H))
    }

    fn reset(&mut self, search: &Search, start_menu: &[PathBuf]) {
        self.query.clear();
        self.last_q.clear();
        self.results.clear();
        self.view = View::Pinned;
        self.sel = 0;
        self.navigated = false;
        self.power_open = false;
        self.profile_open = false;
        self.suggested = None;
        self.drag = None;
        self.apps = search.all_apps(start_menu);
        self.rows.clear();
        let mut letter = None;
        for (i, (name, _)) in self.apps.iter().enumerate() {
            let c = search::fold(name).chars().next().filter(|c| c.is_alphabetic()).map_or('#', |c| c.to_ascii_uppercase());
            if letter != Some(c) {
                letter = Some(c);
                self.rows.push(Row::Letter(c));
            }
            self.rows.push(Row::App(i));
        }
        #[cfg(test)]
        if crate::popup::SAMPLE.load(std::sync::atomic::Ordering::Relaxed) {
            self.user = "You".into();
            let file = |f: &str| recent::Item { path: format!(r"C:\Users\You\{f}"), name: f.rsplit('\\').next().unwrap_or(f).into(), is_dir: !f.contains('.'), opened: std::time::SystemTime::now() };
            self.recent = [r"Documents\Travel plan.docx", r"Pictures\Sunset.png", r"Documents\Budget.xlsx", r"Music\Evening mix", r"Videos\Birthday.mp4", r"Downloads\Recipe.pdf"].map(file).into();
            return;
        }
        self.recent_job.run(|| recent::list(REC_ROWS * 2));
    }

    /// The popup's content. Returns false when it should close (something ran).
    pub fn ui(&mut self, ui: &mut egui::Ui, theme: Theme, size: Vec2, pins: &[Pinned], start_menu: &[PathBuf], windows: &[OpenWindow], search: &mut Search) -> bool {
        let ctx = ui.ctx().clone();
        let fresh = self.seen.is_none_or(|t| t.elapsed() > Duration::from_millis(1500));
        self.seen = Some(Instant::now());
        if fresh {
            self.reset(search, start_menu);
        }
        if let Some(r) = self.recent_job.take() {
            self.recent = r;
        }
        ctx.request_repaint_after(Duration::from_millis(300));
        let top = ui.cursor().min.y;
        let w = ui.available_width();
        let inner_h = size.y - 2.0 * FRAME;
        ui.spacing_mut().item_spacing = vec2(0.0, GAP);
        let searching = !self.query.trim().is_empty();

        // Arrow keys (before the text box sees them).
        let list_len = if searching {
            self.results.len()
        } else if self.view == View::All {
            self.rows.len()
        } else {
            // The grid also holds the suggested apps after the pins.
            pins.len() + self.suggested.as_ref().map_or(0, Vec::len)
        };
        let (mut dx, mut dy) = (0i32, 0i32);
        if !self.power_open {
            ui.input_mut(|i| {
                dy += i.consume_key(Modifiers::NONE, Key::ArrowDown) as i32 - i.consume_key(Modifiers::NONE, Key::ArrowUp) as i32;
                if !searching && self.view == View::Pinned {
                    dx += i.consume_key(Modifiers::NONE, Key::ArrowRight) as i32 - i.consume_key(Modifiers::NONE, Key::ArrowLeft) as i32;
                }
            });
        }
        if (dx != 0 || dy != 0) && list_len > 0 {
            if !self.navigated && !searching {
                self.navigated = true;
                self.sel = self.first_selectable();
            } else if searching || self.view == View::Pinned {
                let step = if searching || self.view == View::All { dy } else { dx + dy * COLS as i32 };
                self.sel = (self.sel as i32 + step).clamp(0, list_len as i32 - 1) as usize;
            } else {
                self.sel = self.step_row(dy);
            }
            self.scroll_to_sel = true;
        }

        // Search box.
        let sbox = egui::TextEdit::singleline(&mut self.query)
            .id(egui::Id::new("lgw-start-search"))
            .hint_text(l("Uygulama, ayar ve dosya ara", "Search apps, settings and files"))
            .font(FontId::proportional(14.0))
            .desired_width(f32::INFINITY)
            .margin(egui::Margin::symmetric(34, 9));
        let resp = ui.add_sized(vec2(w, SEARCH_H), sbox);
        icons::paint(ui.painter(), Icon::Search, Rect::from_center_size(pos2(resp.rect.left() + 18.0, resp.rect.center().y), Vec2::splat(icons::ICON)), theme.fg.gamma_multiply(0.7));
        if fresh || ctx.memory(|m| m.focused().is_none()) {
            resp.request_focus();
        }
        if self.query != self.last_q {
            self.last_q = self.query.clone();
            self.results = if self.query.trim().is_empty() { Vec::new() } else { search.ranked(self.query.trim(), start_menu, windows) };
            self.sel = 0;
            self.navigated = false;
            self.power_open = false;
        }
        let searching = !self.query.trim().is_empty();
        let enter = ui.input(|i| i.key_pressed(Key::Enter));
        let body_top = ui.cursor().min.y;
        // Space the body may use: everything between the search box and the bottom bar.
        let body_h = inner_h - (body_top - top) - BAR_H - GAP;
        let mut keep = true;

        if searching {
            let mut run = enter.then_some(self.sel);
            let items = std::mem::take(&mut self.results);
            egui::ScrollArea::vertical().id_salt("start-results").max_height(body_h).auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, item) in items.iter().enumerate() {
                    let r = search.draw_item(ui, theme, item, i == self.sel);
                    search::context_menu(&r, item);
                    if r.hovered() && ui.input(|i| i.pointer.delta() != Vec2::ZERO) {
                        self.sel = i;
                    }
                    if self.scroll_to_sel && i == self.sel {
                        ui.scroll_to_rect(r.rect, None);
                    }
                    if r.clicked() {
                        run = Some(i);
                    }
                }
            });
            if let Some(item) = run.and_then(|i| items.get(i)) {
                keep = !search.run_item(item);
                if !keep {
                    // Closing: the next opening starts fresh.
                    self.seen = None;
                }
            }
            self.results = items;
        } else if self.view == View::Pinned {
            keep = self.pinned_view(ui, theme, w, body_h, enter, pins, start_menu, search);
            keep &= self.recent_view(ui, theme, w);
            // Fill what is left with the A-Z list instead of empty glass.
            let left = inner_h - BAR_H - (ui.cursor().min.y - top) - GAP;
            if keep && left > HEAD_H + 3.0 * LIST_ROW {
                ui.add_space(GAP);
                keep &= self.all_view(ui, theme, w, left - GAP, false, search, true);
            }
        } else {
            keep = self.all_view(ui, theme, w, body_h, enter, search, false);
        }
        self.scroll_to_sel = false;

        // Fixed height: pad whatever the body left over, then the bottom bar.
        let used = ui.cursor().min.y - top;
        ui.add_space((inner_h - BAR_H - used).max(0.0));
        let (button, prof) = self.bottom_bar(ui, theme, w);
        // Profile menu over the avatar, Windows 11 style.
        if self.profile_open {
            use crate::power::{menu_flyout, Action, Flyout};
            let items = [Some((Icon::Gear, l("Hesap ayarlarını değiştir", "Change account settings"))), None, Some((Icon::Lock, Action::Lock.label())), Some((Icon::SignOut, Action::SignOut.label()))];
            match menu_flyout(&ctx, theme, "start-profile-flyout", prof, true, &items, self.profile_at) {
                Flyout::Clicked(i) => {
                    match i {
                        0 => crate::open("ms-settings:yourinfo"),
                        2 => Action::Lock.run(),
                        _ => Action::SignOut.run(),
                    }
                    keep = false;
                }
                Flyout::Close => self.profile_open = false,
                Flyout::Stay => {}
            }
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                self.profile_open = false;
            }
        }
        // Power menu over the bottom right, Windows 11 style.
        if self.power_open {
            match self.power.flyout(&ctx, theme, button, self.power_at) {
                Some(true) => keep = false,
                Some(false) => self.power_open = false,
                None => {}
            }
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                self.power_open = false;
            }
        }
        if !keep {
            self.seen = None;
        }
        keep
    }

    /// Selected row of the A-Z list stays on an app, never a letter header.
    fn step_row(&self, dir: i32) -> usize {
        let mut i = self.sel as i32;
        loop {
            i += dir.signum();
            match self.rows.get(i as usize) {
                _ if i < 0 => return self.sel,
                None => return self.sel,
                Some(Row::App(_)) => return i as usize,
                Some(Row::Letter(_)) => {}
            }
        }
    }

    fn first_selectable(&self) -> usize {
        if self.view == View::All {
            self.rows.iter().position(|r| matches!(r, Row::App(_))).unwrap_or(0)
        } else {
            0
        }
    }

    /// Section title on the left, optional link button on the right (`back`: chevron points left, in front of the text).
    fn header(ui: &mut egui::Ui, theme: Theme, title: &str, w: f32, link: Option<(&str, bool)>) -> bool {
        let (r, _) = ui.allocate_exact_size(vec2(w, HEAD_H), Sense::hover());
        ui.painter().text(pos2(r.left() + 6.0, r.center().y), Align2::LEFT_CENTER, title, FontId::proportional(14.0), theme.fg);
        let Some((text, back)) = link else { return false };
        let font = FontId::proportional(12.5);
        let tw = ui.painter().layout_no_wrap(text.into(), font.clone(), theme.fg).size().x;
        let b = Rect::from_min_size(pos2(r.right() - tw - 46.0, r.center().y - 12.0), vec2(tw + 46.0, 24.0));
        let resp = ui.interact(b, ui.id().with(("start-link", text)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.hovered() {
            ui.painter().rect_filled(b, 6, theme.fg.gamma_multiply(0.1));
        }
        let (tx, ix, icon) = if back { (b.left() + 28.0, b.left() + 14.0, Icon::ChevronLeft) } else { (b.left() + 12.0, b.right() - 14.0, Icon::ChevronRight) };
        ui.painter().text(pos2(tx, b.center().y), Align2::LEFT_CENTER, text, font, theme.fg);
        icons::paint(ui.painter(), icon, Rect::from_center_size(pos2(ix, b.center().y), Vec2::splat(12.0)), theme.fg);
        resp.clicked()
    }

    /// "Pinned" grid. False when an app was launched.
    #[allow(clippy::too_many_arguments)]
    fn pinned_view(&mut self, ui: &mut egui::Ui, theme: Theme, w: f32, body_h: f32, enter: bool, pins: &[Pinned], start_menu: &[PathBuf], search: &mut Search) -> bool {
        // Few pins left a big empty hole: fill up to two rows with the most used / common apps.
        // Two rows; four when there are no recent files to recommend (fills the empty space).
        let rows_wanted = if self.recent.is_empty() { 4 } else { 2 };
        let want = (rows_wanted * COLS).saturating_sub(pins.len());
        let mut skip: Vec<String> = pins.iter().map(|p| p.name.clone()).collect();
        // Apps the user has arranged stay, whatever is most used this week.
        let kept: Vec<(String, Item)> = self
            .order
            .iter()
            .filter(|o| !skip.iter().any(|s| s.eq_ignore_ascii_case(o)))
            .filter_map(|o| self.apps.iter().find(|a| a.0.eq_ignore_ascii_case(o)).cloned())
            .take(want)
            .collect();
        skip.extend(kept.iter().map(|k| k.0.clone()));
        let want = want - kept.len();
        if self.suggested.as_ref().is_none_or(|e| e.len() > want) {
            self.suggested = Some(if want > 0 { search.suggested(start_menu, &skip, want) } else { Vec::new() });
        }
        let mut extra = kept;
        let fresh = self.suggested.clone().unwrap_or_default();
        extra.extend(fresh.into_iter().filter(|f| !extra.iter().any(|k| k.0.eq_ignore_ascii_case(&f.0))).collect::<Vec<_>>());
        let extra_tex: Vec<Option<egui::TextureHandle>> = extra.iter().map(|e| search.item_tex(ui.ctx(), &e.1)).collect();
        let cells = pins.len() + extra.len();
        if Self::header(ui, theme, l("Sabitlenmiş", "Pinned"), w, Some((l("Tüm uygulamalar", "All apps"), false))) {
            self.view = View::All;
            self.sel = 0;
            self.navigated = false;
            return true;
        }
        // Recommended section below needs its own height; the grid takes the rest.
        let rec_h = if self.recent.is_empty() { HEAD_H + REC_H + 2.0 * GAP } else { HEAD_H + REC_ROWS as f32 * REC_H + 2.0 * GAP };
        let rows = cells.div_ceil(COLS).max(1) as f32;
        let grid_h = (body_h - HEAD_H - GAP - rec_h).max(CELL_H).min(rows * CELL_H);
        // Grid place -> app (pins first, then the extras), as the user arranged them.
        let all_names: Vec<&str> = pins.iter().map(|p| p.name.as_str()).chain(extra.iter().map(|e| e.0.as_str())).collect();
        let place = arrange(&all_names, &self.order);
        let mut launch = (enter && self.navigated).then(|| place.get(self.sel).copied()).flatten();
        let mut drop: Option<(usize, usize)> = None;
        egui::ScrollArea::vertical().id_salt("start-pins").max_height(grid_h).auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let cw = ui.available_width() / COLS as f32;
            let names: Vec<(String, Option<egui::TextureHandle>)> = pins
                .iter()
                .map(|p| (p.name.clone(), p.tex.clone()))
                .chain(extra.iter().zip(&extra_tex).map(|(e, t)| (e.0.clone(), t.clone())))
                .collect();
            let shown: Vec<(String, Option<egui::TextureHandle>)> = place.iter().map(|&i| names[i].clone()).collect();
            let origin = ui.cursor().min;
            // The grid place under the pointer.
            let under = |p: egui::Pos2| {
                let (c, r) = (((p.x - origin.x) / cw).floor(), ((p.y - origin.y) / CELL_H).floor());
                (c >= 0.0 && (c as usize) < COLS && r >= 0.0).then(|| (r as usize * COLS + c as usize).min(shown.len().saturating_sub(1)))
            };
            if self.drag.is_none() {
                ui.ctx().animate_bool_with_time(egui::Id::new("start-lift"), false, 0.0);
            }
            let target = self.drag.and_then(|_| ui.input(|i| i.pointer.interact_pos())).and_then(under);
            for (row, chunk) in shown.chunks(COLS).enumerate() {
                let (rr, _) = ui.allocate_exact_size(vec2(cw * COLS as f32, CELL_H), Sense::hover());
                for (col, app) in chunk.iter().enumerate() {
                    let i = row * COLS + col;
                    let app = Cell { name: &app.0, tex: &app.1 };
                    let cell = Rect::from_min_size(rr.min + vec2(col as f32 * cw, 0.0), vec2(cw, CELL_H)).shrink(2.0);
                    let k = place[i];
                    let resp = ui.interact(cell, ui.id().with(("start-pin", app.name.as_str())), Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::PointingHand);
                    if resp.drag_started_by(egui::PointerButton::Primary) {
                        self.drag = Some(i);
                    }
                    if resp.drag_stopped() {
                        if let (Some(from), Some(to)) = (self.drag.take(), target) {
                            drop = Some((from, to));
                            // It glides into its place from where it was let go.
                            if let Some(p) = ui.input(|i| i.pointer.interact_pos()) {
                                let at = p - origin - vec2(cw / 2.0, 26.0);
                                ui.ctx().animate_value_with_time(egui::Id::new(("start-x", app.name.as_str())), at.x, 0.0);
                                ui.ctx().animate_value_with_time(egui::Id::new(("start-y", app.name.as_str())), at.y, 0.0);
                            }
                        }
                    }
                    // Drawn where it will be if dropped now, sliding there.
                    let j = match (self.drag, target) {
                        (Some(from), Some(to)) => shifted(i, from, to),
                        _ => i,
                    };
                    let to = vec2((j % COLS) as f32 * cw, (j / COLS) as f32 * CELL_H);
                    let x = ui.ctx().animate_value_with_time(egui::Id::new(("start-x", app.name.as_str())), to.x, 0.18);
                    let y = ui.ctx().animate_value_with_time(egui::Id::new(("start-y", app.name.as_str())), to.y, 0.18);
                    let cell = Rect::from_min_size(origin + vec2(x, y), vec2(cw, CELL_H)).shrink(2.0);
                    if self.drag == Some(i) {
                        // Its place-to-be: an empty, outlined slot.
                        ui.painter().rect_filled(cell, 8, theme.accent.gamma_multiply(0.14));
                        ui.painter().rect_stroke(cell, 8, egui::Stroke::new(1.5_f32, theme.accent), egui::StrokeKind::Inside);
                    }
                    if resp.hovered() || (self.navigated && self.sel == i) {
                        ui.painter().rect_filled(cell, 8, theme.fg.gamma_multiply(0.1));
                    }
                    if self.scroll_to_sel && self.sel == i {
                        ui.scroll_to_rect(cell, None);
                    }
                    let ir = Rect::from_center_size(pos2(cell.center().x, cell.top() + 26.0), Vec2::splat(32.0));
                    // The dragged icon follows the pointer, above everything.
                    if self.drag == Some(i) {
                        if let (Some(t), Some(p)) = (app.tex, ui.input(|i| i.pointer.interact_pos())) {
                            let top = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("start-drag")));
                            // Lifted: grows as it is picked up, over a soft shadow.
                            let lift = ui.ctx().animate_bool_with_time(egui::Id::new("start-lift"), true, 0.14);
                            let r = Rect::from_center_size(p - vec2(0.0, 6.0 * lift), Vec2::splat(32.0 + 12.0 * lift));
                            top.add(egui::epaint::Shadow { offset: [0, 8], blur: 18, spread: 0, color: Color32::from_black_alpha((110.0 * lift) as u8) }.as_shape(r, 10));
                            top.image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                        }
                    }
                    if self.drag == Some(i) {
                        continue; // it is in the hand
                    }
                    match &app.tex {
                        Some(t) => {
                            ui.painter().image(t.id(), ir, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                        }
                        None => letter_tile(ui, theme, ir, app.name.chars().next().unwrap_or('?')),
                    }
                    let name = fit(ui, &app.name, 12.0, cell.width() - 6.0);
                    ui.painter().text(pos2(cell.center().x, cell.top() + 58.0), Align2::CENTER_CENTER, name, FontId::proportional(12.0), theme.fg);
                    if resp.clicked() {
                        launch = Some(k);
                    }
                    if let Some(p) = pins.get(k) {
                        if resp.secondary_clicked() {
                            crate::ctxmenu::shell_menu(p.path.to_string_lossy().into_owned());
                        }
                    } else if let Some(e) = extra.get(k - pins.len()) {
                        search::context_menu(&resp, &e.1);
                    }
                }
            }
        });
        if let Some((from, to)) = drop {
            if from != to {
                let mut names: Vec<String> = place.iter().map(|&i| all_names[i].to_string()).collect();
                let moved = names.remove(from);
                names.insert(to.min(names.len()), moved);
                self.order = names;
                self.order_changed = true;
            }
        }
        if let Some(i) = launch {
            if let Some(app) = pins.get(i) {
                crate::open(&app.path.to_string_lossy());
                return false;
            }
            if let Some(e) = extra.get(i - pins.len()) {
                search.run_item(&e.1);
                return false;
            }
        }
        true
    }

    /// "Recommended": recent files in two columns. False when one was opened.
    fn recent_view(&mut self, ui: &mut egui::Ui, theme: Theme, w: f32) -> bool {
        Self::header(ui, theme, l("Önerilenler", "Recommended"), w, None);
        let (area, _) = ui.allocate_exact_size(vec2(w, if self.recent.is_empty() { REC_H } else { REC_ROWS as f32 * REC_H }), Sense::hover());
        if self.recent.is_empty() {
            ui.painter().text(area.left_center() + vec2(6.0, 0.0), Align2::LEFT_CENTER, l("Son dosya yok", "No recent files"), FontId::proportional(12.5), theme.fg.gamma_multiply(0.6));
        }
        let mut open = None;
        for (i, it) in self.recent.iter().take(REC_ROWS * 2).enumerate() {
            let cell = Rect::from_min_size(area.min + vec2((i % 2) as f32 * w / 2.0, (i / 2) as f32 * REC_H), vec2(w / 2.0, REC_H)).shrink2(vec2(2.0, 1.0));
            let resp = ui.interact(cell, ui.id().with(("start-rec", i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.hovered() {
                ui.painter().rect_filled(cell, 8, theme.fg.gamma_multiply(0.1));
            }
            let icon = if it.is_dir { Icon::Folder } else { Icon::File };
            icons::paint(ui.painter(), icon, Rect::from_center_size(pos2(cell.left() + 20.0, cell.center().y), Vec2::splat(20.0)), theme.fg.gamma_multiply(0.85));
            let name = fit(ui, &it.name, 13.0, cell.width() - 46.0);
            let dir = std::path::Path::new(&it.path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            ui.painter().text(pos2(cell.left() + 38.0, cell.center().y - 8.0), Align2::LEFT_CENTER, name, FontId::proportional(13.0), theme.fg);
            let dir = fit(ui, &dir, 11.0, cell.width() - 46.0);
            ui.painter().text(pos2(cell.left() + 38.0, cell.center().y + 9.0), Align2::LEFT_CENTER, dir, FontId::proportional(11.0), theme.fg.gamma_multiply(0.6));
            if resp.clicked() {
                open = Some((it.path.clone(), it.is_dir));
            }
            if resp.secondary_clicked() {
                crate::ctxmenu::shell_menu(it.path.clone());
            }
        }
        match open {
            Some((p, d)) => {
                recent::open_item(&p, d);
                false
            }
            None => true,
        }
    }

    /// A-Z list grouped by letter. False when an app was launched.
    /// `inline`: shown under Pinned/Recommended to fill the rest of the menu (no Back link, no
    /// keyboard selection), like the Windows 11 24H2 Start menu.
    fn all_view(&mut self, ui: &mut egui::Ui, theme: Theme, w: f32, body_h: f32, enter: bool, search: &mut Search, inline: bool) -> bool {
        let link = (!inline).then(|| (l("Geri", "Back"), true));
        if Self::header(ui, theme, l("Tüm uygulamalar", "All apps"), w, link) {
            self.view = View::Pinned;
            self.sel = 0;
            self.navigated = false;
            return true;
        }
        let mut launch = (enter && self.navigated && !inline).then_some(self.sel);
        let area_h = (body_h - HEAD_H - GAP).max(LIST_ROW);
        // `show_rows` adds the outer item spacing (GAP) to each row's pitch, but the rows are packed
        // without it: rows drifted from their slots and the list end / scroll target were off.
        let gap = std::mem::replace(&mut ui.spacing_mut().item_spacing.y, 0.0);
        egui::ScrollArea::vertical().id_salt(if inline { "start-all-inline" } else { "start-all" }).max_height(area_h).auto_shrink([false, false]).show_rows(ui, LIST_ROW, self.rows.len(), |ui, range| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let (x, y0) = (ui.cursor().min.x, ui.cursor().min.y - range.start as f32 * LIST_ROW);
            // Inline, `sel` is a pinned cell, not a row of this list.
            if self.scroll_to_sel && !inline {
                ui.scroll_to_rect(Rect::from_min_size(pos2(x, y0 + self.sel as f32 * LIST_ROW), vec2(w, LIST_ROW)), None);
            }
            for i in range {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), LIST_ROW), Sense::click());
                match self.rows[i] {
                    Row::Letter(c) => {
                        ui.painter().text(pos2(r.left() + 10.0, r.center().y), Align2::LEFT_CENTER, c, FontId::proportional(14.0), theme.accent);
                    }
                    Row::App(a) => {
                        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.hovered() || (!inline && self.navigated && self.sel == i) {
                            ui.painter().rect_filled(r, 6, theme.fg.gamma_multiply(0.1));
                        }
                        let (name, item) = &self.apps[a];
                        let ir = Rect::from_center_size(pos2(r.left() + 22.0, r.center().y), Vec2::splat(22.0));
                        match search.item_tex(ui.ctx(), item) {
                            Some(t) => {
                                ui.painter().image(t.id(), ir, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                            }
                            None => letter_tile(ui, theme, ir, name.chars().next().unwrap_or('?')),
                        }
                        let name = fit(ui, name, 13.0, r.width() - 50.0);
                        ui.painter().text(pos2(r.left() + 42.0, r.center().y), Align2::LEFT_CENTER, name, FontId::proportional(13.0), theme.fg);
                        if resp.clicked() {
                            launch = Some(i);
                        }
                        search::context_menu(&resp, item);
                    }
                }
            }
        });
        ui.spacing_mut().item_spacing.y = gap;
        if let Some(Row::App(a)) = launch.and_then(|i| self.rows.get(i)) {
            return !search.run_item(&self.apps[*a].1);
        }
        true
    }

    /// Avatar circle with the user's initial and the name (a button: the profile menu), and the
    /// power button. Returns (power button, profile button) rects.
    fn bottom_bar(&mut self, ui: &mut egui::Ui, theme: Theme, w: f32) -> (Rect, Rect) {
        let (r, _) = ui.allocate_exact_size(vec2(w, BAR_H), Sense::hover());
        ui.painter().hline(r.x_range(), r.top(), egui::Stroke::new(1.0_f32, theme.fg.gamma_multiply(0.15)));
        let c = pos2(r.left() + 26.0, r.center().y + 1.0);
        let name_w = ui.painter().layout_no_wrap(self.user.clone(), FontId::proportional(13.5), Color32::WHITE).size().x;
        let prof = Rect::from_min_max(pos2(r.left() + 4.0, c.y - 19.0), pos2(r.left() + 62.0 + name_w, c.y + 19.0));
        let pr = ui.interact(prof, ui.id().with("start-profile"), Sense::click());
        if self.profile_open || pr.hovered() {
            let a = if pr.is_pointer_button_down_on() { 0.16 } else if self.profile_open { 0.12 } else { 0.08 };
            ui.painter().rect_filled(prof, 6, theme.fg.gamma_multiply(a));
        }
        if pr.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            self.profile_open = !self.profile_open;
            self.power_open = false;
            self.profile_at = Instant::now();
        }
        ui.painter().circle_filled(c, 15.0, theme.accent);
        let initial = self.user.chars().next().map_or('?', |c| c.to_uppercase().next().unwrap_or(c));
        ui.painter().text(c, Align2::CENTER_CENTER, initial, FontId::proportional(15.0), Color32::WHITE);
        ui.painter().text(pos2(r.left() + 50.0, c.y), Align2::LEFT_CENTER, &self.user, FontId::proportional(13.5), theme.fg);
        // Power button: a rounded square that lights up on hover and stays lit while its menu is open.
        let b = Rect::from_center_size(pos2(r.right() - 22.0, c.y), Vec2::splat(34.0));
        let resp = ui.interact(b, ui.id().with("start-power"), Sense::click());
        if self.power_open || resp.hovered() {
            let a = if resp.is_pointer_button_down_on() { 0.16 } else if self.power_open { 0.12 } else { 0.08 };
            ui.painter().rect_filled(b, 6, theme.fg.gamma_multiply(a));
        }
        icons::paint(ui.painter(), Icon::Power, Rect::from_center_size(b.center(), Vec2::splat(18.0)), theme.fg);
        if resp.on_hover_text(l("Güç", "Power")).clicked() {
            self.power_open = !self.power_open;
            self.profile_open = false;
            self.power_at = Instant::now();
        }
        (b, prof)
    }
}

/// `text` shortened with "…" until it is at most `max_w` wide.
fn fit(ui: &egui::Ui, text: &str, size: f32, max_w: f32) -> String {
    let width = |s: &str| ui.painter().layout_no_wrap(s.into(), FontId::proportional(size), Color32::WHITE).size().x;
    if width(text) <= max_w {
        return text.to_string();
    }
    let mut s: Vec<char> = text.chars().collect();
    while s.len() > 1 {
        s.pop();
        let t = format!("{}…", s.iter().collect::<String>().trim_end());
        if width(&t) <= max_w {
            return t;
        }
    }
    text.to_string()
}

/// Placeholder for an app whose icon failed to load: its first letter on a soft tile.
fn letter_tile(ui: &egui::Ui, theme: Theme, r: Rect, c: char) {
    ui.painter().rect_filled(r, 6, theme.card.gamma_multiply(1.8));
    ui.painter().text(r.center(), Align2::CENTER_CENTER, c.to_uppercase().next().unwrap_or(c), FontId::proportional(r.height() * 0.5), theme.fg);
}

/// Windows display name of the signed-in user, else `%USERNAME%`.
fn user_name() -> String {
    use windows::core::PWSTR;
    use windows::Win32::Security::Authentication::Identity::{GetUserNameExW, NameDisplay};
    let mut buf = [0u16; 256];
    let mut n = buf.len() as u32;
    let ok = unsafe { GetUserNameExW(NameDisplay, Some(PWSTR(buf.as_mut_ptr())), &mut n) };
    let name = if ok { String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())]) } else { String::new() };
    if name.trim().is_empty() {
        std::env::var("USERNAME").unwrap_or_default()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_name_is_not_empty() {
        assert!(!user_name().is_empty());
    }

    #[test]
    fn rows_skip_letters() {
        let mut m = StartMenu::new();
        m.rows = vec![Row::Letter('A'), Row::App(0), Row::App(1), Row::Letter('B'), Row::App(2)];
        m.view = View::All;
        assert_eq!(m.first_selectable(), 1);
        m.sel = 2;
        assert_eq!(m.step_row(1), 4);
        assert_eq!(m.step_row(-1), 1);
        m.sel = 1;
        assert_eq!(m.step_row(-1), 1);
        m.sel = 4;
        assert_eq!(m.step_row(1), 4);
    }
}

/// A pinned-grid cell: a dock pin or a suggested app.
struct Cell<'a> {
    name: &'a String,
    tex: &'a Option<egui::TextureHandle>,
}

#[cfg(test)]
mod order_tests {
    use super::*;

    #[test]
    fn others_make_room_for_the_dragged_cell() {
        let moved = |from, to| (0..5).map(|i| shifted(i, from, to)).collect::<Vec<_>>();
        assert_eq!(moved(1, 3), [0, 3, 1, 2, 4]);
        assert_eq!(moved(3, 0), [1, 2, 3, 0, 4]);
        assert_eq!(moved(2, 2), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn dragged_order_comes_first_and_new_apps_follow() {
        let names = ["Chrome", "Firefox", "Claude", "New"];
        let order: Vec<String> = ["claude", "Chrome", "Gone", "Firefox"].map(String::from).to_vec();
        assert_eq!(arrange(&names, &order), [2, 0, 1, 3]);
        assert_eq!(arrange(&names, &[]), [0, 1, 2, 3]);
    }
}
