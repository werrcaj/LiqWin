//! Live info: a small dark pill that grows out of the dock for a moment (a new song, a USB drive,
//! a low battery, the end of a timer...) and folds back in.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, Color32, FontId, Rect, Sense, TextureHandle, Vec2};

use crate::icons::{self, Icon};

pub enum Art {
    Icon(Icon),
    Picture(TextureHandle),
}

pub struct Note {
    /// A newer note of the same kind replaces the one being shown.
    pub kind: &'static str,
    pub art: Art,
    pub color: Color32,
    pub title: String,
    pub sub: String,
    /// A level bar (0..=1) in place of `sub`.
    pub level: Option<f32>,
    pub secs: f32,
    /// Popup a click opens.
    pub open: Option<&'static str>,
}

const OPEN_S: f32 = 0.42;
const CLOSE_S: f32 = 0.28;

/// How far open the pill is: springs open, eases shut. `shown` / `left` = seconds since it began
/// to open / to close.
fn openness(shown: f32, left: Option<f32>) -> f32 {
    if let Some(t) = left {
        return (1.0 - t / CLOSE_S).clamp(0.0, 1.0).powi(2);
    }
    let u = (shown / OPEN_S).clamp(0.0, 1.0) - 1.0;
    1.0 + 2.2 * u.powi(3) + 1.2 * u.powi(2)
}

#[derive(Default)]
pub struct Island {
    /// Note, when it opened, when it starts to close.
    now: Option<(Note, Instant, Instant)>,
    queue: VecDeque<Note>,
}

impl Island {
    pub fn push(&mut self, n: Note) {
        if let Some(cur) = self.now.as_mut().filter(|c| c.0.kind == n.kind) {
            cur.2 = Instant::now() + Duration::from_secs_f32(n.secs);
            cur.0 = n;
            return;
        }
        self.queue.retain(|q| q.kind != n.kind);
        self.queue.push_back(n);
    }

    /// Draws it at the cursor, `h` points tall; the popup to open when it was clicked. Always takes
    /// one place in `ui`, so the ids of what follows stay the same with and without it.
    pub fn show(&mut self, ui: &mut egui::Ui, h: f32) -> Option<(&'static str, Rect)> {
        let gap = ui.spacing().item_spacing.x;
        if self.now.as_ref().is_some_and(|n| n.2.elapsed().as_secs_f32() >= CLOSE_S) {
            self.now = None;
        }
        if self.now.is_none() {
            if let Some(n) = self.queue.pop_front() {
                let t = Instant::now();
                let end = t + Duration::from_secs_f32(n.secs);
                self.now = Some((n, t, end));
            }
        }
        let Some((n, born, end)) = &mut self.now else {
            ui.allocate_exact_size(Vec2::new(0.0, h), Sense::hover());
            ui.add_space(-gap);
            return None;
        };
        let now = Instant::now();
        let left = (now > *end).then(|| (now - *end).as_secs_f32());
        let k = openness(born.elapsed().as_secs_f32(), left);
        let text = |s: &str, size: f32, a: f32| {
            let mut job = egui::text::LayoutJob::simple_singleline(s.to_owned(), FontId::proportional(size), Color32::WHITE.gamma_multiply(a));
            job.wrap = egui::text::TextWrapping::truncate_at_width(190.0);
            ui.fonts(|f| f.layout_job(job))
        };
        let (title, sub) = (text(&n.title, 13.0, 1.0), text(&n.sub, 11.0, 0.7));
        let pic = h - 12.0;
        let body = title.size().x.max(if n.level.is_some() { 110.0 } else { sub.size().x });
        let full = 6.0 + pic + 9.0 + body + 16.0;
        let (r, resp) = ui.allocate_exact_size(Vec2::new(full * k, h), Sense::click());
        ui.add_space(-gap * (1.0 - k.min(1.0)));
        let seen = k.clamp(0.0, 1.0);
        let p = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
        let round = (r.height().min(r.width()) / 2.0) as u8;
        p.rect_filled(r, round, Color32::from_black_alpha((225.0 * seen) as u8));
        p.rect_stroke(r, round, egui::Stroke::new(1.0_f32, Color32::from_white_alpha((34.0 * seen) as u8)), egui::StrokeKind::Inside);
        let slot = Rect::from_center_size(pos2(r.left() + 6.0 + pic / 2.0, r.center().y), Vec2::splat(pic * (0.6 + 0.4 * seen)));
        match &n.art {
            Art::Picture(t) => {
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                p.add(egui::epaint::RectShape::filled(slot, (slot.width() / 2.0) as u8, Color32::WHITE.gamma_multiply(seen)).with_texture(t.id(), uv));
            }
            Art::Icon(i) => {
                p.circle_filled(slot.center(), slot.width() / 2.0, n.color.gamma_multiply(0.28 * seen));
                icons::paint(&p, *i, Rect::from_center_size(slot.center(), Vec2::splat(slot.width() * 0.56)), n.color.gamma_multiply(seen));
            }
        }
        // The words follow once there is room for them.
        let a = ((seen - 0.5) * 2.0).clamp(0.0, 1.0);
        let x = slot.center().x + pic / 2.0 + 9.0;
        let two = n.level.is_some() || !n.sub.is_empty();
        let tall = title.size().y + if two { 14.0 } else { 0.0 };
        let y = r.center().y - tall / 2.0;
        let bar_y = y + title.size().y + 6.0;
        let words = |at, g: std::sync::Arc<egui::Galley>| p.add(egui::epaint::TextShape::new(at, g, Color32::WHITE).with_opacity_factor(a));
        words(pos2(x, y), title);
        if let Some(v) = n.level {
            let track = Rect::from_min_max(pos2(x, bar_y), pos2(x + body, bar_y + 4.0));
            p.rect_filled(track, 2, Color32::from_white_alpha((50.0 * a) as u8));
            let v = icons::glide(ui, egui::Id::new("island-level"), v.clamp(0.0, 1.0));
            p.rect_filled(Rect::from_min_max(track.min, pos2(x + body * v, track.max.y)), 2, n.color.gamma_multiply(a));
        } else {
            words(pos2(x, bar_y - 6.0), sub);
        }
        if resp.hovered() && left.is_none() {
            *end = (*end).max(now + Duration::from_millis(900)); // stays while the pointer is on it
        }
        if left.is_some() || born.elapsed().as_secs_f32() < OPEN_S {
            ui.ctx().request_repaint();
        } else {
            ui.ctx().request_repaint_after(end.saturating_duration_since(now) + Duration::from_millis(1));
        }
        if resp.clicked() {
            *end = now;
            return n.open.map(|o| (o, r));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(kind: &'static str, title: &str) -> Note {
        Note { kind, art: Art::Icon(Icon::Usb), color: Color32::WHITE, title: title.into(), sub: String::new(), level: None, secs: 3.0, open: None }
    }

    #[test]
    fn opens_fully_and_closes_fully() {
        assert!(openness(0.0, None).abs() < 1e-4 && (openness(OPEN_S, None) - 1.0).abs() < 1e-4 && (openness(9.0, None) - 1.0).abs() < 1e-4);
        assert!(openness(OPEN_S * 0.7, None) > 1.0); // springs a little past its size
        assert_eq!((openness(9.0, Some(0.0)), openness(9.0, Some(CLOSE_S))), (1.0, 0.0));
    }

    #[test]
    fn same_kind_replaces_others_wait() {
        let mut i = Island::default();
        i.now = Some((note("vol", "10"), Instant::now(), Instant::now()));
        i.push(note("vol", "20"));
        i.push(note("usb", "a"));
        i.push(note("usb", "b"));
        assert_eq!(i.now.as_ref().unwrap().0.title, "20");
        assert_eq!(i.queue.iter().map(|n| n.title.as_str()).collect::<Vec<_>>(), ["b"]);
    }

    #[test]
    #[ignore = "draws to target/shots"]
    fn shot_island() {
        crate::popup::shot("island", Vec2::new(620.0, 70.0), |ui, th| {
            ui.horizontal(|ui| {
                for (i, t, s, l) in [(Icon::Usb, "KINGSTON", "USB sürücü takıldı", None), (Icon::Timer, "Süre doldu", "25 dakika", None), (Icon::Speaker, "Spotify", "", Some(0.45))] {
                    let mut is = Island::default();
                    let past = Instant::now() - Duration::from_secs(2);
                    is.now = Some((Note { art: Art::Icon(i), color: th.accent, sub: s.into(), level: l, ..note("x", t) }, past, past + Duration::from_secs(60)));
                    is.show(ui, 44.0);
                }
            });
        });
    }
}
