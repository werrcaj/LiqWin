//! Glass popups above the dock (below it when the dock sits at the top). Each popup is its own borderless, acrylic, always-on-top window,
//! because the dock window is only 60 px tall. One popup is open at a time.
//!
//! Usage from a dock widget:
//!   if resp.clicked() { self.popups.toggle("media", self.dock_x(resp.rect.center().x)); }
//! and in `Dock::update`'s POPUPS match:
//!   "media" => popup::show(ctx, "media", anchor, dock, Vec2::new(320.0, 180.0), theme, |ui| { ... }),

use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

use eframe::egui::{self, pos2, Color32, Frame, Margin, Rect, Vec2, ViewportBuilder, ViewportId};

/// Colours of the current tint, shared by the dock and every popup.
#[derive(Clone, Copy)]
pub struct Theme {
    /// Text colour.
    pub fg: Color32,
    /// Fill of tiles / cards inside the glass.
    pub card: Color32,
    /// Translucent fill painted over the acrylic backdrop.
    pub tint: Color32,
    /// Highlight colour (active app bar, toggles).
    pub accent: Color32,
    /// Liquid glass backdrop (`config.liquid`).
    pub liquid: bool,
}

#[derive(Default)]
pub struct Popups {
    pub open: Option<&'static str>,
    /// Screen x (points) the open popup is centred on.
    pub anchor_x: f32,
    closed: Option<(&'static str, Instant)>,
}

impl Popups {
    /// Open `id`, or close it if it is already open.
    pub fn toggle(&mut self, id: &'static str, anchor_x: f32) {
        dbg_log(&format!("toggle {id} open={:?} closed={:?}", self.open, self.closed.map(|c| (c.0, c.1.elapsed()))));
        if self.open == Some(id) {
            self.close();
            return;
        }
        // Clicking the dock button steals focus from the popup, which closes it a frame earlier:
        // don't reopen it from the same click.
        if let Some((c, t)) = self.closed {
            if c == id && t.elapsed() < Duration::from_millis(300) {
                return;
            }
        }
        self.open = Some(id);
        self.anchor_x = anchor_x;
    }

    pub fn close(&mut self) {
        if let Some(id) = self.open.take() {
            self.closed = Some((id, Instant::now()));
        }
    }
}

/// Draw popup `id` above the dock (below a dock in the top half of the screen), centred on `anchor_x` (screen points), clamped to the work area.
/// Returns false when it should close (Escape, or it lost focus).
pub fn show(
    ctx: &egui::Context,
    id: &str,
    anchor_x: f32,
    dock: Rect,
    size: Vec2,
    theme: Theme,
    mut add: impl FnMut(&mut egui::Ui),
) -> bool {
    // `size` is the maximum; the height shrinks to the content measured on the previous frame.
    let height_key = egui::Id::new(("liqwin-popup-height", id.to_string()));
    let focus_key = egui::Id::new(("liqwin-popup-focused", id.to_string()));
    let anim_key = egui::Id::new(("liqwin-popup-anim", id.to_string()));
    // Not shown on the previous pass: a fresh open, whichever way it was last closed (Escape,
    // focus loss, a menu action, another popup): forget its focus, height and animation state.
    let seen_key = egui::Id::new(("liqwin-popup-seen", id.to_string()));
    let born_key = egui::Id::new(("liqwin-popup-born", id.to_string()));
    let menu_key = egui::Id::new(("liqwin-popup-menu", id.to_string()));
    let hwnd_key = egui::Id::new(("liqwin-popup-hwnd", id.to_string()));
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let last = d.get_temp::<u64>(seen_key);
        d.insert_temp(seen_key, pass);
        if last.is_none_or(|l| l + 1 < pass) {
            d.remove::<bool>(focus_key);
            d.remove::<f32>(height_key);
            d.remove::<(Instant, Instant)>(anim_key);
            d.remove::<Instant>(born_key);
            d.remove::<bool>(menu_key);
            d.remove::<isize>(hwnd_key);
        }
    });
    let start_menu = id == crate::startmenu::ID;
    // The window is created hidden and shown once it has drawn a few frames: shown at once, Windows
    // paints it white for the frames before the GPU's first picture (a white flash on every open).
    let now0 = Instant::now();
    let mut born0 = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(born_key, || now0));
    let shown = born0.elapsed() > Duration::from_millis(60);
    if !shown {
        ctx.request_repaint();
    }
    let size = Vec2::new(size.x, ctx.data(|d| d.get_temp::<f32>(height_key)).map_or(size.y, |h| h.min(size.y)));
    let ppp = ctx.pixels_per_point();
    let wa = crate::work_area();
    let (left, right) = (wa.left as f32 / ppp + 8.0, wa.right as f32 / ppp - 8.0);
    let x = (anchor_x - size.x / 2.0).clamp(left, (right - size.x).max(left));
    let below = dock.center().y * ppp < (wa.top + wa.bottom) as f32 / 2.0;
    let y = if below { dock.max.y + 8.0 } else { dock.min.y - size.y - 8.0 };
    // A tall popup on a short screen (720 p at 125 %) must not open above / below the screen edge.
    let (top, bottom) = (wa.top as f32 / ppp, wa.bottom as f32 / ppp);
    let y = y.clamp(top, (bottom - size.y).max(top));
    let title = format!("LiqWin {id}");
    let mut keep = true;

    ctx.show_viewport_immediate(
        ViewportId::from_hash_of(("liqwin-popup", id)),
        ViewportBuilder::default()
            .with_title(&title)
            .with_position(pos2(x, y))
            .with_inner_size(size)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_taskbar(false)
            .with_resizable(false)
            .with_visible(shown)
            // Hover previews must not take focus from the app the user is working in, nor the
            // search flyout from the dock's search box being typed in.
            .with_active(!matches!(id, "preview" | "search" | "tip" | "volosd")),
        |ctx, _| {
            let hwnd = popup_hwnd(ctx, hwnd_key, &title);
            if let Some(h) = hwnd {
                style(h);
            }
            let liquid = hwnd.is_some_and(|h| crate::liquid::paint(ctx, id, h, theme.liquid, true, theme.tint));
            // Open animation, started only once the glass has its first backdrop (else the flat
            // stand-in shows and the glass pops in half way): glass and content fade in together
            // while the content rises into place, ease-out-expo. The Start menu rises further, grows
            // from 97 % and takes 300 ms; other popups 180 ms. State resets on each fresh open.
            let now = Instant::now();
            let born = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(born_key, || now));
            let ready = !liquid || hwnd.is_some_and(crate::liquid::ready) || born.elapsed() > Duration::from_millis(250);
            let style = STYLE.load(std::sync::atomic::Ordering::Relaxed);
            // t = linear progress; (p = opacity, q = motion, may overshoot for "spring").
            let t = if style == 4 {
                1.0
            } else if !ready {
                0.0
            } else {
                let s = ctx.data_mut(|d| d.get_temp_mut_or_insert_with(anim_key, || (now, now)).0);
                let dur = match style {
                    1 => 0.42,
                    _ if start_menu => 0.30,
                    _ => 0.18,
                };
                (s.elapsed().as_secs_f32() / dur).min(1.0)
            };
            let (p, q) = anim_curves(style, t);
            // Its parts move with it (`icons::enter`).
            let start = ctx.data(|d| d.get_temp::<(Instant, Instant)>(anim_key)).map_or(now, |a| a.0);
            crate::icons::set_opened(ctx, start);
            if t < 1.0 {
                ctx.request_repaint();
            }
            if let Some(h) = hwnd {
                if !matches!(id, "preview" | "tip") {
                    crate::liquid::set_frosted(h);
                }
                crate::liquid::set_fade(h, p);
            }
            // Popups' glass is frosted and more solid than the dock's, so their text reads over
            // anything behind; the Start menu most of all.
            if !matches!(id, "preview" | "tip") {
                let [r, g, b, _] = theme.tint.to_srgba_unmultiplied();
                ctx.layer_painter(egui::LayerId::background()).rect_filled(ctx.screen_rect(), 0, Color32::from_rgba_unmultiplied(r, g, b, ((if start_menu { 175.0 } else { 140.0 }) * p) as u8));
            }
            // Motion per style: rise / spring slide up into place, zoom grows from the dock side.
            let rise = match style {
                0 | 1 => (1.0 - q) * if start_menu { 28.0 } else { 12.0 },
                _ => 0.0,
            };
            let grow = match style {
                0 if start_menu => 0.97 + 0.03 * q,
                1 => 0.94 + 0.06 * q,
                2 => 0.82 + 0.18 * q,
                _ => 1.0,
            };
            let fill = if liquid { Color32::TRANSPARENT } else { theme.tint.gamma_multiply(p) };
            let frame = Frame::NONE.fill(fill).inner_margin(Margin::same(12));
            let content = egui::CentralPanel::default()
                .frame(frame)
                .show(ctx, |ui| {
                    ui.set_opacity(p);
                    ui.visuals_mut().override_text_color = Some(theme.fg);
                    ui.visuals_mut().widgets.active.fg_stroke.color = theme.fg;
                    // Grow from the edge facing the dock (bottom centre; top for a top dock).
                    let r = ui.max_rect();
                    let c = egui::pos2(r.center().x, if below { r.top() } else { r.bottom() }).to_vec2();
                    use egui::emath::TSTransform;
                    let tr = TSTransform::from_translation(egui::vec2(0.0, if below { -rise } else { rise })) * TSTransform::from_translation(c) * TSTransform::from_scaling(grow) * TSTransform::from_translation(-c);
                    ui.with_visual_transform(tr, |ui| add(ui));
                    ui.cursor().min.y - ui.max_rect().min.y
                })
                .inner;
            ctx.data_mut(|d| d.insert_temp(height_key, (content + 24.0).ceil().max(40.0)));
            let (focused, esc, close) =
                ctx.input(|i| (i.viewport().focused, i.key_pressed(egui::Key::Escape), i.viewport().close_requested()));
            // Focus arrives a few frames after creation: only treat a loss of focus as "close"
            // once the popup has actually had it.
            let had_focus = ctx.data_mut(|d| {
                let f = d.get_temp_mut_or(focus_key, false);
                if focused == Some(true) {
                    *f = true;
                }
                *f
            });
            // The dock is WS_EX_NOACTIVATE, so a popup it opens is not given focus by itself — and a
            // popup that never had focus can't close on an outside click. We just received the
            // click, so Windows lets us bring it to the front.
            // Opened from the keyboard (Win key) nobody clicked us, and Windows hands the focus back to
            // the app that had it: for the first 600 ms a lost focus is taken back, not a close.
            // The Start menu stays under a right-click menu opened from it: a chosen command closes
            // both; dismissing the menu on our side gives the focus back, like a fresh open.
            let menu_open = start_menu && crate::ctxmenu::busy();
            if menu_open {
                ctx.data_mut(|d| d.insert_temp(menu_key, true));
                ctx.request_repaint_after(Duration::from_millis(50));
            } else if ctx.data_mut(|d| d.remove_temp::<bool>(menu_key)).is_some() {
                match crate::ctxmenu::end() {
                    crate::ctxmenu::End::Picked => keep = false,
                    crate::ctxmenu::End::Stayed => {
                        born0 = Instant::now();
                        ctx.data_mut(|d| d.insert_temp(born_key, born0));
                    }
                    crate::ctxmenu::End::Left => {}
                }
            }
            let young = born0.elapsed() < Duration::from_millis(600);
            let takes_focus = !matches!(id, "preview" | "search" | "tip" | "volosd");
            // Only while young: a popup that a full-screen game or the foreground lock keeps from
            // the focus must not be pushed every 50 ms forever (the outside-click watch below still
            // closes it).
            if takes_focus && !menu_open && young && (!had_focus || focused == Some(false)) {
                if let Some(h) = hwnd {
                    force_foreground(h);
                }
            }
            // A game that grabs the focus back must not close the popup after a second: losing the
            // focus closes it only with a mouse button down (a click elsewhere); a click outside
            // the popup closes it even when it never had the focus. Not something dragged from inside it.
            let mouse_down = unsafe { GetAsyncKeyState(0x01) < 0 || GetAsyncKeyState(0x02) < 0 };
            let click_outside = takes_focus && mouse_down && ctx.dragged_id().is_none() && born0.elapsed() > Duration::from_millis(300) && !cursor_in(hwnd);
            if takes_focus && focused != Some(true) {
                ctx.request_repaint_after(Duration::from_millis(50)); // watch for that click
            }
            if !menu_open && (esc || close || click_outside || (had_focus && focused == Some(false) && !young && mouse_down)) {
                dbg_log(&format!("close {id} esc={esc} close={close} had_focus={had_focus} focused={focused:?}"));
                keep = false;
            }
        },
    );
    keep
}

/// Rows in a popup, `h` points high at most: fewer shrink it, more scroll. (`min_scrolled_height`: the
/// popup is as high as its content was, so the list must be able to ask for more than it has.)
pub fn scroll(ui: &mut egui::Ui, h: f32, add: impl FnOnce(&mut egui::Ui)) {
    egui::ScrollArea::vertical().max_height(h).min_scrolled_height(h).auto_shrink([false, true]).show(ui, add);
}

/// The popup's window, found by title once per open and cached in `key`: FindWindowW walks every
/// top-level window, and this runs each frame. Revalidated with IsWindow.
fn popup_hwnd(ctx: &egui::Context, key: egui::Id, title: &str) -> Option<windows::Win32::Foundation::HWND> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;
    if let Some(h) = ctx.data(|d| d.get_temp::<isize>(key)).map(|h| HWND(h as _)) {
        if unsafe { IsWindow(Some(h)) }.as_bool() {
            return Some(h);
        }
    }
    let h = crate::find_window(title)?;
    ctx.data_mut(|d| d.insert_temp(key, h.0 as isize));
    Some(h)
}

/// `crate::style_window_titled` for a known window (no FindWindowW): acrylic etc. once, then
/// put back the tool-window bit winit drops.
fn style(h: windows::Win32::Foundation::HWND) {
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{GetPropW, SetPropW, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW};
    unsafe {
        if GetPropW(h, w!("LiqWinStyled")).is_invalid() {
            crate::style_window(h);
            let _ = SetPropW(h, w!("LiqWinStyled"), Some(windows::Win32::Foundation::HANDLE(1 as _)));
        } else {
            crate::shell::ensure_ex_style(h, WS_EX_TOOLWINDOW.0, WS_EX_APPWINDOW.0);
        }
    }
}

/// The cursor is over the popup window `h` (true when unknown: never close on a guess).
fn cursor_in(h: Option<windows::Win32::Foundation::HWND>) -> bool {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect};
    let Some(h) = h else { return true };
    let (mut p, mut r) = (POINT::default(), RECT::default());
    unsafe {
        let _ = GetCursorPos(&mut p);
        let _ = GetWindowRect(h, &mut r);
    }
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

/// Popup open style: index into `config::POPUP_ANIMS` (rise, spring, zoom, fade, none).
static STYLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn set_style(style: usize) {
    STYLE.store(style, std::sync::atomic::Ordering::Relaxed);
}

pub fn anim_style() -> usize {
    STYLE.load(std::sync::atomic::Ordering::Relaxed)
}

/// (opacity, motion) at linear progress `t` for `style`: rise / zoom / fade ease out (expo), spring
/// overshoots its motion a little and settles (ease-out-back) while the opacity eases in quickly.
pub fn anim_curves(style: usize, t: f32) -> (f32, f32) {
    if t >= 1.0 {
        return (1.0, 1.0);
    }
    let expo = 1.0 - 2f32.powf(-10.0 * t);
    match style {
        1 => {
            let (c1, u) = (1.70158_f32 * 1.2, t - 1.0);
            let back = 1.0 + (c1 + 1.0) * u * u * u + c1 * u * u;
            ((t * 2.5).min(1.0), back)
        }
        _ => (expo, expo),
    }
}

/// Bring `h` to the front even when another app has the focus: joined to the foreground window's
/// input queue for the call, Windows lets us take it (plain SetForegroundWindow from a background
/// process is refused).
fn force_foreground(h: windows::Win32::Foundation::HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow};
    unsafe {
        let fg = GetForegroundWindow();
        if fg == h {
            return;
        }
        let (me, them) = (GetCurrentThreadId(), GetWindowThreadProcessId(fg, None));
        // Never join a hung app's input queue: the dock would freeze with it.
        let hung = windows::Win32::UI::WindowsAndMessaging::IsHungAppWindow(fg).as_bool();
        let joined = them != 0 && them != me && !hung && AttachThreadInput(me, them, true).as_bool();
        let _ = BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
        if joined {
            let _ = AttachThreadInput(me, them, false);
        }
    }
}

/// Debug trace to %TEMP%\lgw.log when LGW_LOG is set.
pub fn dbg_log(msg: &str) {
    if std::env::var_os("LGW_LOG").is_some() {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(std::env::temp_dir().join("lgw.log")) {
            let _ = writeln!(f, "{msg}");
        }
    }
}

/// Draws a card off screen, on a plain dark glass, to `target/shots/<name>.png`: a look at the
/// layout without the dock (the liquid glass itself is not drawn).
/// Cards keep the made-up contents given to them instead of reading this PC (README films).
#[cfg(test)]
pub static SAMPLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub fn shot(name: &str, size: Vec2, mut add: impl FnMut(&mut egui::Ui, Theme)) {
    let cfg = crate::config::Config::load();
    crate::i18n::set_lang(&cfg.language);
    let theme = cfg.theme();
    let mut h = egui_kittest::Harness::builder().with_size(size).with_pixels_per_point(2.0).wgpu().build(move |ctx| {
        if ctx.cumulative_pass_nr() == 0 {
            crate::i18n::install_fonts(ctx);
        }
        egui::CentralPanel::default().frame(Frame::NONE.fill(Color32::from_rgb(40, 42, 54)).inner_margin(Margin::same(12))).show(ctx, |ui| {
            ui.visuals_mut().override_text_color = Some(theme.fg);
            add(ui, theme);
        });
    });
    h.run_steps(3);
    let _ = std::fs::create_dir_all("target/shots");
    h.render().unwrap().save(format!("target/shots/{name}.png")).unwrap();
}

/// Films a card for the README at 25 fps in real time: `target/film/<name>/000.png` and on. `add`
/// also gets the seconds since the start.
#[cfg(test)]
pub fn film(name: &str, size: Vec2, secs: f32, mut add: impl FnMut(&mut egui::Ui, Theme, f32)) {
    let cfg = crate::config::Config::load();
    crate::i18n::set_lang(&cfg.language);
    let theme = cfg.theme();
    let start = std::rc::Rc::new(std::cell::Cell::new(None::<Instant>));
    let began = start.clone();
    let mut h = egui_kittest::Harness::builder().with_size(size).with_pixels_per_point(1.5).with_step_dt(0.04).wgpu_setup(eframe::egui_wgpu::WgpuSetup::CreateNew(Default::default())).build(move |ctx| {
        if ctx.cumulative_pass_nr() == 0 {
            return crate::i18n::install_fonts(ctx);
        }
        let Some(t0) = began.get() else { return };
        crate::icons::set_opened(ctx, t0);
        egui::CentralPanel::default().frame(Frame::NONE.fill(Color32::from_rgb(40, 42, 54)).inner_margin(Margin::same(12))).show(ctx, |ui| {
            ui.visuals_mut().override_text_color = Some(theme.fg);
            add(ui, theme, t0.elapsed().as_secs_f32());
        });
    });
    h.run_steps(3);
    let t0 = Instant::now();
    start.set(Some(t0));
    let mut shots = Vec::new();
    for i in 0..(secs * 25.0) as u32 {
        std::thread::sleep((t0 + std::time::Duration::from_millis(40) * i).saturating_duration_since(Instant::now()));
        h.step();
        shots.push(h.render().unwrap());
    }
    eprintln!("{name}: {} frames in {:.1} s of {secs}", shots.len(), t0.elapsed().as_secs_f32());
    let dir = format!("target/film/{name}");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (i, s) in shots.iter().enumerate() {
        s.save(format!("{dir}/{i:03}.png")).unwrap();
    }
}

#[test]
#[ignore]
fn film_cards() {
    let mon = crate::sysmon::SysMon::sample();
    film("system", Vec2::new(320.0, 560.0), 2.0, move |ui, th, _| mon.popup(ui, th));
}

/// The cards that need no other window: `cargo test shots -- --ignored`, then look at `target/shots`.
#[test]
#[ignore]
fn shots_cards() {
    // As the dock's own main thread: the sound card keeps COM objects, which die with the last
    // worker's COM on a thread that has none.
    let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) };
    let mut cal = crate::calendar::Calendar::new();
    shot("calendar", Vec2::new(306.0, 340.0), move |ui, th| cal.popup(ui, th));
    let mut st = crate::screen_time::ScreenTime::new();
    shot("screentime", Vec2::new(320.0, 480.0), move |ui, th| st.popup(ui, th));
    let mut q = crate::quick::Quick::new();
    shot("quick", Vec2::new(360.0, 520.0), move |ui, th| q.popup(ui, th));
    let mut pw = crate::power::Power::default();
    // Dock tiles at every load, and the music tile without a player.
    let mon = crate::sysmon::SysMon::sample();
    let mut m = crate::media::Media::new();
    shot("tiles", Vec2::new(330.0, 70.0), move |ui, th| {
        let th = Theme { accent: Color32::from_rgb(80, 150, 235), ..th };
        ui.horizontal(|ui| {
            for (id, v) in [("cpu", "96%"), ("ram", "83%"), ("gpu", "30%")] {
                let r = crate::load_tile(ui, th, &mon, id, v).rect;
                ui.painter().add(crate::glass_edge(r, 8.0));
            }
            m.tile(ui, th);
        });
    });
    // Long lists: they scroll, and what is under them stays in the popup.
    let mut d = crate::desktops::Desktops::sample(30);
    shot("desktops-30", Vec2::new(270.0, 470.0), move |ui, th| {
        d.popup(ui, th);
    });
    let mon = crate::sysmon::SysMon::sample();
    shot("sysmon", Vec2::new(320.0, 560.0), move |ui, th| mon.popup(ui, th));
    let mut q = crate::quick::Quick::new();
    shot("volume", Vec2::new(360.0, 520.0), move |ui, th| q.volume_popup(ui, th));
    let mut u = crate::usb::Usb::sample();
    shot("usb", Vec2::new(330.0, 200.0), move |ui, th| u.popup(ui, th));
    let mut s = crate::search::Search::sample(30);
    shot("search-30", Vec2::new(400.0, 480.0), move |ui, th| {
        s.popup(ui, th);
    });
    shot("power", Vec2::new(300.0, 290.0), move |ui, th| {
        pw.popup(ui, th);
    });
}
