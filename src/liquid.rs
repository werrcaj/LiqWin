//! Liquid glass: the desktop behind a window, refracted by a thick rounded glass lens.
//!
//! * The window is excluded from capture (WDA_EXCLUDEFROMCAPTURE), so a GDI grab of its rect shows
//!   what is *behind* it. One background thread grabs every registered window (plus a margin for
//!   the blur) at up to ~30 fps, and only while the grabbed pixels or the window changed: a static
//!   desktop is re-checked 5x a second and costs no rendering.
//! * The glass is rendered on the CPU (the dock is ~1100x60 pt): half-resolution box blur for the
//!   frost, per-pixel refraction from a rounded-rect SDF, prism rim, inner shadow, tint and a
//!   specular rim lit from the top left. The result is an egui texture painted under the widgets.
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass),
//! Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, Color32, ColorImage, LayerId, Rect, TextureHandle, TextureOptions};
use eframe::egui_wgpu::{self, wgpu};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Corner radius of the glass, points.
pub const RADIUS: f32 = 18.0;
/// Width of the curved rim (glass height rises from 0 at the edge to 1 on the flat), points.
const MENISCUS: f32 = 18.0;
/// How far inward the edge of the rim looks, points.
const REFRACT: f32 = 26.0;
/// Red / blue split along the normal at the very edge, points.
const PRISM: f32 = 1.5;
/// Largest `refraction` setting, points (its range in `config.rs`).
const REFRACT_MAX: f32 = 60.0;
/// Depth of the soft inner shadow, points.
const SHADOW: f32 = 14.0;
/// Extra screen px grabbed round the window so the blur has real colour at the edges.
const MARGIN: i32 = 32;
/// Box-blur radius on the half-resolution frost (3 passes ~ Gaussian sigma 9 px at full res).
const BLUR: usize = 4;
/// Share of the barely blurred desktop seen through the rim (clear glass edge, frosted centre).
const CLARITY: f32 = 0.7;
/// Tint share of the glass per unit of tint alpha (capped by `veil`): strong enough that the chosen
/// colour shows over a white page, while the refraction still shows through.
const VEIL: f32 = 1.3;

/// Share of the tint colour in the glass for a tint alpha (0..255).
pub fn veil(alpha: u8) -> f32 {
    (alpha as f32 / 255.0 * VEIL).min(0.92)
}

/// `veil` moved by the transparency setting (`Params::clear`): nothing of the tint at 1, all but
/// solid at -1.
fn cleared(veil: f32, clear: f32) -> f32 {
    if clear < 0.0 { veil + (0.97 - veil) * -clear } else { veil * (1.0 - clear) }
}

/// Share of the tint colour in the dock's glass, for choosing a readable text colour.
pub fn dock_veil(alpha: u8) -> f32 {
    cleared(veil(alpha), params().clear)
}

/// User-tunable look of the glass (config keys `blur`, `refraction`, `rim`, `chromatic`).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Params {
    /// Box-blur radius of the frost.
    pub blur: usize,
    /// Inward refraction at the rim, points.
    pub refract: f32,
    /// Specular highlight multiplier (1 = default).
    pub rim: f32,
    /// Red / blue split at the edge.
    pub prism: bool,
    /// Gloss: top reflection band and stronger specular highlights (1 = default, 0 = matte).
    pub gloss: f32,
    /// Mute bright colours behind the glass (`calm`).
    pub calm: bool,
    /// Wide bevelled rim (GPU glass only, not on popups).
    pub thick: bool,
    /// Transparency: -1 = solid, 0 = as the rest makes it, 1 = clear (the dock only).
    pub clear: f32,
}

impl Default for Params {
    fn default() -> Self {
        Params { blur: BLUR, refract: REFRACT, rim: 1.0, prism: true, gloss: 1.0, calm: true, thick: true, clear: 0.0 }
    }
}

static PARAMS: Mutex<Params> = Mutex::new(Params { blur: BLUR, refract: REFRACT, rim: 1.0, prism: true, gloss: 1.0, calm: true, thick: true, clear: 0.0 });

/// Applies to every glass window of this process from the next rendered frame.
pub fn set_params(p: Params) {
    *PARAMS.lock().unwrap_or_else(|e| e.into_inner()) = p;
}

fn params() -> Params {
    *PARAMS.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- pure maths

/// A strong, bright colour darkened, so that light text reads on it; greys and deep colours stay.
/// 0..255; the shader does the same.
fn calm(c: [f32; 3]) -> [f32; 3] {
    let chroma = (c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])) / 255.0;
    let l = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let step = |a: f32, b: f32, v: f32| {
        let t = ((v - a) / (b - a)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let k = step(0.25, 0.6, chroma) * step(0.42, 0.7, l / 255.0);
    let dark = 1.0 + (l.min(76.5) / l.max(0.3) - 1.0) * 0.75 * k;
    c.map(|v| (v + (l - v) * 0.15 * k) * dark)
}

/// Signed distance from `p` (relative to the centre) to a rounded box of half size `b`, radius `r`.
pub fn sd_round_rect(p: (f32, f32), b: (f32, f32), r: f32) -> f32 {
    let q = (p.0.abs() - b.0 + r, p.1.abs() - b.1 + r);
    let outside = (q.0.max(0.0).powi(2) + q.1.max(0.0).powi(2)).sqrt();
    outside + q.0.max(q.1).min(0.0) - r
}

/// Inward refraction (px) at signed distance `d`: 0 on the flat, `refract` at the edge.
/// The glass is a quarter-circle meniscus `meniscus` px wide (shape and exponent from WinGlass).
pub fn bend(d: f32, meniscus: f32, refract: f32) -> f32 {
    rim(d, meniscus).powf(1.85) * refract
}

/// Refraction `refract` px capped for a window `h` px tall: past ~45% of the height the round ends
/// of a pill sample from beyond the centre and turn into bright mirrored arcs. `full` = the setting's
/// maximum in px: the upper part of the slider is squeezed under the cap, so all of it does something.
fn max_refract(refract: f32, h: f32, full: f32) -> f32 {
    let (cap, r) = (0.45 * h, refract.max(0.0));
    let knee = 0.6 * cap;
    if full <= cap || r <= knee { r.min(cap) } else { knee + (cap - knee) * ((r - knee) / (full - knee)).min(1.0) }
}

/// 1 at the edge .. 0 once the glass is flat.
fn rim(d: f32, meniscus: f32) -> f32 {
    let s = (-d / meniscus).clamp(0.0, 1.0);
    1.0 - (1.0 - (1.0 - s) * (1.0 - s)).max(0.0).sqrt()
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// RGB image, 0..255 floats.
pub struct Img {
    pub w: usize,
    pub h: usize,
    pub px: Vec<[f32; 3]>,
}

impl Img {
    /// 2x2 box downsample.
    #[cfg(test)]
    pub fn half(&self) -> Img {
        let (w, h) = ((self.w / 2).max(1), (self.h / 2).max(1));
        let at = |x: usize, y: usize| self.px[y.min(self.h - 1) * self.w + x.min(self.w - 1)];
        let px = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w * 2, i / w * 2);
                let (a, b, c, d) = (at(x, y), at(x + 1, y), at(x, y + 1), at(x + 1, y + 1));
                [0, 1, 2].map(|k| (a[k] + b[k] + c[k] + d[k]) / 4.0)
            })
            .collect();
        Img { w, h, px }
    }

    /// Bilinear sample; pixel k's centre is at k, edges clamp.
    pub fn at(&self, x: f32, y: f32) -> [f32; 3] {
        let x = x.clamp(0.0, (self.w - 1) as f32);
        let y = y.clamp(0.0, (self.h - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let p = |x, y| self.px[y * self.w + x];
        mix(mix(p(x0, y0), p(x1, y0), fx), mix(p(x0, y1), p(x1, y1), fx), fy)
    }
}

/// Bilinear colour source for `shade`.
pub trait Sample: Sync {
    fn at(&self, x: f32, y: f32) -> [f32; 3];
}

impl Sample for Img {
    fn at(&self, x: f32, y: f32) -> [f32; 3] {
        Img::at(self, x, y)
    }
}

/// The raw BGRA grab as a `Sample` (no float copy of the whole frame; only the rim reads it).
struct Bgra<'a> {
    b: &'a [u8],
    w: usize,
    h: usize,
}

impl Bgra<'_> {
    fn px(&self, x: usize, y: usize) -> [f32; 3] {
        let i = (y * self.w + x) * 4;
        [self.b[i + 2] as f32, self.b[i + 1] as f32, self.b[i] as f32]
    }

    /// 2x2 box downsample straight from the bytes.
    fn half(&self) -> Img {
        let (w, h) = ((self.w / 2).max(1), (self.h / 2).max(1));
        let at = |x: usize, y: usize| self.px(x.min(self.w - 1), y.min(self.h - 1));
        let px = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w * 2, i / w * 2);
                let (a, b, c, d) = (at(x, y), at(x + 1, y), at(x, y + 1), at(x + 1, y + 1));
                [0, 1, 2].map(|k| (a[k] + b[k] + c[k] + d[k]) / 4.0)
            })
            .collect();
        Img { w, h, px }
    }
}

impl Sample for Bgra<'_> {
    fn at(&self, x: f32, y: f32) -> [f32; 3] {
        let x = x.clamp(0.0, (self.w - 1) as f32);
        let y = y.clamp(0.0, (self.h - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        mix(mix(self.px(x0, y0), self.px(x1, y0), fx), mix(self.px(x0, y1), self.px(x1, y1), fx), fy)
    }
}

/// Moving-average blur of one line, edges clamped.
fn blur_line(src: &[[f32; 3]], dst: &mut Vec<[f32; 3]>, r: usize) {
    let n = src.len() as isize;
    let at = |i: isize| src[i.clamp(0, n - 1) as usize];
    let (r, k) = (r as isize, 1.0 / (2 * r + 1) as f32);
    let mut sum = [0.0f32; 3];
    for i in -r..=r {
        let v = at(i);
        (0..3).for_each(|c| sum[c] += v[c]);
    }
    dst.clear();
    for i in 0..n {
        dst.push(sum.map(|s| s * k));
        let (add, sub) = (at(i + r + 1), at(i - r));
        (0..3).for_each(|c| sum[c] += add[c] - sub[c]);
    }
}

/// Separable box blur of radius `r`, in place.
pub fn box_blur(img: &mut Img, r: usize) {
    let (w, h) = (img.w, img.h);
    let (mut line, mut out) = (Vec::with_capacity(w.max(h)), Vec::with_capacity(w.max(h)));
    for y in 0..h {
        line.clear();
        line.extend_from_slice(&img.px[y * w..(y + 1) * w]);
        blur_line(&line, &mut out, r);
        img.px[y * w..(y + 1) * w].copy_from_slice(&out);
    }
    for x in 0..w {
        line.clear();
        line.extend((0..h).map(|y| img.px[y * w + x]));
        blur_line(&line, &mut out, r);
        for (y, v) in out.iter().enumerate() {
            img.px[y * w + x] = *v;
        }
    }
}

/// Per-pixel lens of a window, independent of the desktop: computed once per size / DPI.
#[derive(Clone, Copy, Default)]
pub struct Lens {
    /// Where the pixel looks, window px (refracted inward at the rim).
    qx: f32,
    qy: f32,
    /// Red / blue sample offset along the normal (prism rim); 0 inside.
    cx: f32,
    cy: f32,
    /// Share of the barely blurred desktop.
    sharp: f32,
    /// Inner-shadow multiplier.
    shade: f32,
    /// Mix toward white (rim, lip, sheen together).
    white: f32,
    alpha: f32,
}

/// The lens of a `w` x `h` px window at `ppp` px per point, corner radius `corner` px.
/// `clip` = false: opaque everywhere (DWM rounds the window with `corner` and clips the corners,
/// which get the edge's shading). `clip` = true: transparent outside the rounded rect, for shapes
/// DWM cannot round (pill, square).
pub fn lens(w: usize, h: usize, ppp: f32, corner: f32, clip: bool, p: &Params) -> Vec<Lens> {
    let b = (w as f32 / 2.0, h as f32 / 2.0);
    let r = corner.min(b.0).min(b.1);
    let prism = if p.prism { PRISM * ppp } else { 0.0 };
    let (men, refract, shadow) = (MENISCUS * ppp, max_refract(p.refract * ppp, h as f32, REFRACT_MAX * ppp), SHADOW * ppp);
    let light = (-0.6f32, -0.8f32); // top left (y down)
    let sd = |x: f32, y: f32| sd_round_rect((x, y), b, r);
    let mut out = vec![Lens::default(); w * h];
    for j in 0..h {
        for i in 0..w {
            let (x, y) = (i as f32 + 0.5 - b.0, j as f32 + 0.5 - b.1);
            let d0 = sd(x, y);
            let d = d0.min(-0.3);
            let alpha = if clip { (0.5 - d0).clamp(0.0, 1.0) } else { 1.0 };
            let (gx, gy) = (sd(x + 1.0, y) - sd(x - 1.0, y), sd(x, y + 1.0) - sd(x, y - 1.0));
            let len = (gx * gx + gy * gy).sqrt().max(1e-6);
            let n = (gx / len, gy / len);
            let rf = rim(d, men);
            // Rays through the tilted rim bend inward: the rim shows the desktop further inside.
            let k = bend(d, men, refract);
            // Prism rim: red and blue pulled apart along the normal, outermost few px only.
            let ca = prism * smoothstep(-6.0 * ppp, 0.0, d);
            // Soft inner shadow, heavier along the bottom.
            let inner = smoothstep(-shadow, 0.0, d);
            let shade = 1.0 - 0.18 * inner * inner * (0.5 + 0.5 * n.1.max(0.0));
            // Specular: crisp Fresnel edge all round, brightest top left; thick lit lip inside it;
            // a soft slanted sheen across the left third.
            let dot = n.0 * light.0 + n.1 * light.1;
            let (lit, back) = (dot.max(0.0), (-dot).max(0.0));
            let fresnel = smoothstep(-2.0 * ppp, -0.3 * ppp, d);
            let edge = fresnel * (0.2 + 0.7 * lit + 0.25 * back);
            let lip = rf.powf(1.3) * (1.0 - fresnel) * (0.38 * lit + 0.1 * back);
            let slant = x + 0.75 * b.0 - 1.3 * y;
            let wide = 14.0 * ppp;
            let sheen = 0.07 * (-0.5 * slant * slant / (wide * wide)).exp() * (1.0 - fresnel);
            let white = ((1.0 - (1.0 - edge) * (1.0 - lip) * (1.0 - sheen)) * p.rim).clamp(0.0, 1.0);
            out[j * w + i] = Lens {
                qx: x - n.0 * k + b.0,
                qy: y - n.1 * k + b.1,
                cx: n.0 * ca,
                cy: n.1 * ca,
                sharp: CLARITY * rf.powf(0.8),
                shade,
                white,
                alpha,
            };
        }
    }
    out
}

/// Shade `lens` with the desktop: `sharp` is the grab, with the window's top-left at `off`;
/// `frost` its blurred half-resolution copy; `tint` unmultiplied RGBA.
/// Premultiplied pixels, transparent outside the rounded rect.
pub fn shade(sharp: &impl Sample, frost: &Img, off: (f32, f32), lens: &[Lens], tint: [u8; 4]) -> Vec<Color32> {
    let tint_rgb = [tint[0] as f32, tint[1] as f32, tint[2] as f32];
    let veil = veil(tint[3]);
    let muted = params().calm;
    let look = |x: f32, y: f32, sharp_mix: f32| {
        let (sx, sy) = (x + off.0 - 0.5, y + off.1 - 0.5);
        let f = frost.at((sx - 0.5) / 2.0, (sy - 0.5) / 2.0);
        if sharp_mix > 0.0 { mix(f, sharp.at(sx, sy), sharp_mix) } else { f }
    };
    lens.iter()
        .map(|l| {
            if l.alpha <= 0.0 {
                return Color32::TRANSPARENT;
            }
            let mut col = if l.cx != 0.0 || l.cy != 0.0 {
                let (r, g, b) = (
                    look(l.qx + l.cx, l.qy + l.cy, l.sharp),
                    look(l.qx, l.qy, l.sharp),
                    look(l.qx - l.cx, l.qy - l.cy, l.sharp),
                );
                [r[0], g[1], b[2]]
            } else {
                look(l.qx, l.qy, l.sharp)
            };
            // A touch of vibrancy, the tint veil, then shadow and highlights.
            let luma = 0.2126 * col[0] + 0.7152 * col[1] + 0.0722 * col[2];
            col = mix([luma; 3], col, 1.2).map(|c| c.clamp(0.0, 255.0));
            if muted {
                col = calm(col);
            }
            col = mix(mix(col, tint_rgb, veil), [255.0; 3], 0.03).map(|c| c * l.shade);
            let [r, g, b] = mix(col, [255.0; 3], l.white).map(|c| (c.clamp(0.0, 255.0) * l.alpha) as u8);
            Color32::from_rgba_premultiplied(r, g, b, (l.alpha * 255.0) as u8)
        })
        .collect()
}

/// `lens` + `shade` in one go.
#[cfg(test)]
pub fn render(sharp: &Img, frost: &Img, off: (f32, f32), w: usize, h: usize, ppp: f32, tint: [u8; 4]) -> Vec<Color32> {
    shade(sharp, frost, off, &lens(w, h, ppp, 8.0 * ppp, false, &Params::default()), tint)
}

// ---------------------------------------------------------------- windows

/// A window to back with glass, shared between the UI and the capture thread.
struct Target {
    hwnd: isize,
    ppp: f32,
    /// Corner radius of the glass, px.
    corner: f32,
    /// Transparent outside the rounded rect (DWM does not round this window).
    clip: bool,
    tint: [u8; 4],
    /// False while a fullscreen app covers the window: nothing is grabbed.
    live: bool,
    seen: Instant,
    /// Newest rendered glass, taken by the UI (CPU path).
    out: Option<ColorImage>,
    /// Newest grab (GPU path): shaded every frame by `GLASS_WGSL`.
    frame: Option<Arc<Frame>>,
}

static TARGETS: Mutex<Vec<Target>> = Mutex::new(Vec::new());
static CTX: OnceLock<egui::Context> = OnceLock::new();

/// DWM corner rounding of `hwnd` on (8 px, Windows 11 default) or off; set only when it changes.
pub fn dwm_corner(hwnd: HWND, round: bool) {
    static SET: Mutex<Vec<(isize, bool)>> = Mutex::new(Vec::new());
    let mut set = SET.lock().unwrap_or_else(|e| e.into_inner());
    let key = hwnd.0 as isize;
    if set.iter().any(|e| *e == (key, round)) {
        return;
    }
    set.retain(|e| e.0 != key);
    set.push((key, round));
    let pref = if round { DWMWCP_ROUND } else { DWMWCP_DONOTROUND };
    // A window with real alpha and its own corners: without the DWM frame there is no system shadow,
    // which would end in a square around them (`genie::Shadow` draws the dock's).
    let m = if round || !egui_wgpu::composition::ACTIVE.load(Ordering::Relaxed) { -1 } else { 0 };
    let m = windows::Win32::UI::Controls::MARGINS { cxLeftWidth: m, cxRightWidth: m, cyTopHeight: m, cyBottomHeight: m };
    unsafe {
        let _ = windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea(hwnd, &m);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as _, 4);
    }
}

/// The dock and the display it must stay on, when another display continues past its edge.
static KEEP_ON: Mutex<Option<(isize, i32, i32)>> = Mutex::new(None);

/// Cut off what `hwnd` shows above `top` / below `bottom` (screen px): a dock slid away must not
/// appear on the display next to its edge. None: no limit. Applied by the next `paint`.
pub fn keep_on(hwnd: HWND, rows: Option<(i32, i32)>) {
    *KEEP_ON.lock().unwrap_or_else(|e| e.into_inner()) = rows.map(|(t, b)| (hwnd.0 as isize, t, b));
}

/// Clip `hwnd` to a rounded rect of radius `corner` px (None: no clipping) and to `keep_on`. The swap chain has no
/// alpha on an HWND, so pixels the pill / square glass leaves transparent would show black; a
/// window region cuts them off instead. Set only when it changes.
pub fn shape_region(hwnd: HWND, corner: Option<f32>) {
    static SET: Mutex<Vec<(isize, i32, i32, i32, i32, i32)>> = Mutex::new(Vec::new());
    let key = hwnd.0 as isize;
    let mut wr = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut wr) }.is_err() {
        return;
    }
    let (w, h) = (wr.right - wr.left, wr.bottom - wr.top);
    // Rows of the window that may show.
    let keep = KEEP_ON.lock().unwrap_or_else(|e| e.into_inner()).filter(|k| k.0 == key);
    let (y0, y1) = keep.map_or((0, h), |(_, t, b)| ((t - wr.top).clamp(0, h), (b - wr.top).clamp(0, h)));
    let cut = (y0, y1) != (0, h);
    // -1: no rounding. A square (radius 0) needs none either: nothing is left transparent.
    let r = corner.filter(|c| *c >= 1.0).map_or(-1, |c| (c.min(h as f32 / 2.0)).round() as i32);
    let none = r < 0 && !cut;
    let want = if none { (key, 0, 0, -1, 0, 0) } else { (key, w, h, r, y0, y1) };
    let mut set = SET.lock().unwrap_or_else(|e| e.into_inner());
    if set.iter().any(|e| *e == want) || (none && !set.iter().any(|e| e.0 == key)) {
        return;
    }
    set.retain(|e| e.0 != key);
    if !none {
        set.push(want);
    }
    unsafe {
        // The window owns the region once set (it is freed with it or the next one).
        let rgn = if none { None } else { Some(CreateRoundRectRgn(0, 0, w + 1, h + 1, 2 * r.max(0), 2 * r.max(0))) };
        if let Some(g) = rgn.filter(|_| cut) {
            let rows = CreateRectRgn(0, y0, w + 1, y1);
            CombineRgn(Some(g), Some(g), Some(rows), RGN_AND);
            let _ = DeleteObject(rows.into());
        }
        // On failure the region stays ours: free it.
        if SetWindowRgn(hwnd, rgn, true) == 0 {
            if let Some(g) = rgn {
                let _ = DeleteObject(g.into());
            }
        }
    }
}

/// Switch a window between liquid glass (excluded from capture, no DWM backdrop, no border) and
/// the acrylic of `crate::style_window`. False when the capture exclusion is unavailable.
fn set_mode(hwnd: HWND, on: bool) -> bool {
    unsafe {
        // Probe that capture exclusion works here (Windows 10 2004+); the grab loop then keeps the
        // window excluded or capturable per `capturable()`.
        if on && SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_err() {
            return false;
        }
        if !on || capturable() {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_NONE);
        }
        let backdrop = if on { DWMSBT_NONE } else { DWMSBT_TRANSIENTWINDOW };
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &backdrop as *const _ as _, 4);
        let border: u32 = if on { DWMWA_COLOR_NONE } else { DWMWA_COLOR_DEFAULT };
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as _, 4);
    }
    // Windows 11 rounds (and anti-aliases) the corners itself; the glass is drawn opaque to the
    // window edge with the same radius, so nothing transparent is left to show black.
    dwm_corner(hwnd, true);
    true
}

/// Config `capturable`: the dock and popups appear in screenshots and recordings. They are hidden
/// from capture only for the few ms of each backdrop grab (excluded → DwmFlush → BitBlt → shown),
/// otherwise permanently excluded (the old behaviour, no gaps in recordings but invisible in them).
/// LGW_CAPTURABLE=1 forces it on.
static BACKDROP: Mutex<Vec<(isize, [u8; 3])>> = Mutex::new(Vec::new());

/// Average colour of what is behind `hwnd`'s glass (last grab), if it has been grabbed.
pub fn backdrop_avg(hwnd: HWND) -> Option<[u8; 3]> {
    BACKDROP.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|b| b.0 == hwnd.0 as isize).map(|b| b.1.map(|v| v & 0xF0 | 0x08))
}

/// Brightness along each glass window: (key, screen px of the grab's left edge, screen px per
/// column, luminance per column 0..255). The dock picks each widget's text colour from it.
static PROFILE: Mutex<Vec<(isize, f32, f32, Vec<f32>)>> = Mutex::new(Vec::new());
const PROFILE_COLS: usize = 64;

/// Luminance (0..255) of what is behind `hwnd`'s glass at screen x `x0..x1` (physical px).
pub fn backdrop_luma(hwnd: HWND, x0: f32, x1: f32) -> Option<f32> {
    let p = PROFILE.lock().unwrap_or_else(|e| e.into_inner());
    let (_, left, per, cols) = p.iter().find(|b| b.0 == hwnd.0 as isize)?;
    let col = |x: f32| (((x - left) / per).floor().max(0.0) as usize).min(cols.len() - 1);
    let (a, b) = (col(x0), col(x1.max(x0)));
    Some(cols[a..=b].iter().sum::<f32>() / (b - a + 1) as f32)
}

/// Update `key`'s brightness profile from a BGRA grab `w` x `h` covering `width_px` screen px from
/// screen x `left` (smoothed like the average).
fn update_profile(key: isize, left: f32, width_px: f32, bgra: &[u8], w: usize, h: usize) {
    if w == 0 || h == 0 || bgra.len() < w * h * 4 {
        return;
    }
    let muted = params().calm;
    let mut cols = vec![0.0f32; PROFILE_COLS];
    let mut n = vec![0u32; PROFILE_COLS];
    let ystep = (h / 6).max(1);
    let xstep = (w / (PROFILE_COLS * 4)).max(1);
    for y in (0..h).step_by(ystep) {
        for x in (0..w).step_by(xstep) {
            let i = (y * w + x) * 4;
            let mut c = [bgra[i + 2] as f32, bgra[i + 1] as f32, bgra[i] as f32];
            if muted {
                c = calm(c); // the text colour is picked for the glass as it is drawn
            }
            let l = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
            let c = (x * PROFILE_COLS / w).min(PROFILE_COLS - 1);
            cols[c] += l;
            n[c] += 1;
        }
    }
    for (c, k) in cols.iter_mut().zip(&n) {
        *c /= (*k).max(1) as f32;
    }
    let mut p = PROFILE.lock().unwrap_or_else(|e| e.into_inner());
    let per = width_px / PROFILE_COLS as f32;
    match p.iter_mut().find(|e| e.0 == key) {
        Some(e) => {
            e.1 = left;
            e.2 = per;
            for (o, v) in e.3.iter_mut().zip(&cols) {
                *o = *o * 0.75 + v * 0.25;
            }
        }
        None => p.push((key, left, per, cols)),
    }
}

/// Mean of a sparse sample of BGRA pixels, as RGB.
fn mean_rgb(bgra: &[u8]) -> [u8; 3] {
    let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
    for px in bgra.chunks_exact(4).step_by(53) {
        b += px[0] as u64;
        g += px[1] as u64;
        r += px[2] as u64;
        n += 1;
    }
    if n == 0 {
        return [0, 0, 0];
    }
    [(r / n) as u8, (g / n) as u8, (b / n) as u8]
}

pub static SHOW_IN_CAPTURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

fn capturable() -> bool {
    SHOW_IN_CAPTURE.load(std::sync::atomic::Ordering::Relaxed) || std::env::var_os("LGW_CAPTURABLE").is_some()
}

fn set_affinity(hwnd: HWND, exclude: bool) {
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, if exclude { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
    }
}

/// Paint liquid glass filling the current viewport, under everything drawn after it, for window
/// `hwnd`. `on` = setting enabled; `live` = keep following the desktop. Returns false when the
/// glass is off (the caller paints its flat tint over the acrylic instead).
/// `id` names the texture (one per dock / popup).
pub fn paint(ctx: &egui::Context, id: &str, hwnd: HWND, on: bool, live: bool, tint: Color32) -> bool {
    paint_shaped(ctx, id, hwnd, on, live, tint, None)
}

/// `paint` with the glass shape: `radius` = None keeps Windows' 8 px rounding, Some(r) draws a
/// rounded rect of radius `r` points (pill / square) itself, with DWM rounding off.
pub fn paint_shaped(ctx: &egui::Context, id: &str, hwnd: HWND, on: bool, live: bool, tint: Color32, radius: Option<f32>) -> bool {
    let key = hwnd.0 as isize;
    let mut targets = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    let i = targets.iter().position(|t| t.hwnd == key);
    if !on {
        if let Some(i) = i {
            targets.remove(i);
            set_mode(hwnd, false);
        }
        shape_region(hwnd, None);
        return false;
    }
    let i = match i {
        Some(i) => i,
        None => {
            if !set_mode(hwnd, true) {
                return false;
            }
            if CTX.set(ctx.clone()).is_ok() {
                std::thread::Builder::new().name("liquid-glass".into()).spawn(run).ok();
            }
            targets.push(Target { hwnd: key, ppp: 1.0, corner: 8.0, clip: false, tint: [0; 4], live, seen: Instant::now(), out: None, frame: None });
            targets.len() - 1
        }
    };
    let t = &mut targets[i];
    // Game mode: no grabs at all behind a fullscreen game (popups opened over it keep their last glass).
    let live = live && !crate::game_paused();
    (t.ppp, t.tint, t.live, t.seen) = (ctx.pixels_per_point(), tint.to_srgba_unmultiplied(), live, Instant::now());
    (t.corner, t.clip) = match radius {
        Some(r) => (r * t.ppp, true),
        None => (8.0 * ctx.native_pixels_per_point().unwrap_or(1.0), false),
    };
    dwm_corner(hwnd, !t.clip);
    // The dock's window has per-pixel alpha (DirectComposition): nothing to cut.
    let alpha = id == "dock" && egui_wgpu::composition::ACTIVE.load(Ordering::Relaxed);
    // Else the GPU glass smooths its own edge, so the cut stays about 2 px clear of it (GDI's
    // arcs are not exact circles either); what is left over shows the desktop.
    let slack = if GPU.load(Ordering::Relaxed) { 5.0 * t.ppp } else { 0.0 };
    shape_region(hwnd, (t.clip && !alpha).then_some(if t.corner > 8.0 * t.ppp { t.corner - slack } else { t.corner }));
    if GPU.load(Ordering::Relaxed) {
        let (frame, corner, clip) = (t.frame.clone(), t.corner, t.clip);
        drop(targets);
        let painter = ctx.layer_painter(LayerId::background());
        let screen = ctx.screen_rect();
        let (Some(f), Some(win)) = (frame, client_rect(hwnd)) else {
            painter.rect_filled(screen, radius.unwrap_or(RADIUS), tint.gamma_multiply(fade_of(key)));
            return true;
        };
        // The window's position *now* against where the grab was taken: the backdrop stays fixed
        // to the desktop while the window moves, and the lens always fits the current size.
        let (ppp, p, c) = (ctx.pixels_per_point(), params(), tint.to_srgba_unmultiplied());
        let n = |v: u8| v as f32 / 255.0;
        let frosted = FROSTED.lock().unwrap_or_else(|e| e.into_inner()).contains(&key);
        let g = BULGE.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|b| b.0 == key).map_or([0.0; 4], |b| b.1);
        #[rustfmt::skip]
        let u = [
            0.0, 0.0, ppp, corner,
            clip as u8 as f32 * if alpha { 3.0 } else if id == "dock" && crate::genie::SHADOW_ON.load(Ordering::Relaxed) { 2.0 } else { 1.0 }, max_refract(p.refract * ppp, (win.bottom - win.top) as f32, REFRACT_MAX * ppp), p.rim, if p.prism { PRISM * ppp } else { 0.0 },
            (win.left - f.cap.0) as f32, (win.top - f.cap.1) as f32, f.ext.0 as f32, f.ext.1 as f32,
            (f.fw * 4) as f32, (f.fh * 4) as f32, if frosted { veil(c[3]) } else { cleared(veil(c[3]) * if p.thick { 0.35 } else { 1.0 }, p.clear) }, SRGB.load(Ordering::Relaxed) as u8 as f32,
            n(c[0]), n(c[1]), n(c[2]), p.calm as u8 as f32,
            MENISCUS * ppp, SHADOW * ppp, if frosted { 0.15 } else { CLARITY }, if frosted { 0.0 } else { p.clear.max(0.0) },
            g[0], g[1], g[2], g[3],
            p.gloss, if frosted { 0.0 } else { (1.0 - p.blur as f32 / 4.0).clamp(0.0, 1.0) }, fade_of(key),
            if p.thick && !frosted { (0.32 * (win.bottom - win.top) as f32).min(24.0 * ppp) } else { 0.0 },
        ];
        painter.add(egui_wgpu::Callback::new_paint_callback(screen, Glass { key, frame: f, u }));
        return true;
    }
    let img = t.out.take();
    drop(targets);

    let tex_id = egui::Id::new(("liquid-glass", id));
    let mut tex = ctx.data(|d| d.get_temp::<(isize, TextureHandle)>(tex_id));
    if let Some(img) = img {
        match &mut tex {
            Some((k, t)) => {
                *k = key;
                t.set(img, TextureOptions::LINEAR);
            }
            None => tex = Some((key, ctx.load_texture(format!("liquid-glass-{id}"), img, TextureOptions::LINEAR))),
        }
        ctx.data_mut(|d| d.insert_temp(tex_id, tex.clone().unwrap()));
    }
    let painter = ctx.layer_painter(LayerId::background());
    let screen = ctx.screen_rect();
    match tex {
        // A texture of an earlier window (a popup opened again) would show the old backdrop.
        Some((k, t)) if k == key => {
            painter.image(t.id(), screen, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        _ => {
            painter.rect_filled(screen, radius.unwrap_or(RADIUS), tint);
        }
    }
    true
}

/// GDI grab buffer of one window, reused while its size stays the same.
struct Grab {
    dc: HDC,
    bmp: HBITMAP,
    bits: *mut u8,
    w: i32,
    h: i32,
    /// Hash of the last rendered pixels + placement, of the placement alone, and when it last
    /// changed / was checked.
    hash: u64,
    place: u64,
    changed: Instant,
    checked: Instant,
    /// Last render, and until when moves / resizes keep the full rate.
    rendered: Instant,
    fast_until: Instant,
    /// Sparse sample of the pixels last rendered.
    sample: Vec<u8>,
}

impl Grab {
    /// Copy the screen under `cap` into the grab.
    unsafe fn shoot(&self, cap: &RECT) {
        let screen = GetDC(None);
        let _ = BitBlt(self.dc, 0, 0, self.w, self.h, Some(screen), cap.left, cap.top, SRCCOPY);
        ReleaseDC(None, screen);
    }

    fn new(w: i32, h: i32) -> Option<Grab> {
        unsafe {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let dc = CreateCompatibleDC(None);
            SelectObject(dc, bmp.into());
            let long_ago = Instant::now() - Duration::from_secs(10);
            Some(Grab { dc, bmp, bits: bits as *mut u8, w, h, hash: 0, place: 0, changed: long_ago, checked: long_ago, rendered: long_ago, fast_until: long_ago, sample: Vec::new() })
        }
    }

    /// Mean absolute difference (0..255) of a sparse pixel sample against the last render's;
    /// `keep` stores this sample as the new reference.
    fn drift(&mut self, keep: bool) -> f32 {
        let b = self.pixels();
        let cur: Vec<u8> = b.chunks_exact(4).step_by(13).flat_map(|c| [c[0], c[1], c[2]]).collect();
        let d = if cur.len() == self.sample.len() {
            cur.iter().zip(&self.sample).map(|(a, b)| a.abs_diff(*b) as u32).sum::<u32>() as f32 / cur.len().max(1) as f32
        } else {
            255.0
        };
        if keep {
            self.sample = cur;
        }
        d
    }

    fn pixels(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits, (self.w * self.h * 4) as usize) }
    }
}

impl Drop for Grab {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bmp.into());
        }
    }
}

fn hash(bytes: &[u8], seed: u64) -> u64 {
    let mut h = seed ^ 0xcbf2_9ce4_8422_2325;
    for c in bytes.chunks_exact(8) {
        h = (h ^ u64::from_le_bytes(c.try_into().unwrap())).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Client rect of `hwnd` in screen px, None when gone / hidden / minimised.
fn client_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut r = RECT::default();
        GetClientRect(hwnd, &mut r).ok()?;
        let mut p = POINT::default();
        ClientToScreen(hwnd, &mut p).ok().ok()?;
        (r.right > 0 && r.bottom > 0).then(|| RECT { left: p.x, top: p.y, right: p.x + r.right, bottom: p.y + r.bottom })
    }
}

/// The capture thread: grab, and render when anything changed.
fn run() {
    let ctx = CTX.get().unwrap().clone();
    if GPU.load(Ordering::Relaxed) {
        run_dda(&ctx);
        crate::life_log("liquid: Desktop Duplication unavailable, GDI capture");
    }
    let mut grabs: Vec<(isize, Grab)> = Vec::new();
    // Lens per window, keyed by (window, w, h, ppp).
    let mut lenses: Vec<((isize, usize, usize, u32), Vec<Lens>)> = Vec::new();
    loop {
        // Snapshot the targets; forget windows not painted for a while (closed popups).
        let jobs: Vec<(isize, f32, f32, bool, [u8; 4])> = {
            let mut t = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
            t.retain(|t| t.seen.elapsed() < Duration::from_secs(2));
            t.iter().filter(|t| t.live).map(|t| (t.hwnd, t.ppp, t.corner, t.clip, t.tint)).collect()
        };
        let par = params();
        let par_bits = (par.blur as u32) ^ par.refract.to_bits().rotate_left(3) ^ par.rim.to_bits().rotate_left(11) ^ par.prism as u32;
        grabs.retain(|g| jobs.iter().any(|j| j.0 == g.0));
        lenses.retain(|l| jobs.iter().any(|j| j.0 == l.0 .0));
        let mut fresh = false;
        for (key, ppp, corner, clip, tint) in jobs {
            let hwnd = HWND(key as _);
            let Some(win) = client_rect(hwnd) else { continue };
            let show = capturable();
            let mut affinity = 0u32;
            if unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }.is_err() {
                continue;
            }
            // Setting changed live: follow it.
            let excluded = affinity == WDA_EXCLUDEFROMCAPTURE.0;
            if show && excluded {
                set_affinity(hwnd, false);
            } else if !show && !excluded {
                set_affinity(hwnd, true);
            }
            // Window + margin, clamped to the virtual screen.
            let (vx, vy, vw, vh) = unsafe {
                (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN))
            };
            let cap = RECT {
                left: (win.left - MARGIN).max(vx),
                top: (win.top - MARGIN).max(vy),
                right: (win.right + MARGIN).min(vx + vw),
                bottom: (win.bottom + MARGIN).min(vy + vh),
            };
            let (cw, ch) = (cap.right - cap.left, cap.bottom - cap.top);
            if cw < 2 || ch < 2 {
                continue;
            }
            let gi = match grabs.iter().position(|g| g.0 == key && g.1.w == cw && g.1.h == ch) {
                Some(i) => i,
                None => {
                    grabs.retain(|g| g.0 != key);
                    let Some(g) = Grab::new(cw, ch) else { continue };
                    grabs.push((key, g));
                    grabs.len() - 1
                }
            };
            let g = &mut grabs[gi].1;
            // A static desktop is re-checked 5x a second, a changing one ~30x.
            let place = [
                win.left, win.top, win.right, win.bottom, cap.left, cap.top, ppp.to_bits() as i32, i32::from_le_bytes(tint),
                par_bits as i32, corner.to_bits() as i32 ^ clip as i32,
            ];
            let seed = hash(&place.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>(), 0);
            // Same place, nothing changed for a second and checked < 200 ms ago: skip.
            let moved = seed != g.place;
            let recheck = Duration::from_millis(if show { 1000 } else { 200 });
            if !moved && g.changed.elapsed() > Duration::from_secs(1) && g.checked.elapsed() < recheck {
                continue;
            }
            // Capturable mode: every grab hides the window from capture for a composition frame, so
            // never grab more than 4x a second (except right after a move) — recordings and
            // screenshots then see the dock ~94 % of the time instead of flickering during changes.
            if show && !moved && g.checked.elapsed() < Duration::from_millis(250) {
                continue;
            }
            // Full rate for half a second after a move / resize; a continuously changing backdrop
            // (animated wallpaper) is re-rendered at ~4 fps (under 2 fps for big windows), which the
            // blurred frost does not show.
            if moved {
                g.place = seed;
                g.fast_until = Instant::now() + Duration::from_millis(500);
            }
            let big = (win.right - win.left) as i64 * (win.bottom - win.top) as i64 > 400_000;
            let gap = if big && !GPU.load(Ordering::Relaxed) { 600 } else { 250 };
            let slow = Instant::now() > g.fast_until;
            if slow && g.rendered.elapsed() < Duration::from_millis(gap) {
                continue;
            }
            g.checked = Instant::now();
            unsafe {
                // Never grab a window that would show up in its own backdrop: in capturable mode it
                // is excluded just for this grab (DwmFlush waits for the composition that drops it).
                if show {
                    set_affinity(hwnd, true);
                    let _ = DwmFlush();
                }
                g.shoot(&cap);
                if show {
                    set_affinity(hwnd, false);
                }
            }
            {
                // Smoothed (EMA) and quantised to 16 levels: an animated wallpaper must not change the
                // tint (part of the render key) every frame and pin the loop at full rate.
                let avg = mean_rgb(g.pixels());
                update_profile(key, cap.left as f32, cw as f32, g.pixels(), cw as usize, ch as usize);
                let mut b = BACKDROP.lock().unwrap_or_else(|e| e.into_inner());
                let prev = b.iter().find(|e| e.0 == key).map(|e| e.1);
                let mix = |o: u8, n: u8| ((o as u32 * 7 + n as u32) / 8) as u8;
                let smooth = prev.map_or(avg, |p| [mix(p[0], avg[0]), mix(p[1], avg[1]), mix(p[2], avg[2])]);
                b.retain(|e| e.0 != key);
                b.push((key, smooth));
            }
            let h = hash(g.pixels(), seed);
            if h == g.hash {
                continue;
            }
            // Under a barely visible drift (mean < 2 / 255), keep the old glass.
            if slow && g.drift(false) < 2.0 {
                continue;
            }
            g.drift(true);
            (g.hash, g.place) = (h, seed);
            g.changed = Instant::now();
            g.rendered = g.changed;
            let sharp = Bgra { b: g.pixels(), w: cw as usize, h: ch as usize };
            if GPU.load(Ordering::Relaxed) {
                let (frost, fw, fh) = frost_quarter(&sharp);
                fresh |= publish(key, &cap, sharp.b.to_vec(), cw as u32, ch as u32, 1, frost, fw, fh);
                continue;
            }
            let mut frost = sharp.half();
            for _ in 0..3 {
                box_blur(&mut frost, par.blur);
            }
            let (w, h) = ((win.right - win.left) as usize, (win.bottom - win.top) as usize);
            let off = ((win.left - cap.left) as f32, (win.top - cap.top) as f32);
            let lk = (key, w, h, ppp.to_bits() ^ corner.to_bits().rotate_left(7) ^ par_bits.rotate_left(17) ^ clip as u32);
            let li = match lenses.iter().position(|l| l.0 == lk) {
                Some(i) => i,
                None => {
                    lenses.retain(|l| l.0 .0 != key);
                    lenses.push((lk, lens(w, h, ppp, corner, clip, &par)));
                    lenses.len() - 1
                }
            };
            // Big frames shade in bands on scoped threads (a changing desktop costs ~1/N of the wall
            // time); small ones inline, where spawning threads costs more than the work. A persistent
            // pool was not worth it: scoped spawns only happen on a *changed* big frame (<= 30 / s).
            let l = &lenses[li].1;
            let px: Vec<Color32> = match band_count(l.len()) {
                1 => shade(&sharp, &frost, off, l, tint),
                n => std::thread::scope(|sc| {
                    let bands: Vec<_> = l.chunks(l.len().div_ceil(n).max(1)).map(|c| sc.spawn(|| shade(&sharp, &frost, off, c, tint))).collect();
                    bands.into_iter().flat_map(|b| b.join().unwrap_or_default()).collect()
                }),
            };
            if px.len() != w * h {
                continue;
            }
            if let Some(t) = TARGETS.lock().unwrap_or_else(|e| e.into_inner()).iter_mut().find(|t| t.hwnd == key) {
                t.out = Some(ColorImage::new([w, h], px));
                fresh = true;
            }
        }
        if fresh {
            ctx.request_repaint();
        }
        std::thread::sleep(Duration::from_millis(33));
    }
}

// ---------------------------------------------------------------- GPU glass
//
// Same look as `lens` + `shade`, but per pixel in a fragment shader (like Android's AGSL / RenderEffect
// glass): the capture thread only grabs and makes a small blurred copy, and the lens is evaluated every
// frame for the window's current size and screen position.

/// The wgpu renderer is up (`init_gpu`): glass is shaded on the GPU. Off with OpenGL (`LGW_GLOW`).
static GPU: AtomicBool = AtomicBool::new(false);
/// The framebuffer is sRGB (egui writes gamma-space colours into a non-sRGB one normally).
static SRGB: AtomicBool = AtomicBool::new(false);
static GEN: AtomicU64 = AtomicU64::new(1);
/// Glass bulge per window: [x, y, radius, strength] in window px (see `set_bulge`).
static BULGE: Mutex<Vec<(isize, [f32; 4])>> = Mutex::new(Vec::new());

/// Glass opacity per window, 0..1 (see `set_fade`); absent = 1.
static FADE: Mutex<Vec<(isize, f32)>> = Mutex::new(Vec::new());

/// Glass of `hwnd` drawn at `opacity` (0..1): popups fade their glass in with their content.
pub fn set_fade(hwnd: HWND, opacity: f32) {
    let mut f = FADE.lock().unwrap_or_else(|e| e.into_inner());
    f.retain(|e| e.0 != hwnd.0 as isize);
    if opacity < 0.999 {
        f.push((hwnd.0 as isize, opacity.clamp(0.0, 1.0)));
    }
}

/// Windows whose glass is always heavily frosted, whatever the blur setting (the Start menu: its
/// lists must read over anything behind).
static FROSTED: Mutex<Vec<isize>> = Mutex::new(Vec::new());

pub fn set_frosted(hwnd: HWND) {
    let mut f = FROSTED.lock().unwrap_or_else(|e| e.into_inner());
    if !f.contains(&(hwnd.0 as isize)) {
        f.push(hwnd.0 as isize);
    }
}

fn fade_of(key: isize) -> f32 {
    FADE.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|e| e.0 == key).map_or(1.0, |e| e.1)
}

/// The glass of `hwnd` has its first backdrop (GPU path), so it shows real glass, not the flat
/// stand-in tint: popups wait for it before animating in.
pub fn ready(hwnd: HWND) -> bool {
    !GPU.load(Ordering::Relaxed) || TARGETS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|t| t.hwnd == hwnd.0 as isize && t.frame.is_some())
}

/// A glass lens swelling at (x, y) window px with `radius` px, `strength` 0..1 (0 = none): the
/// desktop under it is magnified and its rim catches the light. GPU glass only.
pub fn set_bulge(hwnd: HWND, x: f32, y: f32, radius: f32, strength: f32) {
    let mut b = BULGE.lock().unwrap_or_else(|e| e.into_inner());
    b.retain(|e| e.0 != hwnd.0 as isize);
    if strength > 0.001 {
        b.push((hwnd.0 as isize, [x, y, radius, strength]));
    }
}

/// One grab for the GPU path: the desktop round the window (BGRA `w` x `h`, covering `ext` grab px
/// from screen origin `cap`) and its quarter-resolution copy (BGRA, `fw` x `fh`) for the frost.
struct Frame {
    /// `blur_frost` radius `frost` was made with.
    radius: usize,
    gen: u64,
    cap: (i32, i32),
    ext: (u32, u32),
    sharp: Vec<u8>,
    w: u32,
    h: u32,
    frost: Vec<u8>,
    fw: u32,
    fh: u32,
}

/// Hand a grab of `cap` to window `key`: `sharp` (BGRA `sw` x `sh`, every `k`-th grab px) and the
/// frost source (BGRA `fw` x `fh`, every 4th). Updates its backdrop average and GPU frame. False
/// when the window is gone.
#[allow(clippy::too_many_arguments)]
fn publish(key: isize, cap: &RECT, sharp: Vec<u8>, sw: u32, sh: u32, k: u32, frost: Vec<u8>, fw: u32, fh: u32) -> bool {
    if sharp.len() < (sw * sh * 4) as usize || frost.len() < (fw * fh * 4) as usize {
        return false;
    }
    let settled = {
        // Smoothed (EMA) and quantised by `backdrop_avg`: an animated wallpaper must not flicker the tint.
        let avg = mean_rgb(&frost);
        update_profile(key, cap.left as f32, (cap.right - cap.left) as f32, &frost, fw as usize, fh as usize);
        let mut b = BACKDROP.lock().unwrap_or_else(|e| e.into_inner());
        let prev = b.iter().find(|e| e.0 == key).map(|e| e.1);
        let mix = |o: u8, n: u8| ((o as u32 * 7 + n as u32) / 8) as u8;
        let smooth = prev.map_or(avg, |p| [mix(p[0], avg[0]), mix(p[1], avg[1]), mix(p[2], avg[2])]);
        b.retain(|e| e.0 != key);
        b.push((key, smooth));
        prev == Some(smooth)
    };
    let radius = frost_radius(key, &params());
    // A dirty rect with the same pixels in it (Windows reports plenty): nothing to blur or draw again.
    let same = |t: &Target| t.frame.as_ref().is_some_and(|o| o.radius == radius && o.cap == (cap.left, cap.top) && o.ext == (sw * k, sh * k) && o.sharp == sharp);
    if settled && TARGETS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|t| t.hwnd == key && same(t)) {
        return false;
    }
    let frost = blur_frost(&frost, fw as usize, fh as usize, radius);
    let f = Frame { radius, gen: GEN.fetch_add(1, Ordering::Relaxed), cap: (cap.left, cap.top), ext: (sw * k, sh * k), sharp, w: sw, h: sh, frost, fw, fh };
    let mut t = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(t) = t.iter_mut().find(|t| t.hwnd == key) else { return false };
    t.frame = Some(Arc::new(f));
    true
}

/// One GDI grab as the GPU glass's backdrop. The window is out of capture just for the grab.
fn gdi_backdrop(key: isize, win: &RECT) -> bool {
    let (vx, vy, vw, vh) = unsafe {
        (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN))
    };
    let cap = RECT {
        left: (win.left - MARGIN).max(vx),
        top: (win.top - MARGIN).max(vy),
        right: (win.right + MARGIN).min(vx + vw),
        bottom: (win.bottom + MARGIN).min(vy + vh),
    };
    let (w, h) = (cap.right - cap.left, cap.bottom - cap.top);
    if w < 2 || h < 2 {
        return false;
    }
    let Some(g) = Grab::new(w, h) else { return false };
    let hwnd = HWND(key as _);
    let mut before = 0u32;
    unsafe {
        let _ = GetWindowDisplayAffinity(hwnd, &mut before);
        set_affinity(hwnd, true);
        let _ = DwmFlush();
        g.shoot(&cap);
    }
    set_affinity(hwnd, before == WDA_EXCLUDEFROMCAPTURE.0);
    let sharp = Bgra { b: g.pixels(), w: w as usize, h: h as usize };
    let (frost, fw, fh) = frost_quarter(&sharp);
    publish(key, &cap, sharp.b.to_vec(), w as u32, h as u32, 1, frost, fw, fh)
}

/// GPU-path capture on Desktop Duplication: the backdrop follows the desktop at its own frame rate
/// (an animated wallpaper stays fluid) and is read only when it or the window changed. Returns when
/// duplication is unavailable; the GDI loop takes over.
/// Desktop Duplication anew; it can fail for a moment after a mode change (`None` after 5 s).
fn new_dup() -> Option<crate::dda::Dup> {
    let t = Instant::now();
    loop {
        if let Some(d) = crate::dda::Dup::new() {
            return Some(d);
        }
        if t.elapsed() > Duration::from_secs(5) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn run_dda(ctx: &egui::Context) {
    let Some(mut dup) = crate::dda::Dup::new() else { return };
    // Per window: the last region read and its blur, whether the desktop under it changed since,
    // when it was read, and whether it is left out of duplication.
    struct Seen {
        key: isize,
        cap: RECT,
        blur: usize,
        pending: bool,
        read: Instant,
        dda_excluded: bool,
    }
    let mut seen: Vec<Seen> = Vec::new();
    // Last pass with a read pending or a window moving; a still desktop then waits longer.
    let mut active = Instant::now();
    // Last pass, and last time a glass window appeared, moved or changed size.
    let (mut looked, mut moving) = (Instant::now(), Instant::now());
    loop {
        let jobs: Vec<isize> = {
            let mut t = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
            t.retain(|t| t.seen.elapsed() < Duration::from_secs(2));
            t.iter().filter(|t| t.live).map(|t| t.hwnd).collect()
        };
        seen.retain(|s| jobs.contains(&s.key));
        dup.retain(&jobs);
        if jobs.is_empty() {
            std::thread::sleep(Duration::from_millis(100));
            // Game mode: an open duplication costs the game frames (no direct flip, a copy of every
            // frame) even when nobody reads it.
            if crate::game_paused() {
                drop(dup);
                while crate::game_paused() {
                    std::thread::sleep(Duration::from_millis(250));
                }
                let Some(d) = new_dup() else { return };
                dup = d;
            }
            continue;
        }
        // Blocks until the desktop changes; at most 16 ms while idle (window moves are still
        // followed), 4 ms while a read waits for the rate cap or a window is moving, 50 ms after a
        // second with nothing to do (a still desktop: fewer wake-ups and Win32 calls per window).
        let busy = seen.iter().any(|s| s.pending || s.read.elapsed() < Duration::from_millis(100));
        if busy || jobs.iter().any(|k| !seen.iter().any(|s| s.key == *k)) {
            active = Instant::now();
        }
        let idle = if active.elapsed() < Duration::from_secs(1) { 16 } else { 50 };
        // Windows gathers changes into the next frame by itself: with no window moving, 60 looks a
        // second are plenty, however fast a game or video elsewhere on the screen runs.
        let still = moving.elapsed() > Duration::from_millis(300);
        if still && looked.elapsed() < Duration::from_millis(16) {
            std::thread::sleep(Duration::from_millis(16).saturating_sub(looked.elapsed()));
        }
        looked = Instant::now();
        let dirty = dup.next(if busy { 4 } else { idle });
        if dup.stale() {
            // Monitors or their modes changed: duplicate the new set of outputs. Duplication can
            // fail for a moment after a mode change; give it a few seconds before GDI takes over.
            drop(dup);
            let Some(d) = new_dup() else { return };
            dup = d;
            seen.iter_mut().for_each(|s| s.pending = true);
            continue;
        }
        let blur = frost_radius(0, &params());
        let mut fresh = false;
        for key in jobs {
            let hwnd = HWND(key as _);
            let Some(win) = client_rect(hwnd) else { continue };
            let i = match seen.iter().position(|s| s.key == key) {
                Some(i) => i,
                None => {
                    let long_ago = Instant::now() - Duration::from_secs(1);
                    seen.push(Seen { key, cap: RECT::default(), blur, pending: true, read: long_ago, dda_excluded: crate::dda::exclude(hwnd) });
                    seen.len() - 1
                }
            };
            let s = &mut seen[i];
            // The read queued on an earlier pass, once the GPU has done it.
            if let Some((c, r)) = dup.collect(key) {
                fresh |= publish(key, &c, r.half, r.hw, r.hh, 2, r.quarter, r.qw, r.qh);
            }
            // Out of duplication: free to show in screenshots. Without WCA_EXCLUDED_FROM_DDA (old
            // Windows), only the capture exclusion keeps the glass from seeing itself.
            let mut affinity = 0u32;
            if unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }.is_ok() {
                let exclude = !s.dda_excluded || !capturable();
                if exclude != (affinity == WDA_EXCLUDEFROMCAPTURE.0) {
                    set_affinity(hwnd, exclude);
                }
            }
            let Some(o) = dup.output_rect(&win) else {
                // Duplication is open but Windows has sent no frame yet (it sends none while nobody
                // uses the PC): without this the glass stays black until one comes.
                if s.read.elapsed() > Duration::from_secs(1) {
                    s.read = Instant::now();
                    fresh |= gdi_backdrop(key, &win);
                }
                continue;
            };
            let cap = RECT {
                left: (win.left - MARGIN).max(o.left),
                top: (win.top - MARGIN).max(o.top),
                right: (win.right + MARGIN).min(o.right),
                bottom: (win.bottom + MARGIN).min(o.bottom),
            };
            if cap.right - cap.left < 2 || cap.bottom - cap.top < 2 {
                continue;
            }
            // Read only when the desktop under this window changed (Windows' own dirty rects), the
            // window moved or the blur changed. A moving window (a popup opening) follows at once;
            // changes under a still one at most 30 times a second: the backdrop is blurred, and each
            // new one costs a read-back and a dock frame.
            let moved = cap != s.cap;
            if moved {
                moving = Instant::now();
            }
            s.pending |= moved || blur != s.blur || dirty.iter().any(|d| crate::dda::overlap(d, &cap));
            let gap = if moved { Duration::from_micros(4100) } else { Duration::from_micros(33_300) };
            if !s.pending || s.read.elapsed() < gap {
                continue;
            }
            if !dup.submit(key, &cap) {
                continue;
            }
            (s.cap, s.blur, s.pending, s.read) = (cap, blur, false, Instant::now());
        }
        if fresh {
            // Not `request_repaint()`: egui paints twice for each zero-delay request; one frame per
            // new backdrop halves the dock's work at a 240 Hz backdrop.
            ctx.request_repaint_after(Duration::from_micros(1));
        }
    }
}

/// 4x4 box-filtered quarter-resolution BGRA copy of the grab; the shader blurs it into the frost.
fn frost_quarter(src: &Bgra) -> (Vec<u8>, u32, u32) {
    let (w, h) = ((src.w / 4).max(1), (src.h / 4).max(1));
    let px: Vec<[f32; 3]> = (0..w * h)
        .map(|i| {
            let (x0, y0) = (i % w * 4, i / w * 4);
            let (x1, y1) = ((x0 + 4).min(src.w), (y0 + 4).min(src.h));
            let mut s = [0.0f32; 3];
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = src.px(x, y);
                    (0..3).for_each(|k| s[k] += p[k]);
                }
            }
            let n = ((x1 - x0) * (y1 - y0)).max(1) as f32;
            s.map(|v| v / n)
        })
        .collect();
    let bytes = px.iter().flat_map(|p| [p[2] as u8, p[1] as u8, p[0] as u8, 255]).collect();
    (bytes, w as u32, h as u32)
}

/// Blur of the frost of window `key`: twice the box radius, in quarter-resolution texels. Thick glass is always
/// frosted: what is behind it shows as colours and soft shapes, not as lines and letters.
fn frost_radius(key: isize, p: &Params) -> usize {
    let blur = if FROSTED.lock().unwrap_or_else(|e| e.into_inner()).contains(&key) {
        p.blur.max(10)
    } else if p.thick {
        p.blur + 6
    } else {
        p.blur
    };
    blur.max(2)
}

/// The quarter-resolution BGRA picture blurred by three box passes (~ a Gaussian): every pixel
/// counts, so small bright things melt instead of leaving a grid of copies as sparse shader taps did.
/// `r2` = twice the radius: an odd one widens the middle pass, else every other blur step did nothing.
fn blur_frost(bgra: &[u8], w: usize, h: usize, r2: usize) -> Vec<u8> {
    let mut img = Img { w, h, px: bgra[..w * h * 4].chunks_exact(4).map(|p| [p[0] as f32, p[1] as f32, p[2] as f32]).collect() };
    [r2 / 2, r2.div_ceil(2), r2 / 2].into_iter().for_each(|r| box_blur(&mut img, r));
    img.px.iter().flat_map(|p| [p[0].round() as u8, p[1].round() as u8, p[2].round() as u8, 255]).collect()
}

/// Port of `lens` + `shade`. Uniforms: a = size px, ppp, corner px; b = clip, refract px, rim, prism px;
/// c = window origin in the grab, grab size; d = frost size in grab px, veil, sRGB; tint; e = meniscus,
/// shadow, clarity, transparency (0..1: from the frost to the desktop as it is).
const GLASS_WGSL: &str = r#"
struct U { a: vec4<f32>, b: vec4<f32>, c: vec4<f32>, d: vec4<f32>, tint: vec4<f32>, e: vec4<f32>, g: vec4<f32>, h: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var sharp_t: texture_2d<f32>;
@group(0) @binding(2) var frost_t: texture_2d<f32>;
@group(0) @binding(3) var samp: sampler;

@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

fn sd(p: vec2<f32>, b: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - b + vec2<f32>(r);
    // Thick glass: corners that ease into the sides (superellipse) instead of plain arcs.
    let c = max(q, vec2<f32>(0.0));
    let round = select(length(c), pow(pow(c.x, 2.5) + pow(c.y, 2.5), 0.4), u.h.w > 0.0);
    return round + min(max(q.x, q.y), 0.0) - r;
}

fn rimf(d: f32, men: f32) -> f32 {
    let s = clamp(-d / men, 0.0, 1.0);
    return 1.0 - sqrt(max(1.0 - (1.0 - s) * (1.0 - s), 0.0));
}

// The desktop already blurred (`blur_frost`), at quarter resolution.
fn frost(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(frost_t, samp, uv, 0.0).rgb;
}

fn look(q: vec2<f32>, sharp_mix: f32) -> vec3<f32> {
    let s = q + u.c.xy;
    let h = textureSampleLevel(sharp_t, samp, s / u.c.zw, 0.0).rgb;
    // h.y = clarity: a low blur setting shows the desktop clear instead of frosted.
    if (u.h.y >= 0.999 && u.h.w <= 0.0) { return h; }
    let f = frost(s / u.d.xy);
    // Thick glass: frosted, and only its curved rim bends a clearer picture, with the contrast of
    // lines and letters held down.
    if (u.h.w > 0.0) {
        let e = h - f;
        let m = max(max(abs(e.r), max(abs(e.g), abs(e.b))), 0.001);
        return mix(f + e * min(1.0, 0.08 / m) * sharp_mix, h, u.e.w);
    }
    return mix(f, h, max(max(sharp_mix, u.h.y), u.e.w));
}

// `calm` in Rust: strong bright colours darkened under the text (tint.w = on).
fn calm(c: vec3<f32>) -> vec3<f32> {
    let chroma = max(c.r, max(c.g, c.b)) - min(c.r, min(c.g, c.b));
    let l = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
    let k = smoothstep(0.25, 0.6, chroma) * smoothstep(0.42, 0.7, l) * u.tint.w;
    return mix(c, vec3<f32>(l), 0.15 * k) * mix(1.0, min(l, 0.3) / max(l, 0.001), 0.75 * k);
}

@fragment fn fs(@builtin(position) fc: vec4<f32>) -> @location(0) vec4<f32> {
    let ppp = u.a.z;
    let b = u.a.xy * 0.5;
    let r = min(u.a.w, min(b.x, b.y));
    let x = fc.xy - b;
    let d0 = sd(x, b, r);
    let d = min(d0, -0.3);
    var alpha = 1.0;
    if (u.b.x > 0.5) { alpha = clamp(0.5 - d0, 0.0, 1.0); }
    // b.x = 3: the window has real alpha. Else the edge is smoothed against the desktop behind it instead (not
    // while a popup fades in), with the dock's own shadow on it (b.x = 2; `genie::shadow_at`).
    var desk = vec3<f32>(0.0);
    if (u.b.x > 0.5 && alpha < 1.0) { desk = textureSampleLevel(sharp_t, samp, (fc.xy + u.c.xy) / u.c.zw, 0.0).rgb; }
    if (u.b.x > 1.5) {
        let far = min(max(sd(x - vec2<f32>(0.0, 3.0 * ppp), b, r), 0.0) / (16.0 * ppp), 1.0);
        desk *= 1.0 - 0.38 * (1.0 - far) * (1.0 - far);
    }
    let solid = u.b.x > 0.5 && u.b.x < 2.5 && u.h.z >= 0.999;
    if (alpha <= 0.0 && !solid) { return vec4<f32>(0.0); }
    let g = vec2<f32>(sd(x + vec2<f32>(1.0, 0.0), b, r) - sd(x - vec2<f32>(1.0, 0.0), b, r),
                      sd(x + vec2<f32>(0.0, 1.0), b, r) - sd(x - vec2<f32>(0.0, 1.0), b, r));
    let n = g / max(length(g), 1e-6);
    let rf = max(rimf(d, u.e.x), 1e-6);
    // Thick glass (h.w = depth of its curved rim, px): refraction, dispersion, Fresnel, glare and
    // dark edge after liquid-glass-studio (MIT, (c) 2024 Charles Yin, LICENSE-liquid-glass-studio).
    let bev = u.h.w;
    let depth = -d;
    var bend = 0.0;
    if (bev > 0.0 && depth < bev) {
        // Snell: a ray meets the rounded rim at asin(x^2) and bends by a factor of 1.4.
        let xr = 1.0 - depth / bev;
        let ti = asin(clamp(xr * xr, 0.0, 1.0));
        bend = tan(ti - asin(sin(ti) / 1.4));
    }
    var k = pow(rf, 1.85) * u.b.y;
    if (bev > 0.0) { k = u.b.y * bend; }
    let ca = select(u.b.w * smoothstep(-6.0 * ppp, 0.0, d), 0.14 * k * min(u.b.w, 1.0), bev > 0.0);
    let inner = smoothstep(-u.e.y, 0.0, d);
    var shade = 1.0 - 0.18 * inner * inner * (0.5 + 0.5 * max(n.y, 0.0));
    let dt = dot(n, vec2<f32>(-0.6, -0.8));
    let lit = max(dt, 0.0);
    let back = max(-dt, 0.0);
    let fres = smoothstep(-2.0 * ppp, -0.3 * ppp, d);
    let edge = fres * (0.2 + 0.7 * lit + 0.25 * back);
    let lip = pow(rf, 1.3) * (1.0 - fres) * (0.38 * lit + 0.1 * back);
    let slant = x.x + 0.75 * b.x - 1.3 * x.y;
    let wide = 14.0 * ppp;
    let sheen = 0.07 * exp(-0.5 * slant * slant / (wide * wide)) * (1.0 - fres);
    // Gloss (h.x): a bright reflection band along the top that fades down the glass, a crisper
    // edge and a stronger slanted sheen, like polished glass under a light.
    let gl = u.h.x;
    let yb = clamp(fc.y / u.a.y, 0.0, 1.0);
    let band = 0.16 * gl * pow(1.0 - yb, 3.0) * (1.0 - 0.6 * fres);
    let spec = clamp(edge * (0.6 + 0.4 * gl), 0.0, 1.0);
    var white = clamp((1.0 - (1.0 - spec) * (1.0 - lip) * (1.0 - min(sheen * gl * 1.6, 0.5)) * (1.0 - band)) * u.b.z, 0.0, 1.0);
    var q = x - n * k + b;
    var sm = u.e.z * pow(rf, 0.8);
    if (bev > 0.0) {
        sm = max(sm, 0.5 * bend);
        let e = depth / ppp;
        let geo = clamp(pow(max(1.2 - 0.185 * e, 0.0), 5.0), 0.0, 1.0);
        // Light along the diagonal: bright rim at the upper left, a little less at the lower right,
        // a dark hairline in the two corners between.
        let diag = dot(n, vec2<f32>(-0.6, -0.8));
        let facing = diag * diag;
        let glare = clamp(pow(facing * 1.08 * select(0.8, 1.0, diag > 0.0), 1.1), 0.0, 1.0) * geo;
        shade = 1.0 - 0.35 * (1.0 - facing) * (1.0 - facing) * (1.0 - smoothstep(0.5, 1.5, e));
        let light = 0.75 * glare + 0.14 * geo;
        white = clamp(1.0 - (1.0 - clamp(light * u.b.z, 0.0, 0.95)) * (1.0 - band) * (1.0 - 0.035), 0.0, 1.0);
    }
    // Bulge: a glass lens under the hovered icon (g = centre, radius, strength). It magnifies the
    // desktop toward its centre, is clearer than the frost, and its rim and top catch the light.
    let bv = fc.xy - u.g.xy;
    let bd = length(bv);
    if (u.g.w > 0.0 && bd < u.g.z) {
        let t = 1.0 - bd / u.g.z;
        let dome = sqrt(max(1.0 - (bd / u.g.z) * (bd / u.g.z), 0.0));
        q = q - bv * (0.32 * u.g.w * dome);
        sm = max(sm, 0.45 * u.g.w * t);
        let ring = smoothstep(u.g.z - 4.0 * ppp, u.g.z - 1.2 * ppp, bd) * (1.0 - smoothstep(u.g.z - 1.2 * ppp, u.g.z, bd));
        let top = clamp(-bv.y / u.g.z, 0.0, 1.0) * t;
        white = clamp(white + u.g.w * (0.45 * ring + 0.16 * top * top), 0.0, 1.0);
    }
    var col: vec3<f32>;
    if (ca > 0.0) {
        let o = n * ca;
        col = vec3<f32>(look(q + o, sm).r, look(q, sm).g, look(q - o, sm).b);
    } else {
        col = look(q, sm);
    }
    let luma = dot(col, vec3<f32>(0.2126, 0.7152, 0.0722));
    col = clamp(mix(vec3<f32>(luma), col, 1.2 + 0.1 * gl), vec3<f32>(0.0), vec3<f32>(1.0));
    col = calm(col);
    col = mix(mix(col, u.tint.rgb, u.d.z), vec3<f32>(1.0), select(0.03, 0.0, bev > 0.0)) * shade;
    col = clamp(mix(col, vec3<f32>(1.0), white), vec3<f32>(0.0), vec3<f32>(1.0));
    if (solid) {
        col = mix(desk, col, alpha);
        alpha = 1.0;
    }
    if (u.d.w > 0.5) { col = pow(col, vec3<f32>(2.2)); }
    // h.z = window fade (popups animating in).
    let a = alpha * u.h.z;
    return vec4<f32>(col * a, a);
}
"#;

/// GPU state of all glass windows of this process, kept in egui-wgpu's callback resources.
struct Gpu {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    slots: Vec<Slot>,
}

/// One window's uniforms and textures (sharp, frost, their bind group).
struct Slot {
    key: isize,
    ubuf: wgpu::Buffer,
    tex: Option<(wgpu::Texture, wgpu::Texture, wgpu::BindGroup)>,
    gen: u64,
    used: Instant,
}

/// Switch glass to the GPU path. Call once with the app's wgpu render state.
pub fn init_gpu(rs: &egui_wgpu::RenderState) {
    let device = &rs.device;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("liquid-glass"), source: wgpu::ShaderSource::Wgsl(GLASS_WGSL.into()) });
    let tex = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
        count: None,
    };
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("liquid-glass"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            },
            tex(1),
            tex(2),
            wgpu::BindGroupLayoutEntry { binding: 3, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
        ],
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("liquid-glass"), bind_group_layouts: &[&layout], push_constant_ranges: &[] });
    // egui blends premultiplied colour.
    let blend = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add };
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("liquid-glass"),
        layout: Some(&pl),
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState { format: rs.target_format, blend: Some(wgpu::BlendState { color: blend, alpha: blend }), write_mask: wgpu::ColorWrites::ALL })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    });
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor { mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default() });
    rs.renderer.write().callback_resources.insert(Gpu { pipeline, layout, sampler, slots: Vec::new() });
    SRGB.store(rs.target_format.is_srgb(), Ordering::Relaxed);
    GPU.store(true, Ordering::Relaxed);
}

/// Paint callback of one glass window.
struct Glass {
    key: isize,
    frame: Arc<Frame>,
    u: [f32; 32],
}

impl egui_wgpu::CallbackTrait for Glass {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        sd: &egui_wgpu::ScreenDescriptor,
        _: &mut wgpu::CommandEncoder,
        res: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(Gpu { layout, sampler, slots, .. }) = res.get_mut::<Gpu>() else { return Vec::new() };
        // Closed popups' textures go after a few seconds.
        slots.retain(|s| s.key == self.key || s.used.elapsed() < Duration::from_secs(5));
        let i = match slots.iter().position(|s| s.key == self.key) {
            Some(i) => i,
            None => {
                let ubuf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("liquid-glass"),
                    size: (self.u.len() * 4) as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                slots.push(Slot { key: self.key, ubuf, tex: None, gen: 0, used: Instant::now() });
                slots.len() - 1
            }
        };
        let (s, f) = (&mut slots[i], &self.frame);
        s.used = Instant::now();
        if s.gen != f.gen {
            let fits = s.tex.as_ref().is_some_and(|(a, b, _)| (a.width(), a.height(), b.width(), b.height()) == (f.w, f.h, f.fw, f.fh));
            if !fits {
                let mk = |w, h| {
                    device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("liquid-glass"),
                        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Bgra8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    })
                };
                let (a, b) = (mk(f.w, f.h), mk(f.fw, f.fh));
                let view = |t: &wgpu::Texture| t.create_view(&Default::default());
                let (va, vb) = (view(&a), view(&b));
                let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("liquid-glass"),
                    layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: s.ubuf.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&va) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&vb) },
                        wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(sampler) },
                    ],
                });
                s.tex = Some((a, b, bg));
            }
            let (a, b, _) = s.tex.as_ref().unwrap();
            for (t, bytes, w, h) in [(a, &f.sharp, f.w, f.h), (b, &f.frost, f.fw, f.fh)] {
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo { texture: t, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                    bytes,
                    wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: Some(h) },
                    wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                );
            }
            s.gen = f.gen;
        }
        let mut u = self.u;
        (u[0], u[1]) = (sd.size_in_pixels[0] as f32, sd.size_in_pixels[1] as f32);
        queue.write_buffer(&s.ubuf, 0, &u.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>());
        Vec::new()
    }

    fn paint(&self, _: egui::PaintCallbackInfo, pass: &mut wgpu::RenderPass<'static>, res: &egui_wgpu::CallbackResources) {
        let Some(gpu) = res.get::<Gpu>() else { return };
        let Some((_, _, bg)) = gpu.slots.iter().find(|s| s.key == self.key).and_then(|s| s.tex.as_ref()) else { return };
        pass.set_pipeline(&gpu.pipeline);
        pass.set_bind_group(0, bg, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// Frames below this many pixels are shaded on the calling thread.
const PARALLEL_MIN_PX: usize = 60_000;

/// Threads to shade `px` pixels with: 1 for small frames, else 4 (fewer on small machines).
fn band_count(px: usize) -> usize {
    if px < PARALLEL_MIN_PX {
        return 1;
    }
    std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strong_colours_are_calmed_greys_are_not() {
        let luma = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        for g in [0.0, 60.0, 128.0, 255.0] {
            assert_eq!(calm([g; 3]), [g; 3]);
        }
        for c in [[255.0, 230.0, 0.0], [0.0, 255.0, 60.0], [255.0, 0.0, 0.0]] {
            let q = calm(c);
            assert!(luma(q) < 125.0 && luma(q) <= luma(c) + 0.1, "{q:?}");
            assert!(q.iter().cloned().fold(0.0, f32::max) > 1.3 * q.iter().cloned().fold(255.0, f32::min), "still tinted: {q:?}");
        }
    }

    #[test]
    fn gpu_frost_matches_three_box_passes() {
        // Radius 2 box: variance (5^2 - 1) / 12 = 2 per pass, 6 over three, sigma ~2.45.
        // A fine grid of bright dots melts into an even grey: no copies of the dots left.
        let dots: Vec<u8> = (0..64 * 64).flat_map(|i| [if i % 4 == 0 && i / 64 % 4 == 0 { 255 } else { 0 }; 4]).collect();
        let b = blur_frost(&dots, 64, 64, 8);
        let mid: Vec<u8> = (20..44).flat_map(|y| (20..44).map(move |x| (y * 64 + x) * 4)).map(|i| b[i]).collect();
        assert!(mid.iter().max().unwrap() - mid.iter().min().unwrap() <= 2);
    }

    #[test]
    fn small_frames_stay_on_one_thread() {
        assert_eq!(band_count(100 * 60), 1);
        assert!((1..=4).contains(&band_count(1920 * 80)));
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn rounded_rect_distance() {
        let (b, r) = ((50.0, 20.0), 10.0);
        assert!(close(sd_round_rect((0.0, 0.0), b, r), -20.0)); // centre: nearest edge is top / bottom
        assert!(close(sd_round_rect((0.0, 20.0), b, r), 0.0)); // on the bottom edge
        assert!(close(sd_round_rect((60.0, 0.0), b, r), 10.0)); // right of the box
        // Past the corner the distance is to the arc, not to the bounding box corner.
        let c = (40.0 + 10.0, 10.0 + 10.0); // diagonal point outside the corner arc centred (40, 10)
        assert!(close(sd_round_rect(c, b, r), (200.0f32).sqrt() - 10.0));
    }

    #[test]
    fn refraction_only_on_the_rim() {
        let (men, k) = (16.0, 20.0);
        assert!(close(bend(0.0, men, k), k)); // full bend at the edge
        assert!(close(bend(-16.0, men, k), 0.0) && close(bend(-40.0, men, k), 0.0)); // flat centre
        let v: Vec<f32> = (0..=16).map(|i| bend(-(i as f32), men, k)).collect();
        assert!(v.windows(2).all(|w| w[0] >= w[1]), "bend must fall off inward: {v:?}");
    }

    #[test]
    fn blur_keeps_flat_colour_and_energy() {
        let mut flat = Img { w: 9, h: 5, px: vec![[10.0, 20.0, 30.0]; 45] };
        box_blur(&mut flat, 3);
        assert!(flat.px.iter().all(|p| close(p[0], 10.0) && close(p[2], 30.0)));
        // A dot in the middle spreads out but its total stays (far from the clamped edges).
        let mut dot = Img { w: 21, h: 21, px: vec![[0.0; 3]; 441] };
        dot.px[10 * 21 + 10] = [441.0; 3];
        box_blur(&mut dot, 2);
        let sum: f32 = dot.px.iter().map(|p| p[0]).sum();
        assert!(close(sum, 441.0) && dot.px[10 * 21 + 10][0] < 441.0 && dot.px[10 * 21 + 12][0] > 0.0);
        let half = Img { w: 4, h: 2, px: vec![[0.0; 3], [8.0; 3], [0.0; 3], [8.0; 3], [8.0; 3], [8.0; 3], [0.0; 3], [0.0; 3]] }.half();
        assert_eq!((half.w, half.h, half.px[0][0], half.px[1][0]), (2, 1, 6.0, 2.0));
    }

    #[test]
    fn glass_render() {
        // Grey desktop, no tint: opaque everywhere (DWM rounds the corners), centre close to the
        // desktop, a rim brighter top left than bottom right.
        let (w, h, m) = (120usize, 60usize, 8usize);
        let sharp = Img { w: w + 2 * m, h: h + 2 * m, px: vec![[100.0; 3]; (w + 2 * m) * (h + 2 * m)] };
        let frost = sharp.half();
        let px = render(&sharp, &frost, (m as f32, m as f32), w, h, 1.0, [0, 0, 0, 0]);
        let at = |x: usize, y: usize| px[y * w + x];
        assert_eq!(at(0, 0).a(), 255);
        let c = at(w / 2, h / 2);
        assert_eq!(c.a(), 255);
        assert!((c.r() as i32 - 100).abs() < 12, "centre {c:?}");
        let (tl, br) = (at(w / 2 - 20, 0), at(w / 2 + 20, h - 1));
        assert!(tl.r() > br.r() && tl.r() > c.r(), "rim tl {tl:?} br {br:?}");
        // Refraction: a vertical stripe left of centre is pulled toward the centre near the edge.
        let mut striped = Img { w: w + 2 * m, h: h + 2 * m, px: vec![[0.0; 3]; (w + 2 * m) * (h + 2 * m)] };
        for y in 0..striped.h {
            striped.px[y * striped.w + m + 2] = [255.0; 3]; // 2 px inside the window's left edge
        }
        let p = render(&striped, &striped, (m as f32, m as f32), w, h, 1.0, [0, 0, 0, 0]);
        // At the left rim the window looks ~20 px inward, so the stripe is no longer under x = 2.
        assert!(p[h / 2 * w + 2].r() < 60, "left rim should show the desktop further inside");
    }

    #[test]
    fn transparency_goes_from_solid_to_clear() {
        // The middle leaves the look alone.
        assert_eq!((cleared(0.3, 0.0), cleared(0.3, 1.0)), (0.3, 0.0));
        assert!((cleared(0.3, -1.0) - 0.97).abs() < 1e-6);
        assert!((-10..10).all(|i| cleared(0.3, i as f32 / 10.0) > cleared(0.3, (i + 1) as f32 / 10.0)));
    }

    #[test]
    fn every_step_of_the_sliders_changes_the_glass() {
        // Refraction on a 63 px dock: 28..60 all looked the same.
        let at = |r: i32| max_refract(r as f32, 63.0, REFRACT_MAX);
        assert!((0..60).all(|r| at(r + 1) > at(r)) && (at(60) - 0.45 * 63.0).abs() < 1e-3 && at(10) == 10.0);
        assert_eq!((max_refract(60.0, 400.0, 60.0), crate::config::Config::range("refraction").1), (60.0, REFRACT_MAX));
        let dots: Vec<u8> = (0..64 * 64).flat_map(|i| [if i % 13 == 0 { 255 } else { 0 }; 4]).collect();
        let p = |blur| Params { blur, refract: 0.0, rim: 0.0, prism: false, gloss: 0.0, calm: false, thick: true, clear: 0.0 };
        assert!((0..12).all(|b| blur_frost(&dots, 64, 64, frost_radius(0, &p(b))) != blur_frost(&dots, 64, 64, frost_radius(0, &p(b + 1)))));
    }

    #[test]
    fn pill_lens_clips_and_params_apply() {
        let (w, h) = (120usize, 40usize);
        let def = Params::default();
        let pill = lens(w, h, 1.0, 20.0, true, &def);
        assert_eq!(pill[0].alpha, 0.0); // corner outside the pill
        assert_eq!(pill[h / 2 * w + w / 2].alpha, 1.0);
        assert_eq!(lens(w, h, 1.0, 20.0, false, &def)[0].alpha, 1.0);
        // No chromatic split, no refraction, no rim when switched off.
        let flat = lens(w, h, 1.0, 8.0, false, &Params { blur: 0, refract: 0.0, rim: 0.0, prism: false, gloss: 0.0, calm: false, thick: false, clear: 0.0 });
        assert!(flat.iter().all(|l| l.cx == 0.0 && l.cy == 0.0 && l.white == 0.0));
        let l = flat[h / 2 * w + 1];
        assert!((l.qx - 1.5).abs() < 1e-3, "no inward bend: {}", l.qx);
    }
}

#[cfg(test)]
#[test]
fn a_hiding_dock_is_cut_at_its_display() {
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP};
    unsafe {
        let h = CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), None, WS_POPUP, 100, 1078, 300, 60, None, None, None, None).unwrap();
        let rows = || {
            let mut r = RECT::default();
            let kind = GetWindowRgnBox(h, &mut r);
            (kind.0 != 0).then_some((r.top, r.bottom))
        };
        for corner in [None, Some(20.0)] {
            keep_on(h, Some((0, 1080)));
            shape_region(h, corner);
            assert_eq!(rows(), Some((0, 2)), "{corner:?}"); // only the sliver
            keep_on(h, None);
            shape_region(h, corner);
            assert_eq!(rows(), corner.map(|_| (0, 60)), "{corner:?}"); // whole again
        }
        let _ = DestroyWindow(h);
    }
}
