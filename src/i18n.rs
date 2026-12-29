//! User-visible strings: `t("key")` in the language picked by `set_lang`, or `l("Türkçe", "English")`
//! for one-off strings inside feature modules. The other languages are in `lang/<code>.txt`, one
//! `English<TAB>translation` a line; what a file lacks shows in English.
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass),
//! Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use eframe::egui;

/// (config code, native name). The first two are the columns of `T`, the rest is `FILES`.
pub const LANGS: [(&str, &str); 9] = [
    ("tr", "Türkçe"),
    ("en", "English"),
    ("de", "Deutsch"),
    ("es", "Español"),
    ("fr", "Français"),
    ("pt", "Português (Brasil)"),
    ("ru", "Русский"),
    ("zh", "简体中文"),
    ("ja", "日本語"),
];
const FILES: [&str; LANGS.len() - 2] = [
    include_str!("../lang/de.txt"),
    include_str!("../lang/es.txt"),
    include_str!("../lang/fr.txt"),
    include_str!("../lang/pt.txt"),
    include_str!("../lang/ru.txt"),
    include_str!("../lang/zh.txt"),
    include_str!("../lang/ja.txt"),
];

/// `en` in language `lang` (index in `LANGS`, from 2 on); `en` itself when its file lacks it.
fn from_file(lang: usize, en: &'static str) -> &'static str {
    static MAPS: [OnceLock<HashMap<&str, &str>>; FILES.len()] = [const { OnceLock::new() }; FILES.len()];
    let map = MAPS[lang - 2].get_or_init(|| FILES[lang - 2].lines().filter_map(|l| l.split_once('\t')).collect());
    map.get(en).copied().unwrap_or(en)
}

/// A percentage as the language writes it: %50 in Turkish, 50% elsewhere.
pub fn pct(v: f32) -> String {
    if code() == "tr" { format!("%{v:.0}") } else { format!("{v:.0}%") }
}

/// Config code of the current language.
pub fn code() -> &'static str {
    LANGS[LANG.load(Ordering::Relaxed)].0
}

static LANG: AtomicUsize = AtomicUsize::new(0);
/// Tests that switch the language hold this, so they do not race.
#[cfg(test)]
pub static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Unknown codes fall back to Türkçe.
pub fn set_lang(code: &str) {
    LANG.store(LANGS.iter().position(|l| l.0 == code).unwrap_or(0), Ordering::Relaxed);
}

/// The text in the current language, given its Turkish and its English.
pub fn l(tr: &'static str, en: &'static str) -> &'static str {
    match LANG.load(Ordering::Relaxed) {
        0 => tr,
        1 => en,
        n => from_file(n, en),
    }
}

/// Translation of `key`; the key itself when it is missing.
pub fn t<'a>(key: &'a str) -> &'a str {
    T.iter().find(|e| e.0 == key).map_or(key, |e| l(e.1[0], e.1[1]))
}

/// The Turkish or English text of `s` when `s` is a `t()` translation in the current language
/// (settings search finds a row whatever the UI language).
pub fn other(s: &str) -> Option<&'static str> {
    T.iter().find(|e| l(e.1[0], e.1[1]) == s).map(|e| if e.1[1] == s { e.1[0] } else { e.1[1] })
}

/// Windows' own fonts as fallbacks, for glyphs egui's bundled fonts lack.
pub fn install_fonts(ctx: &egui::Context) {
    add_font(ctx, "segoeui", "segoeui.ttf");
    cjk_font(ctx);
}

/// The Chinese / Japanese font (up to 20 MB in memory), once one of those is the language. Called when the
/// language may have changed.
pub fn cjk_font(ctx: &egui::Context) {
    // Japanese and Chinese draw some characters differently, so each has its own font. YaHei is on
    // every Windows 10 / 11, Yu Gothic only with Japanese: YaHei stands in for it.
    let file = match code() {
        "zh" => "msyh.ttc",
        "ja" if std::path::Path::new(r"C:\Windows\Fonts\YuGothM.ttc").exists() => "YuGothM.ttc",
        "ja" => "msyh.ttc",
        _ => return,
    };
    add_font(ctx, file, file);
}

/// A font for the names of all `LANGS`, for a list of them.
pub fn names_font(ctx: &egui::Context) {
    add_font(ctx, "msyh.ttc", "msyh.ttc");
}

fn add_font(ctx: &egui::Context, name: &str, file: &str) {
    // Once per context: it is asked for on every frame.
    let id = egui::Id::new(("font", name));
    if ctx.data(|d| d.get_temp::<bool>(id)).is_some() {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(id, true));
    let Ok(bytes) = std::fs::read(format!(r"C:\Windows\Fonts\{file}")) else { return };
    let fam = |family| egui::epaint::text::InsertFontFamily { family, priority: egui::epaint::text::FontPriority::Lowest };
    ctx.add_font(egui::epaint::text::FontInsert::new(
        name,
        // On the line of the Segoe UI letters next to it: egui lines fonts up by their tops, and Yu
        // Gothic's ascent is 0.2 em shorter.
        egui::FontData::from_owned(bytes).tweak(egui::FontTweak { y_offset_factor: if file == "YuGothM.ttc" { 0.2 } else { 0.0 }, ..Default::default() }),
        vec![fam(egui::FontFamily::Proportional), fam(egui::FontFamily::Monospace), fam(egui::FontFamily::Name("semibold".into()))],
    ));
}

/// tr, en
const T: &[(&str, [&str; 2])] = &[
    // ---- tints
    ("tint.night", ["Gece", "Night"]),
    ("tint.ice", ["Buz", "Ice"]),
    ("tint.rose", ["Gül Kuvars", "Rose Quartz"]),
    ("tint.ocean", ["Okyanus", "Ocean"]),
    ("tint.forest", ["Orman", "Forest"]),
    ("tint.sunset", ["Gün Batımı", "Sunset"]),
    // ---- short week days, Sunday first
    ("day.0", ["Paz", "Sun"]),
    ("day.1", ["Pzt", "Mon"]),
    ("day.2", ["Sal", "Tue"]),
    ("day.3", ["Çar", "Wed"]),
    ("day.4", ["Per", "Thu"]),
    ("day.5", ["Cum", "Fri"]),
    ("day.6", ["Cmt", "Sat"]),
    // ---- full week days, Sunday first
    ("dayf.0", ["Pazar", "Sunday"]),
    ("dayf.1", ["Pazartesi", "Monday"]),
    ("dayf.2", ["Salı", "Tuesday"]),
    ("dayf.3", ["Çarşamba", "Wednesday"]),
    ("dayf.4", ["Perşembe", "Thursday"]),
    ("dayf.5", ["Cuma", "Friday"]),
    ("dayf.6", ["Cumartesi", "Saturday"]),
    // ---- short months
    ("mon.1", ["Oca", "Jan"]),
    ("mon.2", ["Şub", "Feb"]),
    ("mon.3", ["Mar", "Mar"]),
    ("mon.4", ["Nis", "Apr"]),
    ("mon.5", ["May", "May"]),
    ("mon.6", ["Haz", "Jun"]),
    ("mon.7", ["Tem", "Jul"]),
    ("mon.8", ["Ağu", "Aug"]),
    ("mon.9", ["Eyl", "Sep"]),
    ("mon.10", ["Eki", "Oct"]),
    ("mon.11", ["Kas", "Nov"]),
    ("mon.12", ["Ara", "Dec"]),
    // ---- dock
    ("dock.search", ["Ara veya aç", "Search or open"]),
    ("dock.charging", ["Şarj oluyor", "Charging"]),
    ("dock.battery", ["Pil", "Battery"]),
    ("dock.muted", ["Sessiz", "Muted"]),
    ("dock.unmute", ["tıkla: aç", "click: unmute"]),
    ("dock.volume_scroll", ["Ses · kaydır", "Volume · scroll"]),
    ("dock.volume", ["Ses", "Volume"]),
    // ---- settings
    ("set.title", ["Ayarlar", "Settings"]),
    ("sec.appearance", ["Görünüm", "Appearance"]),
    ("sec.glass", ["Cam", "Glass"]),
    ("sec.dock", ["Boyut ve konum", "Size and position"]),
    ("sec.behaviour", ["Davranış", "Behaviour"]),
    ("sec.clock", ["Saat", "Clock"]),
    ("sec.widgets", ["Widget'lar", "Widgets"]),
    ("sec.animation", ["Animasyonlar", "Animations"]),
    ("sec.system", ["Sistem", "System"]),
    ("sec.pins", ["Sabitlenenler", "Pinned apps"]),
    ("sec.music", ["Müzik çalar", "Music player"]),
    ("sec.screentime", ["Ekran süresi", "Screen time"]),
    ("sec.about", ["Hakkında", "About"]),
    ("set.tint", ["Renk tonu", "Glass tint"]),
    ("set.size", ["Dock boyutu", "Dock size"]),
    ("size.small", ["Küçük", "Small"]),
    ("size.medium", ["Orta", "Medium"]),
    ("size.large", ["Büyük", "Large"]),
    ("size.xl", ["Çok büyük", "Extra large"]),
    ("set.magnify", ["Üzerine gelince simgeleri büyüt", "Magnify icons on hover"]),
    ("set.edge", ["Dock konumu", "Dock position"]),
    ("edge.bottom", ["Alt", "Bottom"]),
    ("edge.top", ["Üst", "Top"]),
    ("set.autohide", ["Dock'u otomatik gizle", "Automatically hide the dock"]),
    ("set.all_monitors", ["Dock'u tüm ekranlarda göster", "Show the dock on every monitor"]),
    ("set.liquid", ["Sıvı cam efekti (Liquid Glass)", "Liquid glass effect"]),
    ("set.animations", ["Pencere animasyonları", "Window animations"]),
    ("set.hide_taskbar", ["Windows görev çubuğunu gizle", "Hide the Windows taskbar"]),
    ("set.hide_taskbar_hint", ["Dock, görev çubuğunun yerini alır. Dock kapanınca görev çubuğu geri gelir.", "The dock replaces the taskbar. It comes back when the dock closes."]),
    ("set.dock_quit", ["Dock'u kapat", "Quit the dock"]),
    ("set.dock_start", ["Dock'u başlat", "Start the dock"]),
    ("set.widgets_hint", ["Dock'ta gösterilecek öğeler", "Items shown in the dock"]),
    ("set.autostart", ["Windows ile başlat", "Start with Windows"]),
    ("about.version", ["Sürüm", "Version"]),
    ("about.desc", ["Windows için yüzen cam dock.", "A floating glass dock for Windows."]),
    ("about.credit", ["WinGlass'tan (Ayoub-Yone) uyarlanan bölümler içerir, MIT Lisansı.", "Contains portions adapted from WinGlass (Ayoub-Yone), MIT License."]),
    // ---- widget names
    ("widget.cpu", ["İşlemci", "CPU"]),
    ("widget.ram", ["Bellek", "Memory"]),
    ("widget.gpu", ["Ekran kartı", "GPU"]),
    ("widget.battery", ["Pil", "Battery"]),
    ("widget.volume", ["Ses", "Volume"]),
    ("widget.clock", ["Saat", "Clock"]),
    ("widget.weather", ["Hava durumu", "Weather"]),
    ("widget.search", ["Arama", "Search"]),
    ("widget.media", ["Medya", "Media"]),
    ("widget.calendar", ["Takvim", "Calendar"]),
    ("widget.sysmon", ["Sistem izleyici", "System monitor"]),
    ("widget.tray", ["Sistem tepsisi", "System tray"]),
    ("widget.pins", ["Sabitlenen tepsi simgeleri", "Pinned tray icons"]),
    ("widget.quick", ["Hızlı ayarlar", "Quick settings"]),
    ("widget.keyboard", ["Klavye dili", "Keyboard layout"]),
    ("widget.notifications", ["Bildirimler", "Notifications"]),
    ("widget.desktop", ["Masaüstünü göster", "Show desktop"]),
    ("widget.desktops", ["Sanal masaüstleri", "Virtual desktops"]),
    ("widget.usb", ["USB çıkar", "Eject USB"]),
    ("widget.screentime", ["Ekran süresi", "Screen time"]),
    ("widget.sticker", ["GIF / çıkartma", "GIF / sticker"]),
    ("widget.power", ["Güç menüsü", "Power menu"]),
    ("widget.recent", ["Son dosyalar", "Recent files"]),
    ("widget.clipboard", ["Pano geçmişi", "Clipboard history"]),
    // ---- first-run wizard
    ("wiz.back", ["Geri", "Back"]),
    ("wiz.next", ["İleri", "Next"]),
    ("wiz.finish", ["Başla", "Get started"]),
    ("wiz.lang.title", ["LiqWin'e hoş geldiniz", "Welcome to LiqWin"]),
    ("wiz.lang.sub", ["Dilinizi seçin", "Select your language"]),
    ("wiz.tint.title", ["Camınızın rengini seçin", "Pick your glass tint"]),
    ("wiz.tint.sub", ["Dock ve açılır pencereler bu tonu kullanır", "The dock and its popups use this tint"]),
    ("wiz.taskbar.title", ["Görev çubuğu gizlensin mi?", "Hide the Windows taskbar?"]),
    ("wiz.taskbar.sub", ["LiqWin görev çubuğunun yerini alabilir. Bunu sonra ayarlardan değiştirebilirsiniz.", "LiqWin can replace the taskbar. You can change this later in settings."]),
    ("wiz.yes", ["Evet, gizle", "Yes, hide it"]),
    ("wiz.no", ["Hayır, kalsın", "No, keep it"]),
    ("wiz.done.title", ["Her şey hazır!", "You're all set!"]),
    ("wiz.done.sub", ["Ayarları dock'a sağ tıklayarak veya masaüstündeki LiqWin Settings kısayoluyla açabilirsiniz.", "Open settings any time by right-clicking the dock or with the LiqWin Settings shortcut on your desktop."]),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_files_are_whole() {
        for (file, (code, _)) in FILES.iter().zip(&LANGS[2..]) {
            let mut keys = std::collections::HashSet::new();
            for line in file.lines() {
                let (en, text) = line.split_once('\t').unwrap_or_else(|| panic!("{code}: no tab in {line:?}"));
                assert!(!text.trim().is_empty() && keys.insert(en), "{code}: {line:?}");
            }
            // What `t` shows is there, unless it reads the same in English.
            let lacks = T.iter().filter(|e| !keys.contains(e.1[1])).count();
            assert!(lacks < 25, "{code}: {lacks} strings of `T` missing");
        }
    }

    #[test]
    fn lookup() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(T.iter().all(|e| e.1.iter().all(|s| !s.is_empty())), "empty translation");
        set_lang("en");
        assert_eq!(t("sec.about"), "About");
        assert_eq!(t("no.such.key"), "no.such.key");
        assert_eq!((other("CPU"), other("İşlemci")), (Some("İşlemci"), None));
        set_lang("de");
        assert_eq!((l("Bugün", "Today"), other("Einstellungen")), ("Heute", Some("Settings")));
        set_lang("xx");
        assert_eq!(t("sec.about"), "Hakkında");
    }
}
