//! Settings in `%APPDATA%\LiqWin\config.txt` (or `$LGW_CONFIG`) as `key=value` lines, shared by
//! the dock and the settings process. Unknown keys are kept on save.
//!
//! Every typed setting is one line of the `settings!` table below: section, name (= config key),
//! type, default (= the dock's original behaviour) and how it is parsed / clamped.

use std::path::PathBuf;
use std::time::SystemTime;

use eframe::egui::Color32;
use windows::Win32::Foundation::SYSTEMTIME;

use crate::i18n::{l, t};
use crate::popup::Theme;

/// Dock widgets that can be switched off with `widget.<id>=0`.
pub const WIDGETS: [&str; 23] = [
    "cpu", "ram", "gpu", "battery", "volume", "clock", "search", "media", "calendar", "sysmon", "tray", "quick", "keyboard",
    "notifications", "desktop", "desktops", "usb", "screentime", "power", "recent", "clipboard", "sticker", "weather",
];
/// Widgets off until the user turns them on.
const WIDGETS_OFF: [&str; 1] = ["clipboard"];
/// Default left-to-right order of the items right of the apps (`order=` overrides it). The
/// "sticker" (GIF / picture, `sticker.rs`) is not one of them: it sits left of the Start button.
/// "pins" are the tray icons pinned out of the overflow: a group of their own, so they can stand
/// apart from the chevron ("tray").
pub const ORDER: [&str; 20] = [
    "search", "media", "cpu", "ram", "gpu", "battery", "volume", "quick", "desktops", "usb", "screentime", "recent", "clipboard",
    "power", "tray", "pins", "weather", "notifications", "clock", "desktop",
];
/// `dock_size` values and their zoom factor.
pub const SIZES: [(&str, f32); 4] = [("small", 0.85), ("medium", 1.0), ("large", 1.15), ("xl", 1.3)];
const SIZE_NAMES: [&str; 4] = [SIZES[0].0, SIZES[1].0, SIZES[2].0, SIZES[3].0];
/// `edge` values: the screen edge the dock sits on.
pub const EDGES: [&str; 2] = ["bottom", "top"];
pub const CORNERS: [&str; 4] = ["pill", "rounded", "square", "glass"];
pub const TEXT_COLORS: [&str; 3] = ["auto", "light", "dark"];
pub const MIDDLE_CLICK: [&str; 3] = ["none", "new", "close"];
pub const CLICK_ACTIVE: [&str; 2] = ["minimize", "nothing"];
pub const INDICATORS: [&str; 3] = ["dots", "numbers", "none"];
/// What a lone press of the Windows key does (`details.rs`). "start": the Start menu, ours or Windows' (`own_start`).
pub const WIN_KEYS: [&str; 6] = ["start", "windows", "desktop", "taskview", "app", "none"];
/// How a window minimized from its title bar flies into its dock button (`minanim.rs`).
pub const MIN_ANIMS: [&str; 4] = ["genie", "scale", "fade", "none"];
pub const DRAG_ANIMS: [&str; 4] = ["wobbly", "jelly", "elastic", "none"];
/// What the Start button shows (`startpic.rs`).
pub const START_LOOKS: [&str; 3] = ["picture", "color", "photo"];
pub const START_ANIMS: [&str; 4] = ["burst", "spin", "bounce", "none"];
pub const HOVER_ANIMS: [&str; 4] = ["lift", "glow", "bounce", "none"];
pub const CLOSE_ANIMS: [&str; 4] = ["fade", "shrink", "fall", "none"];
pub const MAX_ANIMS: [&str; 3] = ["smooth", "spring", "none"];
pub const OPEN_ANIMS: [&str; 4] = ["zoom", "rise", "fade", "none"];
/// How popups and the Start menu open (`popup.rs`).
pub const POPUP_ANIMS: [&str; 5] = ["rise", "spring", "zoom", "fade", "none"];
pub const DATE_FORMATS: [&str; 3] = ["dmy", "dmon", "weekday"];
/// Settings sections (ids used by `reset_section`).
/// Settings pages in sidebar order. "pins", "music" and "screentime" have no keys of their own
/// (settings_pages.rs), so they have no "Reset to defaults".
pub const SECTIONS: [&str; 12] =
    ["appearance", "glass", "dock", "widgets", "pins", "animation", "behaviour", "music", "clock", "screentime", "system", "about"];
/// Pages without settings of their own: no reset button.
pub const TOOL_SECTIONS: [&str; 3] = ["pins", "screentime", "about"];
pub const DEFAULT_ACCENT: [u8; 3] = [80, 170, 255];

pub fn path() -> PathBuf {
    // Not the installed (elevated) dock: any program could point it at a file only administrators may write.
    if let Some(p) = std::env::var_os("LGW_CONFIG").filter(|_| !crate::elevate::protected()) {
        return PathBuf::from(p);
    }
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("LiqWin").join("config.txt")
}

/// How one setting's text is read and written.
trait Kind<T> {
    fn parse(&self, s: &str) -> Option<T>;
    fn show(&self, v: &T) -> String;
    fn range(&self) -> Option<(f32, f32)> {
        None
    }
}

struct Flag;
impl Kind<bool> for Flag {
    fn parse(&self, s: &str) -> Option<bool> {
        match s {
            "1" | "true" => Some(true),
            "0" | "false" => Some(false),
            _ => None,
        }
    }
    fn show(&self, v: &bool) -> String {
        (if *v { "1" } else { "0" }).into()
    }
}

/// Number clamped to `lo..=hi`.
struct Num(f32, f32);
impl Kind<f32> for Num {
    fn parse(&self, s: &str) -> Option<f32> {
        s.parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(self.0, self.1))
    }
    fn show(&self, v: &f32) -> String {
        format!("{}", (v * 1000.0).round() / 1000.0)
    }
    fn range(&self) -> Option<(f32, f32)> {
        Some((self.0, self.1))
    }
}

/// One of `names`, stored as its index.
struct Pick(&'static [&'static str]);
impl Kind<usize> for Pick {
    fn parse(&self, s: &str) -> Option<usize> {
        self.0.iter().position(|n| *n == s)
    }
    fn show(&self, v: &usize) -> String {
        self.0[*v].into()
    }
}

/// Index below the bound.
struct Index(usize);
impl Kind<usize> for Index {
    fn parse(&self, s: &str) -> Option<usize> {
        s.parse().ok().filter(|&v| v < self.0)
    }
    fn show(&self, v: &usize) -> String {
        v.to_string()
    }
}

/// `#rrggbb`, or empty = none.
struct Rgb;
impl Kind<Option<[u8; 3]>> for Rgb {
    fn parse(&self, s: &str) -> Option<Option<[u8; 3]>> {
        if s.is_empty() {
            return Some(None);
        }
        let h = s.strip_prefix('#')?;
        let n = u32::from_str_radix(h, 16).ok().filter(|_| h.len() == 6)?;
        Some(Some([(n >> 16) as u8, (n >> 8) as u8, n as u8]))
    }
    fn show(&self, v: &Option<[u8; 3]>) -> String {
        v.map_or(String::new(), |c| format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]))
    }
}

/// A code from `i18n::LANGS`.
struct Lang;
impl Kind<String> for Lang {
    fn parse(&self, s: &str) -> Option<String> {
        crate::i18n::LANGS.iter().any(|x| x.0 == s).then(|| s.to_string())
    }
    fn show(&self, v: &String) -> String {
        v.clone()
    }
}

macro_rules! settings {
    ($( $sec:literal $name:ident : $ty:ty = $def:expr, $kind:expr; )*) => {
        pub struct Config {
            $( pub $name: $ty, )*
            /// Every line of the file in order (widgets, order and unknown keys live only here).
            raw: Vec<(String, String)>,
            /// `raw` as last read from / written to disk: `save` writes back only what differs from it.
            base: Vec<(String, String)>,
            /// Modification time of the file when loaded; None = no file yet (first run).
            pub mtime: Option<SystemTime>,
            /// The last `save` failed: `raw` still differs from `base`, the next `save` writes it.
            unsaved: bool,
        }

        impl Config {
            fn defaults(raw: Vec<(String, String)>) -> Self {
                Self { $( $name: $def, )* raw, base: Vec::new(), mtime: None, unsaved: false }
            }

            fn read_fields(&mut self) {
                $( if let Some(v) = self.get(stringify!($name)).and_then(|s| Kind::<$ty>::parse(&$kind, s)) { self.$name = v; } )*
            }

            fn write_fields(&mut self) {
                $( let v = Kind::<$ty>::show(&$kind, &self.$name); self.set(stringify!($name), &v); )*
            }

            /// Slider range of numeric setting `key`.
            pub fn range(key: &str) -> (f32, f32) {
                $( if key == stringify!($name) { if let Some(r) = Kind::<$ty>::range(&$kind) { return r; } } )*
                (0.0, 1.0)
            }

            /// Every typed setting of section `sec` back to its default.
            fn reset_fields(&mut self, sec: &str) {
                let d = Self::defaults(Vec::new());
                $( if $sec == sec { self.$name = d.$name; } )*
            }

            #[cfg(test)]
            fn keys() -> Vec<(&'static str, &'static str)> {
                vec![$( ($sec, stringify!($name)), )*]
            }
        }
    };
}

settings! {
    "appearance" tint: usize = 0, Index(crate::TINTS.len());
    // Custom tint colour; None = the preset `tint`.
    "appearance" tint_rgb: Option<[u8; 3]> = None, Rgb;
    "appearance" accent: Option<[u8; 3]> = None, Rgb;
    // No custom accent set: use the Windows accent colour.
    "appearance" follow_system_accent: bool = true, Flag;
    // The accent from the wallpaper, or the album art while music plays (`accent.rs`); a custom
    // accent wins.
    "appearance" accent_live: bool = true, Flag;
    // Light Windows mode: light "Buz" glass + dark text.
    "appearance" follow_system_theme: bool = false, Flag;
    "appearance" text_color: usize = 0, Pick(&TEXT_COLORS);
    // The Start button: its picture, the colour of its panes, its click animation (`startpic.rs`;
    // the photo's path is `start.pic`).
    "appearance" start_look: usize = 0, Pick(&START_LOOKS);
    "appearance" start_rgb: Option<[u8; 3]> = None, Rgb;
    "appearance" start_anim: usize = 0, Pick(&START_ANIMS);
    "dock" dock_size: usize = 1, Pick(&SIZE_NAMES);
    "dock" corner: usize = 1, Pick(&CORNERS);
    "glass" liquid: bool = true, Flag;
    "glass" blur: f32 = 4.0, Num(0.0, 12.0);
    "glass" refraction: f32 = 26.0, Num(0.0, 60.0);
    "glass" rim: f32 = 1.0, Num(0.0, 2.0);
    "glass" chromatic: bool = true, Flag;
    // The dock as a thick slab of clear glass: a wide bevelled rim that mirrors what is behind it.
    "glass" thick: bool = true, Flag;
    // Bright colours behind the glass are muted and darkened there, so text stays readable.
    "glass" calm: bool = true, Flag;
    "glass" tint_opacity: f32 = 1.0, Num(0.0, 2.0);
    // How far one sees through the dock: 50 = as the other glass settings make it, 0 = solid in the
    // tint colour, 100 = perfectly clear. Also on the dock's right-click menu.
    "glass" transparency: f32 = 50.0, Num(0.0, 100.0);
    // Glossy reflection band and highlights (1 = default, up to 3 = ultra glossy, 0 = matte).
    "glass" gloss: f32 = 1.0, Num(0.0, 3.0);
    // A glass lens swells under the hovered app icon.
    "glass" bulge: bool = true, Flag;
    // A soft shadow around the dock (a window of its own, `genie::Shadow`).
    "dock" shadow: bool = true, Flag;
    "dock" icon_size: f32 = 26.0, Num(16.0, 44.0);
    "dock" tile_height: f32 = 44.0, Num(32.0, 64.0);
    "dock" spacing: f32 = 6.0, Num(0.0, 24.0);
    "dock" padding: f32 = 8.0, Num(2.0, 20.0);
    "dock" edge: usize = 0, Pick(&EDGES);
    "dock" edge_gap: f32 = 8.0, Num(0.0, 64.0);
    "dock" offset_x: f32 = 0.0, Num(-1000.0, 1000.0);
    "dock" full_width: bool = false, Flag;
    // Extra width of the Start button (stretched in edit mode); from 40 pt it shows "Start".
    "dock" start_width: f32 = 0.0, Num(0.0, 200.0);
    // Height of the GIF / sticker left of the Start button (a taller one makes the dock taller).
    "widgets" sticker_size: f32 = 44.0, Num(20.0, 160.0);
    // A picture's black background is left out: what it shows stands on the glass itself.
    "widgets" sticker_clear: bool = false, Flag;
    // Neighbouring tiles of a kind share one piece of glass (CPU / RAM / GPU; volume, network, clock…).
    "widgets" group_tiles: bool = true, Flag;
    // CPU / RAM / GPU as a level bar like the volume's; off: the graph of the last minute.
    "widgets" load_bars: bool = true, Flag;
    "dock" magnify: bool = true, Flag;
    "dock" magnify_amount: f32 = crate::geometry::MAG_PEAK, Num(1.0, 1.8);
    "behaviour" autohide: bool = false, Flag;
    "behaviour" autohide_delay: f32 = 1000.0, Num(0.0, 5000.0);
    "behaviour" previews: bool = true, Flag;
    "behaviour" preview_delay: f32 = 400.0, Num(0.0, 2000.0);
    "animation" animations: bool = true, Flag;
    "animation" anim_ms: f32 = 400.0, Num(150.0, 1200.0);
    "animation" min_anim: usize = 0, Pick(&MIN_ANIMS);
    "animation" drag_anim: usize = 0, Pick(&DRAG_ANIMS);
    "animation" hover_anim: usize = 0, Pick(&HOVER_ANIMS);
    "animation" close_anim: usize = 0, Pick(&CLOSE_ANIMS);
    "animation" max_anim: usize = 0, Pick(&MAX_ANIMS);
    "animation" open_anim: usize = 0, Pick(&OPEN_ANIMS);
    "music" music_fx: bool = true, Flag;
    // Lyrics under the player, looked up on lrclib.net and music.163.com by title and artist while it is open.
    "music" lyrics: bool = true, Flag;
    "animation" popup_anim: usize = 0, Pick(&POPUP_ANIMS);
    "behaviour" middle_click: usize = 0, Pick(&MIDDLE_CLICK);
    "behaviour" scroll_cycle: bool = false, Flag;
    // The wheel over an app icon changes that app's volume (with Ctrl when `scroll_cycle` is on).
    "behaviour" scroll_volume: bool = true, Flag;
    // Live info: a pill that grows out of the dock for a moment (`island.rs`).
    "behaviour" island: bool = true, Flag;
    "behaviour" click_active: usize = 0, Pick(&CLICK_ACTIVE);
    "dock" indicator: usize = 0, Pick(&INDICATORS);
    "behaviour" group_apps: bool = true, Flag;
    // Beep when the volume changes (wired in quick.rs `volume_feedback()`).
    "system" volume_feedback: bool = true, Flag;
    "system" own_start: bool = true, Flag;
    // The app of "app" is in the free key `win.app`.
    "behaviour" win_key: usize = 0, Pick(&WIN_KEYS);
    // The lone Windows key works over a fullscreen game too; off: it does nothing there.
    "behaviour" win_key_games: bool = true, Flag;
    // Show the dock and popups in screenshots / screen recordings (liquid glass hides itself only
    // during its few-ms backdrop grabs).
    "system" capturable: bool = true, Flag;
    // Our own notification area: live tray icons with the apps' own click and right-click menus.
    "system" own_tray: bool = true, Flag;
    // The music player detached from the dock into its own floating window, and where it is
    // (screen points; -1 = top right of the work area).
    "music" media_float: bool = false, Flag;
    "music" media_x: f32 = -1.0, Num(-20000.0, 20000.0);
    "music" media_y: f32 = -1.0, Num(-20000.0, 20000.0);
    // Reserve screen space so maximized windows stop above the dock (off: they fill the screen and
    // the dock floats on top, like a macOS dock).
    "system" reserve_space: bool = false, Flag;
    // Tint the glass from the wallpaper behind the dock (follows Wallpaper Engine / slideshows).
    "appearance" tint_from_wallpaper: bool = false, Flag;
    "clock" clock_24h: bool = true, Flag;
    "clock" clock_seconds: bool = false, Flag;
    "clock" clock_date: bool = true, Flag;
    "clock" clock_weekday: bool = true, Flag;
    "clock" date_format: usize = 0, Pick(&DATE_FORMATS);
    // The edit (pencil) button shows only with the pointer on the dock, in place of the divider.
    "widgets" edit_auto_hide: bool = true, Flag;
    "system" hide_taskbar: bool = true, Flag;
    "system" all_monitors: bool = false, Flag;
    "system" autostart: bool = false, Flag;
    // Pause the glass capture, GPU / system sampling and music effects while a fullscreen app or
    // game is in front (the dock is hidden then anyway).
    "system" game_mode: bool = true, Flag;
    // While music plays, the glass takes on the album art's colour.
    "appearance" tint_follow_music: bool = false, Flag;
    // Light "Buz" glass by day, the chosen tint by night: by Windows' light / dark mode when
    // `follow_system_theme` is on, else by the clock (07:00-19:00 = day).
    "appearance" tint_day_night: bool = false, Flag;
    "system" language: String = default_lang().into(), Lang;
}

/// Windows' display language when the dock has it, else English.
fn default_lang() -> &'static str {
    // Primary language id: the low 10 bits of the LANGID.
    match unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() } & 0x3ff {
        0x1f => "tr",
        0x07 => "de",
        0x0a => "es",
        0x0c => "fr",
        0x16 => "pt",
        0x19 => "ru",
        0x04 => "zh",
        0x11 => "ja",
        _ => "en",
    }
}

/// Windows personalization (accent, light / dark, transparency, animations), cached for a few seconds.
pub mod sys {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use windows::core::{w, BOOL, PCWSTR};
    
    use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD};
    use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Sys {
        pub accent: Option<[u8; 3]>,
        /// Explorer\Accent\AccentPalette: 8 shades, light to dark (Windows draws with the light ones on dark surfaces).
        pub palette: Option<[[u8; 3]; 8]>,
        /// "Choose your mode: Light".
        pub light: bool,
        /// Settings > Colours > Transparency effects.
        pub transparency: bool,
        /// Settings > Accessibility > Animation effects.
        pub animations: bool,
        /// Local time is 07:00-19:00 (`tint_day_night` without `follow_system_theme`).
        pub day: bool,
    }

    impl Default for Sys {
        fn default() -> Self {
            Sys { accent: None, palette: None, light: false, transparency: true, animations: true, day: true }
        }
    }

    fn dword(name: PCWSTR) -> Option<u32> {
        let (mut v, mut n) = (0u32, 4u32);
        let ok = unsafe {
            RegGetValueW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), name, RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut n))
        };
        ok.is_ok().then_some(v)
    }

    /// The 32-byte palette value (8 x RGBA) as 8 RGB shades.
    pub(super) fn parse_palette(b: &[u8]) -> Option<[[u8; 3]; 8]> {
        (b.len() >= 32).then(|| std::array::from_fn(|i| [b[i * 4], b[i * 4 + 1], b[i * 4 + 2]]))
    }

    fn palette() -> Option<[[u8; 3]; 8]> {
        let mut buf = [0u8; 64];
        let mut n = buf.len() as u32;
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent"),
                w!("AccentPalette"),
                RRF_RT_REG_BINARY,
                None,
                Some(buf.as_mut_ptr() as *mut _),
                Some(&mut n),
            )
        }
        .ok()
        .ok()?;
        parse_palette(&buf[..n as usize])
    }

    fn read() -> Sys {
        let (mut argb, mut opaque) = (0u32, BOOL(0));
        let accent = unsafe { DwmGetColorizationColor(&mut argb, &mut opaque) }.ok().map(|_| [(argb >> 16) as u8, (argb >> 8) as u8, argb as u8]);
        let mut anim = BOOL(1);
        let _ = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut anim as *mut BOOL as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
        Sys {
            accent,
            palette: palette(),
            light: dword(w!("AppsUseLightTheme")) == Some(1),
            transparency: dword(w!("EnableTransparency")) != Some(0),
            animations: anim.as_bool(),
            day: (7..19).contains(&unsafe { windows::Win32::System::SystemInformation::GetLocalTime() }.wHour),
        }
    }

    static CACHE: Mutex<Option<(Instant, Sys)>> = Mutex::new(None);

    /// Current Windows preferences, re-read at most every 3 s.
    pub fn get() -> Sys {
        let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        match *g {
            Some((t, s)) if t.elapsed() < Duration::from_secs(3) => s,
            _ => {
                let s = read();
                *g = Some((Instant::now(), s));
                s
            }
        }
    }
}

pub(crate) fn mtime() -> Option<SystemTime> {
    std::fs::metadata(path()).and_then(|m| m.modified()).ok()
}

/// Why the last `Config::save` of this process failed; None after a successful one.
static SAVE_ERROR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// The last save failure of this process (shown by the settings window), None when the last save
/// went through.
pub fn last_save_error() -> Option<String> {
    SAVE_ERROR.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_save_error(e: Option<String>) {
    if let Some(e) = &e {
        crate::life_log(&format!("config save failed: {e}"));
    }
    *SAVE_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = e;
}

/// The file's bytes as text. Notepad may save it as UTF-16 ("Unicode") or in the ANSI code page:
/// UTF-16 with a BOM is decoded, a UTF-8 BOM dropped, anything else read as UTF-8 with invalid
/// bytes replaced (the keys are ASCII, so every setting still reads).
pub(crate) fn decode(b: &[u8]) -> String {
    let utf16 = |be: bool| {
        let units: Vec<u16> = b[2..].chunks_exact(2).map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&units)
    };
    match b {
        [0xFF, 0xFE, ..] => utf16(false),
        [0xFE, 0xFF, ..] => utf16(true),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(b).into_owned(),
    }
}

/// The config file's text; empty when there is no file yet. Any other error (locked by a virus
/// scanner, no access) is returned: treating it as empty would let `save` write a file without the
/// pins, order and widgets.
fn read_file(p: &std::path::Path) -> std::io::Result<String> {
    match std::fs::read(p) {
        Ok(b) => Ok(decode(&b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e),
    }
}

/// Held while a process reads, merges and writes the file: the dock and the settings process both
/// save, and without it one could rename its file over the other's in between. Named, so it is
/// shared across processes; released (and closed) on drop.
struct FileLock(windows::Win32::Foundation::HANDLE);

impl FileLock {
    /// Waits up to 3 s; None = the other process holds it that long (hung) or no mutex.
    fn take() -> Option<Self> {
        use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::WaitForSingleObject;
        unsafe {
            let h = crate::elevate::create_mutex(windows::core::w!("Local\\LiqWin.Config")).ok()?;
            // Abandoned = the holder died mid-save; the file is still whole (written by rename).
            match WaitForSingleObject(h, 3000) {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Some(Self(h)),
                _ => {
                    let _ = CloseHandle(h);
                    None
                }
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Threading::ReleaseMutex(self.0);
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

impl Config {
    /// The file as it is now; defaults when there is none yet. On a read error (see `read_file`)
    /// the defaults too, but marked as loaded with an impossible mtime: no first-run wizard, and
    /// `changed()` stays true so the dock tries again.
    pub fn load() -> Self {
        Self::try_load().unwrap_or_else(|e| {
            crate::life_log(&format!("config load failed: {e}"));
            let mut c = Self::parse("");
            c.mtime = Some(SystemTime::UNIX_EPOCH);
            c
        })
    }

    /// The file as it is now, or the read error (the caller keeps what it has).
    pub fn try_load() -> std::io::Result<Self> {
        let mtime = mtime();
        let mut c = Self::parse(&read_file(&path())?);
        c.mtime = mtime;
        Ok(c)
    }

    /// The file changed (or appeared) since this config was loaded.
    pub fn changed(&self) -> bool {
        mtime() != self.mtime
    }

    /// The last `save` failed and its changes still wait to be written (a `save` retries them).
    pub fn unsaved(&self) -> bool {
        self.unsaved
    }

    /// Writes the keys this process changed since load / last save onto the file as it is on disk
    /// now, so keys the other process (dock or settings) wrote meanwhile are kept. Afterwards this
    /// config holds the merged result. On failure nothing is lost: the changes stay pending for the
    /// next `save`, and `last_save_error()` says why.
    pub fn save(&mut self) {
        self.write_fields();
        match self.try_save() {
            Ok(()) => set_save_error(None),
            Err(e) => {
                self.unsaved = true;
                set_save_error(Some(e));
            }
        }
    }

    fn try_save(&mut self) -> Result<(), String> {
        let p = path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _lock = FileLock::take().ok_or("the config file is busy (another LiqWin process holds it)")?;
        // The other process wrote since we loaded: its keys get merged in below, but they were never
        // applied here, so leave `changed()` true and the dock reloads (and applies) them.
        let foreign = self.changed();
        let disk = Self::parse(&read_file(&p).map_err(|e| format!("{}: {e}", p.display()))?);
        let merged = merge(&self.base, &self.raw, disk.raw);
        let text: String = merged.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        // Write then rename, so the dock never reads a half-written file. Per process: the dock and
        // settings never write the same temp file.
        let tmp = p.with_extension(format!("{}.tmp", std::process::id()));
        if let Err(e) = std::fs::write(&tmp, &text).and_then(|_| std::fs::rename(&tmp, &p)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{}: {e}", p.display()));
        }
        *self = Self::parse(&text);
        self.mtime = if foreign { None } else { mtime() };
        Ok(())
    }

    /// The whole file as text (for export).
    pub fn export(&mut self) -> String {
        self.to_text()
    }

    /// Replace every setting with those in `text` (an imported file); `mtime` and the on-disk
    /// baseline are kept, so the next `save` writes all of it.
    pub fn import(&mut self, text: &str) {
        let (mtime, base) = (self.mtime, std::mem::take(&mut self.base));
        *self = Self::parse(text);
        (self.mtime, self.base) = (mtime, base);
    }

    /// Section `sec` (one of `SECTIONS`) back to its defaults.
    pub fn reset_section(&mut self, sec: &str) {
        // The language is no preference to lose with the rest of its page.
        let language = self.language.clone();
        self.reset_fields(sec);
        self.language = language;
        if sec == "widgets" {
            self.raw.retain(|(k, _)| !k.starts_with("widget.") && k != "order");
        }
    }

    /// Called many times a frame: matches `widget.{id}` without building that string.
    pub fn widget_on(&self, id: &str) -> bool {
        let v = self.raw.iter().find(|(k, _)| k.strip_prefix("widget.") == Some(id)).map(|(_, v)| v.as_str());
        v.and_then(|v| Flag.parse(v)).unwrap_or(!WIDGETS_OFF.contains(&id))
    }

    pub fn set_widget(&mut self, id: &str, on: bool) {
        self.set(&format!("widget.{id}"), if on { "1" } else { "0" });
    }

    /// Right-side items in drawing order: `order=` (unknown ids dropped), then every `ORDER` id it
    /// lacks, placed after its nearest default predecessor.
    pub fn order(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        for s in self.get("order").unwrap_or("").split(',') {
            if let Some(id) = ORDER.iter().find(|o| **o == s.trim()) {
                if !out.contains(id) {
                    out.push(id);
                }
            }
        }
        for (i, id) in ORDER.iter().enumerate() {
            if !out.contains(id) {
                let at = ORDER[..i].iter().rev().find_map(|p| out.iter().position(|o| o == p)).map_or(0, |p| p + 1);
                out.insert(at, id);
            }
        }
        out
    }

    pub fn set_order(&mut self, ids: &[&str]) {
        self.set("order", &ids.join(","));
    }

    /// Zoom factor for `dock_size`.
    pub fn scale(&self) -> f32 {
        SIZES[self.dock_size].1
    }

    pub fn top(&self) -> bool {
        EDGES[self.edge] == "top"
    }

    /// Glass corner radius (points) for a dock `h` points tall; None = Windows' own rounding.
    pub fn corner_radius(&self, h: f32) -> Option<f32> {
        match CORNERS[self.corner] {
            "pill" => Some(h / 2.0),
            "square" => Some(0.0),
            "glass" => Some(0.48 * h),
            _ => None,
        }
    }

    /// Liquid glass rendering parameters.
    pub fn glass(&self) -> crate::liquid::Params {
        crate::liquid::Params { blur: self.blur.round() as usize, refract: self.refraction, rim: self.rim, prism: self.chromatic, gloss: self.gloss, calm: self.calm, thick: self.thick, clear: self.transparency / 50.0 - 1.0 }
    }

    /// Colours of the dock, popups and settings window (follows Windows per `follow_system_*`).
    pub fn theme(&self) -> Theme {
        self.theme_with(&sys::get())
    }

    pub(crate) fn theme_with(&self, sys: &sys::Sys) -> Theme {
        // Day / night: Windows' mode when following it, else the clock; day = the light preset.
        let day = if self.follow_system_theme { sys.light } else { sys.day };
        let follow_light = (self.follow_system_theme && sys.light) || (self.tint_day_night && day);
        let (_, c, preset_light) = crate::TINTS[if follow_light { 1 } else { self.tint }];
        let custom = if follow_light { None } else { self.tint_rgb };
        let rgb = custom.unwrap_or([c[0], c[1], c[2]]);
        let auto = if custom.is_some() { luma(rgb) < 150.0 } else { preset_light };
        // A forced text colour that would vanish on this glass (light text on Ice, dark on Night) is
        // ignored: a preset or an old choice must never leave the dock and settings unreadable.
        let light = match TEXT_COLORS[self.text_color] {
            "light" if luma(rgb) < 150.0 => true,
            "dark" if luma(rgb) > 70.0 => false,
            _ => auto,
        };
        let mut alpha = (c[3] as f32 * self.tint_opacity).round().clamp(0.0, 255.0) as u8;
        if !sys.transparency {
            alpha = 245; // Windows transparency off: solid glass
        }
        let fg = if light { Color32::WHITE } else { Color32::from_rgb(25, 25, 30) };
        let card = if light { Color32::from_white_alpha(20) } else { Color32::from_black_alpha(16) };
        // Windows' own rule: light shades of the palette on dark surfaces, dark shades on light ones.
        let shade = sys.palette.map(|p| if light { p[1] } else { p[5] });
        let a = self.accent.or(if self.follow_system_accent { shade.or(sys.accent) } else { None }).unwrap_or(DEFAULT_ACCENT);
        let a = ensure_contrast(a, rgb, 3.0);
        Theme {
            fg,
            card,
            tint: Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], alpha),
            accent: Color32::from_rgb(a[0], a[1], a[2]),
            liquid: self.liquid && sys.transparency,
        }
    }

    /// Clock tile text: (time, caption).
    pub fn clock_text(&self, st: &SYSTEMTIME) -> (String, String) {
        let secs = if self.clock_seconds { format!(":{:02}", st.wSecond) } else { String::new() };
        let time = if self.clock_24h {
            format!("{:02}:{:02}{secs}", st.wHour, st.wMinute)
        } else {
            let h = if st.wHour % 12 == 0 { 12 } else { st.wHour % 12 };
            let pm = if st.wHour >= 12 { l("ÖS", "PM") } else { l("ÖÖ", "AM") };
            format!("{h}:{:02}{secs} {pm}", st.wMinute)
        };
        let wd = st.wDayOfWeek as usize % 7;
        let mut parts: Vec<String> = Vec::new();
        let format = DATE_FORMATS[self.date_format];
        if self.clock_weekday && !(self.clock_date && format == "weekday") {
            parts.push(t(&format!("day.{wd}")).to_string());
        }
        if self.clock_date {
            parts.push(match format {
                "dmon" => format!("{} {}", st.wDay, t(&format!("mon.{}", st.wMonth.clamp(1, 12)))),
                "weekday" => t(&format!("dayf.{wd}")).to_string(),
                _ => format!("{:02}.{:02}.{}", st.wDay, st.wMonth, st.wYear),
            });
        }
        (time, parts.join(" "))
    }

    /// Paths stored under `key`, separated by '|'.
    pub fn paths(&self, key: &str) -> Vec<String> {
        self.get(key).map(|v| v.split('|').filter(|x| !x.is_empty()).map(String::from).collect()).unwrap_or_default()
    }

    /// The hook takes the lone Windows key; else Windows opens its own Start.
    pub fn takes_win_key(&self) -> bool {
        match WIN_KEYS[self.win_key] {
            "start" => self.own_start,
            "windows" => false,
            _ => true,
        }
    }

    pub fn set_paths(&mut self, key: &str, paths: &[String]) {
        self.set(key, &paths.join("|"));
    }

    fn get(&self, k: &str) -> Option<&str> {
        self.raw.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str())
    }

    fn set(&mut self, k: &str, v: &str) {
        match self.raw.iter_mut().find(|(key, _)| key == k) {
            Some(e) => e.1 = v.to_string(),
            None => self.raw.push((k.to_string(), v.to_string())),
        }
    }

    pub(crate) fn parse(text: &str) -> Self {
        let raw: Vec<(String, String)> = text
            .trim_start_matches('\u{feff}')
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect();
        let mut c = Self::defaults(raw);
        c.read_fields();
        c.write_fields(); // every typed key present, so `base` diffs only real changes
        c.base = c.raw.clone();
        c
    }

    fn to_text(&mut self) -> String {
        self.write_fields();
        self.raw.iter().map(|(k, v)| format!("{k}={v}\n")).collect()
    }
}

/// `disk` with every key whose value in `mine` differs from `base` set, and every key dropped
/// from `mine` since `base` removed.
fn merge(base: &[(String, String)], mine: &[(String, String)], mut disk: Vec<(String, String)>) -> Vec<(String, String)> {
    for (k, v) in mine {
        if !base.iter().any(|(bk, bv)| bk == k && bv == v) {
            match disk.iter_mut().find(|(dk, _)| dk == k) {
                Some(e) => e.1 = v.clone(),
                None => disk.push((k.clone(), v.clone())),
            }
        }
    }
    disk.retain(|(k, _)| mine.iter().any(|m| m.0 == *k) || !base.iter().any(|b| b.0 == *k));
    disk
}

/// WCAG relative luminance, 0..1.
fn rel_lum(c: [u8; 3]) -> f32 {
    let f = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
}

/// WCAG contrast ratio, 1..21.
pub(crate) fn contrast(a: [u8; 3], b: [u8; 3]) -> f32 {
    let (x, y) = (rel_lum(a), rel_lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// `c` itself when it stands out from `bg` by `min`:1, else mixed toward white (dark `bg`) or black
/// (light `bg`) in 5 % steps until it does.
pub(crate) fn ensure_contrast(c: [u8; 3], bg: [u8; 3], min: f32) -> [u8; 3] {
    let target = if rel_lum(bg) < 0.4 { 255.0 } else { 0.0 };
    for step in 0..=20 {
        let t = step as f32 * 0.05;
        let m = c.map(|v| (v as f32 + (target - v as f32) * t).round() as u8);
        if contrast(m, bg) >= min {
            return m;
        }
    }
    [target as u8; 3]
}

fn luma(c: [u8; 3]) -> f32 {
    0.2126 * c[0] as f32 + 0.7152 * c[1] as f32 + 0.0722 * c[2] as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_contrast_and_palette() {
        let navy = [10, 30, 90];
        let dark_glass = [18, 18, 24];
        assert!(contrast(navy, dark_glass) < 3.0);
        let fixed = ensure_contrast(navy, dark_glass, 3.0);
        assert!(contrast(fixed, dark_glass) >= 3.0 && fixed[2] > navy[2]);
        // Already fine: untouched. Light glass: darkened instead.
        assert_eq!(ensure_contrast([255, 200, 0], dark_glass, 3.0), [255, 200, 0]);
        let light_glass = [240, 240, 245];
        let d = ensure_contrast([250, 230, 120], light_glass, 3.0);
        assert!(contrast(d, light_glass) >= 3.0 && d[0] < 250);
        assert!((contrast([0, 0, 0], [255, 255, 255]) - 21.0).abs() < 0.01);
        let mut raw = Vec::new();
        for i in 0..8u8 {
            raw.extend_from_slice(&[i, i + 1, i + 2, 255]);
        }
        let p = sys::parse_palette(&raw).unwrap();
        assert_eq!((p[1], p[7]), ([1, 2, 3], [7, 8, 9]));
        assert!(sys::parse_palette(&raw[..31]).is_none());
        // Palette shade is picked per surface and the result always contrasts with the tint.
        let s = sys::Sys { palette: Some(p), ..sys::Sys::default() };
        let th = Config::parse("").theme_with(&s);
        assert!(contrast([th.accent.r(), th.accent.g(), th.accent.b()], [18, 18, 24]) >= 3.0);
    }

    #[test]
    fn round_trip_keeps_unknown_keys() {
        let mut c = Config::parse("tint=3\nhide_taskbar=0\nfoo=bar\nwidget.cpu=0\ndock_size=xl\nlanguage=en\nedge=top\nautohide=1\n");
        assert_eq!((c.tint, c.hide_taskbar, c.dock_size, c.language.as_str()), (3, false, 3, "en"));
        assert!(!c.widget_on("cpu") && c.widget_on("ram") && c.magnify && c.animations && !c.autostart);
        assert!(c.top() && c.autohide && !c.all_monitors);
        c.set_widget("ram", false);
        c.tint = 1;
        let text = c.to_text();
        assert!(text.contains("foo=bar\n") && text.contains("tint=1\n") && text.contains("widget.ram=0\n"));
        let d = Config::parse(&text);
        assert!(d.raw == c.raw && d.tint == 1 && !d.widget_on("ram") && d.top() && d.autohide);
        assert!(!Config::parse("animations=0").animations && !Config::parse("liquid=0").liquid && c.liquid);
        // Defaults and bad values.
        let e = Config::parse("tint=99\nlanguage=xx\ndock_size=huge\nedge=left");
        assert_eq!((e.tint, e.language.as_str(), e.dock_size, e.hide_taskbar), (0, default_lang(), 1, true));
        assert!(!e.top() && !e.autohide && !e.all_monitors);
    }

    #[test]
    fn defaults_match_the_original_dock() {
        let c = Config::parse("");
        assert_eq!((c.icon_size, c.tile_height, c.spacing, c.padding, c.edge_gap, c.offset_x), (26.0, 44.0, 6.0, 8.0, 8.0, 0.0));
        assert_eq!((c.blur, c.refraction, c.rim, c.tint_opacity, c.magnify_amount), (4.0, 26.0, 1.0, 1.0, 1.3));
        assert_eq!((c.autohide_delay, c.preview_delay, c.anim_ms), (1000.0, 400.0, 400.0));
        assert!(c.chromatic && c.previews && c.group_apps && c.clock_24h && c.clock_date && c.clock_weekday);
        assert!(!c.full_width && !c.scroll_cycle && !c.clock_seconds);
        assert_eq!((c.corner, c.middle_click, c.click_active, c.indicator, c.date_format, c.text_color), (1, 0, 0, 0, 0, 0));
        assert_eq!(c.corner_radius(60.0), None);
        assert!(c.tint_rgb.is_none() && c.accent.is_none());
        let th = c.theme_with(&sys::Sys::default());
        assert_eq!((th.fg, th.accent, th.tint), (Color32::WHITE, Color32::from_rgb(80, 170, 255), Color32::from_rgba_unmultiplied(18, 18, 24, 120)));
        assert_eq!(c.glass(), crate::liquid::Params::default());
        assert!(c.widget_on("desktop") && c.widget_on("usb") && !c.widget_on("clipboard"));
        // Every key is unique and in a known section.
        let keys = Config::keys();
        assert!(keys.iter().all(|(s, _)| SECTIONS.contains(s)));
        assert!(keys.iter().enumerate().all(|(i, k)| keys[..i].iter().all(|o| o.1 != k.1)));
    }

    #[test]
    fn new_keys_parse_clamp_and_round_trip() {
        let mut c = Config::parse("blur=99\nrefraction=-5\nicon_size=30\ncorner=pill\naccent=#ff8000\ntint_rgb=#00ff00\nindicator=numbers\nmiddle_click=close\nrim=abc\nfull_width=1\ndate_format=dmon\nanim_ms=NaN");
        assert_eq!((c.blur, c.refraction, c.icon_size, c.rim, c.anim_ms), (12.0, 0.0, 30.0, 1.0, 400.0));
        assert_eq!((c.corner, c.indicator, c.middle_click, c.date_format), (0, 1, 2, 1));
        assert_eq!((c.accent, c.tint_rgb), (Some([255, 128, 0]), Some([0, 255, 0])));
        assert!(c.full_width && c.corner_radius(60.0) == Some(30.0));
        // Bright custom tint: dark text; forced light text is refused (white on green is unreadable).
        assert_eq!(c.theme_with(&sys::Sys::default()).fg, Color32::from_rgb(25, 25, 30));
        c.text_color = 1;
        assert_eq!(c.theme_with(&sys::Sys::default()).fg, Color32::from_rgb(25, 25, 30));
        c.tint_rgb = Some([0, 90, 0]);
        assert_eq!(c.theme_with(&sys::Sys::default()).fg, Color32::WHITE);
        assert!(Config::parse("accent=#12345").accent.is_none() && Config::parse("accent=zz").accent.is_none());
        let text = c.to_text();
        assert!(text.contains("accent=#ff8000\n") && text.contains("corner=pill\n") && text.contains("blur=12\n"));
        let d = Config::parse(&text);
        assert_eq!((d.accent, d.corner, d.blur, d.text_color), (c.accent, 0, 12.0, 1));
        assert_eq!(Config::range("blur"), (0.0, 12.0));
        // Reset one section only.
        let mut e = Config::parse("blur=2\nicon_size=30\nwidget.cpu=0\norder=clock,search\nfoo=1\nsticker_size=90");
        e.reset_section("glass");
        assert_eq!((e.blur, e.icon_size), (4.0, 30.0));
        e.reset_section("dock");
        assert_eq!(e.sticker_size, 90.0); // shown on the Widgets page, reset there
        e.reset_section("widgets");
        assert!(e.widget_on("cpu") && e.order() == ORDER.to_vec() && e.to_text().contains("foo=1\n") && e.sticker_size == 44.0);
        // Import keeps nothing of the old file.
        e.import("tint=2\n");
        assert_eq!((e.tint, e.icon_size), (2, 26.0));
    }

    #[test]
    fn save_merges_with_the_file_on_disk() {
        // Settings loaded the file, then the dock pinned an app; settings changes the tint only.
        let mut settings = Config::parse("tint=1
pins.add=a.lnk
");
        let mut dock = Config::parse("tint=1
pins.add=a.lnk
");
        dock.set_paths("pins.add", &["a.lnk".into(), "b.lnk".into()]);
        dock.set_paths("pins.hide", &["c.lnk".into()]);
        let disk = Config::parse(&dock.to_text()).raw;
        settings.tint = 4;
        settings.reset_section("widgets");
        settings.write_fields();
        let m = Config::parse(&merge(&settings.base, &settings.raw, disk).iter().map(|(k, v)| format!("{k}={v}
")).collect::<String>());
        assert_eq!(m.tint, 4);
        assert_eq!(m.paths("pins.add"), vec!["a.lnk", "b.lnk"]);
        assert_eq!(m.paths("pins.hide"), vec!["c.lnk"]);
        // A key this process removed (widget reset) is removed on disk; others' keys stay.
        let mut a = Config::parse("widget.cpu=0
foo=1
");
        a.reset_section("widgets");
        let disk = Config::parse("widget.cpu=0
foo=2
bar=3
").raw;
        let m = merge(&a.base, &a.raw, disk);
        assert!(!m.iter().any(|e| e.0 == "widget.cpu"));
        assert!(m.contains(&("foo".into(), "2".into())) && m.contains(&("bar".into(), "3".into())));
        assert!(Config::parse("").volume_feedback && !Config::parse("volume_feedback=0").volume_feedback);
    }

    #[test]
    fn own_save_leaves_the_other_process_changes_to_apply() {
        let f = std::env::temp_dir().join(format!("lgw_cfg_test_{}.txt", std::process::id()));
        std::fs::write(&f, "tint=1\n").unwrap();
        std::env::set_var("LGW_CONFIG", &f);
        let mut dock = Config::load();
        // Settings changes the tint; then the dock saves a pin before its next reload.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&f, "tint=2\n").unwrap();
        dock.set_paths("tray.pins", &["k".into()]);
        dock.save();
        assert!(dock.changed(), "the tint was never applied: the dock must still reload");
        let disk = Config::load();
        assert_eq!((disk.tint, disk.paths("tray.pins")), (2, vec!["k".to_string()]));
        // A save with nothing foreign is settled.
        let mut d = Config::load();
        d.set_paths("tray.pins", &[]);
        d.save();
        assert!(!d.changed());
        std::env::remove_var("LGW_CONFIG");
        let _ = std::fs::remove_file(f);
    }

    #[test]
    fn decodes_what_notepad_saves() {
        let le: Vec<u8> = [0xFF, 0xFE].into_iter().chain("tint=2\r\npins.add=ç.lnk".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        let be: Vec<u8> = [0xFE, 0xFF].into_iter().chain("tint=3".encode_utf16().flat_map(u16::to_be_bytes)).collect();
        let c = Config::parse(&decode(&le));
        assert_eq!((c.tint, c.paths("pins.add")), (2, vec!["ç.lnk".to_string()]));
        assert_eq!(Config::parse(&decode(&be)).tint, 3);
        assert_eq!(Config::parse(&decode(b"\xEF\xBB\xBFtint=4\n")).tint, 4);
        // ANSI (cp1254 "ş" = 0xFE): the key still reads, the odd byte becomes U+FFFD.
        let a = Config::parse(&decode(b"tint=5\nfoo=\xFE\n"));
        assert_eq!((a.tint, a.get("foo")), (5, Some("\u{fffd}")));
        // Day / night: the light preset by day, the chosen tint at night.
        let dn = Config::parse("tint=3\ntint_day_night=1");
        let night = sys::Sys { day: false, ..sys::Sys::default() };
        assert_eq!(dn.theme_with(&sys::Sys::default()).tint, Config::parse("tint=1").theme_with(&sys::Sys::default()).tint);
        assert_eq!(dn.theme_with(&night).tint, Config::parse("tint=3").theme_with(&night).tint);
        let win = |t: &str| Config::parse(t).takes_win_key();
        assert!(win("") && !win("own_start=0") && !win("win_key=windows") && win("own_start=0\nwin_key=none"));
        assert!(Config::parse("").game_mode && !Config::parse("").tint_follow_music);
    }

    #[test]
    fn read_errors_are_not_an_empty_file() {
        // A directory where the file should be: reading it fails with something other than NotFound.
        let d = std::env::temp_dir().join(format!("lgw_cfg_dir_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(read_file(&d).is_err() && read_file(&d.join("missing")).unwrap().is_empty());
        let _ = std::fs::remove_dir(d);
    }

    #[test]
    fn widget_order() {
        assert_eq!(Config::parse("").order(), ORDER.to_vec());
        // Saved order first; unknown / duplicate ids dropped; missing ids after their default predecessor.
        let o = Config::parse("order=clock, cpu,bogus,cpu,search").order();
        assert_eq!(o.len(), ORDER.len());
        let pos = |id| o.iter().position(|x| *x == id).unwrap();
        assert!(pos("clock") == 0 && pos("cpu") < pos("search"));
        assert_eq!(pos("ram"), pos("cpu") + 1); // ram follows cpu
        assert_eq!(pos("desktop"), pos("clock") + 1);
        assert!(pos("search") > pos("cpu") && pos("media") == pos("search") + 1);
        let mut c = Config::parse("");
        let mut v = c.order();
        v.swap(0, 1);
        c.set_order(&v);
        assert_eq!(Config::parse(&c.to_text()).order(), v);
    }

    #[test]
    fn clock_formats() {
        let _g = crate::i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::set_lang("en");
        let st = SYSTEMTIME { wYear: 2026, wMonth: 12, wDayOfWeek: 3, wDay: 3, wHour: 15, wMinute: 5, wSecond: 9, ..Default::default() };
        let mut c = Config::parse("");
        assert_eq!(c.clock_text(&st), ("15:05".into(), "Wed 03.12.2026".into()));
        c.clock_24h = false;
        c.clock_seconds = true;
        c.date_format = 1;
        assert_eq!(c.clock_text(&st), ("3:05:09 PM".into(), "Wed 3 Dec".into()));
        c.date_format = 2;
        assert_eq!(c.clock_text(&st).1, "Wednesday");
        c.clock_date = false;
        assert_eq!(c.clock_text(&st).1, "Wed");
        c.clock_weekday = false;
        assert_eq!(c.clock_text(&st).1, "");
        let midnight = SYSTEMTIME { wHour: 0, ..st };
        assert_eq!(c.clock_text(&midnight).0, "12:05:09 AM");
    }
}
