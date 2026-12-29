//! First-run setup wizard (shown by the settings process while config.txt does not exist):
//! language -> glass tint -> hide the taskbar? -> done. Saved only when finished.
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass),
//! Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.

use eframe::egui::{self, Color32, Frame, Margin, RichText, Vec2};

use crate::config::Config;
use crate::i18n::t;
use crate::settings_app::{lang_picker, tint_picker};

const STEPS: usize = 4;

#[derive(Default)]
pub struct Wizard {
    step: usize,
}

impl Wizard {
    /// Draws the current step; true once the user pressed Finish.
    pub fn show(&mut self, ctx: &egui::Context, cfg: &mut Config, fg: Color32, card: Color32, tint: Color32) -> bool {
        let mut finished = false;
        egui::CentralPanel::default().frame(Frame::NONE.fill(tint).inner_margin(Margin::same(28))).show(ctx, |ui| {
            Frame::NONE.fill(card).corner_radius(20).inner_margin(Margin::same(28)).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                let (title, sub) = match self.step {
                    0 => ("wiz.lang.title", "wiz.lang.sub"),
                    1 => ("wiz.tint.title", "wiz.tint.sub"),
                    2 => ("wiz.taskbar.title", "wiz.taskbar.sub"),
                    _ => ("wiz.done.title", "wiz.done.sub"),
                };
                ui.label(RichText::new(t(title)).size(28.0).strong());
                ui.add_space(4.0);
                ui.label(RichText::new(t(sub)).size(15.0).color(fg.gamma_multiply(0.75)));
                ui.add_space(22.0);
                let big = Vec2::new(170.0, 48.0);
                match self.step {
                    0 => {
                        lang_picker(ui, &mut cfg.language, big, 18.0);
                    }
                    1 => {
                        tint_picker(ui, &mut cfg.tint, 56.0, fg);
                    }
                    2 => {
                        ui.horizontal(|ui| {
                            for (val, key) in [(true, "wiz.yes"), (false, "wiz.no")] {
                                let b = egui::Button::selectable(cfg.hide_taskbar == val, RichText::new(t(key)).size(18.0));
                                if ui.add_sized(Vec2::new(200.0, 56.0), b).clicked() {
                                    cfg.hide_taskbar = val;
                                }
                            }
                        });
                    }
                    _ => {}
                }

                // Footer: Back · step dots · Next / Finish, pinned to the bottom of the card.
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.horizontal(|ui| {
                        let nav = Vec2::new(120.0, 40.0);
                        if self.step > 0 && ui.add_sized(nav, egui::Button::new(RichText::new(t("wiz.back")).size(16.0))).clicked() {
                            self.step -= 1;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let last = self.step + 1 == STEPS;
                            let label = RichText::new(t(if last { "wiz.finish" } else { "wiz.next" })).size(16.0).strong();
                            let next = egui::Button::new(label).fill(Color32::from_rgb(80, 170, 255).gamma_multiply(0.8));
                            if ui.add_sized(nav, next).clicked() {
                                if last {
                                    finished = true;
                                } else {
                                    self.step += 1;
                                }
                            }
                            ui.add_space(12.0);
                            for i in (0..STEPS).rev() {
                                let c = if i == self.step { fg } else { fg.gamma_multiply(0.3) };
                                let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                                ui.painter().circle_filled(r.center(), 4.0, c);
                            }
                        });
                    });
                });
            });
        });
        finished
    }
}
