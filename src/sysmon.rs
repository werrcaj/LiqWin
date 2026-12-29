//! System monitor popup: CPU / RAM history graphs, memory, disk C:, uptime, top processes.

use std::collections::{HashMap, VecDeque};

use eframe::egui::{self, pos2, Align2, Color32, FontId, Mesh, RichText, Sense, Stroke, Vec2};
use windows::core::w;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::SystemInformation::{GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

use crate::popup::Theme;

const HISTORY: usize = 60;
const GB: f64 = 1024.0 * 1024.0 * 1024.0;

/// Last `HISTORY` samples, oldest first.
#[derive(Default)]
struct History(VecDeque<f32>);

impl History {
    fn push(&mut self, v: f32) {
        if self.0.len() == HISTORY {
            self.0.pop_front();
        }
        self.0.push_back(v);
    }
}

#[derive(Default)]
pub struct SysMon {
    cpu: History,
    ram: History,
    gpu: History,
    ram_used_gb: f64,
    ram_total_gb: f64,
    disk_free_gb: f64,
    disk_total_gb: f64,
    uptime_s: u64,
    /// (name, MB), largest first.
    top: Vec<(String, f64)>,
    /// `top_processes` off the UI thread: it opens every process (a hitch each second).
    top_job: TopJob,
}

/// `Bg` has no `Default`; this lets `SysMon` keep deriving it.
struct TopJob(crate::tray::Bg<Vec<(String, f64)>>);

impl Default for TopJob {
    fn default() -> Self {
        Self(crate::tray::Bg::new())
    }
}

impl SysMon {
    #[cfg(test)]
    pub fn sample() -> Self {
        let mut s = Self::default();
        for i in 0..HISTORY {
            let t = i as f32;
            s.cpu.push(if i > 55 { 96.0 } else { 30.0 + 25.0 * (t * 0.4).sin() + t * 0.5 });
            s.ram.push(74.0 + t * 0.15);
            s.gpu.push(18.0 + 14.0 * (t * 0.7).sin().abs());
        }
        s.top = vec![("chrome.exe".into(), 2410.0), ("Discord.exe".into(), 812.0), ("Code.exe".into(), 640.0)];
        s
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Once per second with the dock's CPU / RAM %. `detail`: the popup is open, so also refresh
    /// memory, disk, uptime and the process list (skipped otherwise to keep the idle dock cheap).
    pub fn tick(&mut self, cpu: f32, ram: u32, gpu: f32, detail: bool) {
        self.cpu.push(cpu);
        self.ram.push(ram as f32);
        self.gpu.push(gpu);
        if !detail {
            return;
        }
        #[cfg(test)]
        if crate::popup::SAMPLE.load(std::sync::atomic::Ordering::Relaxed) {
            (self.ram_used_gb, self.ram_total_gb, self.disk_free_gb, self.disk_total_gb, self.uptime_s) = (9.6, 32.0, 412.0, 931.0, 15_780);
            return;
        }
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        unsafe {
            let _ = GlobalMemoryStatusEx(&mut m);
        }
        self.ram_total_gb = m.ullTotalPhys as f64 / GB;
        self.ram_used_gb = (m.ullTotalPhys - m.ullAvailPhys) as f64 / GB;
        let (mut free, mut total) = (0u64, 0u64);
        unsafe {
            let _ = GetDiskFreeSpaceExW(w!("C:\\"), Some(&mut free), Some(&mut total), None);
        }
        self.disk_free_gb = free as f64 / GB;
        self.disk_total_gb = total as f64 / GB;
        self.uptime_s = unsafe { GetTickCount64() } / 1000;
        // The list lands a tick later; a job still running is not started twice.
        self.top_job.0.run(|| top_processes(5));
        if let Some(top) = self.top_job.0.take() {
            self.top = top;
        }
    }

    /// Popup contents; about 320 x 430 points.
    pub fn popup(&self, ui: &mut egui::Ui, theme: Theme) {
        crate::icons::header(ui, theme, crate::i18n::l("Sistem", "System"), None, |_| {});
        ui.spacing_mut().item_spacing.y = 6.0;
        for (label, h) in [("CPU", &self.cpu), ("RAM", &self.ram), ("GPU", &self.gpu)] {
            crate::icons::enter(ui, |ui| graph(ui, theme, label, h));
        }
        let row = |ui: &mut egui::Ui, k: &str, v: String| {
            ui.horizontal(|ui| {
                ui.set_min_height(22.0);
                ui.add_space(6.0);
                ui.label(RichText::new(k).color(theme.fg.gamma_multiply(0.7)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(6.0);
                    ui.label(RichText::new(v).strong());
                });
            });
        };
        crate::icons::card(ui, theme, |ui| {
        row(ui, crate::i18n::l("Bellek", "Memory"), format!("{:.1} / {:.1} GB", self.ram_used_gb, self.ram_total_gb));
        row(ui, crate::i18n::l("C: boş", "C: free"), format!("{:.0} / {:.0} GB", self.disk_free_gb, self.disk_total_gb));
        row(ui, crate::i18n::l("Çalışma süresi", "Uptime"), fmt_uptime(self.uptime_s));
        });
        ui.add_space(2.0);
        crate::icons::caption(ui, theme, crate::i18n::l("En çok bellek kullananlar", "Top memory users"));
        crate::icons::card(ui, theme, |ui| {
            for (name, mb) in &self.top {
                row(ui, name, format!("{mb:.0} MB"));
            }
        });
    }
}

/// Colour of a load graph: the accent, orange from 80 %, red from 92 % (steps: a blend of blue and
/// orange is grey).
fn heat(accent: Color32, v: f32) -> Color32 {
    match v {
        v if v >= 92.0 => Color32::from_rgb(255, 80, 70),
        v if v >= 80.0 => Color32::from_rgb(255, 160, 60),
        _ => accent,
    }
}

/// Bar colour for a load: the accent up to half, then toward orange (all orange from 85 %).
pub fn load_color(accent: Color32, v: f32) -> Color32 {
    accent.lerp_to_gamma(Color32::from_rgb(255, 140, 50), ((v - 50.0) / 35.0).clamp(0.0, 1.0))
}

impl SysMon {
    /// The last minute of "cpu" / "ram" / "gpu", faint, behind the numbers of the dock tile `r`.
    pub fn spark(&self, p: &egui::Painter, r: egui::Rect, id: &str, theme: Theme) {
        let h = match id {
            "cpu" => &self.cpu,
            "gpu" => &self.gpu,
            _ => &self.ram,
        };
        let Some(now) = h.0.back() else { return };
        // Clear of the rounded corners at the sides; the baseline is the tile's bottom.
        let plot = egui::Rect::from_min_max(pos2(r.left() + 3.0, r.top() + 6.0), pos2(r.right() - 3.0, r.bottom() - 2.0));
        curve(p, plot, h, heat(theme.accent, *now), 0.38, 0.5, 1.25);
    }
}

/// `h` as a line across `plot` (0-100 %, newest at the right) over a soft area fading to its bottom.
/// Returns the newest point.
fn curve(p: &egui::Painter, plot: egui::Rect, h: &History, color: Color32, fill: f32, line: f32, width: f32) -> Option<egui::Pos2> {
    let step = plot.width() / (HISTORY - 1) as f32;
    let x0 = plot.right() - (h.0.len().max(1) - 1) as f32 * step;
    let pts: Vec<_> =
        h.0.iter().enumerate().map(|(i, v)| pos2(x0 + i as f32 * step, plot.bottom() - plot.height() * v.clamp(0.0, 100.0) / 100.0)).collect();
    if pts.len() < 2 {
        return None;
    }
    let mut m = Mesh::default();
    for q in &pts {
        m.colored_vertex(*q, color.gamma_multiply(fill));
        m.colored_vertex(pos2(q.x, plot.bottom()), Color32::TRANSPARENT);
    }
    for i in 0..(pts.len() as u32 - 1) {
        let k = i * 2;
        m.add_triangle(k, k + 1, k + 2);
        m.add_triangle(k + 1, k + 3, k + 2);
    }
    p.add(egui::Shape::mesh(m));
    let last = pts.last().copied();
    p.add(egui::Shape::line(pts, Stroke::new(width, color.gamma_multiply(line))));
    last
}

/// Labelled 0-100 % line graph of the last minute.
fn graph(ui: &mut egui::Ui, theme: Theme, label: &str, h: &History) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 62.0), Sense::hover());
    let p = ui.painter();
    p.rect(rect, 12, theme.card, Stroke::new(1.0_f32, theme.fg.gamma_multiply(0.09)), egui::StrokeKind::Inside);
    let inner = rect.shrink2(Vec2::new(10.0, 6.0));
    // Under the texts: a full load does not run through them.
    let plot = egui::Rect::from_min_max(pos2(inner.left(), inner.top() + 18.0), inner.max);
    // Subtle 25 / 50 / 75 % guides, the baseline a little stronger.
    for f in [0.25, 0.5, 0.75] {
        p.hline(plot.x_range(), plot.bottom() - plot.height() * f, Stroke::new(1.0_f32, theme.fg.gamma_multiply(0.08)));
    }
    p.hline(plot.x_range(), plot.bottom(), Stroke::new(1.0_f32, theme.fg.gamma_multiply(0.22)));
    if let Some(last) = curve(p, plot, h, theme.accent, 0.31, 1.0, 1.75) {
        p.circle_filled(last, 2.5, theme.accent);
    }
    let now = h.0.back().copied().unwrap_or(0.0);
    let font = FontId::proportional(12.0);
    p.text(inner.left_top(), Align2::LEFT_TOP, label, font.clone(), theme.fg.gamma_multiply(0.75));
    p.text(inner.right_top(), Align2::RIGHT_TOP, crate::i18n::pct(now), font, theme.fg);
}

/// "2 g 3 sa 05 dk" style uptime ("2 d 3 h 05 m" in English).
fn fmt_uptime(s: u64) -> String {
    let (d, h, m) = (s / 86_400, s / 3600 % 24, s / 60 % 60);
    let (ud, uh, um) = (crate::i18n::l("g", "d"), crate::i18n::l("sa", "h"), crate::i18n::l("dk", "m"));
    if d > 0 {
        format!("{d} {ud} {h} {uh} {m:02} {um}")
    } else {
        format!("{h} {uh} {m:02} {um}")
    }
}

/// Processes grouped by exe name, largest total working set first: (name, MB).
fn top_processes(n: usize) -> Vec<(String, f64)> {
    let mut by_name: HashMap<String, u64> = HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return Vec::new() };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, e.th32ProcessID) {
                let mut pmc = PROCESS_MEMORY_COUNTERS::default();
                if K32GetProcessMemoryInfo(h, &mut pmc, std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32).as_bool() {
                    let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                    let name = String::from_utf16_lossy(&e.szExeFile[..len]);
                    *by_name.entry(name).or_default() += pmc.WorkingSetSize as u64;
                }
                let _ = CloseHandle(h);
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    top_n(by_name, n)
}

fn top_n(by_name: HashMap<String, u64>, n: usize) -> Vec<(String, f64)> {
    let mut v: Vec<_> = by_name.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v.into_iter().take(n).map(|(k, b)| (k, b as f64 / (1024.0 * 1024.0))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_keeps_last_minute() {
        let mut h = History::default();
        for i in 0..75 {
            h.push(i as f32);
        }
        assert_eq!(h.0.len(), HISTORY);
        assert_eq!(h.0.front(), Some(&15.0));
        assert_eq!(h.0.back(), Some(&74.0));
    }

    #[test]
    fn uptime_format() {
        let _g = crate::i18n::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::set_lang("tr");
        assert_eq!(fmt_uptime(59), "0 sa 00 dk");
        assert_eq!(fmt_uptime(3 * 3600 + 5 * 60), "3 sa 05 dk");
        assert_eq!(fmt_uptime(2 * 86_400 + 3600), "2 g 1 sa 00 dk");
        crate::i18n::set_lang("en");
        assert_eq!(fmt_uptime(86_400 + 12 * 3600 + 24 * 60), "1 d 12 h 24 m");
        crate::i18n::set_lang("tr");
    }

    #[test]
    fn top_sorted() {
        let m: HashMap<String, u64> =
            [("a".into(), 1 << 20), ("b".into(), 3 << 20), ("c".into(), 2 << 20)].into_iter().collect();
        let t = top_n(m, 2);
        assert_eq!(t, vec![("b".to_string(), 3.0), ("c".to_string(), 2.0)]);
    }
}
