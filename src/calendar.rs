//! Month calendar popup (Monday first, Turkish or English names). Local only, no network.

use eframe::egui::{self, Align2, FontId, Rect, RichText, Sense, Vec2};
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::icons::{self, Icon};
use crate::popup::Theme;

const MONTHS: [[&str; 12]; 2] = [
    ["Ocak", "Şubat", "Mart", "Nisan", "Mayıs", "Haziran", "Temmuz", "Ağustos", "Eylül", "Ekim", "Kasım", "Aralık"],
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"],
];
const WEEKDAYS: [[&str; 7]; 2] =
    [["Pzt", "Sal", "Çar", "Per", "Cum", "Cmt", "Paz"], ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]];
const WEEKDAYS_LONG: [[&str; 7]; 2] = [
    ["Pazartesi", "Salı", "Çarşamba", "Perşembe", "Cuma", "Cumartesi", "Pazar"],
    ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"],
];

/// Entry `i` of a [Turkish, English] list in the current language.
fn named<const N: usize>(list: &[[&'static str; N]; 2], i: usize) -> &'static str {
    crate::i18n::l(list[0][i], list[1][i])
}

/// "3 Aralık 2026, Perşembe" / "Thursday, 3 December 2026" (Chinese and Japanese: year first).
pub fn date_header(y: i32, m: u32, d: u32) -> String {
    let (month, wd) = (named(&MONTHS, m as usize - 1), named(&WEEKDAYS_LONG, weekday(y, m, d) as usize));
    match crate::i18n::code() {
        "tr" => format!("{d} {month} {y}, {wd}"),
        "zh" | "ja" => format!("{y}年{m}月{d}日 {wd}"),
        "de" => format!("{wd}, {d}. {month} {y}"),
        "fr" => format!("{wd} {d} {} {y}", month.to_lowercase()),
        "es" | "pt" => format!("{wd}, {d} de {} de {y}", month.to_lowercase()),
        // The month in the genitive: 29 декабря, 1 марта.
        "ru" => {
            let m = month.to_lowercase();
            let m = m.strip_suffix(['ь', 'й']).map_or(format!("{m}а"), |stem| format!("{stem}я"));
            format!("{wd}, {d} {m} {y}")
        }
        _ => format!("{wd}, {d} {month} {y}"),
    }
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// 0 = Monday … 6 = Sunday (Sakamoto).
fn weekday(y: i32, m: u32, d: u32) -> u32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    let sun0 = (y + y / 4 - y / 100 + y / 400 + T[m as usize - 1] + d as i32).rem_euclid(7);
    ((sun0 + 6) % 7) as u32
}

/// Weekday name of "2026-12-23".
pub fn day_name(date: &str) -> Option<&'static str> {
    let mut n = date.split('-').map(|x| x.parse::<u32>().ok());
    let (y, m, d) = (n.next()??, n.next()??, n.next()??);
    (1..=12).contains(&m).then(|| named(&WEEKDAYS_LONG, weekday(y as i32, m, d) as usize))
}

/// 6 weeks x 7 days of (year, month, day); days outside `m` belong to the neighbouring months.
fn month_grid(y: i32, m: u32) -> [(i32, u32, u32); 42] {
    let (py, pm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    let lead = weekday(y, m, 1);
    let (prev_len, len) = (days_in_month(py, pm), days_in_month(y, m));
    std::array::from_fn(|i| {
        let i = i as u32;
        if i < lead {
            (py, pm, prev_len - lead + 1 + i)
        } else if i - lead < len {
            (y, m, i - lead + 1)
        } else {
            (ny, nm, i - lead - len + 1)
        }
    })
}

fn today() -> (i32, u32, u32) {
    let st = unsafe { GetLocalTime() };
    (st.wYear as i32, st.wMonth as u32, st.wDay as u32)
}

/// The month being shown.
pub struct Calendar {
    year: i32,
    month: u32,
    /// Month that was current when the view was last reset: once the real month moves on (the dock
    /// runs for weeks), the next frame jumps to the new month instead of staying on the old one.
    current: (i32, u32),
    /// When another month was chosen, and where it comes in from (1 = the right).
    turned: Option<(std::time::Instant, f32)>,
}

impl Calendar {
    pub fn new() -> Self {
        let (year, month, _) = today();
        Self { year, month, current: (year, month), turned: None }
    }

    fn shift(&mut self, delta: i32) {
        self.turned = Some((std::time::Instant::now(), delta.signum() as f32));
        let n = self.year * 12 + self.month as i32 - 1 + delta;
        self.year = n.div_euclid(12);
        self.month = n.rem_euclid(12) as u32 + 1;
    }

    /// Popup contents; about 280 x 290 points.
    pub fn popup(&mut self, ui: &mut egui::Ui, theme: Theme) {
        let (ty, tm, td) = today();
        if self.current != (ty, tm) {
            *self = Self::new();
        }
        ui.label(
            RichText::new(date_header(ty, tm, td))
                .size(12.0)
                .color(theme.fg.gamma_multiply(0.7)),
        );
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{} {}", named(&MONTHS, self.month as usize - 1), self.year)).size(16.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icons::button(ui, theme, Icon::ChevronRight, "").clicked() {
                    self.shift(1);
                }
                if icons::button(ui, theme, Icon::ChevronLeft, "").clicked() {
                    self.shift(-1);
                }
                if icons::pill(ui, crate::i18n::l("Bugün", "Today"), theme.card, theme.fg, true).clicked() {
                    let back = (self.year, self.month).cmp(&(ty, tm)) as i32;
                    *self = Self::new();
                    if back != 0 {
                        self.turned = Some((std::time::Instant::now(), -back as f32));
                    }
                }
            });
        });
        ui.add_space(6.0);
        // The chosen month slides in from its side.
        let (k, side) = self.turned.filter(|_| icons::moving()).map_or((1.0, 0.0), |(t, side)| ((t.elapsed().as_secs_f32() / 0.22).min(1.0), side));
        if k < 1.0 {
            ui.ctx().request_repaint();
        }
        let away = (1.0 - k).powi(3);
        icons::card(ui, theme, |ui| {
            ui.multiply_opacity(1.0 - away);
            ui.with_visual_transform(egui::emath::TSTransform::from_translation(Vec2::new(36.0 * side * away, 0.0)), |ui| self.grid(ui, theme, (ty, tm, td)));
        });
    }

    fn grid(&self, ui: &mut egui::Ui, theme: Theme, (ty, tm, td): (i32, u32, u32)) {
        let cell = Vec2::new(ui.available_width() / 7.0, 30.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(cell.x * 7.0, cell.y * 7.0), Sense::hover());
        let at = |i: usize| Rect::from_min_size(rect.min + Vec2::new((i % 7) as f32 * cell.x, (i / 7) as f32 * cell.y), cell);
        let on_accent = {
            let (a, w, k) = ([theme.accent.r(), theme.accent.g(), theme.accent.b()], [255; 3], [20; 3]);
            if crate::config::contrast(a, w) >= crate::config::contrast(a, k) { egui::Color32::WHITE } else { egui::Color32::from_rgb(20, 20, 24) }
        };
        for (i, name) in (0..7).map(|i| (i, named(&WEEKDAYS, i))) {
            let dim = if i >= 5 { 0.45 } else { 0.65 };
            ui.painter().text(at(i).center(), Align2::CENTER_CENTER, name, FontId::proportional(11.0), theme.fg.gamma_multiply(dim));
        }
        for (i, (y, m, d)) in month_grid(self.year, self.month).into_iter().enumerate() {
            let r = at(i + 7);
            let disc = Rect::from_center_size(r.center(), Vec2::splat(28.0));
            let is_today = (y, m, d) == (ty, tm, td);
            let hovered = ui.rect_contains_pointer(r);
            let mut color = if m != self.month {
                theme.fg.gamma_multiply(0.3)
            } else if i % 7 >= 5 {
                theme.fg.gamma_multiply(0.62)
            } else {
                theme.fg
            };
            let p = ui.painter();
            if is_today {
                p.circle_filled(disc.center(), 14.0, if hovered { theme.accent.gamma_multiply(0.88) } else { theme.accent });
                color = on_accent;
            } else if hovered {
                p.circle_filled(disc.center(), 14.0, theme.fg.gamma_multiply(0.12));
            }
            p.text(r.center(), Align2::CENTER_CENTER, d.to_string(), FontId::proportional(13.0), color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_read_as_the_language_writes_them() {
        let _g = crate::i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for (code, m, text) in [
            ("en", 12, "Tuesday, 29 December 2026"),
            ("de", 12, "Dienstag, 29. Dezember 2026"),
            ("fr", 12, "Mardi 29 décembre 2026"),
            ("es", 12, "Martes, 29 de diciembre de 2026"),
            ("ru", 12, "Вторник, 29 декабря 2026"),
            ("ru", 5, "Пятница, 29 мая 2026"),
            ("ru", 8, "Суббота, 29 августа 2026"),
        ] {
            crate::i18n::set_lang(code);
            assert_eq!(date_header(2026, m, 29).to_lowercase(), text.to_lowercase());
        }
        crate::i18n::set_lang("tr");
    }

    #[test]
    fn weekdays() {
        assert_eq!(weekday(2026, 1, 1), 3); // Thursday
        assert_eq!(weekday(2026, 12, 3), 3); // Thursday
        assert_eq!(weekday(2024, 2, 29), 3); // Thursday
        assert_eq!(weekday(2023, 1, 1), 6); // Sunday
    }

    #[test]
    fn grid() {
        let g = month_grid(2026, 12); // starts on Tuesday
        assert_eq!(g[0], (2026, 11, 30));
        assert_eq!(g[1], (2026, 12, 1));
        assert_eq!(g[31], (2026, 12, 31));
        assert_eq!(g[32], (2027, 1, 1));
        let g = month_grid(2024, 2); // leap year, starts on Thursday
        assert_eq!(g[3], (2024, 2, 1));
        assert_eq!(g[31], (2024, 2, 29));
        assert_eq!(month_grid(2023, 1)[6], (2023, 1, 1)); // Sunday start
    }

    #[test]
    fn headers() {
        // The language is global and other tests toggle it, so set it right before reading it.
        let _g = crate::i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::set_lang("en");
        let s = date_header(2026, 1, 5);
        crate::i18n::set_lang("ja");
        assert_eq!(date_header(2026, 12, 2), "2026年12月2日 水曜日");
        crate::i18n::set_lang("tr");
        assert_eq!(date_header(2026, 12, 3), "3 Aralık 2026, Perşembe");
        assert_eq!(s, "Monday, 5 January 2026");
    }

    #[test]
    fn shift_wraps_years() {
        let mut c = Calendar { year: 2026, month: 12, current: (2026, 12), turned: None };
        c.shift(1);
        assert_eq!((c.year, c.month), (2027, 1));
        c.shift(-2);
        assert_eq!((c.year, c.month), (2026, 11));
    }
}
