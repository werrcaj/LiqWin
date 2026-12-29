//! USB eject tile ("usb"): shown only while a removable or external USB drive is connected; its
//! popup lists the drives with an eject button each ("Safely Remove Hardware").
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.
//!
//! Documented APIs only: drive letter -> `\\.\E:` -> `IOCTL_STORAGE_GET_DEVICE_NUMBER` (+ the bus
//! type) -> the matching `GUID_DEVINTERFACE_DISK` device -> its parent node -> `CM_Request_Device_EjectW`.
//! Scans and ejects run on worker threads. A veto (a file open on the drive) is reported, never forced.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, Color32, Rect, RichText, Sense, Vec2};
use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_IDW, CM_Get_Parent, CM_Request_Device_EjectW, PNP_VetoTypeUnknown, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW, SetupDiGetDeviceRegistryPropertyW, CR_SUCCESS,
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, PNP_VETO_TYPE, SPDRP_FRIENDLYNAME, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    BusTypeUsb, CreateFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceProperty, GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_QUERY_PROPERTY,
    STORAGE_DEVICE_DESCRIPTOR, STORAGE_DEVICE_NUMBER, STORAGE_PROPERTY_QUERY,
};
use windows::Win32::System::IO::DeviceIoControl;

use crate::i18n::l;
use crate::popup::Theme;
use crate::icons::{self, Icon};
use crate::tray::{from_wide, spawn, Bg};

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct Drive {
    /// Device instance id of the node to eject (the disk's parent: the USB device).
    pub id: String,
    /// "E:"
    pub letter: String,
    /// Volume label, else the disk's friendly name.
    pub label: String,
    pub free: u64,
    pub total: u64,
}

/// Removable media, or a fixed disk on the USB bus (external SSD / HDD), never the Windows drive.
fn is_listed(drive_type: u32, usb_bus: bool, is_system: bool) -> bool {
    !is_system && (drive_type == DRIVE_REMOVABLE || (drive_type == DRIVE_FIXED && usb_bus))
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Opens with no access rights: enough for the storage IOCTLs, never locks the volume.
fn open_device(path: PCWSTR) -> Option<Handle> {
    unsafe { CreateFileW(path, 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None).ok().map(Handle) }
}

fn device_number(h: HANDLE) -> Option<u32> {
    let mut n = STORAGE_DEVICE_NUMBER::default();
    let mut ret = 0u32;
    unsafe {
        DeviceIoControl(h, IOCTL_STORAGE_GET_DEVICE_NUMBER, None, 0, Some(&mut n as *mut _ as _), size_of::<STORAGE_DEVICE_NUMBER>() as u32, Some(&mut ret), None)
            .ok()?;
    }
    Some(n.DeviceNumber)
}

fn on_usb_bus(h: HANDLE) -> bool {
    let query = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceProperty, QueryType: PropertyStandardQuery, ..Default::default() };
    let mut buf = [0u8; 1024];
    let mut ret = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query as *const _ as _),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some(buf.as_mut_ptr() as _),
            buf.len() as u32,
            Some(&mut ret),
            None,
        )
        .is_ok()
    };
    if !ok || (ret as usize) < size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
        return false;
    }
    let desc = unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR) };
    desc.BusType == BusTypeUsb
}

struct DevInfo(HDEVINFO);
impl Drop for DevInfo {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

/// Device node and friendly name of disk number `disk`.
fn disk_node(disk: u32) -> Option<(u32, String)> {
    unsafe {
        let set = DevInfo(SetupDiGetClassDevsW(Some(&GUID_DEVINTERFACE_DISK), PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE).ok()?);
        for index in 0..256u32 {
            let mut iface = SP_DEVICE_INTERFACE_DATA { cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInterfaces(set.0, None, &GUID_DEVINTERFACE_DISK, index, &mut iface).is_err() {
                break;
            }
            let mut required = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(set.0, &iface, None, 0, Some(&mut required), None);
            if required == 0 {
                continue;
            }
            // cbSize header then the NUL-terminated device path, in a u32-aligned buffer.
            let mut storage = vec![0u32; (required as usize).div_ceil(4)];
            let detail = storage.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            let mut info = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if SetupDiGetDeviceInterfaceDetailW(set.0, &iface, Some(detail), required, None, Some(&mut info)).is_err() {
                continue;
            }
            let Some(h) = open_device(PCWSTR(std::ptr::addr_of!((*detail).DevicePath) as *const u16)) else { continue };
            if device_number(h.0) != Some(disk) {
                continue;
            }
            let mut name = [0u8; 512];
            let friendly = if SetupDiGetDeviceRegistryPropertyW(set.0, &info, SPDRP_FRIENDLYNAME, None, Some(&mut name), None).is_ok() {
                let units: Vec<u16> = name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                from_wide(&units)
            } else {
                String::new()
            };
            return Some((info.DevInst, friendly));
        }
    }
    None
}

/// (drive, device node to eject) for every listed drive. Blocking.
fn scan() -> Vec<(Drive, u32)> {
    let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_ascii_uppercase();
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = char::from(b'A' + i as u8);
        let root = crate::wide(&format!(r"{letter}:\"));
        let drive_type = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
        if drive_type != DRIVE_REMOVABLE && drive_type != DRIVE_FIXED {
            continue;
        }
        let vol_path = crate::wide(&format!(r"\\.\{letter}:"));
        let Some(vol) = open_device(PCWSTR(vol_path.as_ptr())) else { continue };
        if !is_listed(drive_type, on_usb_bus(vol.0), system == format!("{letter}:")) {
            continue;
        }
        let Some(disk) = device_number(vol.0) else { continue };
        drop(vol);
        let Some((node, friendly)) = disk_node(disk) else { continue };
        let mut parent = 0u32;
        if unsafe { CM_Get_Parent(&mut parent, node, 0) } != CR_SUCCESS {
            continue;
        }
        let mut idbuf = [0u16; 512];
        if unsafe { CM_Get_Device_IDW(parent, &mut idbuf, 0) } != CR_SUCCESS {
            continue;
        }
        let mut label = [0u16; 261];
        let label = if unsafe { GetVolumeInformationW(PCWSTR(root.as_ptr()), Some(&mut label), None, None, None, None) }.is_ok() {
            from_wide(&label)
        } else {
            String::new()
        };
        let (mut free, mut total) = (0u64, 0u64);
        unsafe {
            let _ = GetDiskFreeSpaceExW(PCWSTR(root.as_ptr()), None, Some(&mut total), Some(&mut free));
        }
        let label = if label.trim().is_empty() { friendly } else { label };
        out.push((Drive { id: from_wide(&idbuf), letter: format!("{letter}:"), label, free, total }, parent));
    }
    out
}

pub fn list() -> Vec<Drive> {
    scan().into_iter().map(|(d, _)| d).collect()
}

/// Ask Windows to prepare a listed drive for removal. Blocking.
pub fn eject(id: &str) -> Result<(), String> {
    let Some((_, node)) = scan().into_iter().find(|(d, _)| d.id == id) else {
        return Err(l("Sürücü artık bağlı değil", "The drive is no longer connected").into());
    };
    let mut veto = PNP_VETO_TYPE::default();
    let mut veto_name = [0u16; 260];
    let r = unsafe { CM_Request_Device_EjectW(node, Some(&mut veto), Some(&mut veto_name), 0) };
    if r == CR_SUCCESS && veto == PNP_VetoTypeUnknown {
        Ok(())
    } else {
        Err(l("Sürücü kullanımda: açık dosyaları kapatın", "The drive is in use: close its open files").into())
    }
}

/// Counted like Explorer does (1 GB = 1024 MB).
fn size(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    match mb {
        m if m < 1024.0 => format!("{m:.0} MB"),
        m if m < 1024.0 * 1024.0 => format!("{:.1} GB", m / 1024.0),
        m => format!("{:.1} TB", m / 1024.0 / 1024.0),
    }
}

pub struct Usb {
    drives: Vec<Drive>,
    job: Bg<Vec<Drive>>,
    ticks: u32,
    /// Letters known so far; None until the first scan.
    known: Option<Vec<String>>,
    /// Result of the last eject: (ok, message, when); shown for 10 s.
    status: Arc<Mutex<Option<(bool, String, Instant)>>>,
}

impl Usb {
    #[cfg(test)]
    pub fn sample() -> Self {
        let d = |letter: &str, label: &str, total| Drive { id: String::new(), letter: letter.into(), label: label.into(), free: total / 3, total };
        let drives = vec![d("E:", "KINGSTON", 16_008_609_792), d("F:", "Samsung Portable SSD T7 Shield Yedekleme Diski 2026", 2_000_398_934_016)];
        Self { drives, job: Bg::new(), ticks: 0, known: None, status: Arc::default() }
    }

    pub fn new() -> Self {
        let job = Bg::new();
        job.run(list);
        Self { drives: Vec::new(), job, ticks: 0, known: None, status: Arc::default() }
    }

    /// Rescans every 3 s on a worker. The name of a drive plugged in since the last scan.
    pub fn tick(&mut self) -> Option<String> {
        let mut new = None;
        if let Some(d) = self.job.take() {
            if let Some(known) = &self.known {
                new = d.iter().find(|d| !known.contains(&d.letter)).map(|d| if d.label.is_empty() { d.letter.clone() } else { format!("{} ({})", d.label, d.letter) });
            }
            self.known = Some(d.iter().map(|d| d.letter.clone()).collect());
            self.drives = d;
        }
        self.ticks += 1;
        if self.ticks % 3 == 0 {
            self.job.run(list);
        }
        new
    }

    /// Any drive to eject (the tile is hidden otherwise).
    pub fn any(&self) -> bool {
        !self.drives.is_empty()
    }

    pub fn tile(&mut self, ui: &mut egui::Ui, theme: Theme) -> egui::Response {
        icons::tile(ui, theme, 36.0, Icon::Usb, None)
    }

    pub fn popup(&mut self, ui: &mut egui::Ui, theme: Theme) {
        ui.ctx().request_repaint_after(Duration::from_millis(300));
        let n = self.drives.len();
        icons::header(ui, theme, l("Çıkarılabilir sürücüler", "Removable drives"), (n > 0).then(|| n.to_string()), |_| {});
        if n == 0 {
            icons::empty(ui, theme, Icon::Usb, l("Bağlı sürücü yok", "No drives connected"), "");
        }
        let mut eject_id = None;
        for d in &self.drives {
            icons::card(ui, theme, |ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 46.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Usb, Rect::from_center_size(pos2(r.left() + 18.0, r.center().y), Vec2::splat(20.0)), theme.fg);
                // The buttons keep their place whatever the drive is called.
                let x = r.left() + 38.0;
                let w = r.right() - 104.0 - x;
                let name = if d.label.is_empty() { l("USB sürücü", "USB drive") } else { d.label.as_str() };
                // The letter stays when the name is cut.
                let letter = icons::line(ui, &format!(" ({})", d.letter), 13.5, theme.fg, 1, 60.0);
                let title = icons::line(ui, name, 13.5, theme.fg, 1, w - letter.size().x);
                let end = x + title.size().x;
                ui.painter().galley(pos2(x, r.top() + 2.0), title, theme.fg);
                ui.painter().galley(pos2(end, r.top() + 2.0), letter, theme.fg);
                let info = icons::line(ui, &format!("{} {} / {}", size(d.free), l("boş", "free"), size(d.total)), 11.0, theme.fg.gamma_multiply(0.6), 1, w);
                ui.painter().galley(pos2(x, r.top() + 20.0), info, theme.fg);
                // How full it is.
                let track = Rect::from_min_size(pos2(x, r.bottom() - 7.0), Vec2::new(w, 4.0));
                let used = 1.0 - (d.free as f64 / d.total.max(1) as f64).min(1.0) as f32;
                ui.painter().rect_filled(track, 2, theme.fg.gamma_multiply(0.14));
                let col = if used > 0.9 { Color32::from_rgb(255, 120, 110) } else { theme.accent };
                ui.painter().rect_filled(Rect::from_min_size(track.min, Vec2::new(w * used * icons::grow(ui, 0.1, 0.5), 4.0)), 2, col);
                let right = Rect::from_min_max(pos2(r.right() - 100.0, r.top()), r.max);
                ui.scope_builder(egui::UiBuilder::new().max_rect(right).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
                    if icons::pill(ui, l("Çıkar", "Eject"), theme.card, theme.fg, true).clicked() {
                        eject_id = Some(d.id.clone());
                    }
                    if icons::button(ui, theme, Icon::Folder, l("Aç", "Open")).clicked() {
                        crate::open(&format!("{}\\", d.letter));
                    }
                });
            });
            ui.add_space(4.0);
        }
        if let Some(id) = eject_id {
            let status = self.status.clone();
            *status.lock().unwrap() = Some((true, l("Çıkarılıyor…", "Ejecting…").into(), Instant::now()));
            spawn(move || {
                let (ok, msg) = match eject(&id) {
                    Ok(()) => (true, l("Güvenle çıkarabilirsiniz", "Safe to remove").to_string()),
                    Err(e) => (false, e),
                };
                *status.lock().unwrap() = Some((ok, msg, Instant::now()));
            });
            self.ticks = 2; // rescan on the next tick
        }
        if let Some((ok, msg, _)) = self.status.lock().unwrap().clone().filter(|s| s.2.elapsed() < Duration::from_secs(10)) {
            let c = if ok { theme.fg.gamma_multiply(0.8) } else { Color32::from_rgb(255, 120, 120) };
            ui.label(RichText::new(msg).size(12.0).color(c));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_removable_and_usb_disks_never_the_windows_drive() {
        assert!(is_listed(DRIVE_REMOVABLE, false, false));
        assert!(is_listed(DRIVE_FIXED, true, false));
        assert!(!is_listed(DRIVE_FIXED, false, false));
        assert!(!is_listed(DRIVE_FIXED, true, true));
        assert!(!is_listed(5, true, false));
    }

    #[test]
    fn sizes_read_like_explorer() {
        assert_eq!(size(16_008_609_792), "14.9 GB"); // a "16 GB" stick
        assert_eq!(size(500 * 1024 * 1024), "500 MB");
        assert_eq!(size(2_000_398_934_016), "1.8 TB");
        assert_eq!(size(0), "0 MB");
    }

    /// Read-only scan; never ejects a real drive.
    #[test]
    #[ignore = "scans this PC's drives"]
    fn real_scan_is_safe() {
        let system = std::env::var("SystemDrive").unwrap_or_default().to_ascii_uppercase();
        for d in list() {
            eprintln!("usb: {} {} {}", d.letter, d.label, d.id);
            assert_ne!(d.letter, system);
        }
        assert!(eject(r"USB\NOT-A-DRIVE").is_err());
    }
}
