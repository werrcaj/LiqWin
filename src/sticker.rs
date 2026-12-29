//! "sticker" dock item: a picture of the user's choice, animated GIFs played (config `sticker` = its
//! path, default `%APPDATA%\LiqWin\sticker.*`). Decoded once with Windows' own WIC codecs (GIF,
//! PNG, JPEG, WebP, …) on a background thread; GIF frames are composited on a canvas the way
//! browsers do (frame offset, transparency, "restore to background" disposal). Videos (MP4, MOV,
//! WebM…) go through Media Foundation: the first `VIDEO_S` seconds, silent, looped.
//!
//! ponytail: disposal 3 ("restore previous") is treated as "leave in place"; rare in practice.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, Rect, Sense, TextureHandle, TextureOptions, Vec2};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{COLORREF, GENERIC_READ, HWND, POINT, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::{PropVariantToUInt16, PROPVARIANT};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

use windows::Win32::UI::WindowsAndMessaging::*;

use crate::i18n::l;
use crate::popup::Theme;

/// One composited frame and how long it shows.
pub struct Frame {
    pub image: ColorImage,
    pub delay: Duration,
}

/// The app's own GIF library, `%APPDATA%\LiqWin\stickers`: pictures added once stay here even
/// when the originals are deleted.
pub fn library_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("LiqWin").join("stickers")
}

/// Pictures in the library, by name. A `sticker.*` left in the config folder by an older version
/// is moved in first.
pub fn library() -> Vec<PathBuf> {
    let dir = library_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Some(parent) = dir.parent() {
        for e in std::fs::read_dir(parent).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_file() && p.file_stem().is_some_and(|s| s.eq_ignore_ascii_case("sticker")) {
                if let Some(name) = p.file_name() {
                    let _ = std::fs::rename(&p, dir.join(name));
                }
            }
        }
    }
    let mut v: Vec<PathBuf> = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| is_picture(p)).collect();
    v.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    v
}

/// Name of a library picture as shown; the one that comes with the app in the user's language.
pub fn shown_name(p: &Path) -> String {
    match p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() {
        n if n == "Cats.mp4" => l("Kediler", "Cats").into(),
        n => n,
    }
}

/// File types the dock item takes; the last ones need a codec from the Microsoft Store.
pub const PICTURES: [&str; 11] = ["gif", "png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff", "jfif", "heic", "avif"];
pub const VIDEOS: [&str; 7] = ["mp4", "mov", "m4v", "webm", "mkv", "avi", "wmv"];

fn has_ext(p: &Path, of: &[&str]) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| of.contains(&e.to_lowercase().as_str()))
}

fn is_picture(p: &Path) -> bool {
    has_ext(p, &PICTURES) || has_ext(p, &VIDEOS)
}

/// A longer video is cut: every frame of it stays in memory.
const VIDEO_S: u64 = 20;
const VIDEO_FPS: u64 = 15;
/// Most frames the editor holds of a video.
const WHOLE: usize = 240;

/// How a picture is shown (`editor.rs`), kept next to it as `<file name>.edit`: the file itself is
/// never changed.
#[derive(Clone, PartialEq, Debug)]
pub struct Edit {
    /// Part shown, x y w h in 0..1 of the turned picture; None: all of it, but the empty rows
    /// above and below a moving one.
    pub crop: Option<[f32; 4]>,
    /// Part played, s; `to` 0: to the end.
    pub from: f32,
    pub to: f32,
    pub speed: f32,
    /// Forwards, then backwards.
    pub bounce: bool,
    /// Quarter turns clockwise, then the mirrors.
    pub turn: u32,
    pub flip_x: bool,
    pub flip_y: bool,
    /// Width against its natural one.
    pub stretch: f32,
    /// Corner radius, points.
    pub round: f32,
    /// -1..1 each.
    pub light: f32,
    pub contrast: f32,
    pub color: f32,
}

impl Default for Edit {
    fn default() -> Self {
        Edit { crop: None, from: 0.0, to: 0.0, speed: 1.0, bounce: false, turn: 0, flip_x: false, flip_y: false, stretch: 1.0, round: 8.0, light: 0.0, contrast: 0.0, color: 0.0 }
    }
}

impl Edit {
    fn file(picture: &Path) -> PathBuf {
        let mut n = picture.as_os_str().to_owned();
        n.push(".edit");
        n.into()
    }

    pub fn load(picture: &Path) -> Edit {
        std::fs::read_to_string(Self::file(picture)).map(|t| Self::parse(&t)).unwrap_or_default()
    }

    pub fn save(&self, picture: &Path) -> std::io::Result<()> {
        let f = Self::file(picture);
        if *self != Edit::default() {
            return std::fs::write(f, self.text());
        }
        match std::fs::remove_file(f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    fn text(&self) -> String {
        let crop = self.crop.map_or(String::new(), |c| format!("crop={} {} {} {}\n", c[0], c[1], c[2], c[3]));
        let on = |b: bool| b as u8;
        format!(
            "{crop}from={}\nto={}\nspeed={}\nbounce={}\nturn={}\nflip_x={}\nflip_y={}\nstretch={}\nround={}\nlight={}\ncontrast={}\ncolor={}\n",
            self.from, self.to, self.speed, on(self.bounce), self.turn, on(self.flip_x), on(self.flip_y), self.stretch, self.round, self.light, self.contrast, self.color
        )
    }

    /// Anything unknown or out of range falls back or is clamped: the file may be hand-made.
    fn parse(text: &str) -> Edit {
        let mut e = Edit::default();
        for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
            let n: Vec<f32> = v.split_whitespace().filter_map(|x| x.parse().ok()).filter(|x: &f32| x.is_finite()).collect();
            let Some(&x) = n.first() else { continue };
            match k.trim() {
                "crop" if n.len() == 4 => e.crop = Some(inside([n[0], n[1], n[2], n[3]])),
                "from" => e.from = x.max(0.0),
                "to" => e.to = x.max(0.0),
                "speed" => e.speed = x.clamp(0.25, 4.0),
                "bounce" => e.bounce = x != 0.0,
                "turn" => e.turn = x as u32 % 4,
                "flip_x" => e.flip_x = x != 0.0,
                "flip_y" => e.flip_y = x != 0.0,
                "stretch" => e.stretch = x.clamp(0.5, 2.0),
                "round" => e.round = x.clamp(0.0, 40.0),
                "light" => e.light = x.clamp(-1.0, 1.0),
                "contrast" => e.contrast = x.clamp(-1.0, 1.0),
                "color" => e.color = x.clamp(-1.0, 1.0),
                _ => {}
            }
        }
        if e.to > 0.0 && e.to <= e.from {
            (e.from, e.to) = (0.0, 0.0);
        }
        e
    }

    /// Brightness, contrast and colour, on a picture already small.
    pub fn paint(&self, img: &mut ColorImage) {
        if self.light == 0.0 && self.contrast == 0.0 && self.color == 0.0 {
            return;
        }
        // Contrast around the middle grey, up to 3x; brightness bends the curve, so black and white stay.
        let (gain, gamma) = (3f32.powf(self.contrast), 2.5f32.powf(-self.light));
        let lut: Vec<f32> = (0..256).map(|i| (((i as f32 / 255.0).powf(gamma) - 0.5) * gain + 0.5).clamp(0.0, 1.0) * 255.0).collect();
        for p in &mut img.pixels {
            let a = p.a() as f32 / 255.0;
            if a == 0.0 {
                continue;
            }
            let c = [p.r(), p.g(), p.b()].map(|v| lut[(v as f32 / a).round().min(255.0) as usize]);
            let grey = 0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2];
            let c = c.map(|v| ((grey + (v - grey) * (1.0 + self.color)).clamp(0.0, 255.0) * a).round() as u8);
            *p = Color32::from_rgba_premultiplied(c[0], c[1], c[2], p.a());
        }
    }
}

/// Smallest side of a crop.
pub const LEAST: f32 = 0.03;

/// A crop kept inside the picture.
pub fn inside(c: [f32; 4]) -> [f32; 4] {
    let (w, h) = (c[2].clamp(LEAST, 1.0), c[3].clamp(LEAST, 1.0));
    [c[0].clamp(0.0, 1.0 - w), c[1].clamp(0.0, 1.0 - h), w, h]
}

/// Copy `src` into the library (a free name: `name (2).gif` …) with its edit; the copy's path.
pub fn add_to_library(src: &Path) -> Option<PathBuf> {
    let dir = library_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let stem = src.file_stem()?.to_string_lossy().into_owned();
    let ext = src.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let dest = (1..1000).map(|i| dir.join(if i == 1 { format!("{stem}{ext}") } else { format!("{stem} ({i}){ext}") })).find(|p| !p.exists())?;
    std::fs::copy(src, &dest).ok()?;
    let _ = Edit::load(src).save(&dest);
    Some(dest)
}

/// Delete a picture from the library (only files inside it).
pub fn remove_from_library(p: &Path) -> bool {
    let gone = p.parent() == Some(library_dir().as_path()) && std::fs::remove_file(p).is_ok();
    if gone {
        let _ = std::fs::remove_file(Edit::file(p));
    }
    gone
}

/// The picture in use: `sticker=` in the config when that file still exists, else the library's
/// first picture.
pub fn path(configured: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = configured.filter(|p| !p.is_empty()).map(PathBuf::from).filter(|p| p.exists()) {
        return Some(p);
    }
    library().into_iter().next()
}

fn u16_at(reader: &IWICMetadataQueryReader, name: &str) -> Option<u16> {
    unsafe {
        let mut v = PROPVARIANT::default();
        reader.GetMetadataByName(&HSTRING::from(name), &mut v).ok()?;
        PropVariantToUInt16(&v).ok()
    }
}

/// The widest a dock picture gets, times its height; an edited one may be wider.
const WIDEST: f32 = 4.0;
pub const WIDEST_EDITED: f32 = 8.0;

/// What `read` hands out: which part of the time, and how many frames of it at most.
#[derive(Clone, Copy)]
struct Span {
    from: f32,
    to: f32,
    most: usize,
    /// The whole length, with fewer frames a second when it is long (for the editor).
    whole: bool,
}

/// Every frame at its full size and the turn (degrees) it was filmed with -> what is kept of it.
type Each<'a> = &'a mut dyn FnMut(ColorImage, u32) -> ColorImage;

/// The frames of `path` as its edit wants them (one for still pictures), at most `max_h` px tall;
/// no more than `most`. In exactly the size the dock shows them: scaled down once, from the
/// full-size frame or from one at least that big.
pub fn decode(path: &Path, max_h: usize, most: usize) -> Option<Vec<Frame>> {
    decode_as(path, &Edit::load(path), max_h, most)
}

fn decode_as(path: &Path, e: &Edit, max_h: usize, most: usize) -> Option<Vec<Frame>> {
    let span = Span { from: e.from, to: e.to, most, whole: false };
    let widest = if *e == Edit::default() { WIDEST } else { WIDEST_EDITED };
    let last = |img, turn, crop| {
        let mut img = cut(img, turn, e, crop, max_h, e.stretch, widest);
        e.paint(&mut img);
        img
    };
    const ALL: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
    let mut v = if let Some(crop) = e.crop {
        read(path, span, (max_h as f32 * 2.0 / crop[3]) as usize, &mut |img, turn| last(img, turn, crop))?
    } else {
        let mut whole = read(path, span, max_h * 2, &mut |img, turn| cut(img, turn, e, ALL, max_h * 2, 1.0, f32::MAX))?;
        let h = whole[0].image.size[1];
        let crop = if whole.len() == 1 && most > 1 { ALL } else { busy_rows(whole.iter().map(|f| &f.image)) };
        if h as f32 * crop[3] < max_h as f32 * 1.5 && h >= max_h * 2 {
            // Black bars took a good part of the rows: once more, from the full-size frames.
            read(path, span, (max_h as f32 * 2.0 / crop[3]) as usize, &mut |img, turn| last(img, turn, crop))?
        } else {
            let done = Edit { turn: 0, flip_x: false, flip_y: false, ..e.clone() };
            for f in &mut whole {
                f.image = cut(std::mem::take(&mut f.image), 0, &done, crop, max_h, e.stretch, widest);
                e.paint(&mut f.image);
            }
            whole
        }
    };
    if v.len() > 1 {
        for f in &mut v {
            f.delay = f.delay.div_f32(e.speed);
        }
        if e.bounce {
            let back: Vec<Frame> = v[1..v.len() - 1].iter().rev().map(|f| Frame { image: f.image.clone(), delay: f.delay }).collect();
            v.extend(back);
        }
    }
    Some(v)
}

/// The turned and mirrored part `crop` of a frame, at most `max_h` px tall and `widest` times that
/// wide.
fn cut(img: ColorImage, turn: u32, e: &Edit, crop: [f32; 4], max_h: usize, stretch: f32, widest: f32) -> ColorImage {
    let turn = (turn + e.turn * 90) % 360;
    let tall = img.size[if turn % 180 == 90 { 0 } else { 1 }] as f32 * crop[3];
    // Whole-number steps first (cheap), down to no less than twice the size wanted.
    let img = boxed(img, (tall as usize / (2 * max_h).max(1)).max(1));
    let mut img = if turn == 0 { img } else { rotate(&img, turn) };
    mirror(&mut img, e.flip_x, e.flip_y);
    let [w, h] = img.size;
    if crop != [0.0, 0.0, 1.0, 1.0] {
        let part = |at: f32, len: f32, n: usize| {
            let a = ((at * n as f32).round() as usize).min(n - 1);
            (a, ((len * n as f32).round() as usize).clamp(1, n - a))
        };
        let ((x, cw), (y, ch)) = (part(crop[0], crop[2], w), part(crop[1], crop[3], h));
        img = ColorImage::new([cw, ch], (y..y + ch).flat_map(|r| &img.pixels[r * w + x..][..cw]).copied().collect());
    }
    let [w, h] = img.size;
    let nh = h.min(max_h).max(1);
    let nw = ((w * nh) as f32 / h as f32 * stretch).round().clamp(1.0, nh as f32 * widest) as usize;
    if [nw, nh] == [w, h] { img } else { scaled(&img, nw, nh) }
}

pub fn mirror(img: &mut ColorImage, x: bool, y: bool) {
    let w = img.size[0];
    if x {
        img.pixels.chunks_exact_mut(w).for_each(|r| r.reverse());
    }
    if y {
        img.pixels.reverse();
        img.pixels.chunks_exact_mut(w).for_each(|r| r.reverse());
    }
}

/// A picture opened in the editor: small frames of all of it, unedited but upright.
pub struct Clip {
    pub frames: Vec<ColorImage>,
    /// When each frame starts, s.
    pub starts: Vec<f32>,
    pub total: f32,
    /// Full size, px.
    pub size: [usize; 2],
    /// Longest part that can play, s.
    pub longest: f32,
}

pub fn clip(path: &Path, max_h: usize) -> Option<Clip> {
    let mut size = [1, 1];
    let e = Edit::default();
    let v = read(path, Span { from: 0.0, to: 0.0, most: usize::MAX, whole: true }, 2160, &mut |img, turn| {
        size = if turn % 180 == 90 { [img.size[1], img.size[0]] } else { img.size };
        cut(img, turn, &e, [0.0, 0.0, 1.0, 1.0], max_h, 1.0, f32::MAX)
    })?;
    let (mut starts, mut total) = (Vec::new(), 0.0);
    for f in &v {
        starts.push(total);
        total += f.delay.as_secs_f32();
    }
    Some(Clip { frames: v.into_iter().map(|f| f.image).collect(), starts, total, size, longest: if has_ext(path, &VIDEOS) { VIDEO_S as f32 } else { f32::MAX } })
}

/// `rows`: how tall a still picture has to be at least.
fn read(path: &Path, span: Span, rows: usize, each: Each) -> Option<Vec<Frame>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if has_ext(path, &VIDEOS) {
            return video(path, span, each).filter(|v| !v.is_empty()).or_else(|| {
                // A part past the end of a file that was replaced: all of it then.
                (span.from > 0.0).then(|| video(path, Span { from: 0.0, to: 0.0, ..span }, each)).flatten().filter(|v| !v.is_empty())
            });
        }
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = factory.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let count = decoder.GetFrameCount().ok()?.clamp(1, 600);
        if count == 1 {
            let v = still(&factory, &decoder.GetFrame(0).ok()?, rows)?;
            return Some(v.into_iter().map(|f| Frame { image: each(f.image, 0), delay: f.delay }).collect());
        }
        // GIF "logical screen" size; other formats: the first frame's size.
        let screen = decoder.GetMetadataQueryReader().ok().and_then(|r| Some((u16_at(&r, "/logscrdesc/Width")? as u32, u16_at(&r, "/logscrdesc/Height")? as u32)));
        let (mut cw, mut ch) = (0u32, 0u32);
        let mut canvas: Vec<u8> = Vec::new();
        let mut out = Vec::new();
        let mut time = 0.0;
        for i in 0..count {
            if out.len() >= span.most || (span.to > 0.0 && time >= span.to - 0.001 && !out.is_empty()) {
                break;
            }
            let Ok(frame) = decoder.GetFrame(i) else { break };
            let (mut fw, mut fh) = (0u32, 0u32);
            frame.GetSize(&mut fw, &mut fh).ok()?;
            // A GIF frame's size is independent of the 2048 px canvas: a bogus 30000x30000 frame
            // would allocate gigabytes below.
            if fw == 0 || fh == 0 || fw > 4096 || fh > 4096 {
                return None;
            }
            if canvas.is_empty() {
                (cw, ch) = screen.filter(|s| s.0 > 0 && s.1 > 0).unwrap_or((fw, fh));
                if cw == 0 || ch == 0 || cw > 2048 || ch > 2048 {
                    return None;
                }
                canvas = vec![0; (cw * ch * 4) as usize];
            }
            let conv = factory.CreateFormatConverter().ok()?;
            conv.Initialize(&frame, &GUID_WICPixelFormat32bppRGBA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
            let mut px = vec![0u8; (fw * fh * 4) as usize];
            conv.CopyPixels(std::ptr::null(), fw * 4, &mut px).ok()?;
            let meta = frame.GetMetadataQueryReader().ok();
            let at = |n: &str| meta.as_ref().and_then(|m| u16_at(m, n)).unwrap_or(0) as u32;
            let (left, top) = (at("/imgdesc/Left"), at("/imgdesc/Top"));
            // Delay in 1/100 s; browsers show 0–1 as 100 ms.
            let delay = match at("/grctlext/Delay") {
                0 | 1 => 100,
                d => d * 10,
            };
            let disposal = at("/grctlext/Disposal");
            let blit = |canvas: &mut [u8], clear: bool| {
                for y in 0..fh {
                    let cy = top + y;
                    if cy >= ch {
                        break;
                    }
                    for x in 0..fw {
                        let cx = left + x;
                        if cx >= cw {
                            break;
                        }
                        let (s, d) = (((y * fw + x) * 4) as usize, ((cy * cw + cx) * 4) as usize);
                        if clear {
                            canvas[d..d + 4].fill(0);
                        } else if px[s + 3] > 0 {
                            canvas[d..d + 4].copy_from_slice(&px[s..s + 4]);
                        }
                    }
                }
            };
            blit(&mut canvas, false);
            time += delay as f32 / 1000.0;
            // The last frame stands in for a part past the end.
            if time > span.from + 0.001 || i + 1 == count {
                out.push(Frame { image: each(ColorImage::from_rgba_unmultiplied([cw as usize, ch as usize], &canvas), 0), delay: Duration::from_millis(delay as u64) });
            }
            if disposal == 2 {
                blit(&mut canvas, true);
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

/// A still picture of any size (a phone photo has 12 MP and more), the way up its camera noted.
fn still(factory: &IWICImagingFactory, frame: &IWICBitmapFrameDecode, rows: usize) -> Option<Vec<Frame>> {
    unsafe {
        let turn = frame.GetMetadataQueryReader().ok().and_then(|m| u16_at(&m, "/app1/ifd/{ushort=274}")).unwrap_or(1);
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        // Either side may end up as the height (the editor turns pictures).
        let k = (rows as f64 / w.min(h) as f64).min(4096.0 / w.max(h) as f64).min(1.0);
        let size = |v: u32| ((v as f64 * k).round() as u32).max(1);
        let (nw, nh) = (size(w), size(h));
        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler.Initialize(frame, nw, nh, WICBitmapInterpolationModeFant).ok()?;
        let conv = factory.CreateFormatConverter().ok()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppRGBA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let mut px = vec![0u8; (nw * nh * 4) as usize];
        conv.CopyPixels(std::ptr::null(), nw * 4, &mut px).ok()?;
        let img = ColorImage::from_rgba_unmultiplied([nw as usize, nh as usize], &px);
        let img = match turn {
            3 | 4 => rotate(&img, 180),
            5 | 6 => rotate(&img, 90),
            7 | 8 => rotate(&img, 270),
            _ => img,
        };
        Some(vec![Frame { image: img, delay: Duration::ZERO }])
    }
}

/// `img` turned clockwise by 90, 180 or 270 degrees.
pub fn rotate(img: &ColorImage, deg: u32) -> ColorImage {
    let [w, h] = img.size;
    let (nw, nh) = if deg == 180 { (w, h) } else { (h, w) };
    let from = |x: usize, y: usize| match deg {
        90 => (y, h - 1 - x),
        180 => (w - 1 - x, h - 1 - y),
        270 => (w - 1 - y, x),
        _ => (x, y),
    };
    let px = (0..nw * nh).map(|i| from(i % nw, i / nw)).map(|(x, y)| img.pixels[y * w + x]).collect();
    ColorImage::new([nw, nh], px)
}

/// The start of a video, `VIDEO_FPS` frames a second.
fn video(path: &Path, span: Span, each: Each) -> Option<Vec<Frame>> {
    use windows::Win32::Media::MediaFoundation::*;
    const V: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_LITE).ok()?;
        let out = (|| {
            let each = &mut *each;
            let mut attr = None;
            MFCreateAttributes(&mut attr, 1).ok()?;
            let attr = attr?;
            // Converts to RGB itself, in software: no graphics device for a few small frames.
            attr.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1).ok()?;
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &attr).ok()?;
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            reader.SetStreamSelection(V, true).ok()?;
            let turn = reader.GetNativeMediaType(V, 0).ok().and_then(|t| t.GetUINT32(&MF_MT_VIDEO_ROTATION).ok()).unwrap_or(0);
            let want = MFCreateMediaType().ok()?;
            want.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok()?;
            want.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).ok()?;
            reader.SetCurrentMediaType(V, None, &want).ok()?;
            // Size, bytes per line (negative: bottom line first), size to show.
            type Shape = (usize, usize, isize, (usize, usize));
            let layout = |reader: &IMFSourceReader| -> Option<Shape> {
                let t = reader.GetCurrentMediaType(V).ok()?;
                let size = t.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
                let (w, h) = ((size >> 32) as usize, size as u32 as usize);
                let stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(w as isize * 4, |s| s as i32 as isize);
                // Codecs pad the frame (1080 lines come as 1088): this is the part to show.
                let mut a = MFVideoArea::default();
                let raw = std::slice::from_raw_parts_mut(&mut a as *mut _ as *mut u8, std::mem::size_of::<MFVideoArea>());
                let shown = if t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, raw, None).is_ok() { (a.Area.cx as usize, a.Area.cy as usize) } else { (w, h) };
                (w > 0 && h > 0 && w <= 8192 && h <= 8192).then(|| (w, h, stride, (shown.0.clamp(1, w), shown.1.clamp(1, h))))
            };
            let (mut w, mut h, mut stride, mut shown) = layout(&reader)?;
            let mut out: Vec<Frame> = Vec::new();
            // 100 ns units.
            let length = reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION).ok().and_then(|v| u64::try_from(&v).ok()).unwrap_or(0) as f32 / 1e7;
            let (fps, most) = if span.whole {
                // ponytail: the editor sees the first two minutes; seek per frame if longer ones matter.
                let shown = length.clamp(1.0, 120.0);
                let fps = (WHOLE as f32 / shown).min(VIDEO_FPS as f32);
                (fps, (shown * fps).ceil() as usize)
            } else {
                (VIDEO_FPS as f32, span.most.min((VIDEO_S * VIDEO_FPS) as usize))
            };
            if span.from > 0.5 {
                // To the key frame before it; the loop skips the rest. Not seekable: skips it all.
                let _ = reader.SetCurrentPosition(&windows::core::GUID::zeroed(), &PROPVARIANT::from((span.from as f64 * 1e7) as i64));
            }
            while out.len() < most {
                let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
                if reader.ReadSample(V, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample)).is_err() || flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) as u32 != 0 {
                    break;
                }
                if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                    (w, h, stride, shown) = layout(&reader)?;
                }
                // 100 ns units; frames between two of ours are skipped.
                if span.to > 0.0 && time as f64 >= span.to as f64 * 1e7 {
                    break;
                }
                if (time as f64) < (span.from as f64 + out.len() as f64 / fps as f64) * 1e7 - 50_000.0 {
                    continue;
                }
                let Some(sample) = sample else { continue };
                let buf: IMFMediaBuffer = sample.ConvertToContiguousBuffer().ok()?;
                let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                buf.Lock(&mut p, None, Some(&mut len)).ok()?;
                let step = stride.unsigned_abs();
                let img = (len as usize >= step * h && step >= w * 4).then(|| {
                    let data = std::slice::from_raw_parts(p, step * h);
                    let px = (0..shown.1)
                        .flat_map(|y| {
                            let row = if stride < 0 { h - 1 - y } else { y };
                            data[row * step..][..shown.0 * 4].chunks_exact(4).map(|c| Color32::from_rgb(c[2], c[1], c[0]))
                        })
                        .collect();
                    ColorImage::new([shown.0, shown.1], px)
                });
                let _ = buf.Unlock();
                // Phones film upright by noting a quarter turn.
                out.push(Frame { image: each(img?, turn), delay: Duration::from_secs_f32(1.0 / fps) });
            }
            Some(out)
        })();
        let _ = MFShutdown();
        out
    }
}

fn scaled(img: &ColorImage, w: usize, h: usize) -> ColorImage {
    ColorImage::new([w, h], fit(img, w, h, 0.0).chunks_exact(4).map(|p| Color32::from_rgba_premultiplied(p[2], p[1], p[0], p[3])).collect())
}

/// Box-filter `img` down by a whole factor.
pub fn boxed(img: ColorImage, k: usize) -> ColorImage {
    let [w, h] = img.size;
    let k = k.min(w).min(h);
    if k <= 1 {
        return img;
    }
    let (nw, nh) = (w / k, h / k);
    let mut px = Vec::with_capacity(nw * nh);
    for y in 0..nh {
        for x in 0..nw {
            let mut s = [0u32; 4];
            for dy in 0..k {
                for p in &img.pixels[(y * k + dy) * w + x * k..][..k] {
                    for (a, c) in s.iter_mut().zip(p.to_array()) {
                        *a += c as u32;
                    }
                }
            }
            let c = s.map(|v| (v / (k * k) as u32) as u8);
            px.push(Color32::from_rgba_premultiplied(c[0], c[1], c[2], c[3]));
        }
    }
    ColorImage::new([nw, nh], px)
}

/// The rows that are not empty (transparent or near black) in every frame, with a small margin, as a
/// crop: a 16:9 GIF with black bars fills the dock with what moves.
pub fn busy_rows<'a>(frames: impl Iterator<Item = &'a ColorImage>) -> [f32; 4] {
    let (mut top, mut end, mut h) = (usize::MAX, 0, 1);
    for img in frames {
        h = img.size[1];
        let busy = |y: &usize| img.pixels[y * img.size[0]..][..img.size[0]].iter().any(|p| p.a() >= 16 && (p.r() as u16 + p.g() as u16 + p.b() as u16) >= 3 * 18);
        top = (0..h.min(top)).find(busy).unwrap_or(top);
        end = (end..h).rev().find(busy).map_or(end, |y| y + 1);
    }
    if top >= end {
        return [0.0, 0.0, 1.0, 1.0];
    }
    let margin = h / 25;
    let (top, end) = (top.saturating_sub(margin), (end + margin).min(h));
    [0.0, top as f32 / h as f32, 1.0, (end - top) as f32 / h as f32]
}

/// Make a black background transparent: near-black pixels reached from the picture's edge, the ones
/// next to the subject partly (no hard outline). Dark parts inside the subject stay. A picture whose
/// edge is not mostly black is left alone.
fn clear_black(frames: &mut [Frame]) {
    const SOLID: u8 = 44;
    const NONE: u8 = 14;
    let [w, h] = frames[0].image.size;
    let edge: Vec<usize> = (0..w).flat_map(|x| [x, (h - 1) * w + x]).chain((0..h).flat_map(|y| [y * w, y * w + w - 1])).collect();
    let bright = |p: &Color32| p.r().max(p.g()).max(p.b());
    let black = edge.iter().filter(|i| { let p = &frames[0].image.pixels[**i]; p.a() > 250 && bright(p) < NONE + 8 }).count();
    if black * 10 < edge.len() * 6 {
        return;
    }
    for f in frames {
        let px = &mut f.image.pixels;
        let mut seen = vec![false; px.len()];
        let mut todo = edge.clone();
        while let Some(i) = todo.pop() {
            let v = bright(&px[i]);
            if std::mem::replace(&mut seen[i], true) || v >= SOLID {
                continue;
            }
            px[i] = px[i].gamma_multiply(v.saturating_sub(NONE) as f32 / (SOLID - NONE) as f32);
            let (x, y) = (i % w, i / w);
            todo.extend([(x > 0).then(|| i - 1), (x + 1 < w).then_some(i + 1), (y > 0).then(|| i - w), (y + 1 < h).then_some(i + w)].into_iter().flatten().filter(|j| !seen[*j]));
        }
    }
}

/// `img` at exactly `w` x `h` px (Catmull-Rom, widened when shrinking: averages, keeps edges sharp), as
/// premultiplied BGRA with corners of `radius` px rounded off.
fn fit(img: &ColorImage, w: usize, h: usize, radius: f32) -> Vec<u8> {
    let weights = |from: usize, to: usize| -> Vec<Vec<(usize, f32)>> {
        let k = from as f32 / to as f32;
        let wide = k.max(1.0);
        let curve = |x: f32| match x {
            x if x < 1.0 => (1.5 * x - 2.5) * x * x + 1.0,
            x if x < 2.0 => ((2.5 - 0.5 * x) * x - 4.0) * x + 2.0,
            _ => 0.0,
        };
        (0..to)
            .map(|i| {
                let c = (i as f32 + 0.5) * k - 0.5;
                let v: Vec<(usize, f32)> = ((c - 2.0 * wide).floor() as i32..=(c + 2.0 * wide).ceil() as i32)
                    .map(|s| (s.clamp(0, from as i32 - 1) as usize, curve((s as f32 - c).abs() / wide)))
                    .filter(|p| p.1 != 0.0)
                    .collect();
                let sum: f32 = v.iter().map(|p| p.1).sum();
                v.into_iter().map(|(s, a)| (s, a / sum)).collect()
            })
            .collect()
    };
    let [iw, ih] = img.size;
    let (wx, wy) = (weights(iw, w), weights(ih, h));
    let mut rows = vec![[0.0f32; 4]; w * ih];
    for y in 0..ih {
        for (x, ws) in wx.iter().enumerate() {
            for (s, a) in ws {
                let p = img.pixels[y * iw + s].to_array();
                (0..4).for_each(|c| rows[y * w + x][c] += p[c] as f32 * a);
            }
        }
    }
    let mut out = Vec::with_capacity(w * h * 4);
    for (y, ws) in wy.iter().enumerate() {
        for x in 0..w {
            let mut p = [0.0f32; 4];
            for (s, a) in ws {
                (0..4).for_each(|c| p[c] += rows[s * w + x][c] * a);
            }
            let dx = (radius - x as f32 - 0.5).max(x as f32 + 0.5 - (w as f32 - radius)).max(0.0);
            let dy = (radius - y as f32 - 0.5).max(y as f32 + 0.5 - (h as f32 - radius)).max(0.0);
            let m = if radius > 0.0 { (radius + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0) } else { 1.0 };
            let a = p[3].clamp(0.0, 255.0); // the curve overshoots at edges; colour stays within alpha
            out.extend([p[2], p[1], p[0], a].map(|v| (v.clamp(0.0, a) * m).round() as u8));
        }
    }
    out
}

/// What the playing thread shows: place in the dock and corner radius, px.
type Spot = ([i32; 4], f32);

/// A GIF playing in a layered child window of the dock. Dropping it ends the thread and the window.
struct Player {
    hwnd: HWND,
    spot: Spot,
    tx: mpsc::Sender<Spot>,
}

impl Player {
    fn new(dock: HWND, frames: std::sync::Arc<Vec<Frame>>) -> Option<Self> {
        let hwnd = unsafe {
            CreateWindowExW(WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE, w!("STATIC"), w!(""), WS_CHILD | WS_VISIBLE | WS_DISABLED, 0, 0, 1, 1, Some(dock), None, None, None).ok()?
        };
        let (tx, rx) = mpsc::channel::<Spot>();
        let h = hwnd.0 as isize;
        std::thread::Builder::new().name("sticker".into()).spawn(move || play(HWND(h as _), &frames, rx)).ok()?;
        Some(Player { hwnd, spot: ([0; 4], 0.0), tx })
    }

    fn place(&mut self, at: [i32; 4], radius: f32) {
        if self.spot != (at, radius) {
            self.spot = (at, radius);
            let _ = self.tx.send(self.spot);
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Shows the frames in `h` until the `Player` is gone, at most ~20 a second.
fn play(h: HWND, frames: &[Frame], rx: Receiver<Spot>) {
    let Ok(mut spot) = rx.recv() else { return };
    let mut i = 0;
    // The frames as shown, made on the first round: scaling each one again on every round was most
    // of the dock's idle work. ponytail: past `CACHE` bytes the rest is scaled each time.
    const CACHE: usize = 48 << 20;
    let mut ready: Vec<Option<Vec<u8>>> = vec![None; frames.len()];
    let (mut made, mut bytes) = ((0, 0, 0), 0);
    loop {
        // Not while the dock is away for a fullscreen app.
        let away = crate::FS_HIDDEN.load(std::sync::atomic::Ordering::Relaxed);
        if !away {
            let ([x, y, w, t], radius) = spot;
            let (w, t) = (w.max(1), t.max(1));
            if made != (w, t, radius.to_bits()) {
                (made, bytes) = ((w, t, radius.to_bits()), 0);
                ready.fill(None);
            }
            if let Some(px) = &ready[i] {
                show(h, px, (x, y), (w, t));
            } else {
                let px = fit(&frames[i].image, w as usize, t as usize, radius);
                show(h, &px, (x, y), (w, t));
                if bytes + px.len() <= CACHE {
                    bytes += px.len();
                    ready[i] = Some(px);
                }
            }
        }
        let mut wait = if away { Duration::from_millis(500) } else { Duration::ZERO };
        while wait < Duration::from_millis(50) {
            wait += frames[i].delay.max(Duration::from_millis(10));
            i = (i + 1) % frames.len();
        }
        match rx.recv_timeout(wait) {
            Ok(s) => {
                spot = rx.try_iter().last().unwrap_or(s);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => return,
        }
    }
}

fn show(h: HWND, bgra: &[u8], at: (i32, i32), size: (i32, i32)) {
    unsafe {
        let dc = CreateCompatibleDC(None);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: size.0, biHeight: -size.1, biPlanes: 1, biBitCount: 32, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
            let old = SelectObject(dc, bmp.into());
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
            let (p, s, o) = (POINT { x: at.0, y: at.1 }, SIZE { cx: size.0, cy: size.1 }, POINT::default());
            let _ = UpdateLayeredWindow(h, None, Some(&p), Some(&s), Some(dc), Some(&o), COLORREF(0), Some(&blend), ULW_ALPHA);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
        }
        let _ = DeleteDC(dc);
    }
}

pub struct Sticker {
    /// `path()` for a config value, looked up again when the value changes or every 30 s (a file
    /// dropped in later); `library()` touches the disk, too often on the UI thread every 3 s.
    resolved: Option<(Option<String>, Option<PathBuf>, Instant)>,
    /// File the textures below come from.
    loaded: Option<PathBuf>,
    /// The black background was left out of them.
    clear: bool,
    /// Height they were made for, px.
    px: usize,
    /// The edit they were made with, and the config's `sticker.rev` it was read at.
    edit: Edit,
    rev: String,
    frames: std::sync::Arc<Vec<Frame>>,
    /// The first frame, drawn by the dock itself for a still picture.
    still: Option<TextureHandle>,
    player: Option<Player>,
    size: Vec2,
    job: Option<Receiver<Option<Vec<Frame>>>>,
}

impl Sticker {
    pub fn new() -> Self {
        Self { resolved: None, loaded: None, clear: false, px: 0, frames: Default::default(), still: None, player: None, edit: Edit::default(), rev: String::new(), size: Vec2::ZERO, job: None }
    }

    #[cfg(test)]
    pub fn loading(&self) -> bool {
        self.frames.is_empty()
    }

    /// Dock tile: the picture `tile_h` tall (width from its aspect, at most 4x the height), playing.
    /// `configured` = the config's `sticker` path, if any; `rev` changes when its edit did.
    pub fn tile(&mut self, ui: &mut egui::Ui, dock: Option<HWND>, theme: Theme, configured: Option<&str>, rev: &str, tile_h: f32, clear: bool) -> egui::Response {
        let fresh = self.resolved.as_ref().is_some_and(|r| r.0.as_deref() == configured && r.2.elapsed() < Duration::from_secs(30)) && self.rev == rev;
        if !fresh {
            self.resolved = Some((configured.map(String::from), path(configured), Instant::now()));
            self.rev = rev.into();
        }
        let edit = if fresh { self.edit.clone() } else { self.resolved.as_ref().and_then(|r| r.1.as_deref()).map(Edit::load).unwrap_or_default() };
        let file = self.resolved.as_ref().and_then(|r| r.1.clone());
        let px = (tile_h * ui.ctx().pixels_per_point()).round() as usize;
        // Another size: made again too, with the old frames shown meanwhile.
        if file != self.loaded || clear != self.clear || edit != self.edit || (px != self.px && self.job.is_none()) {
            if file != self.loaded || clear != self.clear {
                (self.frames, self.still, self.player) = Default::default();
            }
            (self.clear, self.px) = (clear, px);
            self.edit = edit.clone();
            self.loaded = file.clone();
            self.job = file.map(|f| {
                let (tx, rx) = mpsc::channel();
                std::thread::spawn(move || {
                    let mut frames = decode_as(&f, &edit, px, usize::MAX);
                    if let Some(v) = frames.as_mut().filter(|_| clear) {
                        clear_black(v);
                    }
                    let _ = tx.send(frames);
                });
                rx
            });
        }
        if let Some(rx) = &self.job {
            if let Ok(res) = rx.try_recv() {
                self.job = None;
                if let Some(frames) = res {
                    self.size = Vec2::new(frames[0].image.size[0] as f32, frames[0].image.size[1] as f32);
                    // Mipmapped: a big picture shrunk to the dock stays crisp instead of shimmering.
                    let opts = TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));
                    self.still = Some(ui.ctx().load_texture("sticker", frames[0].image.clone(), opts));
                    self.frames = std::sync::Arc::new(frames);
                    self.player = None;
                }
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
        }
        let h = tile_h;
        let w = if self.size.y > 0.0 { (h * self.size.x / self.size.y).clamp(24.0, h * WIDEST_EDITED) } else { h };
        let (r, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
        if self.frames.is_empty() {
            // Nothing (yet): a quiet placeholder that says what goes here.
            ui.painter().rect_filled(r, 8, theme.card);
            ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, "GIF", egui::FontId::proportional(12.0), theme.fg.gamma_multiply(0.6));
            return resp;
        }
        // A GIF plays in a small window of its own inside the dock, fed by its own thread: the dock
        // is not drawn again for every frame of it.
        if self.frames.len() > 1 {
            let k = ui.ctx().pixels_per_point();
            let at = [r.left() * k, r.top() * k, r.width() * k, r.height() * k].map(|v| v.round() as i32);
            if self.player.is_none() {
                self.player = dock.and_then(|d| Player::new(d, self.frames.clone()));
            }
            if let Some(p) = &mut self.player {
                p.place(at, (self.edit.round.min(h / 2.0) * k).round());
                return resp;
            }
        }
        if let Some(tex) = &self.still {
            let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().add(egui::epaint::RectShape::filled(r, self.edit.round.min(h / 2.0), Color32::WHITE).with_texture(tex.id(), uv));
        }
        resp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_background_goes_dark_parts_inside_stay() {
        let mut img = ColorImage::new([7, 7], vec![Color32::BLACK; 49]);
        for i in (0..49).filter(|i| (2..5).contains(&(i % 7)) && (2..5).contains(&(i / 7))) {
            img.pixels[i] = Color32::from_rgb(200, 150, 120);
        }
        img.pixels[24] = Color32::BLACK; // enclosed by the subject
        let mut v = vec![Frame { image: img, delay: Duration::ZERO }];
        clear_black(&mut v);
        let p = &v[0].image.pixels;
        assert_eq!((p[0].a(), p[8].a(), p[16].a(), p[24].a()), (0, 0, 255, 255));
        // A bright picture is left alone.
        let mut v = vec![Frame { image: ColorImage::new([4, 4], vec![Color32::from_rgb(90, 90, 90); 16]), delay: Duration::ZERO }];
        v[0].image.pixels[0] = Color32::BLACK;
        clear_black(&mut v);
        assert!(v[0].image.pixels.iter().all(|p| p.a() == 255));
    }

    #[test]
    fn black_bars_are_trimmed_across_frames() {
        // 4 wide x 50 tall; frame 1 has content on row 20, frame 2 on row 30: rows 20..=30 kept
        // plus a 2-row margin (50 / 25).
        let frame = |row: usize| {
            let mut px = vec![Color32::BLACK; 4 * 50];
            px[row * 4] = Color32::WHITE;
            Frame { image: ColorImage::new([4, 50], px), delay: Duration::from_millis(100) }
        };
        let (a, b) = (frame(20).image, frame(30).image);
        assert_eq!(busy_rows([&a, &b].into_iter()), [0.0, 18.0 / 50.0, 1.0, 15.0 / 50.0]);
        // Nothing to trim, or nothing at all to see: everything stays.
        assert_eq!(busy_rows([&ColorImage::filled([2, 2], Color32::WHITE)].into_iter()), [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(busy_rows([&ColorImage::filled([2, 2], Color32::BLACK)].into_iter()), [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn edits_survive_their_file() {
        let e = Edit { crop: Some([0.1, 0.2, 0.5, 0.25]), from: 1.5, to: 4.0, speed: 2.0, bounce: true, turn: 3, flip_y: true, stretch: 1.5, round: 0.0, light: 0.3, contrast: -0.2, color: 1.0, ..Default::default() };
        assert_eq!(Edit::parse(&e.text()), e);
        assert_eq!(Edit::parse(&Edit::default().text()), Edit::default());
        let bad = Edit::parse("crop=5 -1 9 NaN\nspeed=0\nturn=9\nfrom=5\nto=2\nround=x\ncolor=inf\n");
        assert_eq!(bad, Edit { speed: 0.25, turn: 1, ..Default::default() });
        // Colours: black and white stay, grey gets lighter; no colour left at -1.
        let mut img = ColorImage::new([4, 1], vec![Color32::BLACK, Color32::WHITE, Color32::from_gray(100), Color32::TRANSPARENT]);
        Edit { light: 0.5, ..Default::default() }.paint(&mut img);
        assert!(img.pixels[0] == Color32::BLACK && img.pixels[1] == Color32::WHITE && img.pixels[2].r() > 110 && img.pixels[3] == Color32::TRANSPARENT);
        let mut img = ColorImage::filled([1, 1], Color32::from_rgb(200, 20, 20));
        Edit { color: -1.0, ..Default::default() }.paint(&mut img);
        assert!(img.pixels[0].r() == img.pixels[0].b());
    }

    #[test]
    fn frames_fit_the_window_exactly() {
        let img = ColorImage::new([10, 6], vec![Color32::from_rgb(200, 100, 50); 60]);
        for (w, h) in [(7, 5), (10, 6), (23, 17)] {
            let p = fit(&img, w, h, 0.0);
            assert_eq!(p.len(), w * h * 4);
            assert!(p.chunks(4).all(|c| c == [50, 100, 200, 255]), "{w}x{h}");
        }
        let p = fit(&img, 40, 30, 8.0);
        assert_eq!((p[3], p[(15 * 40 + 20) * 4 + 3]), (0, 255)); // corner cut, middle whole
    }

    #[test]
    fn tall_frames_are_shrunk() {
        let (e, all) = (Edit::default(), [0.0, 0.0, 1.0, 1.0]);
        let size = |w: usize, h: usize, e: &Edit, crop, stretch| cut(ColorImage::filled([w, h], Color32::WHITE), 0, e, crop, 100, stretch, WIDEST).size;
        assert_eq!((size(800, 450, &e, all, 1.0), size(4, 50, &e, all, 1.0)), ([178, 100], [4, 50]));
        assert_eq!((size(800, 100, &e, all, 1.0), size(800, 400, &e, [0.5, 0.0, 0.25, 0.5], 1.5)), ([400, 100], [150, 100]));
        // Lying on its side, the crop counts on the turned picture.
        assert_eq!(size(800, 400, &Edit { turn: 1, ..e }, [0.0, 0.0, 1.0, 0.5], 1.0), [100, 100]);
        // 1 2 / 3 4 / 5 6 turned right once: 5 3 1 / 6 4 2.
        let n = |v: &[u8]| v.iter().map(|g| Color32::from_gray(*g)).collect::<Vec<_>>();
        let a = ColorImage::new([2, 3], n(&[1, 2, 3, 4, 5, 6]));
        assert_eq!((rotate(&a, 90).size, rotate(&a, 90).pixels), ([3, 2], n(&[5, 3, 1, 6, 4, 2])));
        assert_eq!(rotate(&rotate(&a, 90), 270).pixels, a.pixels);
        assert_eq!(rotate(&rotate(&a, 90), 90).pixels, rotate(&a, 180).pixels);
    }

    /// `LGW_MEDIA` = a folder of videos / pictures: each decodes; a contact sheet of them.
    #[test]
    #[ignore = "needs files"]
    fn real_files_decode() {
        for f in std::fs::read_dir(std::env::var("LGW_MEDIA").unwrap()).unwrap().flatten().map(|e| e.path()).filter(|p| is_picture(p)) {
            let t = Instant::now();
            let v = decode(&f, 50, usize::MAX).unwrap_or_else(|| panic!("{f:?}"));
            println!("{:?}: {} frames of {:?}, {:?}, took {:?}", f.file_name().unwrap(), v.len(), v[0].image.size, v[0].delay, t.elapsed());
            assert!(v.iter().all(|x| x.image.size == v[0].image.size && x.image.size[1] <= 50));
            let (w, n) = (v[0].image.size[0], v.len());
            let h = v[0].image.size[1];
            let mut out = vec![0u8; w * 6 * h * 3];
            for (k, fr) in (0..6).map(|k| (k, &v[k * n / 6].image)) {
                for (i, p) in fr.pixels.iter().enumerate() {
                    let o = ((i / w) * w * 6 + k * w + i % w) * 3;
                    // Over a blue glass: what was cleared shows it.
                    let b = |c: u8, back: u32| (c as u32 + back * (255 - p.a() as u32) / 255).min(255) as u8;
                    out[o..o + 3].copy_from_slice(&[b(p.r(), 60), b(p.g(), 90), b(p.b(), 150)]);
                }
            }
            let _ = std::fs::create_dir_all("target/shots");
            std::fs::write(format!("target/shots/{}.ppm", f.file_stem().unwrap().to_string_lossy()), [format!("P6 {} {h} 255\n", w * 6).into_bytes(), out].concat()).unwrap();
        }
    }

    #[test]
    fn plays_a_two_frame_gif() {
        // 1x1 GIF89a, palette red / black: frame 1 red for 100 ms, frame 2 black for 200 ms.
        let frame = |delay: u8, lzw: u8| [0x21, 0xF9, 4, 0, delay, 0, 0, 0, 0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, lzw, 0x01, 0];
        let mut gif = b"GIF89a".to_vec();
        gif.extend([1, 0, 1, 0, 0x80, 0, 0, 0xFF, 0, 0, 0, 0, 0]);
        gif.extend(frame(10, 0x44)); // pixel = colour 0
        gif.extend(frame(20, 0x4C)); // pixel = colour 1
        gif.push(0x3B);
        let f = std::env::temp_dir().join(format!("lgw_sticker_{}.gif", std::process::id()));
        std::fs::write(&f, gif).unwrap();
        let frames = decode(&f, 100, 99).expect("decoded");
        let _ = std::fs::remove_file(&f);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].image.size, [1, 1]);
        assert_eq!((frames[0].image.pixels[0], frames[1].image.pixels[0]), (Color32::from_rgb(255, 0, 0), Color32::from_rgb(0, 0, 0)));
        assert_eq!((frames[0].delay, frames[1].delay), (Duration::from_millis(100), Duration::from_millis(200)));
    }
}
