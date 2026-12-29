//! The Start button's picture (built in, four panes in a colour, or the user's photo) and its click
//! animation, for the dock, for `genie::burst` (past the dock's edges) and for the settings preview.

use std::path::{Path, PathBuf};

use eframe::egui::{self, pos2, Color32, ColorImage, Vec2};

use crate::config::{self, Config};

/// Side of the picture in px, about what a large dock shows.
const SIDE: usize = 96;
/// Key of the photo's path in the config.
const PHOTO: &str = "start.pic";
/// Files the photo may be.
pub const KINDS: &str = "*.png;*.jpg;*.jpeg;*.webp;*.bmp;*.gif;*.ico;*.heic";

/// Changes whenever `image` would give another picture.
pub fn key(cfg: &Config) -> String {
    format!("{} {:?} {:?}", cfg.start_look, cfg.start_rgb, photo_path(cfg))
}

pub fn photo_path(cfg: &Config) -> Option<PathBuf> {
    cfg.paths(PHOTO).first().map(PathBuf::from)
}

/// The square picture as set, and whether that worked (a photo that is gone or unreadable: the
/// built-in one).
pub fn image(cfg: &Config) -> (ColorImage, bool) {
    match config::START_LOOKS[cfg.start_look] {
        "color" => (panes(cfg.start_rgb.unwrap_or(config::DEFAULT_ACCENT)), true),
        "photo" => match photo_path(cfg).and_then(|p| photo(&p)) {
            Some(img) => (img, true),
            None => (built_in(), false),
        },
        _ => (built_in(), true),
    }
}

fn built_in() -> ColorImage {
    let i = eframe::icon_data::from_png_bytes(include_bytes!("../assets/start.png")).expect("assets/start.png");
    ColorImage::from_rgba_unmultiplied([i.width as usize, i.height as usize], &i.rgba)
}

/// How much of the px at `x`, `y` a rounded square with its corner at `at` covers.
fn cover(x: usize, y: usize, at: (f32, f32), side: f32, radius: f32) -> f32 {
    let half = side / 2.0;
    let q = |v: usize, a: f32| ((v as f32 + 0.5 - a - half).abs() - (half - radius)).max(0.0);
    let (dx, dy) = (q(x, at.0), q(y, at.1));
    (radius + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0)
}

/// Windows' four panes in `rgb`, a little lighter at the top.
fn panes(rgb: [u8; 3]) -> ColorImage {
    let side = SIDE as f32 * 0.44;
    let far = SIDE as f32 - side - 2.0;
    let px = (0..SIDE * SIDE).map(|i| {
        let (x, y) = (i % SIDE, i / SIDE);
        let a = [(2.0, 2.0), (far, 2.0), (2.0, far), (far, far)].map(|at| cover(x, y, at, side, 9.0)).into_iter().fold(0.0, f32::max);
        let light = 0.28 * (1.0 - y as f32 / SIDE as f32);
        let [r, g, b] = rgb.map(|c| (c as f32 + (255.0 - c as f32) * light) as u8);
        Color32::from_rgb(r, g, b).gamma_multiply(a)
    });
    ColorImage::new([SIDE, SIDE], px.collect())
}

/// The middle square of the photo, corners rounded.
fn photo(path: &Path) -> Option<ColorImage> {
    let path = path.to_path_buf();
    // Its own thread: the caller's may be a single-threaded COM apartment, which must not wait.
    let src = std::thread::spawn(move || crate::media::picture(&std::fs::read(path).ok()?, 768)).join().ok()??;
    Some(square(&src))
}

fn square(src: &ColorImage) -> ColorImage {
    let [w, h] = src.size;
    let side = w.min(h);
    let (x0, y0) = ((w - side) / 2, (h - side) / 2);
    let span = |i: usize| (i * side / SIDE, ((i + 1) * side).div_ceil(SIDE).max(i * side / SIDE + 1));
    let px = (0..SIDE * SIDE).map(|i| {
        let (x, y) = (i % SIDE, i / SIDE);
        let ((xa, xb), (ya, yb)) = (span(x), span(y));
        let (mut sum, mut n) = ([0u32; 4], 0);
        for sy in ya..yb {
            for sx in xa..xb {
                let c = src.pixels[(y0 + sy) * w + x0 + sx].to_array();
                (0..4).for_each(|k| sum[k] += c[k] as u32);
                n += 1;
            }
        }
        let [r, g, b, a] = sum.map(|s| (s / n) as u8);
        Color32::from_rgba_premultiplied(r, g, b, a).gamma_multiply(cover(x, y, (0.0, 0.0), SIDE as f32, SIDE as f32 * 0.22))
    });
    ColorImage::new([SIDE, SIDE], px.collect())
}

/// Takes `src` as the photo: a copy next to the settings, so moving the original away changes
/// nothing. The copy before it goes.
pub fn set_photo(cfg: &mut Config, src: &Path) -> std::io::Result<()> {
    let dir = config::path().parent().map(Path::to_path_buf).unwrap_or_default();
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let to = dir.join(format!("start-{stamp}.{}", src.extension().unwrap_or_default().to_string_lossy()));
    std::fs::create_dir_all(&dir)?;
    std::fs::copy(src, &to)?;
    if let Some(old) = photo_path(cfg).filter(|p| p.parent() == Some(&dir) && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("start-"))) {
        let _ = std::fs::remove_file(old);
    }
    cfg.set_paths(PHOTO, &[to.to_string_lossy().into_owned()]);
    Ok(())
}

/// The picture at one moment of the click animation; lengths in sizes of the picture.
pub struct Pose {
    pub angle: f32,
    /// The four panes this far from the centre.
    pub gap: f32,
    pub grow: f32,
    /// Off its place, away from the screen's edge.
    pub lift: f32,
    /// A ring spreads behind.
    pub ring: bool,
}

/// `anim`: index into `config::START_ANIMS`; `t` 0..1, at rest at both ends. `room`: 0 inside the
/// dock .. 1 free to leave it.
pub fn pose(anim: usize, t: f32, room: f32) -> Pose {
    let rest = Pose { angle: 0.0, gap: 0.0, grow: 1.0, lift: 0.0, ring: false };
    if !(t > 0.0 && t < 1.0) {
        return rest;
    }
    use std::f32::consts::{PI, TAU};
    let turn = TAU * (1.0 - (1.0 - t).powi(3));
    let wave = (PI * t).sin();
    match config::START_ANIMS[anim] {
        "burst" => Pose { angle: turn, gap: wave * (0.17 + 0.15 * room), grow: 1.0 + wave * (0.18 + 0.22 * room), lift: 0.35 * room * wave, ring: true },
        "spin" => Pose { angle: turn, grow: 1.0 + wave * (0.08 + 0.17 * room), ..rest },
        // Two hops, the second lower.
        "bounce" => Pose { lift: (TAU * t).sin().abs() * (1.0 - t) * (0.14 + 0.76 * room), ..rest },
        _ => rest,
    }
}

/// The picture around `c`, `size` at rest, at `t` of its click animation (1: at rest). `part`: the
/// panes that far apart at rest; `dir`: where it rises to, -1 up, 1 down.
#[allow(clippy::too_many_arguments)]
pub fn mark(p: &egui::Painter, tex: egui::TextureId, c: egui::Pos2, size: f32, anim: usize, t: f32, room: f32, dir: f32, part: f32, ring: Color32) {
    let at = pose(anim, t, room);
    if at.ring {
        let ease = 1.0 - (1.0 - t).powi(3);
        p.circle_stroke(c, size * (0.45 + (0.6 + 0.5 * room) * ease), egui::Stroke::new(3.0 * (1.0 - t), ring.gamma_multiply(1.0 - t)));
    }
    let c = c + Vec2::new(0.0, dir * at.lift * size);
    let rot = egui::emath::Rot2::from_angle(at.angle);
    let half = size * at.grow / 4.0;
    let gap = (at.gap + part) * size;
    let mut mesh = egui::Mesh::with_texture(tex);
    for (dx, dy) in [(-1.0_f32, -1.0_f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let centre = Vec2::new(dx, dy) * (half + gap);
        let uv0 = pos2(if dx < 0.0 { 0.0 } else { 0.5 }, if dy < 0.0 { 0.0 } else { 0.5 });
        let i = mesh.vertices.len() as u32;
        for (cx, cy) in [(0.0_f32, 0.0_f32), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            let corner = centre + Vec2::new((cx * 2.0 - 1.0) * half, (cy * 2.0 - 1.0) * half);
            mesh.vertices.push(egui::epaint::Vertex { pos: c + rot * corner, uv: uv0 + Vec2::new(cx, cy) * 0.5, color: Color32::WHITE });
        }
        mesh.add_triangle(i, i + 1, i + 2);
        mesh.add_triangle(i, i + 2, i + 3);
    }
    p.add(egui::Shape::mesh(mesh));
}

/// Only the four panes part under the pointer: a photo stays whole.
pub fn part(cfg: &Config, hover: f32) -> f32 {
    if config::START_LOOKS[cfg.start_look] == "photo" { 0.0 } else { hover * 0.03 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_and_photo_make_the_picture() {
        let img = panes([200, 0, 0]);
        let at = |i: &ColorImage, x: usize, y: usize| i.pixels[y * SIDE + x];
        assert_eq!((at(&img, 48, 48).a(), at(&img, 20, 20).a(), at(&img, 75, 75).a()), (0, 255, 255));
        assert!(at(&img, 75, 75).r() >= 200 && at(&img, 75, 75).g() < 40);
        // A wide picture, red | green | red: the middle square of it, round at the corners.
        let wide = ColorImage::new([300, 100], (0..30_000).map(|i| if (100..200).contains(&(i % 300)) { Color32::GREEN } else { Color32::RED }).collect());
        let sq = square(&wide);
        assert_eq!((sq.size, at(&sq, 1, 48), at(&sq, 94, 48), at(&sq, 0, 0).a()), ([SIDE, SIDE], Color32::GREEN, Color32::GREEN, 0));
        // Smaller than the button.
        assert_eq!(at(&square(&ColorImage::filled([3, 5], Color32::BLUE)), 48, 48), Color32::BLUE);
    }

    #[test]
    fn a_lost_photo_shows_the_built_in_picture() {
        let cfg = Config::parse("start_look=photo\nstart.pic=C:\\no\\such.png");
        let (img, ok) = image(&cfg);
        assert!(!ok && img == built_in());
        assert_ne!(key(&cfg), key(&Config::parse("start_look=photo")));
    }

    #[test]
    fn a_photo_is_read_from_its_file() {
        let img = photo(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/app.png"))).unwrap();
        assert!(img.pixels[48 * SIDE + 48].a() == 255);
    }

    #[test]
    fn every_animation_starts_and_ends_at_rest() {
        for a in 0..config::START_ANIMS.len() {
            for t in [0.001, 0.999] {
                let p = pose(a, t, 1.0);
                let turned = p.angle.sin().abs();
                assert!(p.gap < 0.01 && (p.grow - 1.0).abs() < 0.01 && p.lift < 0.02 && turned < 0.03, "{a} {t}");
            }
        }
    }
}
