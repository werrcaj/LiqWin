//! Window previews like the Windows taskbar's: hovering a running app's icon for `preview_delay` (config) opens
//! a glass popup above it with one card per window (title, close button, live DWM thumbnail drawn by
//! Windows into the popup). Click a card = focus that window; the popup closes `CLOSE_DELAY` after
//! the cursor has left both the icon and the popup.
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.

use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, Align2, Color32, FontId, Rect, Sense, Stroke, TextureHandle, Vec2};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
    DWMWA_EXTENDED_FRAME_BOUNDS, DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect, IsIconic};

use crate::popup::{Popups, Theme};
use crate::shell::OpenWindow;

/// Popup id (window title "LiqWin preview").
pub const ID: &str = "preview";
const CLOSE_DELAY: Duration = Duration::from_millis(300);
const CARD: Vec2 = Vec2::new(200.0, 150.0);
const GAP: f32 = 8.0;
const COLS: usize = 5;
const HEAD: f32 = 24.0;

pub enum Action {
    Focus(HWND),
    Close(HWND),
}

/// The app button under the cursor: (key, its windows, icon, screen x of its centre in points).
pub type Hovered = (String, Vec<HWND>, Option<TextureHandle>, f32);

#[derive(Default)]
pub struct Previews {
    /// Key of the button under the cursor and since when.
    hover: Option<(String, Instant)>,
    /// Clicked / right-clicked button: no preview for it until the cursor leaves it.
    blocked: Option<String>,
    /// Key of the app shown in the open popup.
    shown: Option<String>,
    hwnds: Vec<HWND>,
    icon: Option<TextureHandle>,
    /// Since when the cursor is off both the button and the popup.
    away: Option<Instant>,
    /// Popup window the thumbnails are registered on, and (source window, HTHUMBNAIL).
    dest: isize,
    thumbs: Vec<(isize, isize)>,
}

impl Previews {
    /// Once per dock frame, after the app buttons: open / switch / close the preview popup.
    /// `open_delay`: hover time before the preview opens (config `preview_delay`).
    pub fn track(&mut self, ctx: &egui::Context, popups: &mut Popups, hovered: Option<Hovered>, open_delay: Duration) {
        if popups.open == Some(ID) && self.hwnds.is_empty() {
            popups.close(); // every window of the app was closed from the popup
        }
        let open = popups.open == Some(ID);
        if !open {
            self.release();
            self.shown = None;
        }
        let hovered = hovered.filter(|h| !h.1.is_empty());
        let Some((key, hwnds, icon, x)) = hovered else {
            self.hover = None;
            self.blocked = None;
            if open {
                if cursor_over_popup() {
                    self.away = None;
                } else if self.away.get_or_insert_with(Instant::now).elapsed() >= CLOSE_DELAY {
                    popups.close();
                    self.release();
                    self.shown = None;
                    self.away = None;
                    return;
                }
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            return;
        };
        self.away = None;
        if self.hover.as_ref().is_none_or(|h| h.0 != key) {
            self.hover = Some((key.clone(), Instant::now()));
        }
        if self.blocked.as_ref().is_some_and(|b| *b != key) {
            self.blocked = None;
        }
        if self.blocked.is_some() {
            return;
        }
        if open {
            // Already showing: follow the cursor to the next app at once, like Windows.
            if self.shown.as_ref() != Some(&key) {
                popups.anchor_x = x;
                self.shown = Some(key);
            }
            self.hwnds = hwnds;
            self.icon = icon;
        } else if popups.open.is_none() {
            let since = self.hover.as_ref().map_or(Duration::ZERO, |h| h.1.elapsed());
            if since >= open_delay {
                popups.open = Some(ID);
                popups.anchor_x = x;
                self.shown = Some(key);
                self.hwnds = hwnds;
                self.icon = icon;
            } else {
                ctx.request_repaint_after(open_delay - since);
            }
        }
    }

    /// The button `key` was clicked: close the preview and keep it closed while the cursor stays there.
    pub fn dismiss(&mut self, popups: &mut Popups, key: String) {
        if popups.open == Some(ID) {
            popups.close();
        }
        self.release();
        self.shown = None;
        self.blocked = Some(key);
    }

    pub fn popup_size(&self) -> Vec2 {
        let n = self.hwnds.len().max(1);
        let (cols, rows) = (n.min(COLS) as f32, n.div_ceil(COLS) as f32);
        // +2: slack so the last card of a full row never wraps on rounding.
        Vec2::new(cols * (CARD.x + GAP) - GAP + 26.0, rows * (CARD.y + GAP) - GAP + 24.0)
    }

    /// Popup contents; `windows` gives the titles.
    pub fn ui(&mut self, ui: &mut egui::Ui, windows: &[OpenWindow], theme: Theme) -> Option<Action> {
        let dest = crate::find_window(&format!("LiqWin {ID}")).map_or(0, |h| h.0 as isize);
        if dest != self.dest {
            self.release();
            self.dest = dest;
        }
        // Windows closed elsewhere while the cursor sits on the popup (no re-hover refreshes the list):
        // drop their cards instead of showing dead, untitled ones; `track` closes an emptied popup.
        self.hwnds.retain(|h| windows.iter().any(|w| w.hwnd == *h));
        let ppp = ui.ctx().pixels_per_point();
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let mut act = None;
        let mut live = Vec::new();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(GAP);
            for h in self.hwnds.clone() {
                let title = windows.iter().find(|w| w.hwnd == h).map_or("", |w| w.title.as_str());
                let (r, card) = ui.allocate_exact_size(CARD, Sense::click());
                let card = card.on_hover_text(title);
                let close = Rect::from_center_size(pos2(r.max.x - 14.0, r.min.y + HEAD / 2.0 + 2.0), Vec2::splat(20.0));
                let x = ui.interact(close, card.id.with("close"), Sense::click());
                let p = ui.painter();
                let hot = card.hovered() || x.hovered();
                p.rect_filled(r, 10, if hot { theme.card.gamma_multiply(1.8) } else { theme.card });
                // Title row: app icon, title, close button.
                let mut tx = r.min.x + 8.0;
                if let Some(t) = &self.icon {
                    p.image(t.id(), Rect::from_center_size(pos2(tx + 8.0, close.center().y), Vec2::splat(16.0)), uv, Color32::WHITE);
                    tx += 22.0;
                }
                crate::media::text_left(ui, p, pos2(tx, close.center().y), title, 12.0, theme.fg, close.min.x - 4.0 - tx);
                if card.hovered() || x.hovered() {
                    if x.hovered() {
                        p.rect_filled(close, 6, Color32::from_rgb(196, 43, 28));
                    }
                    let (c, s) = (close.center(), 4.5);
                    let stroke = Stroke::new(1.4_f32, if x.hovered() { Color32::WHITE } else { theme.fg });
                    p.line_segment([c + Vec2::new(-s, -s), c + Vec2::new(s, s)], stroke);
                    p.line_segment([c + Vec2::new(-s, s), c + Vec2::new(s, -s)], stroke);
                }
                let body = Rect::from_min_max(pos2(r.min.x + 8.0, r.min.y + HEAD + 6.0), r.max - Vec2::splat(8.0));
                if unsafe { IsIconic(h).as_bool() } && self.kept_picture(h).is_none() {
                    if let Some(t) = &self.icon {
                        p.image(t.id(), Rect::from_center_size(body.center() - Vec2::new(0.0, 10.0), Vec2::splat(32.0)), uv, Color32::WHITE);
                    }
                    let label = crate::i18n::l("Simge durumunda", "Minimized");
                    p.text(body.center() + Vec2::new(0.0, 18.0), Align2::CENTER_CENTER, label, FontId::proportional(11.0), theme.fg.gamma_multiply(0.6));
                } else {
                    let px = |v: f32| (v * ppp).round() as i32;
                    live.push((h, RECT { left: px(body.min.x), top: px(body.min.y), right: px(body.max.x), bottom: px(body.max.y) }));
                }
                if x.clicked() || card.middle_clicked() || x.middle_clicked() {
                    act = Some(Action::Close(h));
                } else if card.clicked() {
                    act = Some(Action::Focus(h));
                }
            }
        });
        self.sync(&live);
        if let Some(Action::Close(h)) = act {
            self.hwnds.retain(|w| *w != h);
        }
        act
    }

    /// Size of the last picture DWM kept of a minimized window; None when it has none (only a title bar).
    fn kept_picture(&mut self, h: HWND) -> Option<(i32, i32)> {
        let t = self.thumb(h)?;
        let s = unsafe { DwmQueryThumbnailSourceSize(t) }.ok()?;
        (s.cx > 0 && s.cy >= 60).then_some((s.cx, s.cy))
    }

    /// The window's thumbnail on the popup, registered on first use.
    fn thumb(&mut self, h: HWND) -> Option<isize> {
        if self.dest == 0 {
            return None;
        }
        if let Some((_, t)) = self.thumbs.iter().find(|(src, _)| *src == h.0 as isize) {
            return Some(*t);
        }
        let t = unsafe { DwmRegisterThumbnail(HWND(self.dest as _), h) }.ok()?;
        self.thumbs.push((h.0 as isize, t));
        Some(t)
    }

    /// Show exactly the thumbnails in `live` (source window, box in popup px).
    fn sync(&mut self, live: &[(HWND, RECT)]) {
        self.thumbs.retain(|(src, t)| {
            let keep = live.iter().any(|(h, _)| h.0 as isize == *src);
            if !keep {
                unsafe {
                    let _ = DwmUnregisterThumbnail(*t);
                }
            }
            keep
        });
        if self.dest == 0 {
            return;
        }
        for &(h, boxed) in live {
            let Some(thumb) = self.thumb(h) else { continue };
            // Minimized: the kept picture is the whole frame already, and shown a little dimmed.
            let iconic = unsafe { IsIconic(h).as_bool() };
            // Crop the invisible resize borders of Windows 10/11 frames.
            let (mut outer, mut frame) = (RECT::default(), RECT::default());
            unsafe {
                if GetWindowRect(h, &mut outer).is_err() {
                    continue;
                }
                if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut frame as *mut RECT as _, std::mem::size_of::<RECT>() as u32).is_err() {
                    frame = outer;
                }
            }
            let src = if iconic {
                let Some((w, h)) = self.kept_picture(h) else { continue };
                RECT { left: 0, top: 0, right: w, bottom: h }
            } else {
                RECT { left: frame.left - outer.left, top: frame.top - outer.top, right: frame.right - outer.left, bottom: frame.bottom - outer.top }
            };
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: fit_in(boxed, src.right - src.left, src.bottom - src.top),
                rcSource: src,
                opacity: if iconic { 190 } else { 255 },
                fVisible: true.into(),
                fSourceClientAreaOnly: false.into(),
            };
            unsafe {
                let _ = DwmUpdateThumbnailProperties(thumb, &props);
            }
        }
    }

    fn release(&mut self) {
        for (_, t) in self.thumbs.drain(..) {
            unsafe {
                let _ = DwmUnregisterThumbnail(t);
            }
        }
    }
}

fn cursor_over_popup() -> bool {
    let Some(h) = crate::find_window(&format!("LiqWin {ID}")) else { return false };
    let (mut pt, mut r) = (POINT::default(), RECT::default());
    let ok = unsafe { GetCursorPos(&mut pt).is_ok() && GetWindowRect(h, &mut r).is_ok() };
    ok && pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom
}

/// Largest rect with the source's aspect ratio centred in `boxed`, never upscaled past 1:1.
fn fit_in(boxed: RECT, src_w: i32, src_h: i32) -> RECT {
    let (bw, bh) = (boxed.right - boxed.left, boxed.bottom - boxed.top);
    let (sw, sh) = (src_w.max(0) as f64, src_h.max(0) as f64);
    let (w, h) = if sw <= 0.0 || sh <= 0.0 {
        (0, 0)
    } else {
        let s = (bw as f64 / sw).min(bh as f64 / sh).min(1.0);
        ((sw * s).round() as i32, (sh * s).round() as i32)
    };
    let (left, top) = (boxed.left + (bw - w) / 2, boxed.top + (bh - h) / 2);
    RECT { left, top, right: left + w, bottom: top + h }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnails_keep_their_aspect_centred_and_never_upscale() {
        let boxed = RECT { left: 100, top: 50, right: 500, bottom: 290 };
        let r = fit_in(boxed, 1920, 1080);
        assert_eq!((r.left, r.top, r.right, r.bottom), (100, 57, 500, 282));
        let tall = fit_in(boxed, 1080, 1920);
        assert_eq!((tall.left, tall.top, tall.right - tall.left, tall.bottom - tall.top), (232, 50, 135, 240));
        let small = fit_in(boxed, 300, 200);
        assert_eq!((small.right - small.left, small.bottom - small.top), (300, 200));
        let gone = fit_in(boxed, 0, 100);
        assert_eq!(gone.right - gone.left, 0);
    }

    #[test]
    fn popup_fits_its_cards() {
        let mut p = Previews::default();
        p.hwnds = vec![HWND::default(); 7];
        let s = p.popup_size();
        assert_eq!(s, Vec2::new(5.0 * CARD.x + 4.0 * GAP + 26.0, 2.0 * CARD.y + GAP + 24.0));
        p.hwnds.truncate(1);
        assert_eq!(p.popup_size(), CARD + Vec2::new(26.0, 24.0));
    }
}
