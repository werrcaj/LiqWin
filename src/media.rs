//! Now-playing tile and popup via Windows System Media Transport Controls (SMTC).
//!
//! A worker thread (MTA) owns every WinRT object: once per second, or right after a command,
//! it picks a media session and publishes a snapshot. The UI thread only copies that snapshot and
//! uploads the album art as a texture when it changed.
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, pos2, text::LayoutJob, Align2, Color32, ColorImage, FontId, Rect, Sense, TextFormat, TextureHandle,
    TextureOptions, Vec2,
};
use windows::core::Interface;
use windows::Graphics::Imaging::{
    BitmapAlphaMode, BitmapDecoder, BitmapInterpolationMode, BitmapPixelFormat, BitmapTransform, ColorManagementMode,
    ExifOrientationMode,
};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;

use crate::popup::Theme;

const ART_PX: u32 = 160;
/// Players often publish the new title before the new cover: keep re-reading it this long.
const COVER_REFRESH: Duration = Duration::from_secs(4);

#[derive(Clone, Copy)]
enum Cmd {
    PlayPause,
    Next,
    Previous,
    Shuffle,
    Repeat,
    /// Jump to this position, ms from the start of the track.
    Seek(i64),
}

#[derive(Clone, Default)]
struct Snap {
    has_session: bool,
    title: String,
    artist: String,
    app: String,
    playing: bool,
    duration_ms: i64,
    /// Position at `at`.
    position_ms: i64,
    at: Option<Instant>,
    art: Option<Arc<ColorImage>>,
    /// Bumped whenever `art` changes.
    art_gen: u64,
    /// Shuffle on, when the player supports it.
    shuffle: Option<bool>,
    /// Repeat: 0 off, 1 track, 2 list; None when the player does not support it.
    repeat: Option<i32>,
}

pub struct Media {
    shared: Arc<Mutex<Snap>>,
    tx: Sender<Cmd>,
    snap: Snap,
    tex: Option<TextureHandle>,
    /// The cover shrunk to a few pixels: stretched over the card it is a free blur.
    blur: Option<TextureHandle>,
    tex_gen: u64,
    last_scroll: Option<Instant>,
    /// Vivid colour of the album art (the player's glow), accent when there is none.
    art_color: Option<Color32>,
    /// Spectrum, lights and the beat (config `music_fx`); off: a calm, cheaper player.
    pub fx: bool,
    /// Lyrics under the player (config `lyrics`; the player's own button flips it too).
    pub lyrics: bool,
    words: crate::lyrics::View,
    /// Silk waves' phase and the comets' place on the edge (0..1), advanced every frame by their
    /// current speed, so a beat never makes them jump. The first is f64 (it only grows; an f32
    /// would lose precision after days) and is wrapped before use.
    phase: (f64, f32),
    /// Turn of the spinning cover, radians.
    spin: f32,
    last_frame: Option<Instant>,
    /// Where the progress bar is being dragged to (0..1).
    seek_drag: Option<f32>,
    /// Our own like (1) / dislike (-1) per title: YouTube Music cannot be asked which it is.
    votes: std::collections::HashMap<String, i8>,
    /// Our last vote until the page shows it: the title, what the page said then, and when.
    voted: Option<(String, Option<i8>, Instant)>,
    /// YouTube Music's own like state for what it plays (read off its page), and when it was asked.
    ytm_vote: Arc<Mutex<Option<i8>>>,
    ytm_asked: Option<Instant>,
    /// When the tile last had a player to show.
    had_session: Option<Instant>,
}

/// The most saturated of a sparse sample of `img`'s pixels, brightened a little: the colour the
/// player glows with.
fn vivid(img: &ColorImage) -> Option<Color32> {
    let mut best: Option<(f32, Color32)> = None;
    for p in img.pixels.iter().step_by(37) {
        let (r, g, b) = (p.r() as f32, p.g() as f32, p.b() as f32);
        let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
        if mx < 40.0 {
            continue;
        }
        let sat = (mx - mn) / mx * (mx / 255.0).sqrt();
        if best.is_none_or(|b| sat > b.0) {
            best = Some((sat, *p));
        }
    }
    best.map(|(_, c)| {
        let k = 255.0 / c.r().max(c.g()).max(c.b()).max(1) as f32 * 0.9;
        Color32::from_rgb((c.r() as f32 * k) as u8, (c.g() as f32 * k) as u8, (c.b() as f32 * k) as u8)
    })
}

/// `img` averaged down to `n` x `n` pixels.
fn shrink(img: &ColorImage, n: usize) -> ColorImage {
    let [w, h] = img.size;
    let mut out = ColorImage::filled([n, n], Color32::BLACK);
    for y in 0..n {
        for x in 0..n {
            let (mut sum, mut count) = ([0u32; 3], 0u32);
            // At least one source pixel per cell, or a cover smaller than `n` gets black blocks.
            let span = |i: usize, len: usize| i * len / n..((i + 1) * len / n).max(i * len / n + 1).min(len);
            for sy in span(y, h) {
                for sx in span(x, w) {
                    let c = img.pixels[sy * w + sx];
                    sum = [sum[0] + c.r() as u32, sum[1] + c.g() as u32, sum[2] + c.b() as u32];
                    count += 1;
                }
            }
            let m = |v: u32| (v / count.max(1)) as u8;
            out.pixels[y * n + x] = Color32::from_rgb(m(sum[0]), m(sum[1]), m(sum[2]));
        }
    }
    out
}

/// Animated equalizer: `n` bars in `r`, bouncing while `playing`, resting low when paused.
fn equalizer(p: &egui::Painter, r: Rect, n: usize, playing: bool, color: Color32, t: f64) {
    let w = r.width() / (n as f32 * 1.8 - 0.8);
    for i in 0..n {
        let phase = i as f64 * 1.7;
        let h = if playing { 0.25 + 0.75 * (0.5 + 0.5 * (t * (5.0 + i as f64 * 1.3) + phase).sin() as f32).powf(1.5) } else { 0.2 };
        let x = r.left() + i as f32 * w * 1.8;
        let bar = Rect::from_min_max(pos2(x, r.bottom() - r.height() * h), pos2(x + w, r.bottom()));
        p.rect_filled(bar, w / 2.0, color);
    }
}


/// Seconds since the process started, for looping animations. f64: an f32 lost 31 ms after
/// 3 days and froze after ~48; callers take sin / fract in f64 and only then cast to f32.
fn clock() -> f64 {
    static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_secs_f64()
}

impl Media {
    pub fn new() -> Self {
        let shared = Arc::new(Mutex::new(Snap::default()));
        let (tx, rx) = mpsc::channel();
        let s = shared.clone();
        let _ = std::thread::Builder::new().name("smtc".into()).spawn(move || worker(s, rx));
        Self { shared, tx, snap: Snap::default(), tex: None, blur: None, tex_gen: 0, last_scroll: None, art_color: None, fx: true, lyrics: true, words: Default::default(), phase: (0.0, 0.0), spin: 0.0, last_frame: None, seek_drag: None, votes: Default::default(), voted: None, ytm_vote: Default::default(), ytm_asked: None, had_session: None }
    }

    /// Copy the worker's latest snapshot; upload album art when it changed.
    pub fn tick(&mut self, ctx: &egui::Context) {
        self.snap = self.shared.lock().unwrap().clone();
        if self.snap.art_gen != self.tex_gen {
            self.tex_gen = self.snap.art_gen;
            self.tex = self.snap.art.as_ref().map(|img| ctx.load_texture("media-art", (**img).clone(), TextureOptions::LINEAR));
            self.art_color = self.snap.art.as_deref().and_then(vivid);
            self.blur = self.snap.art.as_deref().map(|img| ctx.load_texture("media-blur", shrink(img, 6), TextureOptions::LINEAR));
        }
    }

    fn send(&mut self, cmd: Cmd) {
        // Optimistic: the worker's snapshot catches up within a second. Applied to the shared
        // snapshot too, or the next frame's `tick` copies the old state back (the knob snaps back).
        let apply = |s: &mut Snap| match cmd {
            Cmd::PlayPause if s.has_session => {
                // Freeze / restart the extrapolated position where it is now.
                if let (true, Some(at)) = (s.playing, s.at) {
                    s.position_ms += at.elapsed().as_millis() as i64;
                }
                s.at = Some(Instant::now());
                s.playing = !s.playing;
            }
            Cmd::Seek(ms) => {
                s.position_ms = ms;
                s.at = Some(Instant::now());
            }
            Cmd::Shuffle => s.shuffle = s.shuffle.map(|v| !v),
            Cmd::Repeat => s.repeat = s.repeat.map(|m| (m + 1) % 3),
            _ => {}
        };
        apply(&mut self.snap);
        apply(&mut self.shared.lock().unwrap());
        let _ = self.tx.send(cmd);
    }

    fn position_ms(&self) -> i64 {
        let s = &self.snap;
        let extra = match (s.playing, s.at) {
            (true, Some(at)) => at.elapsed().as_millis() as i64,
            _ => 0,
        };
        (s.position_ms + extra).clamp(0, s.duration_ms.max(0))
    }

    /// Dock tile: art (click = play/pause), title/artist (click = open popup, returned response),
    /// small previous/next buttons; scrolling over the tile skips tracks.
    pub fn tile(&mut self, ui: &mut egui::Ui, theme: Theme) -> egui::Response {
        if !self.snap.has_session {
            // Between two tracks a player may be gone for a moment: the tile keeps its size a while.
            let wide = self.had_session.is_some_and(|t| t.elapsed() < Duration::from_secs(5));
            return empty_tile(ui, theme, wide);
        }
        self.had_session = Some(Instant::now());
        // Everything scales with the tile height and stays vertically centred.
        let k = crate::icons::tile_k();
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(220.0 * k, crate::icons::tile_h()), Sense::click());
        let p = ui.painter().clone();
        p.rect_filled(rect, 8, theme.card);

        let side = rect.height() - 12.0;
        let art = Rect::from_min_size(pos2(rect.left() + 6.0, rect.center().y - side / 2.0), Vec2::splat(side));
        let art_resp = ui.interact(art, resp.id.with("art"), Sense::click());
        self.paint_art(&p, art, theme, 6.0);
        if art_resp.hovered() {
            p.rect_filled(art, 6, Color32::from_black_alpha(140));
            play_icon(&p, art.center(), 7.0, self.snap.playing, Color32::WHITE);
        } else if self.snap.playing {
            // Small bouncing bars over the cover's corner while music plays.
            let eq = Rect::from_min_size(pos2(art.right() - 13.0, art.bottom() - 11.0), Vec2::new(10.0, 8.0));
            p.rect_filled(eq.expand(2.0), 3, Color32::from_black_alpha(120));
            equalizer(&p, eq, 3, true, Color32::WHITE, clock());
            // Game mode: the hidden dock's bars need not bounce.
            if !crate::game_paused() {
                ui.ctx().request_repaint_after(Duration::from_millis(150));
            }
        }
        if art_resp.clicked() {
            self.send(Cmd::PlayPause);
        }

        let text_x = art.right() + 8.0;
        let text_w = rect.right() - 52.0 * k - text_x;
        let (title, artist) = (self.snap.title.as_str(), self.snap.artist.as_str());
        let run = self.snap.playing || resp.hovered();
        let (h1, h2) = (one_line(ui, title, 13.0 * k, theme.fg, text_w).size().y, one_line(ui, artist, 10.5 * k, theme.fg, text_w).size().y);
        let y = rect.center().y - (h1 + h2) / 2.0;
        marquee(ui, &p, pos2(text_x, y), title, 13.0 * k, theme.fg, text_w, run);
        marquee(ui, &p, pos2(text_x, y + h1), artist, 10.5 * k, theme.fg.gamma_multiply(0.75), text_w, run);

        // How far the song is: a thin line along the tile's bottom, in the cover's colour.
        if self.snap.duration_ms > 0 {
            let track = Rect::from_min_max(pos2(text_x, rect.bottom() - 4.0), pos2(rect.right() - 10.0, rect.bottom() - 2.0));
            let done = (self.position_ms() as f32 / self.snap.duration_ms as f32).clamp(0.0, 1.0);
            p.rect_filled(track, 1, theme.fg.gamma_multiply(0.15));
            p.rect_filled(Rect::from_min_max(track.min, pos2(track.left() + track.width() * done, track.bottom())), 1, self.art_color.unwrap_or(theme.accent));
        }

        for (i, cmd) in [Cmd::Previous, Cmd::Next].into_iter().enumerate() {
            let b = Rect::from_center_size(pos2(rect.right() - (38.0 - i as f32 * 22.0) * k, rect.center().y), Vec2::splat(20.0 * k));
            let r = ui.interact(b, resp.id.with(i), Sense::click());
            if r.hovered() {
                p.rect_filled(b, 5, theme.card);
            }
            skip_icon(&p, b.center(), 4.5 * k, matches!(cmd, Cmd::Next), theme.fg);
            if r.clicked() {
                self.send(cmd);
            }
        }

        if ui.rect_contains_pointer(rect) {
            let d = ui.input(|i| i.raw_scroll_delta.y);
            // One skip per gesture: touchpads send a stream of small scroll events.
            if d != 0.0 && self.last_scroll.is_none_or(|t| t.elapsed() > Duration::from_millis(500)) {
                self.last_scroll = Some(Instant::now());
                self.send(if d < 0.0 { Cmd::Next } else { Cmd::Previous });
            }
        }
        resp
    }

    /// What plays now: title, artist, cover.
    pub fn now(&self) -> Option<(&str, &str, Option<TextureHandle>)> {
        let s = &self.snap;
        (s.has_session && s.playing && !s.title.is_empty()).then(|| (s.title.as_str(), s.artist.as_str(), self.tex.clone()))
    }

    pub fn has_session(&self) -> bool {
        self.snap.has_session
    }

    /// The album art's colour while music plays (`tint_follow_music`), else None.
    pub fn playing_color(&self) -> Option<Color32> {
        self.art_color.filter(|_| self.snap.playing)
    }

    /// The popup's colours: with a cover the card is dark, so light text whatever the dock's theme.
    pub fn card_theme(&self, mut theme: Theme) -> Theme {
        if self.snap.has_session && self.blur.is_some() {
            theme.fg = Color32::WHITE;
            theme.card = Color32::from_white_alpha(28);
        }
        theme
    }

    /// Height of the player's window: taller while it shows lyrics.
    pub fn height(&self) -> f32 {
        264.0 + if self.snap.has_session && self.lyrics && self.words.ready() { crate::lyrics::HEIGHT } else { 0.0 }
    }

    /// Popup: the blurred cover behind, a round cover with the spectrum around it, title / artist /
    /// app, a waveform progress bar, and shuffle / previous / play / next / repeat.
    pub fn popup(&mut self, ui: &mut egui::Ui, theme: Theme) {
        let theme = self.card_theme(theme);
        let full = ui.available_rect_before_wrap();
        let p = ui.painter().clone();
        if !self.snap.has_session {
            let (r, _) = ui.allocate_exact_size(Vec2::new(full.width(), 112.0), Sense::hover());
            let disc = Rect::from_center_size(pos2(r.center().x, r.top() + 34.0), Vec2::splat(52.0));
            p.rect_filled(disc, 26, theme.card);
            note_icon(&p, disc.center(), theme.fg.gamma_multiply(0.7));
            let (l1, l2) = (crate::i18n::l("Medya yok", "Nothing playing"), crate::i18n::l("Bir şey çaldığınızda burada görünür", "Playing media will show up here"));
            p.text(pos2(r.center().x, r.top() + 78.0), Align2::CENTER_CENTER, l1, FontId::proportional(15.0), theme.fg);
            p.text(pos2(r.center().x, r.top() + 98.0), Align2::CENTER_CENTER, l2, FontId::proportional(11.5), theme.fg.gamma_multiply(0.6));
            return;
        }
        if self.lyrics {
            self.words.track(ui.ctx(), &self.snap.title, &self.snap.artist, self.snap.duration_ms);
        }
        // `whole`: player and lyrics; `full`: the player alone, on top. (The window follows `height`.)
        let whole = Rect::from_min_size(full.min, Vec2::new(full.width(), self.height() - 24.0));
        let full = Rect::from_min_size(full.min, Vec2::new(full.width(), 240.0));
        ui.allocate_rect(whole, Sense::hover());
        let t = clock();
        let playing = self.snap.playing;
        let fx = self.fx;
        if fx {
            // Paused too: the waves and comets drift on (15 fps is enough for that slow motion);
            // 30 fps while playing still reads smooth at a fraction of the cost.
            ui.ctx().request_repaint_after(Duration::from_millis(if playing { 33 } else { 66 }));
        } else if playing {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        // Loudness of the speakers (0..1, smooth), its beat (a kick on every hit, decaying) and spectrum.
        let (beat, pulse, spec) = if playing && fx { beat() } else { (0.0, 0.0, [0.0; BANDS]) };
        let dt = self.last_frame.map_or(0.0, |l| l.elapsed().as_secs_f32().min(0.1));
        self.last_frame = Some(Instant::now());
        // The cover turns like a record while playing, with a nudge on every beat.
        if playing && fx {
            self.spin = (self.spin + dt * (0.35 + 2.5 * pulse)) % std::f32::consts::TAU;
        }
        let glow = self.art_color.unwrap_or(theme.accent);
        let rgba = |a: f32| Color32::from_rgba_unmultiplied(glow.r(), glow.g(), glow.b(), (a.clamp(0.0, 1.0) * 255.0) as u8);
        // The card breathes: it grows into the window's margin with the music, as the cover and ring do.
        let card = whole.expand(if playing && fx { 1.0 + 3.0 * beat + 7.0 * pulse } else { 0.0 });
        let clip = p.with_clip_rect(card);

        // The cover, blurred, fills the card and breathes with the beat; darkened so text reads.
        if let Some(b) = &self.blur {
            let uv = Rect::from_min_max(pos2(0.0, 0.27), pos2(1.0, 0.73));
            let tint = Color32::from_white_alpha((120.0 + 110.0 * pulse) as u8);
            // A dark base first: the window behind may be bright.
            p.rect_filled(card, 16.0, Color32::from_black_alpha(215));
            p.add(egui::epaint::RectShape::filled(card, 16.0, tint).with_texture(b.id(), uv));
            p.rect_filled(card, 16.0, Color32::from_black_alpha(70));
        }
        if fx {
            // Paused: they ease down to a slow drift.
            let speed = 0.3 + 0.7 * ui.ctx().animate_bool_with_time(ui.id().with("media-run"), playing, 0.8);
            self.phase.0 += (dt * speed * (1.3 + 3.0 * pulse)) as f64;
            // The waves' phase wrapped per use (sin, the slower cos, the sparks' fract), then f32.
            let tau = std::f64::consts::TAU;
            let (ph_sin, ph_cos, ph_fr) = ((self.phase.0 % tau) as f32, (self.phase.0 * 0.54 % tau) as f32, (self.phase.0 * 0.7).fract() as f32);
            self.phase.1 = (self.phase.1 + dt * speed * (0.09 + 0.08 * beat + 0.22 * pulse)).fract();
            // The second colour: the cover's hue turned, or the accent for a grey cover.
            let (hi, lo) = (glow.r().max(glow.g()).max(glow.b()), glow.r().min(glow.g()).min(glow.b()));
            let other = if hi - lo < 50 { theme.accent } else { Color32::from_rgb(glow.b(), glow.r(), glow.g()) };
            // Silk: two ribbons of thin waves crossing each other, swelling with the bass.
            let (n, steps) = (14, 64);
            let bass = spec[..6].iter().sum::<f32>() / 6.0;
            for (ribbon, color) in [(0.0_f32, glow), (1.0, other)] {
                let dir = 1.0 - 2.0 * ribbon;
                for i in 0..n {
                    let k = i as f32 / (n - 1) as f32;
                    let pts: Vec<_> = (0..=steps)
                        .map(|j| {
                            let u = j as f32 / steps as f32;
                            let env = (std::f32::consts::PI * u).sin().powf(0.7);
                            let amp = (20.0 + 18.0 * bass + 22.0 * pulse) * env * dir;
                            let wave = amp * (u * 5.0 + dir * ph_sin + k * 0.9 + ribbon * 2.1).sin();
                            let spread = (k - 0.5) * (30.0 + 22.0 * pulse) * (0.6 + 0.4 * (u * 3.0 - ph_cos).cos());
                            pos2(card.left() + card.width() * u, full.center().y + 6.0 + wave + spread)
                        })
                        .collect();
                    let a = 0.07 + 0.24 * (1.0 - (k - 0.5).abs() * 2.0) + 0.18 * pulse;
                    clip.add(egui::Shape::line(pts, egui::Stroke::new(1.0_f32, silk(color, a))));
                }
            }
            // Spectrum rising from the bottom edge: bass in the middle, treble to both sides.
            let n = BANDS * 2;
            let w = (card.width() - 24.0) / n as f32;
            for i in 0..n {
                let band = if i < BANDS { BANDS - 1 - i } else { i - BANDS };
                let v = spec[band];
                let h = 3.0 + 46.0 * v + 14.0 * pulse * v;
                let x = card.left() + 12.0 + i as f32 * w;
                let bar = Rect::from_min_max(pos2(x + 1.0, card.bottom() - h), pos2(x + w - 1.0, card.bottom()));
                clip.rect_filled(bar, w / 2.0, rgba(0.10 + 0.28 * v));
                clip.circle_filled(pos2(bar.center().x, bar.top()), 1.3, rgba(0.35 + 0.6 * v));
            }
            // The card's edge lights up with the beat.
            for (w, a) in [(10.0_f32, 0.14), (5.0, 0.28), (1.5, 0.9)] {
                p.rect_stroke(card.shrink(1.0), 16.0, egui::Stroke::new(w, rgba(a * (0.10 + 0.90 * pulse))), egui::StrokeKind::Inside);
            }
            // Flowing light along the edge: long ribbons that swell in the middle, taper to nothing at
            // both ends and ripple as they glide, like the waves inside. Each is a soft glow under a
            // bright core; the beat makes them longer and thicker.
            let edge = card.shrink(1.5);
            let (ripple, lap) = (ph_fr as f32 * std::f32::consts::TAU, self.phase.1);
            for (i, color) in [glow, other, glow].into_iter().enumerate() {
                // Two long ribbons half a lap apart, and a faint short one running the other way.
                let (start, len, width, dir) = match i {
                    0 => (lap, 0.30, 1.0, 1.0),
                    1 => (lap + 0.5, 0.26, 0.9, 1.0),
                    _ => (1.0 - lap * 1.6 + 0.2, 0.14, 0.5, -1.0),
                };
                let len = len * (1.0 + 0.35 * pulse);
                let n = 90;
                let pts: Vec<_> = (0..=n).map(|j| round_rect_point(edge, 16.0, start - dir * len * j as f32 / n as f32)).collect();
                for j in 0..n {
                    let u = (j as f32 + 0.5) / n as f32;
                    let swell = (std::f32::consts::PI * u).sin().powf(1.6);
                    let wave = 0.75 + 0.25 * (u * 9.0 - ripple * 2.0 + i as f32).sin();
                    let w = swell * wave * width * (1.0 + 0.6 * pulse);
                    let seg = [pts[j], pts[j + 1]];
                    p.line_segment(seg, egui::Stroke::new(14.0 * w, silk(color, 0.16 * swell)));
                    p.line_segment(seg, egui::Stroke::new(5.5 * w, silk(color, 0.50 * swell)));
                    p.line_segment(seg, egui::Stroke::new(0.6 + 2.0 * w, Color32::from_white_alpha((245.0 * swell) as u8)));
                }
            }
        }

        // Round cover: halo and size follow the beat.
        let d = 124.0_f32.min(full.height() - 12.0);
        let c = pos2(full.left() + d / 2.0 + 38.0, full.center().y);
        let s = if playing { 1.0 + 0.16 * pulse + 0.05 * beat + 0.008 * (t * 2.2).sin() as f32 } else { 0.96 };
        for (k, a) in [(1.32_f32, 0.10), (1.18, 0.16), (1.07, 0.24)] {
            p.circle_filled(c, d / 2.0 * s * (k + 0.10 * pulse), rgba(a * (0.6 + 0.3 * beat + 0.9 * pulse)));
        }
        let art = Rect::from_center_size(c, Vec2::splat(d * s));
        // Sound ring: the real spectrum around the cover, mirrored (bass on top, treble below), and a
        // shock wave that leaves the cover on every beat.
        if playing && fx {
            let r0 = d * s / 2.0 + 8.0;
            if pulse > 0.05 {
                clip.circle_stroke(c, r0 + 34.0 * (1.0 - pulse), egui::Stroke::new(1.0 + 4.0 * pulse, rgba(0.85 * pulse)));
            }
            for (i, v) in spec.iter().enumerate() {
                let a = std::f32::consts::PI * (i as f32 + 0.5) / BANDS as f32;
                let mix = |ch: u8| (ch as f32 + (255.0 - ch as f32) * v * 0.7) as u8;
                let col = Color32::from_rgb(mix(glow.r()), mix(glow.g()), mix(glow.b())).gamma_multiply(0.45 + 0.55 * v);
                for side in [-1.0_f32, 1.0] {
                    let dir = Vec2::new(side * a.sin(), -a.cos());
                    let (from, to) = (c + dir * r0, c + dir * (r0 + 2.0 + 19.0 * v + 7.0 * pulse));
                    clip.line_segment([from, to], egui::Stroke::new(2.4_f32, col));
                    clip.circle_filled(to, 1.2, col);
                }
            }
        }
        p.add(egui::epaint::Shadow { offset: [0, 6], blur: 20, spread: 0, color: Color32::from_black_alpha(120) }.as_shape(art, d / 2.0));
        self.paint_disc(&p, art, theme, if playing && fx { self.spin } else { 0.0 });
        // Progress ring around the cover.
        if self.snap.duration_ms > 0 {
            let frac = (self.position_ms() as f32 / self.snap.duration_ms as f32).clamp(0.0, 1.0);
            let r = d * s / 2.0 + 4.0;
            p.circle_stroke(c, r, egui::Stroke::new(2.0_f32, theme.fg.gamma_multiply(0.12)));
            let n = (64.0 * frac).ceil() as usize;
            if n > 0 {
                let pts: Vec<_> = (0..=n).map(|i| {
                    let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * frac * i as f32 / n as f32;
                    c + Vec2::angled(a) * r
                }).collect();
                p.add(egui::Shape::line(pts, egui::Stroke::new(2.5_f32, glow)));
            }
        }

        // Past the longest ring bar, and fixed: the text must not move with the beat.
        let x = c.x + d / 2.0 + 48.0;
        let w = full.right() - x - 8.0;
        let (title, artist) = (self.snap.title.as_str(), self.snap.artist.as_str());
        // The title leaves room for the lyrics and detach / dock buttons in the top right corner.
        let top = full.center().y - 84.0;
        marquee(ui, &p, pos2(x, top), title, 17.0, theme.fg, w - 58.0, self.snap.playing);
        marquee(ui, &p, pos2(x, top + 28.0), artist, 12.5, theme.fg.gamma_multiply(0.8), w, self.snap.playing);
        equalizer(&p, Rect::from_min_size(pos2(x, top + 54.0), Vec2::new(14.0, 10.0)), 4, playing, glow, t);
        let source = if self.lyrics && self.words.none() { format!("{}  ·  {}", self.snap.app, self.words.tip(true)) } else { self.snap.app.clone() };
        p.galley(pos2(x + 20.0, top + 52.0), one_line(ui, &source, 10.5, theme.fg.gamma_multiply(0.55), w - 20.0), theme.fg);

        // Progress: a glowing knob riding a thin bar, only when the session has a timeline.
        let y = top + 90.0;
        if self.snap.duration_ms > 0 {
            let dur = self.snap.duration_ms;
            let bar = Rect::from_min_max(pos2(x, y - 1.5), pos2(full.right() - 12.0, y + 1.5));
            // Click or drag along the bar to seek (the knob follows; the jump is sent on release).
            let hit = ui.interact(bar.expand2(Vec2::new(4.0, 9.0)), ui.id().with("media-seek"), Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let at = hit.interact_pointer_pos().map(|q| ((q.x - bar.left()) / bar.width()).clamp(0.0, 1.0));
            if hit.is_pointer_button_down_on() || hit.dragged() {
                self.seek_drag = at.or(self.seek_drag);
            }
            if hit.clicked() || hit.drag_stopped() {
                if let Some(f) = at.or(self.seek_drag) {
                    self.send(Cmd::Seek((f as f64 * dur as f64) as i64));
                }
                self.seek_drag = None;
            } else if !(hit.is_pointer_button_down_on() || hit.dragged()) {
                // Released elsewhere / popup closed mid-drag: never keep a stale knob.
                self.seek_drag = None;
            }
            let frac = self.seek_drag.unwrap_or((self.position_ms() as f32 / dur as f32).clamp(0.0, 1.0));
            let pos = (frac as f64 * dur as f64) as i64;
            let grow = ui.ctx().animate_bool_with_time(hit.id.with("h"), hit.hovered() || self.seek_drag.is_some(), 0.12);
            // A waveform (its shape comes from the title, so each track has its own): played bars
            // glow, those at the playhead jump with the beat.
            let n = (bar.width() / 4.5) as usize;
            let seed = self.snap.title.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
            let step = bar.width() / n as f32;
            for i in 0..n {
                let u = (i as f32 + 0.5) / n as f32;
                let noise = (seed.wrapping_add(i as u32).wrapping_mul(2_654_435_761) >> 24) as f32 / 255.0;
                let near = (1.0 - (u - frac).abs() * 14.0).max(0.0);
                let half = 1.5 + (6.0 * noise + 1.0) * (1.0 + 0.25 * grow) + 6.0 * near * pulse;
                let col = if u <= frac { glow } else { theme.fg.gamma_multiply(0.22) };
                let x = bar.left() + step * i as f32;
                p.rect_filled(Rect::from_min_max(pos2(x, y - half), pos2(x + step - 1.8, y + half)), 1.5, col);
            }
            let kx = bar.left() + bar.width() * frac;
            p.circle_filled(pos2(kx, y), 6.0 + 4.0 * pulse + 2.0 * grow, rgba(0.35));
            p.circle_filled(pos2(kx, y), 3.5 + 1.5 * grow, Color32::WHITE);
            let font = FontId::proportional(10.0);
            let dim = theme.fg.gamma_multiply(0.7);
            p.text(pos2(x, y + 11.0), Align2::LEFT_TOP, fmt_time(pos), font.clone(), dim);
            p.text(pos2(bar.right(), y + 11.0), Align2::RIGHT_TOP, fmt_time(self.snap.duration_ms), font, dim);
        } else {
            // The timeline vanished mid-drag (track change): drop it, or the next track shows it.
            self.seek_drag = None;
        }

        // Transport: shuffle, previous, play, next, repeat. Hover grows them; play pulses.
        // Room under it for the vote pill: the pair rises together when the card is short.
        let cy = (y + 44.0).min(full.bottom() - 64.0);
        let cx = x + w / 2.0;
        let gap = (w / 5.0).min(48.0);
        let cmds = [Cmd::Shuffle, Cmd::Previous, Cmd::PlayPause, Cmd::Next, Cmd::Repeat];
        for (i, cmd) in cmds.into_iter().enumerate() {
            let big = matches!(cmd, Cmd::PlayPause);
            let b = Rect::from_center_size(pos2(cx + (i as f32 - 2.0) * gap, cy), Vec2::splat(if big { 42.0 } else { 30.0 }));
            let r = ui.interact(b, ui.id().with(("media-btn", i)), Sense::click());
            let hover = ui.ctx().animate_bool_with_time(r.id.with("h"), r.hovered(), 0.12);
            let press = if r.is_pointer_button_down_on() { 0.9 } else { 1.0 };
            let on = match cmd {
                Cmd::Shuffle => self.snap.shuffle == Some(true),
                Cmd::Repeat => self.snap.repeat.is_some_and(|m| m > 0),
                _ => false,
            };
            let col = if on { glow } else { theme.fg };
            match cmd {
                Cmd::PlayPause => {
                    if playing {
                        let k = (t * 1.6).fract() as f32;
                        p.circle_stroke(b.center(), 20.0 + 10.0 * k + 6.0 * pulse, egui::Stroke::new(2.0_f32, rgba(0.45 * (1.0 - k))));
                    }
                    let rad = (20.0 + 2.0 * hover + 2.5 * pulse) * press;
                    p.circle_filled(b.center(), rad, Color32::WHITE);
                    play_icon(&p, b.center(), 8.0 * press, playing, Color32::from_rgb(20, 20, 26));
                }
                _ => {
                    if hover > 0.0 {
                        p.circle_filled(b.center(), 15.0 * hover * press, theme.fg.gamma_multiply(0.12));
                    }
                    let sz = 6.0 * (1.0 + 0.12 * hover) * press;
                    match cmd {
                        Cmd::Shuffle => shuffle_icon(&p, b.center(), sz, col),
                        Cmd::Repeat => repeat_icon(&p, b.center(), sz, col, self.snap.repeat == Some(1)),
                        _ => skip_icon(&p, b.center(), sz, matches!(cmd, Cmd::Next), col),
                    }
                    if on {
                        p.circle_filled(b.center() + Vec2::new(0.0, 12.0), 1.6, glow);
                    }
                }
            }
            let usable = match cmd {
                Cmd::Shuffle => self.snap.shuffle.is_some(),
                Cmd::Repeat => self.snap.repeat.is_some(),
                _ => true,
            };
            if usable && r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.send(cmd);
            }
        }

        // Dislike / like under the play button: one glass pill split in two, the thumbs drawn palm to
        // palm, the chosen half lit. YouTube Music's own state shows (read off its page every ~2 s
        // while this card is open); a click presses its button there, and clicking the lit half undoes it.
        let title = self.snap.title.clone();
        if self.ytm_asked.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.ytm_asked = Some(Instant::now());
            let out = self.ytm_vote.clone();
            std::thread::spawn(move || *out.lock().unwrap() = ytm_vote());
        }
        let theirs = *self.ytm_vote.lock().unwrap();
        if self.voted.as_ref().is_some_and(|v| !vote_pending(v, &title, theirs)) {
            self.voted = None;
        }
        let vote = match theirs {
            Some(v) if self.voted.is_none() => v,
            _ => self.votes.get(&title).copied().unwrap_or(0),
        };
        let pill = Rect::from_center_size(pos2(cx, cy + 42.0), Vec2::new(112.0, 32.0));
        p.rect_filled(pill, 16.0, theme.fg.gamma_multiply(0.08));
        p.rect_stroke(pill, 16.0, egui::Stroke::new(1.0_f32, theme.fg.gamma_multiply(0.18)), egui::StrokeKind::Inside);
        p.line_segment([pos2(cx, pill.top() + 8.0), pos2(cx, pill.bottom() - 8.0)], egui::Stroke::new(1.0_f32, theme.fg.gamma_multiply(0.2)));
        for (i, v) in [-1i8, 1].into_iter().enumerate() {
            let half = if i == 0 { Rect::from_min_max(pill.min, pos2(cx, pill.bottom())) } else { Rect::from_min_max(pos2(cx, pill.top()), pill.max) };
            let r = ui.interact(half, ui.id().with(("media-vote", i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let hover = ui.ctx().animate_bool_with_time(r.id.with("h"), r.hovered(), 0.12);
            let lit = ui.ctx().animate_bool_with_time(r.id.with("on"), vote == v, 0.2);
            let press = if r.is_pointer_button_down_on() { 0.88 } else { 1.0 };
            let round = if i == 0 { egui::CornerRadius { nw: 16, sw: 16, ne: 0, se: 0 } } else { egui::CornerRadius { nw: 0, sw: 0, ne: 16, se: 16 } };
            if lit > 0.0 {
                p.rect_filled(half.shrink(1.0), round, glow.gamma_multiply(0.35 * lit));
            }
            if hover > 0.0 {
                p.rect_filled(half.shrink(1.0), round, theme.fg.gamma_multiply(0.08 * hover));
            }
            let col = if vote == v { Color32::WHITE } else { theme.fg.gamma_multiply(0.85) };
            // Fingers toward the middle: the left (dislike) hand faces right, the right one left.
            thumb_icon(&p, half.center(), (8.0 + 0.8 * hover + 0.8 * lit) * press, v > 0, i == 1, vote == v, col);
            if r.clicked() && !title.is_empty() {
                self.votes.insert(title.clone(), if vote == v { 0 } else { v });
                self.voted = Some((title.clone(), theirs, Instant::now()));
                ytm_press(v);
            }
        }

        // Lyrics button, left of the detach / dock one: three lines of text, the middle one sung.
        let c = pos2(full.right() - 38.0, full.top() + 11.0);
        let r = ui.interact(Rect::from_center_size(c, Vec2::splat(22.0)), ui.id().with("media-lyrics"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let ready = self.lyrics && self.words.ready();
        p.circle_filled(c, 11.0, if ready { glow.gamma_multiply(0.45) } else { theme.card.gamma_multiply(if r.hovered() { 2.2 } else { 1.0 }) });
        for (dy, w, a) in [(-4.0_f32, 3.5_f32, 0.6), (0.0, 5.5, 1.0), (4.0, 3.5, 0.6)] {
            let a = if self.lyrics { a } else { 0.4 };
            p.line_segment([c + Vec2::new(-w, dy), c + Vec2::new(w, dy)], egui::Stroke::new(1.6_f32, theme.fg.gamma_multiply(a)));
        }
        if r.on_hover_text(self.words.tip(self.lyrics)).clicked() {
            self.lyrics = !self.lyrics;
        }
        if whole.height() > full.height() {
            let r = Rect::from_min_max(pos2(whole.left() + 6.0, full.bottom() + 8.0), pos2(whole.right() - 6.0, whole.bottom() - 6.0));
            p.rect_filled(r, 14.0, Color32::from_black_alpha(70));
            let pos = self.position_ms();
            if let Some(ms) = self.words.show(ui, r, pos, self.snap.duration_ms, playing, glow, dt) {
                self.send(Cmd::Seek(ms));
            }
        }
    }
    /// The cover as a disc turned by `rot` radians (a textured fan; a rect cannot rotate).
    fn paint_disc(&self, p: &egui::Painter, r: Rect, theme: Theme, rot: f32) {
        let Some(t) = &self.tex else { return self.paint_art(p, r, theme, r.width() / 2.0) };
        let (c, rad) = (r.center(), r.width() / 2.0);
        let mut mesh = egui::Mesh::with_texture(t.id());
        mesh.vertices.push(egui::epaint::Vertex { pos: c, uv: pos2(0.5, 0.5), color: Color32::WHITE });
        let n = 64u32;
        for i in 0..=n {
            let a = std::f32::consts::TAU * i as f32 / n as f32;
            let uv = Vec2::angled(a - rot) * 0.5;
            mesh.vertices.push(egui::epaint::Vertex { pos: c + Vec2::angled(a) * rad, uv: pos2(0.5 + uv.x, 0.5 + uv.y), color: Color32::WHITE });
        }
        for i in 1..=n {
            mesh.add_triangle(0, i, i + 1);
        }
        p.add(egui::Shape::mesh(mesh));
        // A record's spindle and sheen.
        p.circle_stroke(c, rad - 0.5, egui::Stroke::new(1.0_f32, Color32::from_white_alpha(40)));
        p.circle_filled(c, rad * 0.07, Color32::from_black_alpha(140));
        p.circle_stroke(c, rad * 0.07, egui::Stroke::new(1.0_f32, Color32::from_white_alpha(60)));
    }

    fn paint_art(&self, p: &egui::Painter, r: Rect, theme: Theme, radius: f32) {
        match &self.tex {
            Some(t) => {
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                p.add(egui::epaint::RectShape::filled(r, radius, Color32::WHITE).with_texture(t.id(), uv));
            }
            None => {
                p.rect_filled(r, radius, theme.card);
                p.text(r.center(), Align2::CENTER_CENTER, "♪", FontId::proportional(r.height() * 0.5), theme.fg.gamma_multiply(0.6));
            }
        }
    }
}

/// Compact dock tile while nothing plays: note icon and a label, no transport buttons.
/// Nothing plays: just a note.
fn empty_tile(ui: &mut egui::Ui, theme: Theme, wide: bool) -> egui::Response {
    let k = crate::icons::tile_k();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(if wide { 220.0 } else { 40.0 } * k, crate::icons::tile_h()), Sense::click());
    let fill = if resp.hovered() { theme.card.gamma_multiply(1.8) } else { theme.card };
    let p = ui.painter();
    p.rect_filled(rect, 8, fill);
    note_icon(p, rect.center() + Vec2::new(-2.0, 1.5), theme.fg.gamma_multiply(0.7));
    resp
}

/// Painted music note.
fn note_icon(p: &egui::Painter, c: egui::Pos2, color: Color32) {
    let s = egui::Stroke::new(1.6_f32, color);
    p.circle_filled(c + Vec2::new(-3.5, 5.0), 3.0, color);
    p.circle_filled(c + Vec2::new(5.0, 3.0), 3.0, color);
    p.line_segment([c + Vec2::new(-0.8, 5.0), c + Vec2::new(-0.8, -7.0)], s);
    p.line_segment([c + Vec2::new(7.7, 3.0), c + Vec2::new(7.7, -9.0)], s);
    p.line_segment([c + Vec2::new(-0.8, -7.0), c + Vec2::new(7.7, -9.0)], egui::Stroke::new(2.4_f32, color));
}

/// Paints one elided line of text with its left edge centred on `at`; true when it was cut.
pub(crate) fn text_left(ui: &egui::Ui, p: &egui::Painter, at: egui::Pos2, text: &str, size: f32, color: Color32, width: f32) -> bool {
    let g = one_line(ui, text, size, color, width);
    let cut = g.elided;
    p.galley(pos2(at.x, at.y - g.size().y / 2.0), g, color);
    cut
}

/// Single-line galley truncated with "…".
pub(crate) fn one_line(ui: &egui::Ui, text: &str, size: f32, color: Color32, width: f32) -> Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(text.to_owned(), TextFormat::simple(FontId::proportional(size), color));
    job.wrap.max_width = width.max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    ui.fonts(|f| f.layout_job(job))
}

/// How far a too long line has scrolled `t` seconds after it appeared: it rests, runs one full
/// `lap` to the left, rests again.
fn marquee_at(t: f32, lap: f32) -> f32 {
    const REST: f32 = 2.5;
    const SPEED: f32 = 32.0;
    ((t % (REST + lap / SPEED)) - REST).max(0.0) * SPEED
}

/// One line of text from `at`; longer than `width` it scrolls by while `run`, else it ends in "…".
fn marquee(ui: &egui::Ui, p: &egui::Painter, at: egui::Pos2, text: &str, size: f32, color: Color32, width: f32, run: bool) {
    let cut = one_line(ui, text, size, color, width);
    if !cut.elided || !run {
        p.galley(at, cut, color);
        return;
    }
    let g = one_line(ui, text, size, color, f32::INFINITY);
    let now = ui.input(|i| i.time);
    // A new text starts from its beginning.
    let id = egui::Id::new(("marquee", ui.layer_id(), at.y as i32));
    let since = ui.data_mut(|d| {
        let e = d.get_temp_mut_or_insert_with(id, || (text.to_owned(), now));
        if e.0 != text {
            *e = (text.to_owned(), now);
        }
        e.1
    });
    let lap = g.size().x + 36.0;
    let x = marquee_at((now - since) as f32, lap);
    let clip = Rect::from_min_size(at, Vec2::new(width, g.size().y)).intersect(p.clip_rect());
    let p = p.with_clip_rect(clip);
    p.galley(pos2(at.x - x, at.y), g.clone(), color);
    p.galley(pos2(at.x - x + lap, at.y), g, color);
    if !crate::game_paused() && !crate::FS_HIDDEN.load(std::sync::atomic::Ordering::Relaxed) {
        ui.ctx().request_repaint_after(Duration::from_millis(if x > 0.0 { 31 } else { 100 }));
    }
}

/// Play triangle, or pause bars when `playing`.
fn play_icon(p: &egui::Painter, c: egui::Pos2, s: f32, playing: bool, color: Color32) {
    if playing {
        for dx in [-s * 0.45, s * 0.45] {
            p.rect_filled(Rect::from_center_size(c + Vec2::new(dx, 0.0), Vec2::new(s * 0.5, s * 1.8)), 1, color);
        }
    } else {
        let pts = vec![c + Vec2::new(-s * 0.6, -s), c + Vec2::new(-s * 0.6, s), c + Vec2::new(s * 0.9, 0.0)];
        p.add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
    }
}

/// Triangle plus bar: next (pointing right) or previous.
fn skip_icon(p: &egui::Painter, c: egui::Pos2, s: f32, next: bool, color: Color32) {
    let d = if next { 1.0 } else { -1.0 };
    let pts = vec![c + Vec2::new(-s * 0.8 * d, -s), c + Vec2::new(-s * 0.8 * d, s), c + Vec2::new(s * 0.6 * d, 0.0)];
    p.add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
    p.rect_filled(Rect::from_center_size(c + Vec2::new(s * 0.85 * d, 0.0), Vec2::new(s * 0.35, s * 2.0)), 0, color);
}

/// "m:ss", or "h:mm:ss" from one hour.
fn fmt_time(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

// ------------------------------------------------------------------ worker (WinRT)

/// `op.get()` with a 2 s deadline: a frozen player (a hung browser) never completes its
/// operation and would hang the worker forever. Polls the status (0 = Started), then cancels;
/// `GetResults` then fails. A macro: `IAsyncOperation` lives in a crate this one cannot name.
macro_rules! wait {
    ($op:expr) => {{
        let op = $op;
        let end = Instant::now() + Duration::from_secs(2);
        while op.Status().is_ok_and(|s| s.0 == 0) {
            if Instant::now() > end {
                let _ = op.Cancel();
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        op.GetResults()
    }};
}

fn worker(shared: Arc<Mutex<Snap>>, rx: Receiver<Cmd>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut manager: Option<Manager> = None;
    // (track key, re-read cover until)
    let mut track: (String, Instant) = (String::new(), Instant::now());
    loop {
        if manager.is_none() {
            manager = Manager::RequestAsync().and_then(|op| wait!(op)).ok();
        }
        let cmd = match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let session = match manager.as_ref().map(choose_session) {
            // The manager went stale (e.g. its server restarted): fetch it again next round.
            Some(Err(_)) => {
                manager = None;
                None
            }
            Some(Ok(s)) => s,
            None => None,
        };
        if let (Some(cmd), Some(s)) = (cmd, &session) {
            let _ = match cmd {
                Cmd::PlayPause => s.TryTogglePlayPauseAsync(),
                Cmd::Seek(ms) => {
                    let start = s.GetTimelineProperties().and_then(|t| t.StartTime()).map(|t| t.Duration).unwrap_or(0);
                    s.TryChangePlaybackPositionAsync(start + ms * 10_000)
                }
                Cmd::Next => s.TrySkipNextAsync(),
                Cmd::Previous => s.TrySkipPreviousAsync(),
                Cmd::Shuffle => {
                    let on = s.GetPlaybackInfo().and_then(|i| i.IsShuffleActive()).and_then(|v| v.Value()).unwrap_or(false);
                    s.TryChangeShuffleActiveAsync(!on)
                }
                Cmd::Repeat => {
                    use windows::Media::MediaPlaybackAutoRepeatMode as M;
                    let m = s.GetPlaybackInfo().and_then(|i| i.AutoRepeatMode()).and_then(|v| v.Value()).unwrap_or(M::None);
                    // Off, then the list, then the track (as most players cycle).
                    let next = if m == M::None { M::List } else if m == M::List { M::Track } else { M::None };
                    s.TryChangeAutoRepeatModeAsync(next)
                }
            }
            .and_then(|op| wait!(op));
            std::thread::sleep(Duration::from_millis(150)); // let the player update its state
        }

        let mut snap = read_snap(session.as_ref());
        let prev = shared.lock().unwrap().clone();
        let key = format!("{}|{}|{}", snap.app, snap.title, snap.artist);
        let now = Instant::now();
        let new_track = key != track.0;
        if new_track {
            track = (key, now + COVER_REFRESH);
        }
        snap.art = if new_track || !snap.has_session { None } else { prev.art.clone() };
        if snap.has_session && (snap.art.is_none() || now < track.1) {
            // Only a cover read replaces the one shown: a failed re-read (None) would flicker it
            // away and re-upload the textures.
            if let Some(fresh) = session.as_ref().and_then(read_art) {
                if snap.art.as_ref().is_none_or(|a| a.pixels != fresh.pixels) {
                    snap.art = Some(Arc::new(fresh));
                }
            }
        }
        let art_changed = snap.art.as_ref().map(Arc::as_ptr) != prev.art.as_ref().map(Arc::as_ptr);
        snap.art_gen = prev.art_gen + art_changed as u64;
        *shared.lock().unwrap() = snap;
    }
}

fn is_playing(s: &Session) -> bool {
    s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()).is_ok_and(|st| st == Status::Playing)
}

/// A playing session wins over Windows' "current" one (often a paused background tab). Err when
/// the manager itself fails, so the worker drops it.
fn choose_session(m: &Manager) -> windows::core::Result<Option<Session>> {
    let mut all = Vec::new();
    let list = m.GetSessions()?;
    for i in 0..list.Size().unwrap_or(0) {
        all.extend(list.GetAt(i).ok());
    }
    Ok(all.iter().find(|s| is_playing(s)).cloned().or_else(|| m.GetCurrentSession().ok()).or_else(|| all.into_iter().next()))
}

fn read_snap(session: Option<&Session>) -> Snap {
    let Some(s) = session else { return Snap::default() };
    let mut snap = Snap { has_session: true, playing: is_playing(s), at: Some(Instant::now()), ..Default::default() };
    if let Ok(info) = s.GetPlaybackInfo() {
        let ctl = info.Controls().ok();
        if ctl.as_ref().is_some_and(|c| c.IsShuffleEnabled().unwrap_or(false)) {
            snap.shuffle = Some(info.IsShuffleActive().and_then(|v| v.Value()).unwrap_or(false));
        }
        if ctl.as_ref().is_some_and(|c| c.IsRepeatEnabled().unwrap_or(false)) {
            use windows::Media::MediaPlaybackAutoRepeatMode as M;
            let m = info.AutoRepeatMode().and_then(|v| v.Value()).unwrap_or(M::None);
            snap.repeat = Some(if m == M::Track { 1 } else if m == M::List { 2 } else { 0 });
        }
    }
    snap.app = s.SourceAppUserModelId().map(|a| app_name(&a.to_string())).unwrap_or_default();
    if let Ok(props) = s.TryGetMediaPropertiesAsync().and_then(|op| wait!(op)) {
        snap.title = props.Title().map(|t| t.to_string()).unwrap_or_default();
        snap.artist = props.Artist().map(|t| t.to_string()).unwrap_or_default();
    }
    if let Ok(tl) = s.GetTimelineProperties() {
        let start = tl.StartTime().map(|t| t.Duration).unwrap_or(0);
        let end = tl.EndTime().map(|t| t.Duration).unwrap_or(0);
        let pos = tl.Position().map(|t| t.Duration).unwrap_or(0);
        snap.duration_ms = ((end - start) / 10_000).max(0);
        snap.position_ms = (pos - start) / 10_000;
        // Stamp the position now, not before the (up to 2 s) properties wait: the UI extrapolates
        // from `at`, so an early stamp would count that wait twice.
        snap.at = Some(Instant::now());
        // Many players only stamp the position when it changes: extrapolate to now.
        if snap.playing {
            if let Ok(updated) = tl.LastUpdatedTime() {
                let ft = unsafe { GetSystemTimeAsFileTime() };
                let now = (ft.dwHighDateTime as i64) << 32 | ft.dwLowDateTime as i64;
                if updated.UniversalTime > 0 && now > updated.UniversalTime {
                    snap.position_ms += (now - updated.UniversalTime) / 10_000;
                }
            }
        }
        snap.position_ms = snap.position_ms.clamp(0, snap.duration_ms);
    }
    snap
}

/// "Spotify.exe" -> "Spotify", "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic" -> "ZuneMusic".
fn app_name(aumid: &str) -> String {
    let s = aumid.rsplit('!').next().unwrap_or(aumid);
    let s = s.strip_suffix(".exe").or_else(|| s.strip_suffix(".EXE")).unwrap_or(s);
    let s = s.rsplit(['.', '\\']).next().unwrap_or(s);
    // Firefox's id is only its 16-hex-digit install hash; a few others read better renamed.
    if s.len() == 16 && s.chars().all(|c| c.is_ascii_hexdigit()) {
        return "Firefox".into();
    }
    match s.to_lowercase().as_str() {
        "zunemusic" => "Media Player".into(),
        "msedge" => "Edge".into(),
        "chrome" => "Chrome".into(),
        _ => s.to_string(),
    }
}

/// Album art decoded by WIC (Windows.Graphics.Imaging) to RGBA, scaled to fit ART_PX.
fn read_art(s: &Session) -> Option<ColorImage> {
    let props = wait!(s.TryGetMediaPropertiesAsync().ok()?).ok()?;
    let stream = wait!(props.Thumbnail().ok()?.OpenReadAsync().ok()?).ok()?;
    decode(&stream.cast().ok()?, ART_PX)
}

/// The vivid colour of an image file's bytes (the wallpaper). Slow: off the UI thread.
pub fn vivid_of_file(bytes: &[u8]) -> Option<Color32> {
    // Averaged down first: a few odd pixels are not the picture's colour.
    vivid(&shrink(&picture(bytes, ART_PX)?, 48))
}

/// An image file's bytes decoded to fit `px`. Slow: off the UI thread.
pub fn picture(bytes: &[u8], px: u32) -> Option<ColorImage> {
    use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mem = InMemoryRandomAccessStream::new().ok()?;
    let w = DataWriter::CreateDataWriter(&mem).ok()?;
    w.WriteBytes(bytes).ok()?;
    wait!(w.StoreAsync().ok()?).ok()?;
    mem.Seek(0).ok()?;
    decode(&mem.cast().ok()?, px)
}

fn decode(stream: &windows::Storage::Streams::IRandomAccessStream, max: u32) -> Option<ColorImage> {
    let dec = wait!(BitmapDecoder::CreateAsync(stream).ok()?).ok()?;
    let (w, h) = (dec.PixelWidth().ok()?, dec.PixelHeight().ok()?);
    if w == 0 || h == 0 {
        return None;
    }
    let k = (max as f32 / w.max(h) as f32).min(1.0);
    let (tw, th) = (((w as f32 * k) as u32).max(1), ((h as f32 * k) as u32).max(1));
    let tr = BitmapTransform::new().ok()?;
    tr.SetScaledWidth(tw).ok()?;
    tr.SetScaledHeight(th).ok()?;
    tr.SetInterpolationMode(BitmapInterpolationMode::Fant).ok()?;
    let op = dec
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Rgba8,
            BitmapAlphaMode::Straight,
            &tr,
            ExifOrientationMode::IgnoreExifOrientation,
            ColorManagementMode::DoNotColorManage,
        )
        .ok()?;
    let px = wait!(op).ok()?.DetachPixelData().ok()?;
    (px.len() == (tw * th * 4) as usize).then(|| ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &px))
}

#[cfg(test)]
impl Media {
    /// A made-up song playing, with its lyrics and beats, whatever this PC plays.
    pub fn sample() -> Media {
        FILM.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut m = Media::new();
        m.shared = Default::default();
        let art = Some(Arc::new(ColorImage::new([64, 64], (0..4096).map(|i| Color32::from_rgb(230, (i / 64 * 3) as u8, 60 + (i % 64) as u8 * 2)).collect())));
        *m.shared.lock().unwrap() = Snap { has_session: true, playing: true, title: "Sample song".into(), artist: "Sample artist".into(), app: "Firefox".into(), duration_ms: 40_000, position_ms: 14_000, at: Some(Instant::now()), art_gen: 1, art, ..Default::default() };
        m.words = crate::lyrics::View::sample("Sample song", "Sample artist", true);
        m.fx = true;
        m.ytm_asked = Some(Instant::now() + Duration::from_secs(60));
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_format() {
        assert_eq!(fmt_time(0), "0:00");
        assert_eq!(fmt_time(65_400), "1:05");
        assert_eq!(fmt_time(3_725_000), "1:02:05");
        assert_eq!(fmt_time(-5), "0:00");
    }

    #[test]
    fn tiny_cover_shrinks_without_black_cells() {
        let img = ColorImage::filled([2, 3], Color32::WHITE);
        assert!(shrink(&img, 6).pixels.iter().all(|&p| p == Color32::WHITE));
    }

    /// Live: prints YouTube Music's like state (needs it open).
    #[test]
    fn a_long_title_rests_runs_a_lap_and_rests_again() {
        assert_eq!((marquee_at(0.0, 320.0), marquee_at(2.4, 320.0)), (0.0, 0.0));
        assert!((marquee_at(3.5, 320.0) - 32.0).abs() < 0.01 && marquee_at(12.4, 320.0) < 320.0);
        assert_eq!(marquee_at(13.0, 320.0), 0.0);
    }

    #[test]
    #[ignore]
    fn live_ytm_vote() {
        let t = Instant::now();
        println!("ytm_vote = {:?} in {:?}", ytm_vote(), t.elapsed());
    }

    #[test]
    fn own_vote_shows_until_the_page_moves() {
        let v = ("a".to_string(), Some(0), Instant::now());
        assert!(vote_pending(&v, "a", Some(0))); // the page has not caught up
        assert!(!vote_pending(&v, "a", Some(1))); // it has
        assert!(!vote_pending(&v, "b", Some(0))); // next track
    }

    /// Against a stand-in page (two aria-pressed buttons, title "LGW vote test <dislike>,<like>") open in a browser,
    /// never the real YouTube Music: the press works and the page stays where it is.
    #[test]
    #[ignore]
    fn live_press_vote() {
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetForegroundWindow, GetWindowTextW, IsIconic};
        let mut h = Default::default();
        let page = loop {
            h = unsafe { FindWindowExW(None, Some(h), None, None) }.expect("open the test page first");
            let mut buf = [0u16; 128];
            let n = unsafe { GetWindowTextW(h, &mut buf) } as usize;
            if String::from_utf16_lossy(&buf[..n]).starts_with("LGW vote test") {
                break h;
            }
        };
        // The browser builds its accessibility tree on the first question.
        let t = Instant::now();
        while vote_in(page).is_none() && t.elapsed() < Duration::from_secs(8) {
            std::thread::sleep(Duration::from_millis(250));
        }
        println!("right after {:?}", t.elapsed());
        let front = unsafe { GetForegroundWindow() };
        let min = unsafe { IsIconic(page) }.as_bool();
        println!("minimised: {min}, in front: {}, before: {:?}", front == page, vote_in(page));
        for (press, want) in [(1, "false,true"), (-1, "true,false"), (-1, "false,false")] {
            assert!(press_vote(page, press));
            std::thread::sleep(Duration::from_millis(1500));
            // The page writes its state in its title; what UI Automation says lags while minimised.
            let mut buf = [0u16; 128];
            let n = unsafe { GetWindowTextW(page, &mut buf) } as usize;
            let title = String::from_utf16_lossy(&buf[..n]);
            println!("pressed {press}: {title:?}, UI Automation {:?}", vote_in(page));
            assert!(title.contains(want));
        }
        // (Another app may take the front meanwhile; the page must not, nor leave its minimised state.)
        assert!(front == page || unsafe { GetForegroundWindow() } != page);
        assert_eq!(min, unsafe { IsIconic(page) }.as_bool());
    }

    /// Draws the music card (not) voted, small and long texts, to `target/shots/*.png`:
    /// `cargo test shots -- --ignored`, then look at them.
    #[test]
    #[ignore]
    fn shots_media() {
        for (name, vote, title) in [("media-liked", 1, "pyro (TikTok Version & Bass Boosted)"), ("media-none", 0, "Kısa"), ("media-disliked", -1, "İğne deliği")] {
            let mut m = Media::new();
            m.shared = Default::default();
            m.snap = Snap { has_session: true, title: title.into(), artist: "waypoint on noclip ve residue on zero".into(), app: "Firefox".into(), duration_ms: 123_000, position_ms: 19_000, shuffle: Some(true), repeat: Some(1), ..Default::default() };
            m.fx = true;
            m.votes.insert(title.into(), vote);
            // Asked just now, not: never reads the real page.
            m.ytm_asked = Some(Instant::now() + Duration::from_secs(60));
            m.lyrics = false;
            crate::popup::shot(name, Vec2::new(520.0, 264.0), move |ui, th| m.popup(ui, th));
        }
    }

    #[test]
    #[ignore = "writes PNGs"]
    fn shots_lyrics() {
        for (name, pos, synced, cover) in [("lyrics", 17_300, true, true), ("lyrics-wrap", 22_600, true, false), ("lyrics-plain", 19_000, false, true)] {
            let mut m = Media::new();
            m.shared = Default::default();
            // A made-up cover: a warm gradient.
            let art = cover.then(|| Arc::new(ColorImage::new([64, 64], (0..4096).map(|i| Color32::from_rgb(230, (i / 64 * 3) as u8, 60 + (i % 64) as u8 * 2)).collect())));
            *m.shared.lock().unwrap() = Snap { has_session: true, title: "Sample song".into(), artist: "Sample artist".into(), app: "Firefox".into(), duration_ms: 40_000, position_ms: pos, art_gen: 1, art, ..Default::default() };
            m.words = crate::lyrics::View::sample("Sample song", "Sample artist", synced);
            m.ytm_asked = Some(Instant::now() + Duration::from_secs(60));
            crate::popup::shot(name, Vec2::new(520.0, 264.0 + crate::lyrics::HEIGHT), move |ui, th| {
                m.tick(ui.ctx());
                m.popup(ui, th)
            });
        }
    }

    #[test]
    #[ignore = "writes PNGs"]
    fn film_music() {
        let mut m = Media::sample();
        crate::popup::film("music", Vec2::new(520.0, 264.0 + crate::lyrics::HEIGHT), 6.0, move |ui, th, _| {
            m.tick(ui.ctx());
            m.popup(ui, th)
        });
    }

    #[test]
    fn app_names() {
        assert_eq!(app_name("Spotify.exe"), "Spotify");
        assert_eq!(app_name("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"), "Media Player");
        assert_eq!(app_name("MSEdge"), "Edge");
        assert_eq!(app_name("308046B0AF4A39CB"), "Firefox");
    }
}

/// A thumbs-up hand (the familiar 24-unit icon: cuff, palm, thumb), `s` about half its height: thumb
/// up or down, fingers to the right or (`mirror`) left. Outlined, or `filled` when chosen.
fn thumb_icon(p: &egui::Painter, c: egui::Pos2, s: f32, up: bool, mirror: bool, filled: bool, col: Color32) {
    let (fx, fy, u) = (if mirror { -1.0 } else { 1.0 }, if up { 1.0 } else { -1.0 }, s / 10.0);
    let at = |&(x, y): &(f32, f32)| c + Vec2::new(fx * (x - 12.0) * u, fy * (y - 11.0) * u);
    let pts = |v: &[(f32, f32)]| v.iter().map(at).collect::<Vec<_>>();
    // The hand's outline is concave (where the thumb meets the palm): filled as two convex halves.
    let thumb = [(7.59, 7.59), (14.17, 1.0), (15.23, 2.05), (15.6, 2.6), (15.67, 3.11), (15.64, 3.43), (14.69, 8.0), (7.0, 9.0), (7.15, 8.2)];
    let palm = [(7.0, 9.0), (14.69, 8.0), (21.0, 8.0), (22.4, 8.6), (23.0, 10.0), (23.0, 12.0), (22.86, 12.73), (19.84, 19.78), (19.1, 20.6), (18.0, 21.0), (9.0, 21.0), (7.6, 20.4), (7.0, 19.0)];
    let hand = [(14.17, 1.0), (15.23, 2.05), (15.6, 2.6), (15.67, 3.11), (15.64, 3.43), (14.69, 8.0), (21.0, 8.0), (22.4, 8.6), (23.0, 10.0), (23.0, 12.0), (22.86, 12.73), (19.84, 19.78), (19.1, 20.6), (18.0, 21.0), (9.0, 21.0), (7.6, 20.4), (7.0, 19.0), (7.0, 9.0), (7.15, 8.2), (7.59, 7.59)];
    let cuff = Rect::from_two_pos(at(&(1.0, 9.0)), at(&(5.0, 21.0)));
    let line = egui::Stroke::new(0.17 * s, col);
    if filled {
        p.add(egui::Shape::convex_polygon(pts(&thumb), col, egui::Stroke::NONE));
        p.add(egui::Shape::convex_polygon(pts(&palm), col, egui::Stroke::NONE));
        p.rect_filled(cuff, 0.12 * s, col);
    }
    // Always outlined: rounds the fill's edges and hides the seam between its halves.
    p.add(egui::Shape::closed_line(pts(&hand), line));
    p.rect_stroke(cuff.shrink(0.085 * s), 0.12 * s, line, egui::StrokeKind::Middle);
}

/// The YouTube Music window: the app, or a browser whose open tab is it.
fn ytm_window() -> Option<windows::Win32::Foundation::HWND> {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe extern "system" fn find(h: HWND, out: LPARAM) -> BOOL {
        let mut buf = [0u16; 512];
        let n = unsafe { GetWindowTextW(h, &mut buf) }.max(0) as usize;
        if unsafe { IsWindowVisible(h) }.as_bool() && String::from_utf16_lossy(&buf[..n]).contains("YouTube Music") {
            unsafe { *(out.0 as *mut HWND) = h };
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut ytm = HWND::default();
    let _ = unsafe { EnumWindows(Some(find), LPARAM(&mut ytm as *mut HWND as isize)) };
    (!ytm.is_invalid()).then_some(ytm)
}

/// Our own vote still stands in for the page's state: same track, and the page has not moved from what
/// it said when we voted. A minimised Firefox tells of the change only seconds later (12 s seen).
fn vote_pending((title, was, at): &(String, Option<i8>, Instant), now_title: &str, theirs: Option<i8>) -> bool {
    title == now_title && theirs == *was && at.elapsed() < Duration::from_secs(30)
}

/// The like (1) and dislike (-1) buttons of the page in `hwnd`, through UI Automation (Chrome, Edge,
/// Firefox expose aria-pressed as a toggle). None: UI Automation failed. Slow-ish (~70 ms).
fn vote_buttons(hwnd: windows::Win32::Foundation::HWND) -> Option<Vec<(i8, windows::Win32::UI::Accessibility::IUIAutomationTogglePattern)>> {
    use windows::core::{Interface, BSTR};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::*;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let uia: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
        // Or pressing a button brings its window forward.
        uia.SetAutoSetFocus(false).ok()?;
        let root = uia.ElementFromHandle(hwnd).ok()?;
        let button = uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_ButtonControlTypeId.0)).ok()?;
        // Its labels in English and Turkish.
        let names = ["Like", "Dislike", "Beğen", "Beğenme"];
        let mut any = uia.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(BSTR::from(names[0]))).ok()?;
        for n in &names[1..] {
            let c = uia.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(BSTR::from(*n))).ok()?;
            any = uia.CreateOrCondition(&any, &c).ok()?;
        }
        let found = root.FindAll(TreeScope_Descendants, &uia.CreateAndCondition(&button, &any).ok()?).ok()?;
        let mut out = Vec::new();
        for i in 0..found.Length().ok()? {
            let e = found.GetElement(i).ok()?;
            let down = matches!(e.CurrentName().ok()?.to_string().as_str(), "Dislike" | "Beğenme");
            if let Ok(t) = e.GetCurrentPattern(UIA_TogglePatternId).and_then(|p| p.cast()) {
                out.push((if down { -1 } else { 1 }, t));
            }
        }
        Some(out)
    }
}

/// The like state the page in `hwnd` shows: 1 like, -1 dislike, 0 none. None: no such buttons.
fn vote_in(hwnd: windows::Win32::Foundation::HWND) -> Option<i8> {
    use windows::Win32::UI::Accessibility::ToggleState_On;
    let b = vote_buttons(hwnd)?;
    let on = b.iter().find(|(_, t)| unsafe { t.CurrentToggleState() }.is_ok_and(|s| s == ToggleState_On));
    (!b.is_empty()).then(|| on.map_or(0, |(v, _)| *v))
}

/// Presses the like (1) / dislike (-1) button of the page in `hwnd` where it is, without bringing the
/// window forward. False when there is no single such button (a list of songs has one each) or it refused.
fn press_vote(hwnd: windows::Win32::Foundation::HWND, v: i8) -> bool {
    let b = vote_buttons(hwnd).unwrap_or_default();
    let mut mine = b.iter().filter(|(w, _)| *w == v);
    matches!((mine.next(), mine.next()), (Some((_, t)), None) if unsafe { t.Toggle() }.is_ok())
}

/// YouTube Music's like state for what it plays. Off the UI thread.
fn ytm_vote() -> Option<i8> {
    vote_in(ytm_window()?)
}

/// Likes (1) / dislikes (-1) in YouTube Music, or takes that back: its own button is pressed in the
/// background, the keyboard shortcut only when that is not possible.
fn ytm_press(v: i8) {
    std::thread::spawn(move || {
        let Some(ytm) = ytm_window() else { return };
        if !press_vote(ytm, v) {
            ytm_key(if v > 0 { '+' } else { '_' });
        }
    });
}

/// Types YouTube Music's shortcut `ch` ('+' like, '_' dislike) into its window (the app, or a browser
/// whose open tab is it): Windows' media controls have no rating. The window comes forward for the
/// keystroke, then the previous one (or the minimised state) comes back. No window: nothing.
fn ytm_key(ch: char) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VkKeyScanW, VIRTUAL_KEY, VK_CONTROL, VK_MENU, VK_SHIFT};
    use windows::Win32::UI::WindowsAndMessaging::*;
    std::thread::spawn(move || unsafe {
        let scan = VkKeyScanW(ch as u16);
        let Some(ytm) = ytm_window().filter(|_| scan != -1) else { return };
        let (prev, min) = (GetForegroundWindow(), IsIconic(ytm).as_bool());
        if min {
            let _ = ShowWindow(ytm, SW_RESTORE);
        }
        let _ = SetForegroundWindow(ytm);
        std::thread::sleep(Duration::from_millis(150));
        let mods: Vec<VIRTUAL_KEY> = [(1, VK_SHIFT), (2, VK_CONTROL), (4, VK_MENU)].into_iter().filter(|(bit, _)| (scan >> 8) & bit != 0).map(|m| m.1).collect();
        crate::desktops::chord(&mods, &[VIRTUAL_KEY((scan & 0xff) as u16)]);
        std::thread::sleep(Duration::from_millis(150));
        if min {
            let _ = ShowWindow(ytm, SW_MINIMIZE);
        } else if !prev.is_invalid() {
            let _ = SetForegroundWindow(prev);
        }
    });
}

/// A colour washed toward white, `a` opaque.
fn silk(glow: Color32, a: f32) -> Color32 {
    let m = |c: u8| ((c as f32) * 0.65 + 255.0 * 0.35) as u8;
    Color32::from_rgba_unmultiplied(m(glow.r()), m(glow.g()), m(glow.b()), (a.clamp(0.0, 1.0) * 255.0) as u8)
}

/// Point at `s` (0..1, clockwise from the start of the top edge) on the outline of `r` with
/// corner radius `rad`.
fn round_rect_point(r: Rect, rad: f32, s: f32) -> egui::Pos2 {
    use std::f32::consts::{FRAC_PI_2, PI};
    let rad = rad.min(r.width() / 2.0).min(r.height() / 2.0);
    let (w, h) = (r.width() - 2.0 * rad, r.height() - 2.0 * rad);
    let arc = FRAC_PI_2 * rad;
    let mut d = s.rem_euclid(1.0) * 2.0 * (w + h + 2.0 * arc);
    // Straight edge then corner, four times: top, right, bottom, left.
    for (i, len) in [w, arc, h, arc, w, arc, h, arc].into_iter().enumerate() {
        if d <= len || i == 7 {
            let k = if len > 0.0 { (d / len).min(1.0) } else { 0.0 };
            let corner = |cx: f32, cy: f32, a0: f32| pos2(cx, cy) + Vec2::angled(a0 + FRAC_PI_2 * k) * rad;
            return match i {
                0 => pos2(r.left() + rad + w * k, r.top()),
                1 => corner(r.right() - rad, r.top() + rad, -FRAC_PI_2),
                2 => pos2(r.right(), r.top() + rad + h * k),
                3 => corner(r.right() - rad, r.bottom() - rad, 0.0),
                4 => pos2(r.right() - rad - w * k, r.bottom()),
                5 => corner(r.left() + rad, r.bottom() - rad, FRAC_PI_2),
                6 => pos2(r.left(), r.bottom() - rad - h * k),
                _ => corner(r.left() + rad, r.top() + rad, PI),
            };
        }
        d -= len;
    }
    r.left_top()
}

/// Two crossing arrows.
fn shuffle_icon(p: &egui::Painter, c: egui::Pos2, s: f32, color: Color32) {
    let st = egui::Stroke::new(1.6_f32, color);
    let (l, r, t, b) = (c.x - s * 1.2, c.x + s * 1.2, c.y - s * 0.7, c.y + s * 0.7);
    p.line_segment([pos2(l, b), pos2(r - s * 0.2, t)], st);
    p.line_segment([pos2(l, t), pos2(r - s * 0.2, b)], st);
    for (y, dy) in [(t, 1.0), (b, -1.0)] {
        p.line_segment([pos2(r, y), pos2(r - s * 0.6, y)], st);
        p.line_segment([pos2(r, y), pos2(r - s * 0.25, y + dy * s * 0.45)], st);
    }
}

/// A loop with an arrow; a small "1" inside when repeating one track.
fn repeat_icon(p: &egui::Painter, c: egui::Pos2, s: f32, color: Color32, one: bool) {
    let st = egui::Stroke::new(1.6_f32, color);
    let r = Rect::from_center_size(c, Vec2::new(s * 2.4, s * 1.5));
    p.rect_stroke(r, s * 0.5, st, egui::StrokeKind::Middle);
    p.line_segment([pos2(r.right() - s * 0.9, r.top() - s * 0.4), pos2(r.right() - s * 0.4, r.top())], st);
    p.line_segment([pos2(r.right() - s * 0.9, r.top() + s * 0.4), pos2(r.right() - s * 0.4, r.top())], st);
    if one {
        p.text(c, Align2::CENTER_CENTER, "1", FontId::proportional(s * 1.2), color);
    }
}

/// Loudness of what the speakers play, its beat and its spectrum, all 0..1. A background thread listens to the
/// mix (WASAPI loopback: local only, nothing is stored or sent); a beat is the bass (kick, 808)
/// rising sharply above where it just was; snares, claps and hats are none. It runs only
/// while the player asks (stops ~3 s after the last call).
fn beat() -> (f32, f32, [f32; BANDS]) {
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
    #[cfg(test)]
    if FILM.load(Relaxed) {
        // For the README's film: a made-up song, a kick every half second.
        let t = clock_ms() as f32 / 1000.0;
        let kick = (-(t % 0.5) * 7.0).exp();
        let spec = std::array::from_fn(|i| {
            let u = i as f32 / BANDS as f32;
            let sway = 0.5 + 0.5 * (t * (3.0 + 5.0 * u) + i as f32 * 1.9).sin();
            ((1.0 - 0.45 * u) * (0.25 + 0.6 * sway) + if u < 0.3 { 0.5 * kick } else { 0.0 }).min(1.0)
        });
        return (0.45 + 0.4 * kick, kick, spec);
    }
    static RUNNING: AtomicBool = AtomicBool::new(false);
    static LEVEL: AtomicU32 = AtomicU32::new(0);
    static PULSE: AtomicU32 = AtomicU32::new(0);
    static ASKED: AtomicU64 = AtomicU64::new(0);
    static SPEC: Mutex<[f32; BANDS]> = Mutex::new([0.0; BANDS]);
    let now_ms = || clock_ms();
    ASKED.store(now_ms(), Relaxed);
    if !RUNNING.swap(true, Relaxed) {
        let spawned = std::thread::Builder::new().name("beat".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let mut det = Bass::default();
            while now_ms().saturating_sub(ASKED.load(Relaxed)) < 3000 {
                // (Re)open the default output; after an error (device changed) try again shortly.
                let _ = listen(&mut det, &|| now_ms().saturating_sub(ASKED.load(Relaxed)) < 3000, &|l, p, s| {
                    LEVEL.store(l.to_bits(), Relaxed);
                    PULSE.store(p.to_bits(), Relaxed);
                    *SPEC.lock().unwrap_or_else(|e| e.into_inner()) = s;
                });
                std::thread::sleep(Duration::from_millis(500));
            }
            LEVEL.store(0, Relaxed);
            PULSE.store(0, Relaxed);
            *SPEC.lock().unwrap_or_else(|e| e.into_inner()) = [0.0; BANDS];
            RUNNING.store(false, Relaxed);
        });
        if spawned.is_err() {
            RUNNING.store(false, Relaxed);
        }
    }
    let spec = *SPEC.lock().unwrap_or_else(|e| e.into_inner());
    (f32::from_bits(LEVEL.load(Relaxed)), f32::from_bits(PULSE.load(Relaxed)), spec)
}

#[cfg(test)]
static FILM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn clock_ms() -> u64 {
    static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Loopback capture of the default output until `keep` says stop or the device fails; every packet
/// goes through `det` and the result to `out`.
fn listen(det: &mut Bass, keep: &dyn Fn() -> bool, out: &dyn Fn(f32, f32, [f32; BANDS])) -> windows::core::Result<()> {
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let id = |d: &IMMDevice| {
            d.GetId().map(|p| {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as _));
                s
            })
        };
        let opened = id(&dev)?;
        let mut checked = Instant::now();
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
        let fmt = client.GetMixFormat()?;
        let (ch, rate, bits) = ((*fmt).nChannels as usize, (*fmt).nSamplesPerSec as f32, (*fmt).wBitsPerSample);
        let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 1_000_000, 0, fmt, None);
        CoTaskMemFree(Some(fmt as _));
        init?;
        // The shared-mode mix is 32-bit float on every current Windows; anything else is skipped.
        if bits != 32 || ch == 0 {
            return Ok(());
        }
        let cap: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        det.rate = rate;
        let mut silent_since: Option<Instant> = None;
        while keep() {
            std::thread::sleep(Duration::from_millis(16));
            // The user switched output (headphones): return, and the caller reopens the new default.
            if checked.elapsed() > Duration::from_secs(1) {
                checked = Instant::now();
                if en.GetDefaultAudioEndpoint(eRender, eConsole).and_then(|d| id(&d)).ok().as_ref() != Some(&opened) {
                    break;
                }
            }
            let mut got = false;
            while cap.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
                let samples: &[f32] = if silent { &[] } else { std::slice::from_raw_parts(data as *const f32, frames as usize * ch) };
                let r = det.packet(samples, ch, frames as usize);
                cap.ReleaseBuffer(frames)?;
                out(r.0, r.1, det.spec);
                got = true;
            }
            if got {
                det.analyse(0.016);
            }
            // Nothing plays: loopback sends no packets, so let the meters fall by themselves.
            if !got {
                let s = *silent_since.get_or_insert_with(Instant::now);
                if s.elapsed() > Duration::from_millis(30) {
                    let r = det.packet(&[], ch, (rate * 0.008) as usize);
                    det.analyse(0.016);
                    out(r.0, r.1, det.spec);
                }
            } else {
                silent_since = None;
            }
        }
        let _ = client.Stop();
        Ok(())
    }
}

const BANDS: usize = 32;
/// Beat tuning: smallest rise of the bass (normalised units), rise vs just before, rise vs the
/// biggest recent one, seconds between hits. In real mixes kicks rise far less than alone.
const GATE: f32 = 0.03;
const RATIO: f32 = 0.4;
const PROM: f32 = 0.5;
const GAP: f32 = 0.25;
/// Samples per spectrum (~43 ms at 48 kHz), a power of two.
const WINDOW: usize = 2048;

/// Level, beat and spectrum from audio packets (pure, tested below).
struct Bass {
    rate: f32,
    level: f32,
    pulse: f32,
    /// Four-pole low-pass at 100 Hz (kick, 808; plucks, pads and snares above it stay out).
    lp: [f32; 4],
    /// The bass: envelope, where it was just before, and the biggest recent rise.
    onset: [f32; 3],
    /// The newest `WINDOW` mono samples, a ring written at `at`.
    wave: Vec<f32>,
    at: usize,
    /// Loudest recent band (automatic gain) and the bars.
    peak: f32,
    /// Loudest recent level of the raw mix: the input is scaled by it, so the effects look the same
    /// at any volume (Windows' or the player's).
    loud: f32,
    spec: [f32; BANDS],
    /// Seconds since the last hit: a new one needs a short gap, so flutter cannot chain hits.
    since: f32,
}

impl Default for Bass {
    fn default() -> Self {
        Bass { rate: 0.0, level: 0.0, pulse: 0.0, lp: [0.0; 4], onset: [0.0; 3], wave: vec![0.0; WINDOW], at: 0, peak: 0.0, loud: 0.0, spec: [0.0; BANDS], since: 1.0 }
    }
}

impl Bass {
    /// `samples` interleaved with `ch` channels (empty = `frames` of silence).
    fn packet(&mut self, samples: &[f32], ch: usize, frames: usize) -> (f32, f32) {
        if frames == 0 {
            return (self.level, self.pulse);
        }
        let rate = if self.rate > 0.0 { self.rate } else { 48_000.0 };
        let a = 1.0 - (-std::f32::consts::TAU * 100.0 / rate).exp();
        let (mut low, mut all) = (0.0f32, 0.0f32);
        let mono = |f: usize| if samples.is_empty() { 0.0 } else { samples[f * ch..f * ch + ch].iter().sum::<f32>() / ch as f32 };
        let dt = frames as f32 / rate;
        // Rises at once (this packet included, so the gain is the same at any volume from the very
        // first packet), falls over ~5 s: a quiet bridge stays quiet, a volume change settles quickly.
        let raw = (0..frames).map(mono).map(|x| x * x).sum::<f32>();
        self.loud = (raw / frames as f32).sqrt().max(self.loud * (-dt / 5.0).exp());
        // Below ~-50 dB it is silence or hiss, not quiet music: no boost.
        let gain = 0.35 / self.loud.max(0.003);
        for f in 0..frames {
            let m = mono(f) * gain;
            self.lp[0] += (m - self.lp[0]) * a;
            for j in 1..4 {
                self.lp[j] += (self.lp[j - 1] - self.lp[j]) * a;
            }
            low = low.max(self.lp[3].abs());
            all += m * m;
            self.wave[self.at] = m;
            self.at = (self.at + 1) % WINDOW;
        }
        let rms = (all / frames as f32).sqrt();
        let k = |tau: f32| 1.0 - (-dt / tau).exp();
        let lv = (rms * 2.4).min(1.0);
        self.level += (lv - self.level) * k(if lv > self.level { 0.02 } else { 0.2 });
        let mut hit = 0.0f32;
        self.since += dt;
        // The floor is in units of the normalised mix. A hit must also be prominent against the
        // recent biggest rise (`top`, ~1.5 s memory), so a ghost note does not count.
        let [env, before, top] = &mut self.onset;
        *env = low.max(*env * (-dt / 0.03).exp());
        let rise = *env - *before;
        *top = rise.max(*top * (-dt / 1.5).exp());
        // A hit: well above just before (a wobble in a held note is not), above the floor,
        // prominent, and not right after the last one. Its strength follows the prominence.
        if rise > GATE && rise > PROM * *top && rise > RATIO * *before && self.since > GAP {
            hit = 0.6 + 0.4 * (rise / top.max(1e-6)).clamp(0.0, 1.0);
            self.since = 0.0;
        }
        // Down faster than up: many mixes duck a constant bass for a moment at every kick, and its
        // return is the beat.
        *before += (*env - *before) * k(if *env > *before { 0.12 } else { 0.03 });
        self.pulse = (self.pulse * (-dt / 0.14).exp()).max(hit);
        (self.level, self.pulse)
    }

    /// New bars from the last `WINDOW` samples, `dt` seconds after the previous ones.
    fn analyse(&mut self, dt: f32) {
        let rate = if self.rate > 0.0 { self.rate } else { 48_000.0 };
        let mut re: Vec<f32> = (0..WINDOW)
            .map(|i| self.wave[(self.at + i) % WINDOW] * (0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / WINDOW as f32).cos()))
            .collect();
        let mut im = vec![0.0; WINDOW];
        fft(&mut re, &mut im);
        // Bands spaced by octaves from 40 Hz to 12 kHz; higher ones are boosted (music thins out there).
        let edge = |i: usize| 40.0 * 300f32.powf(i as f32 / BANDS as f32);
        let mut now = [0.0f32; BANDS];
        for (i, v) in now.iter_mut().enumerate() {
            let lo = ((edge(i) * WINDOW as f32 / rate) as usize).clamp(1, WINDOW / 2 - 1);
            let hi = ((edge(i + 1) * WINDOW as f32 / rate) as usize).clamp(lo + 1, WINDOW / 2);
            let mag = (lo..hi).map(|b| re[b].hypot(im[b])).fold(0.0f32, f32::max) * 4.0 / WINDOW as f32;
            *v = mag * (edge(i) / 100.0).sqrt();
        }
        self.peak = now.iter().copied().fold(self.peak * (-dt / 4.0).exp(), f32::max).max(0.02);
        for (bar, v) in self.spec.iter_mut().zip(now) {
            *bar = (v / self.peak).powf(1.1).max(*bar - dt * 2.6).clamp(0.0, 1.0);
        }
    }
}

/// In-place radix-2 FFT; the length is a power of two.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let step = -std::f32::consts::TAU / len as f32;
        for k in 0..len / 2 {
            let (sin, cos) = (step * k as f32).sin_cos();
            for start in (0..n).step_by(len) {
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * cos - im[b] * sin, re[b] * sin + im[b] * cos);
                (re[b], im[b]) = (re[a] - tr, im[a] - ti);
                (re[a], im[a]) = (re[a] + tr, im[a] + ti);
            }
        }
        len *= 2;
    }
}
#[cfg(test)]
mod fx_tests {
    use super::*;

    #[test]
    fn steady_bass_does_not_beat_but_kicks_do() {
        let mut b = Bass { rate: 48_000.0, ..Default::default() };
        let tone = |f: f32, amp: f32, n: usize, t0: usize| -> Vec<f32> { (0..n).map(|i| amp * (std::f32::consts::TAU * f * (t0 + i) as f32 / 48_000.0).sin()).collect() };
        let mut t = 0;
        // Two seconds of a steady 60 Hz hum: loud, but no beat once settled.
        let mut last = (0.0, 0.0);
        for _ in 0..200 {
            last = b.packet(&tone(60.0, 0.5, 480, t), 1, 480);
            t += 480;
        }
        assert!(last.0 > 0.5 && last.1 < 0.05, "{last:?}");
        // Quiet, then a kick: the beat fires, then decays within a few hundred ms.
        for _ in 0..150 {
            b.packet(&tone(60.0, 0.05, 480, t), 1, 480);
            t += 480;
        }
        let (_, hit) = b.packet(&tone(60.0, 0.6, 480, t), 1, 480);
        t += 480;
        let (_, hit2) = b.packet(&tone(60.0, 0.6, 480, t), 1, 480);
        assert!(hit.max(hit2) > 0.5, "{hit} {hit2}");
        let mut after = 1.0;
        for _ in 0..40 {
            t += 480;
            after = b.packet(&tone(60.0, 0.05, 480, t), 1, 480).1;
        }
        assert!(after < 0.1, "{after}");
        // A clap (treble burst) is no beat.
        let mut c = Bass { rate: 48_000.0, ..Default::default() };
        for _ in 0..50 {
            c.packet(&tone(60.0, 0.05, 480, 0), 1, 480);
        }
        let (_, treble) = c.packet(&tone(5000.0, 0.6, 480, 0), 1, 480);
        assert!(treble < 0.1, "{treble}");
    }

    #[test]
    fn a_huge_hit_or_loud_snares_do_not_hide_the_next_kicks() {
        let mut b = Bass { rate: 48_000.0, ..Default::default() };
        let (mut kicks, mut fired, mut seed) = (0, 0, 1u32);
        // Kicks every 0.5 s over a held bass; one huge kick at 1 s; loud noise snares between kicks.
        for n in 0..400 {
            let kick = n % 50 < 6;
            let amp = if kick { if n / 50 == 2 { 1.0 } else { 0.45 } } else { 0.25 };
            let snare = n % 50 >= 25 && n % 50 < 28;
            let wave: Vec<f32> = (0..480)
                .map(|i| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let noise = if snare { 0.5 * ((seed >> 9) as f32 / 4_194_304.0 - 1.0) } else { 0.0 };
                    amp * (std::f32::consts::TAU * 55.0 * (n * 480 + i) as f32 / 48_000.0).sin() + noise
                })
                .collect();
            let before = b.pulse;
            let (_, pulse) = b.packet(&wave, 1, 480);
            if n >= 150 && n % 50 == 0 {
                kicks += 1;
            }
            if n >= 150 && n % 50 < 6 && pulse > 0.6 && before <= 0.6 {
                fired += 1;
            }
        }
        assert_eq!(fired, kicks);
    }

    #[test]
    fn wobble_in_a_held_note_is_not_a_beat() {
        let mut b = Bass { rate: 48_000.0, ..Default::default() };
        let mut hits = 0;
        // A held bass note whose loudness wobbles ±15% every 30 ms, with a real kick once a second.
        for n in 0..400 {
            let wobble = [1.0, 1.15, 0.9, 1.1, 0.85, 1.05][(n / 3) % 6];
            let amp = if n % 100 < 8 { 0.7 } else { 0.35 * wobble };
            let wave: Vec<f32> = (0..480).map(|i| amp * (std::f32::consts::TAU * 55.0 * (n * 480 + i) as f32 / 48_000.0).sin()).collect();
            let before = b.pulse;
            let (_, pulse) = b.packet(&wave, 1, 480);
            if n >= 100 && pulse > 0.4 && before <= 0.4 {
                hits += 1;
            }
        }
        assert_eq!(hits, 3);
    }

    #[test]
    fn volume_does_not_change_the_effects() {
        let run = |amp: f32| {
            let mut b = Bass { rate: 48_000.0, ..Default::default() };
            let (mut level, mut top) = (0.0f32, 0.0f32);
            for n in 0..400 {
                let k = if n % 50 < 8 { 1.0 } else { 0.55 };
                let wave: Vec<f32> = (0..480).map(|i| amp * k * (std::f32::consts::TAU * 55.0 * (n * 480 + i) as f32 / 48_000.0).sin()).collect();
                let (l, p) = b.packet(&wave, 1, 480);
                if n >= 200 {
                    level = level.max(l);
                    top = top.max(p);
                }
            }
            (level, top)
        };
        let (loud, quiet) = (run(0.8), run(0.08));
        assert!((loud.0 - quiet.0).abs() < 0.05 && (loud.1 - quiet.1).abs() < 0.05, "{loud:?} {quiet:?}");
    }

    #[test]
    fn kicks_over_a_held_808_and_the_spectrum() {
        let mut b = Bass { rate: 48_000.0, ..Default::default() };
        let mut t = 0;
        let mut hits = 0;
        // A held bass note with a modest kick twice a second: every kick after the first second fires.
        for n in 0..400 {
            let amp = if n % 50 < 8 { 0.6 } else { 0.35 };
            let wave: Vec<f32> = (0..480).map(|i| amp * (std::f32::consts::TAU * 55.0 * (t + i) as f32 / 48_000.0).sin()).collect();
            let before = b.pulse;
            let (_, pulse) = b.packet(&wave, 1, 480);
            if n >= 100 && pulse > 0.4 && before <= 0.4 {
                hits += 1;
            }
            t += 480;
        }
        assert_eq!(hits, 6);
        // A 1 kHz tone lights the band around 1 kHz.
        let wave: Vec<f32> = (0..WINDOW).map(|i| 0.5 * (std::f32::consts::TAU * 1000.0 * i as f32 / 48_000.0).sin()).collect();
        b.packet(&wave, 1, WINDOW);
        b.analyse(1.0);
        let top = (0..BANDS).max_by(|&x, &y| b.spec[x].total_cmp(&b.spec[y])).unwrap();
        assert!((17..=19).contains(&top), "{top}");
    }
}

/// Shared synthetic evaluation set (see the beat notes): precision, recall and false hits per second
/// of `Bass::packet` on 48 kHz mono scenes, run with `cargo test --release beat_eval -- --nocapture`.
#[cfg(test)]
mod beat_eval {
    use super::*;
    use std::f32::consts::TAU;

    const SR: f32 = 48_000.0;
    const LEN: usize = 8 * 48_000;

    struct Rng(u32);
    impl Rng {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0 as f32 / u32::MAX as f32 * 2.0 - 1.0
        }
    }

    /// Adds `f(t)` for `dur` seconds from `at` seconds.
    fn add(buf: &mut [f32], at: f32, dur: f32, mut f: impl FnMut(f32) -> f32) {
        let s = (at * SR) as usize;
        for i in 0..((dur * SR) as usize).min(buf.len().saturating_sub(s)) {
            buf[s + i] += f(i as f32 / SR);
        }
    }

    fn kick(buf: &mut [f32], at: f32, amp: f32) {
        let mut ph = 0.0f32;
        add(buf, at, 0.12, |t| {
            ph += TAU * (50.0 - 10.0 * t / 0.12) / SR;
            amp * (-t / 0.05).exp() * (1.0 - t / 0.12) * ph.sin()
        });
    }

    /// Band-limited noise: one-pole high-pass at `lo` then low-pass at `hi`.
    fn noise(buf: &mut [f32], at: f32, dur: f32, amp: f32, tau: f32, lo: f32, hi: f32, rng: &mut Rng) {
        let (a, b) = (1.0 - (-TAU * lo / SR).exp(), 1.0 - (-TAU * hi / SR).exp());
        let (mut l, mut h) = (0.0f32, 0.0f32);
        add(buf, at, dur, |t| {
            let x = rng.next();
            l += (x - l) * a;
            h += (x - l - h) * b;
            amp * 3.0 * (-t / tau).exp() * h
        });
    }

    fn snare(buf: &mut [f32], at: f32, amp: f32, rng: &mut Rng) {
        noise(buf, at, 0.15, amp, 0.05, 1000.0, 10_000.0, rng);
        add(buf, at, 0.15, |t| amp * 0.7 * (-t / 0.04).exp() * (TAU * 200.0 * t).sin());
    }

    fn pad(buf: &mut [f32], amp: f32) {
        add(buf, 0.0, 8.0, |t| amp * (1.0 + 0.1 * (TAU * 0.3 * t).sin()) * [220.0, 277.2, 329.6].iter().map(|f| (TAU * f * t).sin()).sum::<f32>() / 3.0);
    }

    /// Scenes: (name, samples, ground-truth onsets in seconds: the kicks; snares and hats must not hit).
    fn scenes() -> Vec<(&'static str, Vec<f32>, Vec<f32>)> {
        let mut out = vec![];
        let mut rng = Rng(12345);
        // 1. EDM: four-on-the-floor, offbeat open hats, sidechained bass.
        let beat = 60.0 / 128.0;
        let mut b = vec![0.0; LEN];
        let mut truth = vec![];
        let mut last = -1.0f32;
        let kicks: Vec<f32> = (0..17).map(|i| i as f32 * beat).collect();
        add(&mut b, 0.0, 8.0, |t| {
            if kicks.iter().any(|&k| k <= t && k > last) {
                last = *kicks.iter().filter(|&&k| k <= t).last().unwrap();
            }
            0.4 * (1.0 - 0.8 * (-(t - last) / 0.15).exp()) * (TAU * 55.0 * t).sin()
        });
        for &k in &kicks {
            kick(&mut b, k, 0.9);
            truth.push(k);
            noise(&mut b, k + beat / 2.0, 0.2, 0.15, 0.08, 6000.0, 12_000.0, &mut rng);
        }
        out.push(("edm", b, truth));
        // 2. Hip-hop: kick on 1 and 3-and, snare on 2 and 4, long wobbling 808 with a glide.
        let beat = 60.0 / 90.0;
        let mut b = vec![0.0; LEN];
        let mut truth = vec![];
        let mut ph = 0.0f32;
        let mut w = 1.0f32;
        add(&mut b, 0.0, 8.0, |t| {
            let bar = t % (4.0 * beat);
            let f = if bar < 2.0 * beat { 45.0 } else { 45.0 + 10.0 * ((bar - 2.0 * beat) / 0.1).min(1.0) };
            ph += TAU * f / SR;
            if (t * SR) as usize % 1440 == 0 {
                w = 1.0 + 0.15 * rng.next();
            }
            0.5 * w * (-bar / 3.0).exp() * ph.sin()
        });
        for bar in 0..3 {
            let t0 = bar as f32 * 4.0 * beat;
            for (o, is_kick) in [(0.0, true), (1.0, false), (2.5, true), (3.0, false)] {
                let at = t0 + o * beat;
                if is_kick {
                    kick(&mut b, at, 0.8);
                    truth.push(at);
                } else {
                    snare(&mut b, at, 0.5, &mut rng);
                }
            }
        }
        out.push(("hiphop", b, truth));
        // 3. Rock: kick/snare, constant distorted chord, crash every 2 bars.
        let beat = 0.5;
        let mut b = vec![0.0; LEN];
        let mut truth = vec![];
        add(&mut b, 0.0, 8.0, |t| 0.25 * (3.0 * [110.0, 165.0, 220.0].iter().map(|f| (TAU * f * t).sin()).sum::<f32>()).tanh());
        for i in 0..16 {
            let at = i as f32 * beat;
            if i % 2 == 0 {
                kick(&mut b, at, 0.8);
                truth.push(at);
            } else {
                snare(&mut b, at, 0.6, &mut rng);
            }
            if i % 8 == 0 {
                noise(&mut b, at, 2.0, 0.3, 1.0, 3000.0, 14_000.0, &mut rng);
            }
        }
        out.push(("rock", b, truth));
        // 4. Soft: a kick at -18 dB under a pad and plucked notes.
        let beat = 0.6;
        let mut b = vec![0.0; LEN];
        let mut truth = vec![];
        pad(&mut b, 0.3);
        for i in 0..14 {
            let at = i as f32 * beat;
            kick(&mut b, at, 0.8 * 0.126);
            truth.push(at);
            for half in [0.0, 0.5] {
                if rng.next() > -0.3 {
                    let f = 200.0 + 300.0 * (rng.next() + 1.0);
                    add(&mut b, at + half * beat + 0.02 * rng.next().abs(), 0.6, |t| 0.25 * (-t / 0.3).exp() * (TAU * f * t).sin());
                }
            }
        }
        out.push(("soft", b, truth));
        // 5. No beat: pad and a held bass wobbling ±15% every 30 ms.
        let mut b = vec![0.0; LEN];
        pad(&mut b, 0.3);
        let mut w = 1.0f32;
        add(&mut b, 0.0, 8.0, |t| {
            if (t * SR) as usize % 1440 == 0 {
                w = 1.0 + 0.15 * rng.next();
            }
            0.4 * w * (TAU * 55.0 * t).sin()
        });
        out.push(("nobeat", b, vec![]));
        // 7. Drum & bass at 174 BPM: kick, snare, quiet ghost snares, closed hats.
        let beat = 60.0 / 174.0;
        let mut b = vec![0.0; LEN];
        let mut truth = vec![];
        add(&mut b, 0.0, 8.0, |t| 0.3 * (TAU * 49.0 * t).sin());
        for bar in 0..6 {
            let t0 = bar as f32 * 4.0 * beat;
            for (o, is_kick) in [(0.0, true), (1.0, false), (2.5, true), (3.0, false)] {
                let at = t0 + o * beat;
                if is_kick {
                    kick(&mut b, at, 0.8);
                    truth.push(at);
                } else {
                    snare(&mut b, at, 0.6, &mut rng);
                }
            }
            for o in [0.5, 1.75, 3.5] {
                snare(&mut b, t0 + o * beat, 0.12, &mut rng);
            }
            for e in 0..8 {
                noise(&mut b, t0 + e as f32 * beat / 2.0, 0.03, 0.1, 0.01, 6000.0, 12_000.0, &mut rng);
            }
        }
        out.push(("dense", b, truth));
        out
    }

    /// (precision, recall, false hits per second) after a one-second warm-up.
    fn score(wave: &[f32], truth: &[f32], gain: f32) -> (f32, f32, f32) {
        let mut b = Bass { rate: SR, ..Default::default() };
        let (mut tp, mut fp) = (0, 0);
        let mut found = vec![false; truth.len()];
        for (n, p) in wave.chunks(480).enumerate() {
            let p: Vec<f32> = p.iter().map(|x| x * gain).collect();
            let before = b.pulse;
            let (_, pulse) = b.packet(&p, 1, p.len());
            let t = n as f32 * 0.01;
            if t < 1.0 || !(pulse > 0.4 && before <= 0.4) {
                continue;
            }
            match truth.iter().position(|&o| t >= o - 0.0101 && t <= o + 0.06) {
                Some(i) if !found[i] => (found[i], tp) = (true, tp + 1),
                _ => fp += 1,
            }
        }
        let want = truth.iter().filter(|&&o| o >= 1.0 && o < 7.9).count();
        let got = truth.iter().zip(&found).filter(|(&o, &f)| f && o >= 1.0 && o < 7.9).count();
        let secs = (wave.len() as f32 / SR - 1.0).max(1.0);
        (if tp + fp > 0 { tp as f32 / (tp + fp) as f32 } else { 1.0 }, if want > 0 { got as f32 / want as f32 } else { 1.0 }, fp as f32 / secs)
    }

    /// Hits on real music: every 16-bit 48 kHz mono .wav in the folder `LGW_SONGS` gets a .rs.txt
    /// with the seconds of its hits, to compare with a reference made elsewhere.
    #[test]
    #[ignore = "needs a folder of songs"]
    fn beat_songs() {
        for f in std::fs::read_dir(std::env::var("LGW_SONGS").expect("LGW_SONGS")).unwrap().flatten().map(|e| e.path()).filter(|f| f.extension().is_some_and(|e| e == "wav")) {
            let bytes = std::fs::read(&f).unwrap();
            let data = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
            let wave: Vec<f32> = bytes[data..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect();
            let mut b = Bass { rate: SR, ..Default::default() };
            let mut out = String::new();
            for (n, p) in wave.chunks_exact(480).enumerate() {
                let before = b.pulse;
                if b.packet(p, 1, p.len()).1 > before {
                    out += &format!("{:.2} {:.2}\n", n as f32 * 0.01, b.pulse);
                }
            }
            std::fs::write(f.with_extension("rs.txt"), out).unwrap();
        }
    }

    #[test]
    fn beat_eval() {
        let mut fails = vec![];
        println!("{:<10} {:>6} {:>6} {:>6}", "scene", "prec", "recall", "fp/s");
        for (name, wave, truth) in scenes() {
            let (p, r, f) = score(&wave, &truth, 1.0);
            println!("{name:<10} {p:>6.2} {r:>6.2} {f:>6.2}");
            if truth.is_empty() {
                if f > 0.1 { fails.push(name.to_string()) }
            } else if p < 0.9 || r < 0.85 {
                fails.push(name.to_string());
            }
            if name == "edm" || name == "hiphop" {
                let (q, s, g) = score(&wave, &truth, 0.1);
                println!("{:<10} {q:>6.2} {s:>6.2} {g:>6.2}", format!("{name}x0.1"));
                if (q - p).abs() > 0.05 || (s - r).abs() > 0.05 {
                    fails.push(format!("{name} volume"));
                }
            }
        }
        assert!(fails.is_empty(), "{fails:?}");
    }
}
