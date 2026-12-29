//! The setup window: language and two choices, then the work, then done. The work itself is done by
//! an elevated copy of this program (`elevate`).

use std::sync::mpsc::{channel, Receiver};
use std::time::Instant;

use eframe::egui::{self, epaint::Shadow, pos2, vec2, Align2, Color32, CornerRadius, FontId, Mesh, Pos2, Rect, Sense, Stroke, StrokeKind, UiBuilder, Vec2};

use crate::i18n::{self, l, t, LANGS};

const SIZE: Vec2 = vec2(460.0, 580.0);
const FG: Color32 = Color32::from_rgb(240, 242, 250);
const DIM: Color32 = Color32::from_rgb(163, 169, 190);
const BLUE: Color32 = Color32::from_rgb(58, 134, 255);
const PINK: Color32 = Color32::from_rgb(214, 72, 150);

enum Stage {
    Ask,
    Work(Receiver<bool>),
    Done,
    Failed,
}

pub struct Setup {
    removing: bool,
    /// Settings are there already: they stay, so there is nothing to choose.
    update: bool,
    lang: usize,
    autostart: bool,
    taskbar: bool,
    stage: Stage,
    /// When the stage began: its texts slide in.
    since: Instant,
    logo: Option<egui::TextureHandle>,
}

/// The settings of a dock that is or was installed here, under its present or its old name.
fn own_config() -> Option<String> {
    let base = std::path::PathBuf::from(std::env::var_os("APPDATA")?);
    ["LiqWin", "GlassDock"].iter().find_map(|d| std::fs::read_to_string(base.join(d).join("config.txt")).ok())
}

/// Shows the window until it is closed. True when the work was done.
pub fn run(removing: bool) -> bool {
    use eframe::egui_wgpu::{wgpu, WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};
    let mut setup = WgpuSetupCreateNew::default();
    setup.instance_descriptor.backends = wgpu::Backends::DX12;
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/app.png")).unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("LiqWin Setup").with_inner_size(SIZE).with_resizable(false).with_decorations(false).with_transparent(true).with_icon(icon),
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: WgpuConfiguration { wgpu_setup: WgpuSetup::CreateNew(setup), ..Default::default() },
        centered: true,
        ..Default::default()
    };
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let told = done.clone();
    let shown = eframe::run_native(
        "LiqWin Setup",
        options,
        Box::new(move |cc| {
            fonts(&cc.egui_ctx);
            Ok(Box::new(App(Setup::new(removing, own_config()), told)))
        }),
    );
    // No window (no usable graphics): do what was asked for instead of nothing.
    if shown.is_err() {
        return !removing && crate::elevate(&[]);
    }
    done.load(std::sync::atomic::Ordering::Relaxed)
}

struct App(Setup, std::sync::Arc<std::sync::atomic::AtomicBool>);

impl eframe::App for App {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.0.show(ctx);
        self.1.store(matches!(self.0.stage, Stage::Done), std::sync::atomic::Ordering::Relaxed);
    }
}

fn fonts(ctx: &egui::Context) {
    let mut defs = egui::FontDefinitions::default();
    for (name, file) in [("segoeui", "segoeui.ttf"), ("semibold", "seguisb.ttf")] {
        if let Ok(b) = std::fs::read(format!(r"C:\Windows\Fonts\{file}")) {
            defs.font_data.insert(name.into(), std::sync::Arc::new(egui::FontData::from_owned(b)));
            let mut list = defs.families[&egui::FontFamily::Proportional].clone();
            list.insert(0, name.into());
            let family = if name == "semibold" { egui::FontFamily::Name(name.into()) } else { egui::FontFamily::Proportional };
            defs.families.insert(family, list);
        }
    }
    let plain = defs.families[&egui::FontFamily::Proportional].clone();
    defs.families.entry(egui::FontFamily::Name("semibold".into())).or_insert(plain);
    ctx.set_fonts(defs);
}

fn bold(size: f32) -> FontId {
    FontId::new(size, egui::FontFamily::Name("semibold".into()))
}

impl Setup {
    /// `config`: the settings already on this PC. English until another language is picked or set there.
    pub fn new(removing: bool, config: Option<String>) -> Self {
        let set = config.as_deref().and_then(|c| c.lines().find_map(|l| l.strip_prefix("language=")));
        let lang = LANGS.iter().position(|x| x.0 == set.unwrap_or("en")).unwrap_or(1);
        Setup { removing, update: config.is_some(), lang, autostart: true, taskbar: true, stage: Stage::Ask, since: Instant::now(), logo: None }
    }

    fn go(&mut self, stage: Stage) {
        (self.stage, self.since) = (stage, Instant::now());
    }

    fn start(&mut self, ctx: &egui::Context) {
        let mut args = Vec::new();
        if !self.removing && !self.update {
            args = vec![format!("--set=language={}", LANGS[self.lang].0), format!("--set=autostart={}", self.autostart as u8), format!("--set=hide_taskbar={}", self.taskbar as u8)];
        }
        let ((tx, rx), ctx) = (channel(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(crate::elevate(&args));
            ctx.request_repaint();
        });
        self.go(Stage::Work(rx));
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        i18n::set_lang(LANGS[self.lang].0);
        i18n::cjk_font(ctx);
        if let Stage::Work(rx) = &self.stage {
            if let Ok(ok) = rx.try_recv() {
                self.go(if ok { Stage::Done } else { Stage::Failed });
            }
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ctx, |ui| self.ui(ui));
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let r = ui.max_rect();
        let time = ui.input(|i| i.time) as f32;
        let working = matches!(self.stage, Stage::Work(_));
        backdrop(ui, r, if working { time } else { 0.0 });
        if ui.interact(r, ui.id().with("move"), Sense::drag()).drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        // Texts and controls of a new stage rise in.
        let k = (self.since.elapsed().as_secs_f32() / 0.35).min(1.0);
        let rise = (1.0 - k).powi(3);
        if k < 1.0 || working {
            ctx.request_repaint();
        }

        // The icon, breathing during the work.
        let logo = self.logo.get_or_insert_with(|| {
            let i = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/app.png")).unwrap_or_default();
            let img = egui::ColorImage::from_rgba_unmultiplied([i.width as usize, i.height as usize], &i.rgba);
            ctx.load_texture("logo", img, egui::TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear)))
        });
        let size = 116.0 * if working { 1.0 + 0.035 * (time * 3.0).sin() } else { 1.0 };
        let at = Rect::from_center_size(pos2(r.center().x, r.top() + 122.0), Vec2::splat(size));
        let glow = Shadow { offset: [0, 14], blur: 46, spread: 0, color: Color32::from_black_alpha(130) };
        ui.painter().add(glow.as_shape(at.shrink(6.0), 26));
        ui.painter().image(logo.id(), at, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);

        if close_button(ui, pos2(r.right() - 28.0, r.top() + 28.0), !working) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }

        let mut body = ui.new_child(UiBuilder::new().max_rect(r.translate(vec2(0.0, 14.0 * rise))));
        body.multiply_opacity(1.0 - rise);
        let ui = &mut body;
        let r = ui.max_rect();
        let (title, under): (&str, &str) = match (&self.stage, self.removing) {
            (Stage::Ask, false) => ("LiqWin", t("about.desc")),
            (Stage::Ask, true) => (l("LiqWin kaldırılsın mı?", "Uninstall LiqWin?"), l("Ayarların ve resimlerin korunur", "Your settings and pictures are kept")),
            (Stage::Work(_), false) => (l("Kuruluyor…", "Installing…"), l("Windows yönetici izni soracak", "Windows will ask for administrator rights")),
            (Stage::Work(_), true) => (l("Kaldırılıyor…", "Uninstalling…"), l("Windows yönetici izni soracak", "Windows will ask for administrator rights")),
            (Stage::Done, false) => (l("LiqWin hazır", "LiqWin is ready"), t("wiz.done.sub")),
            (Stage::Done, true) => (l("LiqWin kaldırıldı", "LiqWin is uninstalled"), l("Ayarların ve resimlerin korunur", "Your settings and pictures are kept")),
            (Stage::Failed, _) => (l("Kurulum tamamlanamadı", "Setup could not finish"), l("Windows yönetici izni soracak", "Windows will ask for administrator rights")),
        };
        let p = ui.painter().clone();
        text(&p, title, bold(27.0), FG, r, 214.0);
        text(&p, under, FontId::proportional(14.0), DIM, r, 254.0);

        let row = |i: usize| Rect::from_min_size(pos2(r.left() + 36.0, r.top() + 302.0 + i as f32 * 54.0), vec2(r.width() - 72.0, 46.0));
        let main = Rect::from_min_size(pos2(r.left() + 36.0, r.bottom() - 82.0), vec2(r.width() - 72.0, 46.0));
        match self.stage {
            Stage::Ask => {
                if self.update && !self.removing {
                    text(&p, l("Ayarların ve resimlerin korunur", "Your settings and pictures are kept"), FontId::proportional(14.0), FG, r, 340.0);
                } else if !self.removing {
                    card(ui, row(0), l("Görüntüleme dili", "Display language"));
                    self.language(ui, row(0));
                    switch(ui, row(1), t("set.autostart"), &mut self.autostart);
                    switch(ui, row(2), t("set.hide_taskbar"), &mut self.taskbar);
                }
                let label = if self.removing { l("LiqWin'i kaldır", "Uninstall") } else if self.update { l("Güncelle", "Update") } else { l("Kur", "Install") };
                if primary(ui, main, label) {
                    self.start(&ctx);
                }
            }
            Stage::Work(_) => progress(ui, Rect::from_center_size(pos2(r.center().x, r.top() + 372.0), vec2(r.width() - 130.0, 6.0)), time),
            Stage::Done => {
                tick(&p, pos2(r.center().x, r.top() + 378.0), (self.since.elapsed().as_secs_f32() / 0.5).min(1.0));
                if self.since.elapsed().as_secs_f32() < 0.6 {
                    ctx.request_repaint();
                }
                if primary(ui, main, l("Kapat", "Close")) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            Stage::Failed => {
                if primary(ui, main, l("Tekrar dene", "Try again")) {
                    self.start(&ctx);
                }
            }
        }
    }

    fn language(&mut self, ui: &mut egui::Ui, row: Rect) {
        let r = Rect::from_min_max(pos2(row.right() - 186.0, row.top() + 7.0), row.max - vec2(8.0, 7.0));
        let resp = ui.interact(r, ui.id().with("lang"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let p = ui.painter();
        p.rect(r, 9, Color32::from_white_alpha(if resp.hovered() { 34 } else { 20 }), Stroke::new(1.0_f32, Color32::from_white_alpha(28)), StrokeKind::Inside);
        p.text(r.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, LANGS[self.lang].1, FontId::proportional(14.0), FG);
        let c = r.right_center() - vec2(16.0, 0.0);
        p.line(vec![c + vec2(-4.0, -2.0), c + vec2(0.0, 2.5), c + vec2(4.0, -2.0)], Stroke::new(1.6_f32, DIM));
        egui::Popup::menu(&resp)
            .width(r.width())
            .frame(egui::Frame::NONE.fill(Color32::from_rgb(34, 37, 52)).stroke(Stroke::new(1.0_f32, Color32::from_white_alpha(30))).corner_radius(11).inner_margin(5.0))
            .show(|ui| {
                i18n::names_font(ui.ctx());
                ui.spacing_mut().item_spacing.y = 1.0;
                for (i, (_, name)) in LANGS.iter().enumerate() {
                    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                    let fill = if i == self.lang { BLUE } else if resp.hovered() { Color32::from_white_alpha(24) } else { Color32::TRANSPARENT };
                    ui.painter().rect_filled(r, 7, fill);
                    ui.painter().text(r.left_center() + vec2(9.0, 0.0), Align2::LEFT_CENTER, *name, FontId::proportional(14.0), FG);
                    if resp.clicked() {
                        self.lang = i;
                        ui.close();
                    }
                }
            });
    }
}

/// Centred text, wrapped, from `y` below the top of `r`.
fn text(p: &egui::Painter, s: &str, font: FontId, col: Color32, r: Rect, y: f32) {
    let mut job = egui::text::LayoutJob::simple(s.into(), font, col, r.width() - 72.0);
    job.halign = egui::Align::Center;
    let g = p.layout_job(job);
    p.galley(pos2(r.center().x, r.top() + y - 18.0), g, col);
}

/// Dark glass with the icon's colours glowing through; they drift with `time`.
fn backdrop(ui: &egui::Ui, r: Rect, time: f32) {
    let r = r.shrink(1.0);
    let p = ui.painter();
    p.rect_filled(r, 20, Color32::from_rgb(17, 19, 29));
    for (i, (x, y, size, col)) in [(0.16, 0.10, 250.0, BLUE), (0.88, 0.20, 230.0, PINK), (0.55, 0.36, 200.0, Color32::from_rgb(120, 76, 230))].into_iter().enumerate() {
        let turn = time * 0.9 + i as f32 * 2.1;
        glow(p, r, r.lerp_inside(vec2(x, y)) + vec2(turn.sin(), turn.cos()) * if time > 0.0 { 22.0 } else { 0.0 }, size, col.gamma_multiply(0.34));
    }
    p.rect_stroke(r, 20, Stroke::new(1.0_f32, Color32::from_white_alpha(38)), StrokeKind::Inside);
}

/// `at`, or the nearest point to it inside `r` with its round corners.
fn keep_in(r: Rect, at: Pos2) -> Pos2 {
    let at = r.clamp(at);
    let mid = r.shrink(20.0).clamp(at);
    let d = at - mid;
    if d.length() > 20.0 { mid + d.normalized() * 20.0 } else { at }
}

/// A soft disc kept inside `r`: `col` in the middle, nothing at the edge.
fn glow(p: &egui::Painter, r: Rect, c: Pos2, radius: f32, col: Color32) {
    const N: u32 = 96;
    const RINGS: u32 = 20;
    let mut m = Mesh::default();
    m.colored_vertex(c, col);
    for ring in 1..=RINGS {
        let k = ring as f32 / RINGS as f32;
        for i in 0..N {
            m.colored_vertex(keep_in(r, c + Vec2::angled(i as f32 / N as f32 * std::f32::consts::TAU) * radius * k), col.gamma_multiply((1.0 - k * k).powi(2)));
        }
    }
    let at = |ring: u32, i: u32| if ring == 0 { 0 } else { 1 + (ring - 1) * N + i % N };
    for ring in 0..RINGS {
        for i in 0..N {
            m.add_triangle(at(ring, i), at(ring + 1, i), at(ring + 1, i + 1));
            if ring > 0 {
                m.add_triangle(at(ring, i), at(ring + 1, i + 1), at(ring, i + 1));
            }
        }
    }
    p.add(m);
}

fn card(ui: &egui::Ui, r: Rect, title: &str) {
    let p = ui.painter();
    p.rect(r, 13, Color32::from_white_alpha(13), Stroke::new(1.0_f32, Color32::from_white_alpha(22)), StrokeKind::Inside);
    // Long titles get smaller rather than run into the control.
    let mut g = p.layout_no_wrap(title.into(), FontId::proportional(14.5), FG);
    let room = r.width() - if title == l("Görüntüleme dili", "Display language") { 214.0 } else { 84.0 };
    if g.size().x > room {
        g = p.layout_no_wrap(title.into(), FontId::proportional((14.5 * room / g.size().x).max(10.0)), FG);
    }
    p.galley(pos2(r.left() + 16.0, r.center().y - g.size().y / 2.0), g, FG);
}

fn switch(ui: &mut egui::Ui, r: Rect, title: &str, on: &mut bool) {
    let resp = ui.interact(r, ui.id().with(title), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        *on = !*on;
    }
    card(ui, r, title);
    let k = ui.ctx().animate_bool_with_time(resp.id, *on, 0.16);
    let s = Rect::from_center_size(pos2(r.right() - 36.0, r.center().y), vec2(42.0, 24.0));
    let p = ui.painter();
    p.rect_filled(s, 12, Color32::from_white_alpha(36));
    p.rect_filled(s, 12, BLUE.gamma_multiply(k));
    p.circle_filled(pos2(egui::lerp(s.left() + 12.0..=s.right() - 12.0, k), s.center().y), if resp.hovered() { 9.0 } else { 8.0 }, Color32::WHITE);
}

/// The big button, blue to pink.
fn primary(ui: &mut egui::Ui, r: Rect, label: &str) -> bool {
    let resp = ui.interact(r, ui.id().with("primary"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let over = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.12);
    let r = if resp.is_pointer_button_down_on() { r.shrink(1.5) } else { r };
    let p = ui.painter();
    p.add(Shadow { offset: [0, 6], blur: 22, spread: 0, color: BLUE.gamma_multiply(0.25 + 0.25 * over) }.as_shape(r, 14));
    // A gradient with round ends: slices as high as the corner lets them be.
    let (round, steps) = (14.0_f32, r.width() as usize);
    let mut m = Mesh::default();
    for i in 0..=steps {
        let x = i as f32 / steps as f32 * r.width();
        let d = (round - x.min(r.width() - x)).max(0.0);
        let cut = round - (round * round - d * d).sqrt();
        let col = BLUE.lerp_to_gamma(PINK, i as f32 / steps as f32 * 0.75).lerp_to_gamma(Color32::WHITE, 0.1 * over);
        m.colored_vertex(pos2(r.left() + x, r.top() + cut), col);
        m.colored_vertex(pos2(r.left() + x, r.bottom() - cut), col);
        if i > 0 {
            let n = 2 * i as u32;
            m.add_triangle(n - 2, n - 1, n);
            m.add_triangle(n - 1, n, n + 1);
        }
    }
    p.add(m);
    p.rect_stroke(r, CornerRadius::same(14), Stroke::new(1.0_f32, Color32::from_white_alpha(50)), StrokeKind::Inside);
    p.text(r.center(), Align2::CENTER_CENTER, label, bold(15.5), Color32::WHITE);
    resp.clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter))
}

fn close_button(ui: &mut egui::Ui, c: Pos2, on: bool) -> bool {
    if !on {
        return false; // the elevated copy is at work: closing would not stop it
    }
    let resp = ui.interact(Rect::from_center_size(c, Vec2::splat(30.0)), ui.id().with("close"), Sense::click());
    let p = ui.painter();
    p.circle_filled(c, 14.0, Color32::from_white_alpha(if resp.hovered() { 36 } else { 0 }));
    for s in [vec2(4.5, 4.5), vec2(4.5, -4.5)] {
        p.line_segment([c - s, c + s], Stroke::new(1.5_f32, if resp.hovered() { FG } else { DIM }));
    }
    resp.clicked()
}

fn progress(ui: &egui::Ui, r: Rect, time: f32) {
    let p = ui.painter();
    p.rect_filled(r, 3, Color32::from_white_alpha(28));
    let (w, k) = (r.width() * 0.34, (time * 0.75).fract());
    let x = r.left() - w + (r.width() + w) * (k * k * (3.0 - 2.0 * k));
    let bar = Rect::from_min_size(pos2(x, r.top()), vec2(w, r.height())).intersect(r);
    if bar.width() > 1.0 {
        p.rect_filled(bar, 3, BLUE.lerp_to_gamma(PINK, k));
    }
}

/// A check mark that draws itself, `k` 0..1.
fn tick(p: &egui::Painter, c: Pos2, k: f32) {
    let green = Color32::from_rgb(56, 201, 138);
    p.circle(c, 30.0 * (0.7 + 0.3 * k), green.gamma_multiply(0.18 * k), Stroke::new(2.0_f32, green.gamma_multiply(k)));
    let pts = [c + vec2(-11.0, 1.0), c + vec2(-3.0, 9.0), c + vec2(12.0, -8.0)];
    let mid = pts[0].lerp(pts[1], (k * 2.5).min(1.0));
    p.line_segment([pts[0], mid], Stroke::new(3.0_f32, green));
    if k > 0.4 {
        p.line_segment([pts[1], pts[1].lerp(pts[2], (k - 0.4) / 0.6)], Stroke::new(3.0_f32, green));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_first_then_the_own_language() {
        assert_eq!(LANGS[Setup::new(false, None).lang].0, "en");
        assert_eq!(LANGS[Setup::new(true, Some("tint=1\nlanguage=tr\n".into())).lang].0, "tr");
    }

    /// The window from the question to the end, for the README: target/film/000.png and on.
    #[test]
    #[ignore]
    fn film() {
        let (tx, rx) = channel();
        let mut s = Setup::new(false, None);
        s.since -= std::time::Duration::from_secs(2);
        let (mut first, mut rx, t0) = (true, Some(rx), Instant::now());
        let mut h = egui_kittest::Harness::builder().with_size(SIZE).with_pixels_per_point(1.0).with_step_dt(0.04).wgpu_setup(eframe::egui_wgpu::WgpuSetup::CreateNew(Default::default())).build(move |ctx| {
            if std::mem::take(&mut first) {
                return fonts(ctx);
            }
            if t0.elapsed().as_secs_f32() > 1.2 {
                if let Some(rx) = rx.take() {
                    s.go(Stage::Work(rx));
                }
            }
            s.show(ctx);
        });
        let (mut shots, mut tx) = (Vec::new(), Some(tx));
        for i in 0..150 {
            std::thread::sleep((t0 + std::time::Duration::from_millis(40) * i).saturating_duration_since(Instant::now()));
            if i == 105 {
                tx.take().unwrap().send(true).unwrap();
            }
            h.step();
            shots.push(h.render().unwrap());
        }
        eprintln!("{:.1} s", t0.elapsed().as_secs_f32());
        std::fs::create_dir_all("target/film").unwrap();
        for (i, s) in shots.iter().enumerate() {
            s.save(format!("target/film/{i:03}.png")).unwrap();
        }
    }

    /// Off-screen pictures of the window: target/setup-*.png.
    #[test]
    #[ignore]
    fn shots() {
        let done = std::time::Duration::from_secs(2);
        for (name, removing, config, lang, stage) in [
            ("ask", false, None, "en", 0),
            ("ask-ru", false, None, "ru", 0),
            ("work", false, None, "en", 1),
            ("done", false, None, "en", 2),
            ("update", false, Some("language=tr"), "tr", 0),
            ("remove", true, Some("language=de"), "de", 0),
        ] {
            let mut s = Setup::new(removing, config.map(String::from));
            s.lang = LANGS.iter().position(|x| x.0 == lang).unwrap();
            let (_tx, rx) = channel();
            s.stage = match stage {
                1 => Stage::Work(rx),
                2 => Stage::Done,
                _ => Stage::Ask,
            };
            s.since = Instant::now().checked_sub(done).unwrap();
            let mut first = true;
            let mut h = egui_kittest::Harness::builder().with_size(SIZE).with_pixels_per_point(1.0).wgpu().build(move |ctx| {
                if std::mem::take(&mut first) {
                    return fonts(ctx);
                }
                s.show(ctx);
            });
            h.run_steps(6);
            h.render().unwrap().save(format!("target/setup-{name}.png")).unwrap();
        }
    }
}
