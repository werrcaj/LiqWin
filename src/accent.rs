//! A lively accent (config `accent_live`): the colour of the wallpaper, or of the album art while
//! music plays, in place of the Windows accent. Never over an accent the user picked.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::Color32;

/// `c` bright and saturated enough to be an accent; None when it is close to grey or black.
pub fn lively(c: [u8; 3]) -> Option<[u8; 3]> {
    let f = c.map(|v| v as f32);
    let (mx, mn) = (f[0].max(f[1]).max(f[2]), f[0].min(f[1]).min(f[2]));
    if mx < 30.0 || (mx - mn) / mx < 0.25 {
        return None;
    }
    // Same hue, value 235, saturation 0.55 .. 0.8 (pale colours look grey on glass, full ones shout).
    let s = ((mx - mn) / mx).clamp(0.55, 0.8);
    Some(f.map(|v| (235.0 * (1.0 - s * (mx - v) / (mx - mn))).round() as u8))
}

/// Windows' own copy of the current wallpaper picture.
pub fn wallpaper_file() -> std::path::PathBuf {
    #[cfg(test)]
    if let Some(p) = std::env::var_os("LGW_WALLPAPER") {
        return p.into(); // the README pictures
    }
    std::path::PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join(r"Microsoft\Windows\Themes\TranscodedWallpaper")
}

#[derive(Default)]
pub struct Live {
    /// Colour of the wallpaper file, read on a worker.
    wall: Arc<Mutex<Option<[u8; 3]>>>,
    stamp: Option<SystemTime>,
    checked: Option<Instant>,
    /// Last colour seen on the bare desktop behind the dock (live wallpapers have no file).
    seen: Option<[u8; 3]>,
}

impl Live {
    /// Once a second. `desktop`: what is behind the dock while no window is.
    pub fn tick(&mut self, desktop: Option<[u8; 3]>) {
        if self.checked.is_none_or(|t| t.elapsed() > Duration::from_secs(30)) {
            self.checked = Some(Instant::now());
            let file = wallpaper_file();
            let stamp = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
            if stamp != self.stamp {
                (self.stamp, self.seen) = (stamp, None);
                let out = self.wall.clone();
                std::thread::spawn(move || {
                    let c = std::fs::read(file).ok().and_then(|b| crate::media::vivid_of_file(&b));
                    *out.lock().unwrap_or_else(|e| e.into_inner()) = c.and_then(|c| lively([c.r(), c.g(), c.b()]));
                });
            }
        }
        if let Some(c) = desktop.and_then(lively) {
            // A moving wallpaper changes a little all the time: only a real change counts.
            if self.seen.is_none_or(|s| s.iter().zip(&c).map(|(a, b)| a.abs_diff(*b) as u32).sum::<u32>() > 60) {
                self.seen = Some(c);
            }
        }
    }

    /// The accent now: the cover's colour while music plays, else the desktop's.
    pub fn pick(&self, art: Option<Color32>) -> Option<[u8; 3]> {
        art.and_then(|c| lively([c.r(), c.g(), c.b()])).or(self.seen).or(*self.wall.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lively_keeps_the_hue_and_refuses_greys() {
        assert_eq!(lively([90, 88, 86]), None);
        assert_eq!(lively([3, 0, 9]), None);
        let c = lively([23, 45, 80]).unwrap(); // a dark navy wallpaper
        assert!(c[2] == 235 && c[0] < c[1] && c[1] < c[2] && c[0] >= 47, "{c:?}");
        let mut l = Live { checked: Some(Instant::now()), ..Default::default() };
        l.tick(Some([20, 60, 120]));
        let blue = l.pick(None);
        l.tick(Some([60, 60, 60])); // a grey moment: the colour stays
        l.tick(Some([21, 62, 120])); // hardly moved
        assert!(blue.is_some() && l.pick(None) == blue);
        assert_ne!(l.pick(Some(Color32::from_rgb(200, 40, 40))), blue); // music first
        assert_eq!(l.pick(Some(Color32::GRAY)), blue); // black and white cover
    }

    /// `cargo test wallpaper_colour -- --ignored --nocapture`
    #[test]
    #[ignore = "reads this PC's wallpaper"]
    fn wallpaper_colour() {
        let mut l = Live::default();
        l.tick(None);
        std::thread::sleep(Duration::from_secs(4));
        println!("wallpaper accent: {:?}", l.pick(None));
    }
}
