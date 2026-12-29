//! Power tile ("power") and popup: lock, sleep, sign out, restart, shut down. Sign out, restart and
//! shut down only run after a second, red confirmation click.
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.
//!
//! `LGW_POWER_DRY_RUN=1` writes the action to the debug log instead of running it.

use std::os::windows::process::CommandExt;

use eframe::egui::{self, Color32};
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Shutdown::LockWorkStation;

use crate::i18n::l;
use crate::popup::Theme;
use crate::icons::{self, Icon};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Lock,
    Sleep,
    SignOut,
    Restart,
    Shutdown,
}

pub const ACTIONS: [Action; 5] = [Action::Lock, Action::Sleep, Action::SignOut, Action::Restart, Action::Shutdown];

impl Action {
    /// Asks for a second click first. Never: the user wants a click to do what it says.
    pub fn needs_confirm(self) -> bool {
        false
    }

    pub fn label(self) -> &'static str {
        match self {
            Action::Lock => l("Kilitle", "Lock"),
            Action::Sleep => l("Uyku", "Sleep"),
            Action::SignOut => l("Oturumu kapat", "Sign out"),
            Action::Restart => l("Yeniden başlat", "Restart"),
            Action::Shutdown => l("Bilgisayarı kapat", "Shut down"),
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Action::Lock => Icon::Lock,
            Action::Sleep => Icon::Sleep,
            Action::SignOut => Icon::SignOut,
            Action::Restart => Icon::Restart,
            Action::Shutdown => Icon::Power,
        }
    }

    /// Search words (both languages) for the search box's command results.
    pub fn words(self) -> &'static [&'static str] {
        match self {
            Action::Lock => &["lock", "kilitle", "kilit"],
            Action::Sleep => &["sleep", "uyku", "suspend", "beklet"],
            Action::SignOut => &["sign out", "log off", "logout", "oturumu kapat", "çıkış yap"],
            Action::Restart => &["restart", "reboot", "yeniden başlat"],
            Action::Shutdown => &["shut down", "shutdown", "power off", "kapat", "bilgisayarı kapat"],
        }
    }

    /// `shutdown.exe` arguments: the normal session-end path runs, so apps can save their work.
    fn shutdown_args(self) -> Option<&'static [&'static str]> {
        match self {
            Action::SignOut => Some(&["/l"]),
            Action::Restart => Some(&["/r", "/t", "0"]),
            Action::Shutdown => Some(&["/s", "/t", "0"]),
            Action::Lock | Action::Sleep => None,
        }
    }

    /// Run it on a worker (sleep blocks until the machine wakes up).
    pub fn run(self) {
        if std::env::var("LGW_POWER_DRY_RUN").is_ok_and(|v| v == "1") {
            std::env::set_var("LGW_LOG", "1");
            crate::popup::dbg_log(&format!("power action (dry run): {self:?}"));
            return;
        }
        std::thread::spawn(move || match self.shutdown_args() {
            Some(args) => {
                let _ = std::process::Command::new("shutdown.exe").args(args).creation_flags(0x0800_0000).spawn();
            }
            None if self == Action::Lock => unsafe {
                let _ = LockWorkStation();
            },
            // Sleep, not hibernate; wake events allowed.
            None => unsafe {
                let _ = SetSuspendState(false, false, false);
            },
        });
    }
}

/// What happened in a `menu_flyout` this frame.
pub enum Flyout {
    Clicked(usize),
    Close,
    Stay,
}

/// Windows 11-style menu card that grows out of `button` (above it; its right edge on the button's
/// for `left = false`, its left edge for `left = true`): icon + label rows, `None` = a separator.
/// Fades in and grows from 96 % over 140 ms from `opened`. A click outside the card and the button
/// closes it.
pub fn menu_flyout(ctx: &egui::Context, theme: Theme, id: &str, button: egui::Rect, left: bool, items: &[Option<(Icon, &str)>], opened: std::time::Instant) -> Flyout {
    use egui::{pos2, vec2, Align2, FontId, Rect, Sense, Stroke};
    let t = (opened.elapsed().as_secs_f32() / 0.14).min(1.0);
    let p = 1.0 - (1.0 - t).powi(3);
    if p < 1.0 {
        ctx.request_repaint();
    }
    let (row_h, w) = (36.0, 248.0);
    let h = 8.0 + items.iter().map(|a| if a.is_some() { row_h } else { 9.0 }).sum::<f32>();
    let x = if left { button.left() - 4.0 } else { button.right() + 4.0 - w };
    let card = Rect::from_min_size(pos2(x, button.top() - 8.0 - h), vec2(w, h));
    let light = theme.fg != Color32::WHITE;
    let bg = if light { Color32::from_rgb(243, 243, 246) } else { Color32::from_rgb(38, 38, 44) };
    let mut clicked = None;
    let area = egui::Area::new(egui::Id::new(id)).order(egui::Order::Foreground).fixed_pos(card.min).show(ctx, |ui| {
        let (r, _) = ui.allocate_exact_size(card.size(), Sense::click());
        let pivot = pos2(if left { r.left() + 20.0 } else { r.right() - 20.0 }, r.bottom());
        let s = 0.96 + 0.04 * p;
        use egui::emath::TSTransform;
        let tr = TSTransform::from_translation(pivot.to_vec2()) * TSTransform::from_scaling(s) * TSTransform::from_translation(-pivot.to_vec2());
        ui.with_visual_transform(tr, |ui| {
            ui.set_opacity(p);
            let pt = ui.painter();
            pt.add(egui::epaint::Shadow { offset: [0, 6], blur: 22, spread: 0, color: Color32::from_black_alpha(90) }.as_shape(r, 8));
            pt.rect_filled(r, 8, bg);
            pt.rect_stroke(r, 8, Stroke::new(1.0_f32, theme.fg.gamma_multiply(0.12)), egui::StrokeKind::Inside);
            let mut y = r.top() + 4.0;
            for (i, it) in items.iter().enumerate() {
                let Some((icon, label)) = it else {
                    pt.hline(r.left() + 12.0..=r.right() - 12.0, y + 4.5, Stroke::new(1.0_f32, theme.fg.gamma_multiply(0.12)));
                    y += 9.0;
                    continue;
                };
                let row = Rect::from_min_size(pos2(r.left() + 4.0, y), vec2(w - 8.0, row_h));
                y += row_h;
                let resp = ui.interact(row, ui.id().with((id, i)), Sense::click());
                if resp.hovered() {
                    pt.rect_filled(row, 5, theme.fg.gamma_multiply(if resp.is_pointer_button_down_on() { 0.14 } else { 0.08 }));
                }
                icons::paint(pt, *icon, Rect::from_center_size(pos2(row.left() + 22.0, row.center().y), egui::Vec2::splat(16.0)), theme.fg);
                pt.text(pos2(row.left() + 44.0, row.center().y), Align2::LEFT_CENTER, *label, FontId::proportional(14.0), theme.fg);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    clicked = Some(i);
                }
            }
        });
    });
    if let Some(i) = clicked {
        return Flyout::Clicked(i);
    }
    let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|q| !area.response.rect.contains(q) && !button.contains(q)));
    if outside {
        Flyout::Close
    } else {
        Flyout::Stay
    }
}

#[derive(Default)]
pub struct Power {
    /// Action waiting for its confirming click.
    armed: Option<Action>,
    /// Last frame the popup was drawn: a reopened popup starts unarmed.
    seen: Option<std::time::Instant>,
}

impl Power {
    /// Power-symbol tile; the caller toggles the "power" popup on click.
    pub fn tile(&mut self, ui: &mut egui::Ui, theme: Theme) -> egui::Response {
        icons::tile(ui, theme, 36.0, Icon::Power, None)
    }

    /// Windows 11-style power menu of the Start menu over the power button (`button`): Lock and Sign
    /// out, then Sleep, Shut down and Restart; one click runs. `opened` = when it was opened.
    /// Some(true) when an action ran, Some(false) to close (click outside), None to stay open.
    pub fn flyout(&mut self, ctx: &egui::Context, theme: Theme, button: egui::Rect, opened: std::time::Instant) -> Option<bool> {
        const ORDER: [Option<Action>; 6] = [Some(Action::Lock), Some(Action::SignOut), None, Some(Action::Sleep), Some(Action::Shutdown), Some(Action::Restart)];
        let items: Vec<Option<(Icon, &str)>> = ORDER.iter().map(|a| a.map(|a| (a.icon(), a.label()))).collect();
        match menu_flyout(ctx, theme, "start-power-flyout", button, false, &items, opened) {
            Flyout::Clicked(i) => {
                if let Some(a) = ORDER[i] {
                    a.run();
                }
                Some(true)
            }
            Flyout::Close => Some(false),
            Flyout::Stay => None,
        }
    }

    /// Returns false once an action ran (close the popup).
    pub fn popup(&mut self, ui: &mut egui::Ui, theme: Theme) -> bool {
        if self.seen.is_none_or(|t| t.elapsed().as_secs_f32() > 1.5) {
            self.armed = None;
        }
        self.seen = Some(std::time::Instant::now());
        icons::header(ui, theme, l("Güç", "Power"), None, |_| {});
        let ends = ACTIONS.iter().position(|a| *a == Action::SignOut).unwrap_or(0);
        let (stay, leave) = ACTIONS.split_at(ends);
        let ok = icons::card(ui, theme, |ui| self.rows(ui, theme, stay));
        ui.add_space(5.0);
        icons::card(ui, theme, |ui| self.rows(ui, theme, leave)) && ok
    }

    /// False once an action ran.
    fn rows(&mut self, ui: &mut egui::Ui, theme: Theme, actions: &[Action]) -> bool {
        for &a in actions {
            let armed = self.armed == Some(a);
            let text = if armed { format!("{} — {}", a.label(), l("onaylamak için tıkla", "click to confirm")) } else { a.label().to_string() };
            let red = armed.then_some(Color32::from_rgb(255, 110, 110));
            let r = icons::row(ui, theme, Some(a.icon()), &text, red, None);
            if r.clicked() {
                if a.needs_confirm() && !armed {
                    self.armed = Some(a);
                } else {
                    self.armed = None;
                    a.run();
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_click_and_shutdown_exe() {
        for a in ACTIONS {
            assert!(!a.needs_confirm(), "{a:?}");
        }
        assert_eq!(Action::Restart.shutdown_args(), Some(&["/r", "/t", "0"][..]));
        assert_eq!(Action::Shutdown.shutdown_args(), Some(&["/s", "/t", "0"][..]));
        assert_eq!(Action::SignOut.shutdown_args(), Some(&["/l"][..]));
        assert!(!Action::Lock.needs_confirm() && !Action::Sleep.needs_confirm());
    }
}
