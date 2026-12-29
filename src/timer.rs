//! Countdown timer and stopwatch: set in the clock's popup, shown running on the dock.
//! ponytail: kept in memory only, a restart of the dock ends them.

use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, vec2, Color32, FontId, RichText, Sense, Shape, Stroke, Vec2};

use crate::i18n::l;
use crate::icons::{self, Icon};
use crate::popup::Theme;

pub struct Timer {
    /// Countdown: when it ends (running), or what is left (paused).
    end: Option<Instant>,
    left: Option<Duration>,
    total: Duration,
    /// Stopwatch: running since, and what it had before.
    since: Option<Instant>,
    before: Duration,
    minutes: u32,
}

/// "4:05", "1:02:09".
pub fn clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A countdown reads 0 only when it is over.
fn up(d: Duration) -> u64 {
    d.as_millis().div_ceil(1000) as u64
}

impl Default for Timer {
    fn default() -> Self {
        Self { end: None, left: None, total: Duration::ZERO, since: None, before: Duration::ZERO, minutes: 15 }
    }
}

impl Timer {
    fn start(&mut self, total: Duration) {
        (self.total, self.left, self.end) = (total, None, Some(Instant::now() + total));
    }

    fn remaining(&self) -> Option<Duration> {
        self.end.map(|e| e.saturating_duration_since(Instant::now())).or(self.left)
    }

    fn pause(&mut self) {
        match (self.end.take(), self.left.take()) {
            (Some(e), _) => self.left = Some(e.saturating_duration_since(Instant::now())),
            (None, Some(d)) => self.end = Some(Instant::now() + d),
            _ => {}
        }
    }

    fn elapsed(&self) -> Duration {
        self.before + self.since.map_or(Duration::ZERO, |s| s.elapsed())
    }

    fn watch(&self) -> bool {
        self.since.is_some() || !self.before.is_zero()
    }

    /// Something to show on the dock.
    pub fn active(&self) -> bool {
        self.remaining().is_some() || self.watch()
    }

    /// Every frame: the length of a countdown that just ended. Keeps the frames coming it needs.
    pub fn tick(&mut self, ctx: &egui::Context) -> Option<Duration> {
        let end = self.end?;
        let now = Instant::now();
        if now >= end {
            self.end = None;
            return Some(self.total);
        }
        ctx.request_repaint_after(end - now + Duration::from_millis(5));
        None
    }

    /// Dock tile: the time, inside a ring that empties with the countdown.
    pub fn tile(&self, ui: &mut egui::Ui, theme: Theme) -> egui::Response {
        let k = icons::tile_k();
        let left = self.remaining();
        let text = clock(left.map_or(self.elapsed().as_secs(), up));
        // As wide as its widest digits: the dock does not breathe with every second.
        let room: String = text.chars().map(|c| if c == ':' { c } else { '0' }).collect();
        let font = FontId::proportional(14.0 * k);
        let w = ui.fonts(|f| f.layout_no_wrap(room, font.clone(), theme.fg)).size().x;
        let (r, resp) = ui.allocate_exact_size(Vec2::new(w + 42.0 * k, icons::tile_h()), Sense::click());
        let p = ui.painter();
        p.rect_filled(r, 8, theme.card);
        let running = self.end.is_some() || (left.is_none() && self.since.is_some());
        let (c, rad) = (pos2(r.left() + 18.0 * k, r.center().y), 7.5 * k);
        p.circle_stroke(c, rad, Stroke::new(2.2 * k, theme.fg.gamma_multiply(0.2)));
        let part = match left {
            Some(d) => d.as_secs_f32() / self.total.as_secs_f32().max(1.0),
            None => self.elapsed().as_secs_f32() / 60.0 % 1.0,
        };
        let n = (48.0 * part).ceil().max(1.0) as usize;
        let arc = (0..=n).map(|i| c + Vec2::angled(std::f32::consts::TAU * (part * i as f32 / n as f32 - 0.25)) * rad).collect();
        let col = if running { theme.accent } else { theme.fg.gamma_multiply(0.5) };
        p.add(Shape::line(arc, Stroke::new(2.2 * k, col)));
        p.text(pos2(c.x + rad + 8.0 * k, r.center().y), egui::Align2::LEFT_CENTER, text, font, theme.fg.gamma_multiply(if running { 1.0 } else { 0.6 }));
        if resp.hovered() {
            p.rect_filled(r, 8, theme.fg.gamma_multiply(0.08));
        }
        self.next_second(ui.ctx());
        resp
    }

    /// The next frame when the shown second changes, not sooner.
    fn next_second(&self, ctx: &egui::Context) {
        let ms = match (self.end, self.since) {
            (Some(_), _) => self.remaining().map_or(0, |d| d.as_millis() % 1000),
            (None, Some(_)) => 1000 - self.elapsed().as_millis() % 1000,
            _ => return,
        };
        ctx.request_repaint_after(Duration::from_millis(ms as u64 + 5));
    }

    /// The part under the calendar.
    pub fn section(&mut self, ui: &mut egui::Ui, theme: Theme) {
        ui.add_space(8.0);
        icons::card(ui, theme, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            egui::Frame::NONE.inner_margin(egui::Margin::symmetric(4, 2)).show(ui, |ui| self.controls(ui, theme));
        });
        self.next_second(ui.ctx());
    }

    fn controls(&mut self, ui: &mut egui::Ui, theme: Theme) {
        let chip = |ui: &mut egui::Ui, text: &str, w: f32| ui.add(egui::Button::new(RichText::new(text).size(12.0)).fill(theme.card).corner_radius(8).min_size(vec2(w, 26.0))).clicked();
        let big = |ui: &mut egui::Ui, secs: u64, color: Color32| ui.label(RichText::new(clock(secs)).size(22.0).color(color));
        icons::caption(ui, theme, l("Zamanlayıcı", "Timer"));
        if let Some(d) = self.remaining() {
            ui.horizontal(|ui| {
                big(ui, up(d), theme.fg);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icons::button(ui, theme, Icon::Close, l("İptal", "Cancel")).clicked() {
                        (self.end, self.left) = (None, None);
                    }
                    if chip(ui, if self.end.is_some() { l("Duraklat", "Pause") } else { l("Sürdür", "Resume") }, 70.0) {
                        self.pause();
                    }
                });
            });
        } else {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for m in [1u32, 5, 10, 25] {
                    if chip(ui, &format!("{m} {}", l("dk", "min")), 40.0) {
                        self.start(Duration::from_secs(m as u64 * 60));
                    }
                }
                let v = &mut ui.visuals_mut().widgets;
                for w in [&mut v.inactive, &mut v.hovered, &mut v.active] {
                    (w.weak_bg_fill, w.bg_fill) = (theme.fg.gamma_multiply(0.12), theme.fg.gamma_multiply(0.12));
                }
                ui.visuals_mut().extreme_bg_color = theme.fg.gamma_multiply(0.12);
                ui.add(egui::DragValue::new(&mut self.minutes).range(1..=1440).speed(0.25));
                if icons::button(ui, theme, Icon::Check, l("Bu dakikayla başlat", "Start with these minutes")).clicked() {
                    self.start(Duration::from_secs(self.minutes as u64 * 60));
                }
            });
        }
        ui.add_space(6.0);
        icons::caption(ui, theme, l("Kronometre", "Stopwatch"));
        ui.horizontal(|ui| {
            big(ui, self.elapsed().as_secs(), theme.fg.gamma_multiply(if self.watch() { 1.0 } else { 0.5 }));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.watch() && icons::button(ui, theme, Icon::Restart, l("Sıfırla", "Reset")).clicked() {
                    (self.since, self.before) = (None, Duration::ZERO);
                }
                if chip(ui, if self.since.is_some() { l("Durdur", "Stop") } else { l("Başlat", "Start") }, 70.0) {
                    self.before = self.elapsed();
                    self.since = if self.since.is_some() { None } else { Some(Instant::now()) };
                }
            });
        });
    }
}

/// Windows' own alarm sound, once.
pub fn ring() {
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
    let f = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default()).join(r"Media\Alarm01.wav");
    let f = crate::wide(&f.to_string_lossy());
    unsafe {
        let _ = PlaySoundW(windows::core::PCWSTR(f.as_ptr()), None, SND_FILENAME | SND_ASYNC | SND_NODEFAULT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_pauses_and_ends_once() {
        assert_eq!([clock(0), clock(65), clock(3729)], ["0:00", "1:05", "1:02:09"]);
        assert_eq!((up(Duration::from_millis(1)), up(Duration::from_secs(2))), (1, 2));
        let ctx = egui::Context::default();
        let mut t = Timer::default();
        assert!(!t.active() && t.tick(&ctx).is_none());
        t.start(Duration::from_millis(40));
        t.pause();
        std::thread::sleep(Duration::from_millis(60));
        assert!(t.tick(&ctx).is_none() && t.active()); // paused: time stands still
        t.pause();
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(t.tick(&ctx), Some(Duration::from_millis(40)));
        assert!(t.tick(&ctx).is_none() && !t.active());
    }

    #[test]
    #[ignore = "draws to target/shots"]
    fn shot_timer() {
        let mut cal = crate::calendar::Calendar::new();
        let mut t = Timer::default();
        crate::popup::shot("timer", Vec2::new(306.0, 540.0), move |ui, th| {
            cal.popup(ui, th);
            t.section(ui, th);
        });
        let mut t = Timer::default();
        t.start(Duration::from_secs(1500));
        t.end = Some(Instant::now() + Duration::from_secs(1010));
        crate::popup::shot("timer-tile", Vec2::new(130.0, 70.0), move |ui, th| {
            t.tile(ui, th);
        });
    }
}
