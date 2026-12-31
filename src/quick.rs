//! Network tile + Windows 11 style control centre (toggle tiles for Wi-Fi with its network list,
//! Bluetooth, airplane mode, hotspot, night light, focus, battery saver, accessibility; display
//! brightness; volume with an output-device picker), and the volume tile + popup (output device,
//! master and per-app volume).
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.
//!
//! Radios, Wi-Fi scans and brightness (WMI / DDC/CI) run on worker threads; audio is fast and
//! stays on the UI thread. Never handles Wi-Fi keys: a secured network without a saved profile
//! opens Windows' Wi-Fi page.

use crate::audiodev::{self, Device};
use crate::i18n::l;
use crate::netstate::{self, arc_points, Net as Conn};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, pos2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Shape, Stroke, TextureHandle, Vec2};
use windows::Networking::Connectivity::NetworkInformation;
use windows::Networking::NetworkOperators::{NetworkOperatorTetheringManager, TetheringCapability, TetheringOperationalState};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::{RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_ANY};
use windows::core::{w, Interface, BSTR, PCWSTR};
use windows::Devices::Radios::{Radio, RadioKind, RadioState};
use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR, GetPhysicalMonitorsFromHMONITOR,
    SetMonitorBrightness, PHYSICAL_MONITOR,
};
use windows::Win32::Foundation::{HANDLE, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, AudioSessionStateActive, AudioSessionStateExpired, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator,
};
use windows::Win32::NetworkManagement::WiFi::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoSetProxyBlanket, CLSCTX_ALL, CLSCTX_INPROC_SERVER, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::Wmi::*;

use crate::popup::Theme;
use crate::media::text_left;
use crate::tray::{from_wide, glyph_tile, icon_for, image_path, spawn, Bg};

// ---------------------------------------------------------------- radios (Wi-Fi / Bluetooth on-off)

/// (Wi-Fi on, Bluetooth on); None = no such radio.
fn radios() -> (Option<bool>, Option<bool>) {
    let read = || -> windows::core::Result<(Option<bool>, Option<bool>)> {
        let list = Radio::GetRadiosAsync()?.get()?;
        let (mut wifi, mut bt) = (None, None);
        for i in 0..list.Size()? {
            let r = list.GetAt(i)?;
            let on = r.State()? == RadioState::On;
            match r.Kind()? {
                RadioKind::WiFi => wifi = Some(wifi.unwrap_or(false) || on),
                RadioKind::Bluetooth => bt = Some(bt.unwrap_or(false) || on),
                _ => {}
            }
        }
        Ok((wifi, bt))
    };
    read().unwrap_or((None, None))
}

/// Blocking: call on a worker.
fn set_radio(kind: RadioKind, on: bool) {
    let _ = (|| -> windows::core::Result<()> {
        Radio::RequestAccessAsync()?.get()?;
        let list = Radio::GetRadiosAsync()?.get()?;
        for i in 0..list.Size()? {
            let r = list.GetAt(i)?;
            if r.Kind()? == kind {
                r.SetStateAsync(if on { RadioState::On } else { RadioState::Off })?.get()?;
            }
        }
        Ok(())
    })();
}

// ---------------------------------------------------------------- Wi-Fi networks (wlanapi)

#[derive(Debug, Clone, PartialEq)]
struct Net {
    ssid: String,
    /// 0..=100
    signal: u32,
    secured: bool,
    connected: bool,
    /// Windows has a profile for it: one click connects.
    saved: bool,
}

const ERROR_ACCESS_DENIED: u32 = 5;
/// Error text when Windows hides SSIDs from apps without location access (Windows 11 24H2+).
const NEEDS_LOCATION: &str = "location";

/// A WLAN client handle + the first wireless interface; closed on drop.
struct Wlan {
    handle: HANDLE,
    interface: windows::core::GUID,
}

impl Wlan {
    fn open() -> Result<Wlan, String> {
        unsafe {
            let (mut version, mut handle) = (0u32, HANDLE::default());
            if WlanOpenHandle(2, None, &mut version, &mut handle) != 0 {
                return Err(l("WLAN hizmeti çalışmıyor", "WLAN service is not running").into());
            }
            let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
            let code = WlanEnumInterfaces(handle, None, &mut list);
            let interface = (code == 0 && !list.is_null() && (*list).dwNumberOfItems > 0).then(|| (*list).InterfaceInfo[0].InterfaceGuid);
            if !list.is_null() {
                WlanFreeMemory(list as *const _);
            }
            match interface {
                Some(interface) => Ok(Wlan { handle, interface }),
                None => {
                    WlanCloseHandle(handle, None);
                    Err(l("Wi-Fi bağdaştırıcısı yok", "No Wi-Fi adapter").into())
                }
            }
        }
    }

    fn networks(&self) -> Result<Vec<WLAN_AVAILABLE_NETWORK>, String> {
        unsafe {
            let mut list: *mut WLAN_AVAILABLE_NETWORK_LIST = std::ptr::null_mut();
            let code = WlanGetAvailableNetworkList(self.handle, &self.interface, 0, None, &mut list);
            if code == ERROR_ACCESS_DENIED {
                return Err(NEEDS_LOCATION.into());
            }
            if code != 0 || list.is_null() {
                return Err(format!("{} ({code})", l("Ağ listesi alınamadı", "Could not read the network list")));
            }
            let n = (*list).dwNumberOfItems as usize;
            let items = std::slice::from_raw_parts((*list).Network.as_ptr(), n).to_vec();
            WlanFreeMemory(list as *const _);
            Ok(items)
        }
    }
}

impl Drop for Wlan {
    fn drop(&mut self) {
        unsafe {
            WlanCloseHandle(self.handle, None);
        }
    }
}

fn ssid_of(n: &WLAN_AVAILABLE_NETWORK) -> String {
    let len = (n.dot11Ssid.uSSIDLength as usize).min(32);
    String::from_utf8_lossy(&n.dot11Ssid.ucSSID[..len]).into_owned()
}

/// One row per SSID (Windows lists a network once per profile plus once bare); hidden networks
/// dropped. Connected first, then by signal.
fn merge(raw: Vec<Net>) -> Vec<Net> {
    let mut out: Vec<Net> = Vec::new();
    for n in raw.into_iter().filter(|n| !n.ssid.is_empty()) {
        match out.iter_mut().find(|o| o.ssid == n.ssid) {
            Some(o) => {
                o.connected |= n.connected;
                o.saved |= n.saved;
                o.signal = o.signal.max(n.signal);
            }
            None => out.push(n),
        }
    }
    out.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.signal.cmp(&a.signal)).then(a.ssid.cmp(&b.ssid)));
    out
}

/// Nearby networks; `rescan` asks for a fresh scan (results show up on a later call).
fn networks(rescan: bool) -> Result<Vec<Net>, String> {
    let wlan = Wlan::open()?;
    if rescan {
        unsafe { WlanScan(wlan.handle, &wlan.interface, None, None, None) };
    }
    let raw = wlan
        .networks()?
        .iter()
        .map(|n| Net {
            ssid: ssid_of(n),
            signal: n.wlanSignalQuality.min(100),
            secured: n.bSecurityEnabled.as_bool(),
            connected: n.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0,
            saved: n.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE != 0,
        })
        .collect();
    Ok(merge(raw))
}

/// Connect to `ssid` through the profile Windows already has for it.
fn connect(ssid: &str) -> Result<(), String> {
    let wlan = Wlan::open()?;
    let all = wlan.networks()?;
    let net = all
        .iter()
        .find(|n| ssid_of(n) == ssid && n.dwFlags & WLAN_AVAILABLE_NETWORK_HAS_PROFILE != 0)
        .ok_or(l("Kayıtlı profil yok", "No saved profile"))?;
    let profile = crate::wide(&from_wide(&net.strProfileName));
    let mut dot11 = net.dot11Ssid;
    let params = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: wlan_connection_mode_profile,
        strProfile: PCWSTR(profile.as_ptr()),
        pDot11Ssid: &mut dot11,
        pDesiredBssidList: std::ptr::null_mut(),
        dot11BssType: net.dot11BssType,
        dwFlags: 0,
    };
    match unsafe { WlanConnect(wlan.handle, &wlan.interface, &params, None) } {
        0 => Ok(()),
        code => Err(format!("{} ({code})", l("Bağlanılamadı", "Could not connect"))),
    }
}

// ---------------------------------------------------------------- other toggles (hotspot, airplane, night light, saver)

/// The hotspot manager for the internet connection, when Windows allows sharing it.
fn tethering() -> Option<NetworkOperatorTetheringManager> {
    let p = NetworkInformation::GetInternetConnectionProfile().ok()?;
    let cap = NetworkOperatorTetheringManager::GetTetheringCapabilityFromConnectionProfile(&p).ok()?;
    if cap != TetheringCapability::Enabled {
        return None;
    }
    NetworkOperatorTetheringManager::CreateFromConnectionProfile(&p).ok()
}

fn hotspot() -> Option<bool> {
    tethering()?.TetheringOperationalState().ok().map(|s| s == TetheringOperationalState::On)
}

fn set_hotspot(on: bool) {
    if let Some(m) = tethering() {
        let op = if on { m.StartTetheringAsync() } else { m.StopTetheringAsync() };
        let _ = op.and_then(|o| o.get());
    }
}

/// Raw registry value (any type); None when missing.
fn reg_value(root: HKEY, key: &str, value: &str) -> Option<Vec<u8>> {
    let (k, v) = (crate::wide(key), crate::wide(value));
    let mut len = 0u32;
    unsafe {
        if RegGetValueW(root, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_ANY, None, None, Some(&mut len)).0 != 0 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        if RegGetValueW(root, PCWSTR(k.as_ptr()), PCWSTR(v.as_ptr()), RRF_RT_ANY, None, Some(buf.as_mut_ptr() as _), Some(&mut len)).0 != 0 {
            return None;
        }
        buf.truncate(len as usize);
        Some(buf)
    }
}

/// Airplane mode as the radio manager records it; None when the PC has no radio management.
fn airplane() -> Option<bool> {
    let v = reg_value(HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\RadioManagement\SystemRadioState", "")?;
    Some(v.first() == Some(&1))
}

const NIGHT_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\CloudStore\Store\DefaultAccount\Current\default$windows.data.bluelightreduction.bluelightreductionstate\windows.data.bluelightreduction.bluelightreductionstate";

/// Night light state blob: byte 18 is 0x15 while it is on (0x13 off). ponytail: undocumented
/// CloudStore layout, the tile just reads "off" if Windows changes it.
fn night_on(data: &[u8]) -> bool {
    data.get(18) == Some(&0x15)
}

/// Battery saver; None without a battery.
fn saver() -> Option<bool> {
    crate::battery()?;
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s).ok()? };
    Some(s.SystemStatusFlag == 1)
}

/// On/off state of every toggle tile; None = not available on this PC.
#[derive(Clone, Copy, Default)]
struct Toggles {
    wifi: Option<bool>,
    bt: Option<bool>,
    hotspot: Option<bool>,
    airplane: Option<bool>,
    night: bool,
    saver: Option<bool>,
}

#[derive(Default)]
struct Status {
    toggles: Toggles,
    nets: Vec<Net>,
    net_err: Option<String>,
    conn: Conn,
    /// When the read started: results older than the last toggle are stale.
    started: Option<Instant>,
}

fn read_status(rescan: bool) -> Status {
    let started = Some(Instant::now());
    let (wifi, bt) = radios();
    let (nets, net_err) = match networks(rescan) {
        Ok(n) => (n, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    let night = reg_value(HKEY_CURRENT_USER, NIGHT_KEY, "Data").is_some_and(|d| night_on(&d));
    let toggles = Toggles { wifi, bt, hotspot: hotspot(), airplane: airplane(), night, saver: saver() };
    Status { toggles, nets, net_err, conn: netstate::read(), started }
}

// ---------------------------------------------------------------- brightness (WMI panel, DDC/CI monitors)

#[derive(Clone)]
struct Display {
    /// `internal` for the laptop panel, `ddc:<device>:<index>` for an external monitor.
    id: String,
    name: String,
    percent: u32,
}

/// DDC/CI is a slow serial bus that must never see two writers.
static BUS: Mutex<()> = Mutex::new(());
const DDC_GAP: Duration = Duration::from_millis(50);

/// Raw DDC value -> percent of the monitor's range.
fn to_percent(min: u32, cur: u32, max: u32) -> u32 {
    if max <= min {
        return 0;
    }
    (((cur.clamp(min, max) - min) as f64 / (max - min) as f64) * 100.0).round() as u32
}

/// Percent -> raw DDC value in the monitor's range.
fn from_percent(min: u32, max: u32, percent: u32) -> u32 {
    if max <= min {
        return min;
    }
    min + ((max - min) as f64 * percent.min(100) as f64 / 100.0).round() as u32
}

struct Physical {
    device: String,
    monitors: Vec<PHYSICAL_MONITOR>,
}

impl Drop for Physical {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyPhysicalMonitors(&self.monitors);
        }
    }
}

fn physical_monitors() -> Vec<Physical> {
    unsafe extern "system" fn cb(hmon: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> windows::core::BOOL {
        unsafe { (*(lp.0 as *mut Vec<HMONITOR>)).push(hmon) };
        windows::core::BOOL(1)
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut handles as *mut _ as isize));
    }
    let mut out = Vec::new();
    for hmon in handles {
        unsafe {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            let device = if GetMonitorInfoW(hmon, &mut info as *mut _ as *mut _).as_bool() { from_wide(&info.szDevice) } else { String::new() };
            let mut count = 0u32;
            if GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut count).is_err() || count == 0 {
                continue;
            }
            let mut monitors = vec![PHYSICAL_MONITOR::default(); count as usize];
            if GetPhysicalMonitorsFromHMONITOR(hmon, &mut monitors).is_ok() {
                out.push(Physical { device, monitors });
            }
        }
    }
    out
}

/// (min, current, max); monitors drop the odd reply, so retry.
fn ddc_read(m: &PHYSICAL_MONITOR) -> Option<(u32, u32, u32)> {
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(DDC_GAP);
        }
        let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
        if unsafe { GetMonitorBrightness(m.hPhysicalMonitor, &mut min, &mut cur, &mut max) } != 0 && max > min {
            return Some((min, cur, max));
        }
    }
    None
}

fn ddc_displays() -> Vec<Display> {
    let mut out = Vec::new();
    for (n, p) in physical_monitors().iter().enumerate() {
        for (i, m) in p.monitors.iter().enumerate() {
            let Some((min, cur, max)) = ddc_read(m) else { continue };
            let desc = { let raw = m.szPhysicalMonitorDescription; from_wide(&raw) };
            let name = if desc.is_empty() || desc.to_lowercase().contains("generic") { format!("{} {}", l("Ekran", "Display"), n + 1) } else { desc };
            out.push(Display { id: format!("ddc:{}:{i}", p.device), name, percent: to_percent(min, cur, max) });
        }
    }
    out
}

fn ddc_set(id: &str, percent: u32) -> Option<()> {
    let (device, index) = id.strip_prefix("ddc:")?.rsplit_once(':')?;
    let index: usize = index.parse().ok()?;
    let all = physical_monitors();
    let m = all.iter().find(|p| p.device == device)?.monitors.get(index)?;
    let (min, _, max) = ddc_read(m)?;
    std::thread::sleep(DDC_GAP);
    (unsafe { SetMonitorBrightness(m.hPhysicalMonitor, from_percent(min, max, percent)) } != 0).then_some(())
}

fn wmi() -> Option<IWbemServices> {
    unsafe {
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
        let services =
            locator.ConnectServer(&BSTR::from("ROOT\\WMI"), &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None).ok()?;
        CoSetProxyBlanket(&services, RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE, None, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, None, EOAC_NONE)
            .ok()?;
        Some(services)
    }
}

fn first_object(services: &IWbemServices, query: &str) -> Option<IWbemClassObject> {
    unsafe {
        let e = services
            .ExecQuery(&BSTR::from("WQL"), &BSTR::from(query), WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY, None)
            .ok()?;
        let mut objects = [None];
        let mut returned = 0u32;
        if e.Next(WBEM_INFINITE, &mut objects, &mut returned).is_err() || returned == 0 {
            return None;
        }
        objects[0].take()
    }
}

fn internal_display(services: &IWbemServices) -> Option<Display> {
    let obj = first_object(services, "SELECT CurrentBrightness FROM WmiMonitorBrightness WHERE Active = TRUE")?;
    let mut value = VARIANT::default();
    unsafe { obj.Get(w!("CurrentBrightness"), 0, &mut value, None, None).ok()? };
    let percent = u32::try_from(&value).or_else(|_| i32::try_from(&value).map(|v| v.max(0) as u32)).ok()?;
    Some(Display { id: "internal".into(), name: crate::i18n::l("Dahili ekran", "Built-in display").into(), percent: percent.min(100) })
}

fn internal_set(percent: u32) -> Option<()> {
    let services = wmi()?;
    let methods = first_object(&services, "SELECT * FROM WmiMonitorBrightnessMethods WHERE Active = TRUE")?;
    unsafe {
        let mut path = VARIANT::default();
        methods.Get(w!("__PATH"), 0, &mut path, None, None).ok()?;
        let path = BSTR::try_from(&path).ok()?;
        let mut class: Option<IWbemClassObject> = None;
        services.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut class), None).ok()?;
        let mut signature: Option<IWbemClassObject> = None;
        class?.GetMethod(w!("WmiSetBrightness"), 0, &mut signature, std::ptr::null_mut()).ok()?;
        let input = signature?.SpawnInstance(0).ok()?;
        // WMI carries CIM uint32 as VT_I4 (a VT_UI4 Timeout is refused); uint8 stays VT_UI1.
        input.Put(w!("Timeout"), 0, &VARIANT::from(1i32), 0).ok()?;
        input.Put(w!("Brightness"), 0, &VARIANT::from(percent.min(100) as u8), 0).ok()?;
        services.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), WBEM_GENERIC_FLAG_TYPE(0), None, &input, None, None).ok()?;
    }
    Some(())
}

/// Every display whose brightness can be changed: the laptop panel first, then DDC/CI monitors.
fn brightness_list() -> Vec<Display> {
    let _bus = BUS.lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<Display> = wmi().and_then(|s| internal_display(&s)).into_iter().collect();
    out.extend(ddc_displays());
    out
}

fn set_brightness(id: String, percent: u32) {
    spawn(move || {
        let _bus = BUS.lock().unwrap_or_else(|e| e.into_inner());
        let _ = if id == "internal" { internal_set(percent) } else { ddc_set(&id, percent) };
    });
}

// ---------------------------------------------------------------- audio (UI thread; COM STA from main)

struct AppVol {
    /// Lower-case exe, or "::system" for system sounds.
    key: String,
    exe: String,
    name: String,
    volume: f32,
    muted: bool,
    active: bool,
}

/// Every non-expired session on the default output with its group key.
fn audio_sessions() -> Vec<(String, String, bool, ISimpleAudioVolume)> {
    let own = std::process::id();
    let mut out = Vec::new();
    unsafe {
        let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return out };
        let Ok(dev) = en.GetDefaultAudioEndpoint(eRender, eConsole) else { return out };
        let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { return out };
        let Ok(list) = mgr.GetSessionEnumerator() else { return out };
        for i in 0..list.GetCount().unwrap_or(0) {
            let Ok(control) = list.GetSession(i) else { continue };
            let Ok(c2) = control.cast::<IAudioSessionControl2>() else { continue };
            let Ok(vol) = control.cast::<ISimpleAudioVolume>() else { continue };
            let state = control.GetState().unwrap_or(AudioSessionStateExpired);
            let pid = c2.GetProcessId().unwrap_or(0);
            if state == AudioSessionStateExpired || pid == own {
                continue;
            }
            // S_OK (0) = the system sounds session.
            let (key, exe) = if c2.IsSystemSoundsSession().0 == 0 {
                ("::system".to_string(), String::new())
            } else {
                let exe = image_path(pid).unwrap_or_default();
                (if exe.is_empty() { format!("::pid:{pid}") } else { exe.to_lowercase() }, exe)
            };
            out.push((key, exe, state == AudioSessionStateActive, vol));
        }
    }
    out
}

/// Sessions grouped by app: level of the loudest, muted only if all are. System sounds first,
/// then playing apps, then by name.
fn app_volumes() -> Vec<AppVol> {
    if audio_stuck() {
        return Vec::new();
    }
    let mut out: Vec<AppVol> = Vec::new();
    for (key, exe, active, vol) in audio_sessions() {
        let (v, m) = unsafe { (vol.GetMasterVolume().unwrap_or(1.0), vol.GetMute().map(|b| b.as_bool()).unwrap_or(false)) };
        match out.iter_mut().find(|a| a.key == key) {
            Some(a) => {
                a.volume = a.volume.max(v);
                a.muted &= m;
                a.active |= active;
            }
            None => {
                let name = if key == "::system" {
                    crate::i18n::l("Sistem sesleri", "System sounds").to_string()
                } else {
                    std::path::Path::new(&exe).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| key.clone())
                };
                out.push(AppVol { key, exe, name, volume: v, muted: m, active });
            }
        }
    }
    out.sort_by(|a, b| {
        (b.key == "::system").cmp(&(a.key == "::system")).then(b.active.cmp(&a.active)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

/// Whether a cache stamped `at` must be rebuilt (never built, or older than `max`).
fn stale(at: Option<Instant>, max: Duration) -> bool {
    at.is_none_or(|t| t.elapsed() >= max)
}

thread_local! {
    /// Sessions of the default output, refreshed at most once a second (slider drags call `for_app`
    /// every frame; enumerating sessions each time is a COM round trip per session).
    static SESSIONS: std::cell::RefCell<(Option<Instant>, Vec<(String, String, bool, ISimpleAudioVolume)>)> =
        const { std::cell::RefCell::new((None, Vec::new())) };
    /// Default output's volume interface: the enumerator is created once, the default device is
    /// re-checked every `SPEAKER_RECHECK` (device switch) and the cache dropped on any failure.
    static SPEAKER: std::cell::RefCell<Speaker> = const { std::cell::RefCell::new(Speaker { en: None, vol: None, id: String::new(), at: None }) };
}

const SPEAKER_RECHECK: Duration = Duration::from_secs(2);

struct Speaker {
    en: Option<IMMDeviceEnumerator>,
    vol: Option<IAudioEndpointVolume>,
    id: String,
    at: Option<Instant>,
}

impl Speaker {
    /// The cached volume interface, rebuilt when missing or when the default device changed.
    fn get(&mut self) -> Option<IAudioEndpointVolume> {
        if self.vol.is_some() && !stale(self.at, SPEAKER_RECHECK) {
            return self.vol.clone();
        }
        unsafe {
            if self.en.is_none() {
                self.en = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL).ok();
            }
            let dev = self.en.as_ref()?.GetDefaultAudioEndpoint(eRender, eConsole).ok();
            let id = dev.as_ref().and_then(|d| d.GetId().ok()).map(|p| {
                let s = p.to_string().unwrap_or_default();
                windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
                s
            });
            let Some((dev, id)) = dev.zip(id) else {
                self.drop_all();
                return None;
            };
            if self.vol.is_none() || id != self.id {
                self.vol = dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None).ok();
                self.id = id;
            }
            self.at = Some(Instant::now());
        }
        self.vol.clone()
    }

    fn drop_all(&mut self) {
        self.en = None;
        self.vol = None;
        self.at = None;
    }
}

/// Since when the volume worker waits for the audio service (None: it answered).
static AUDIO_ASKED: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// The audio service hangs: whoever calls it now would hang too, so nobody does until it answers.
fn audio_stuck() -> bool {
    AUDIO_ASKED.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|t| t.elapsed() > Duration::from_secs(1))
}

/// Run `f` on the default speaker's volume; a failure (device removed / invalidated) drops the cache
/// and retries once with a fresh interface.
fn with_speaker<R>(f: impl Fn(&IAudioEndpointVolume) -> windows::core::Result<R>) -> Option<R> {
    if audio_stuck() {
        return None;
    }
    for _ in 0..2 {
        let vol = SPEAKER.with(|s| s.borrow_mut().get())?;
        match f(&vol) {
            Ok(r) => return Some(r),
            Err(_) => SPEAKER.with(|s| s.borrow_mut().drop_all()),
        }
    }
    None
}

fn for_app(key: &str, f: impl Fn(&ISimpleAudioVolume)) {
    if audio_stuck() {
        return;
    }
    let sessions = SESSIONS.with(|c| {
        let mut c = c.borrow_mut();
        if stale(c.0, Duration::from_secs(1)) {
            *c = (Some(Instant::now()), audio_sessions());
        }
        c.1.iter().filter(|s| s.0 == key).map(|s| s.3.clone()).collect::<Vec<_>>()
    });
    for vol in &sessions {
        f(vol);
    }
}

/// The volume of the app whose exe is `exe` changed by `by`; its new level, None when it plays nothing.
pub fn nudge_app(exe: &str, by: f32) -> Option<f32> {
    let level = std::cell::Cell::new(None);
    for_app(&exe.to_lowercase(), |v| unsafe {
        let new = ((v.GetMasterVolume().unwrap_or(1.0) + by).clamp(0.0, 1.0) * 100.0).round() / 100.0;
        if v.SetMasterVolume(new, std::ptr::null()).is_ok() {
            let _ = v.SetMute(false, std::ptr::null());
            level.set(Some(new));
        }
    });
    level.get()
}

fn master() -> Option<(f32, bool)> {
    with_speaker(|s| unsafe { Ok((s.GetMasterVolumeLevelScalar()?, s.GetMute()?.as_bool())) })
}

fn set_master(level: f32) {
    with_speaker(|s| unsafe { s.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null()) });
    volume_feedback();
}

/// Like Windows: once the volume stops changing (scroll / slider released), play the default
/// beep at the new level so the user can hear it. One debounced beep per change burst.
/// `volume_feedback` setting, set by the dock from its config.
pub static FEEDBACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

fn volume_feedback() {
    use std::sync::{Mutex, Once};
    if !FEEDBACK.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
    // Each change pings the beeper thread, which sleeps until one comes, then waits for 300 ms
    // without one (end of the burst) and beeps.
    static TX: Mutex<Option<Sender<()>>> = Mutex::new(None);
    static BEEPER: Once = Once::new();
    BEEPER.call_once(|| {
        let (tx, rx) = channel::<()>();
        *TX.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let _ = std::thread::Builder::new().name("volume-feedback".into()).spawn(move || {
            while rx.recv().is_ok() {
                loop {
                    match rx.recv_timeout(Duration::from_millis(300)) {
                        Ok(()) => continue,
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                unsafe {
                    let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(windows::Win32::UI::WindowsAndMessaging::MB_OK);
                }
            }
        });
    });
    if let Some(tx) = TX.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = tx.send(());
    }
}

fn toggle_master_mute() {
    with_speaker(|s| unsafe {
        let m = s.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        s.SetMute(!m, std::ptr::null())
    });
}

/// Hand-drawn slider on `r`: readable rail (text colour at 20 %), accent fill, text-coloured handle.
/// `v` is 0..=1; the response is marked changed while the pointer moves it.
pub(crate) fn slider_at(ui: &mut egui::Ui, theme: Theme, r: Rect, id: egui::Id, v: &mut f32, enabled: bool) -> egui::Response {
    let mut resp = ui.interact(r, id, if enabled { Sense::click_and_drag() } else { Sense::hover() });
    let (x0, x1) = (r.left() + 8.0, r.right() - 8.0);
    if enabled {
        if let Some(pos) = resp.interact_pointer_pos() {
            let nv = ((pos.x - x0) / (x1 - x0)).clamp(0.0, 1.0);
            if (nv - *v).abs() > 0.0005 {
                *v = nv;
                resp.mark_changed();
            }
        }
    }
    let a = if enabled { 1.0 } else { 0.4 };
    let (p, cy) = (ui.painter(), r.center().y);
    let rail = Rect::from_min_max(pos2(x0, cy - 2.5), pos2(x1, cy + 2.5));
    p.rect_filled(rail, 3, theme.fg.gamma_multiply(0.2 * a));
    let hx = x0 + (x1 - x0) * v.clamp(0.0, 1.0);
    p.rect_filled(Rect::from_min_max(rail.min, pos2(hx, rail.max.y)), 3, theme.accent.gamma_multiply(a));
    let hr = if resp.hovered() || resp.dragged() { 8.0 } else { 7.0 };
    p.circle_filled(pos2(hx, cy), hr, theme.fg.gamma_multiply(a));
    p.circle_stroke(pos2(hx, cy), hr, Stroke::new(1.0_f32, Color32::from_black_alpha(60)));
    resp
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum DevKind {
    Headphones,
    Monitor,
    Speaker,
}

/// Guess the kind of an output from its Windows name.
fn device_kind(name: &str) -> DevKind {
    let n = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    if has(&["headphone", "headset", "kulaklık", "kulaklik", "airpods", "buds", "earphone", "bluetooth"]) {
        DevKind::Headphones
    } else if has(&["hdmi", "displayport", "display", "monitor", "odyssey", "nvidia high", "amd high", "intel(r) display", "tv"]) {
        DevKind::Monitor
    } else {
        DevKind::Speaker
    }
}

fn paint_device(p: &egui::Painter, c: Pos2, kind: DevKind, color: Color32) {
    let s = Stroke::new(1.5_f32, color);
    match kind {
        DevKind::Speaker => paint_speaker(p, c + Vec2::new(2.0, 0.0), 1.0, false, color),
        DevKind::Headphones => {
            p.add(Shape::line(arc_points(c + Vec2::new(0.0, 1.0), 6.5, 180.0, 360.0), s));
            for dx in [-6.5_f32, 6.5] {
                p.rect_filled(Rect::from_center_size(c + Vec2::new(dx, 3.0), Vec2::new(3.5, 6.5)), 1.5, color);
            }
        }
        DevKind::Monitor => {
            p.rect_stroke(Rect::from_center_size(c + Vec2::new(0.0, -1.0), Vec2::new(15.0, 10.0)), 2, s, egui::StrokeKind::Middle);
            p.line_segment([c + Vec2::new(0.0, 4.0), c + Vec2::new(0.0, 7.0)], s);
            p.line_segment([c + Vec2::new(-3.5, 7.0), c + Vec2::new(3.5, 7.0)], s);
        }
    }
}

/// Bell: the system-sounds icon.
fn paint_bell(p: &egui::Painter, c: Pos2, color: Color32) {
    let s = Stroke::new(1.5_f32, color);
    let body = [(-6.0, 4.0), (-5.0, -2.0), (-3.0, -6.0), (0.0, -7.5), (3.0, -6.0), (5.0, -2.0), (6.0, 4.0)];
    p.add(Shape::line(body.iter().map(|&(x, y)| c + Vec2::new(x, y)).collect(), s));
    p.line_segment([c + Vec2::new(-7.5, 4.0), c + Vec2::new(7.5, 4.0)], s);
    p.circle_filled(c + Vec2::new(0.0, 7.0), 1.8, color);
}

fn paint_check(p: &egui::Painter, c: Pos2, color: Color32) {
    p.add(Shape::line(vec![c + Vec2::new(-4.5, 0.5), c + Vec2::new(-1.5, 3.5), c + Vec2::new(4.5, -3.5)], Stroke::new(1.8_f32, color)));
}

/// Speaker cone with 0-2 sound waves by level, or a cross when muted (emoji speakers are
/// missing or inconsistent in egui's fonts).
pub(crate) fn paint_speaker(p: &egui::Painter, c: egui::Pos2, level: f32, muted: bool, color: Color32) {
    let c = c - Vec2::new(3.0, 0.0);
    let cone = vec![
        c + Vec2::new(-6.0, -2.5),
        c + Vec2::new(-3.0, -2.5),
        c + Vec2::new(1.0, -6.5),
        c + Vec2::new(1.0, 6.5),
        c + Vec2::new(-3.0, 2.5),
        c + Vec2::new(-6.0, 2.5),
    ];
    p.add(egui::Shape::convex_polygon(cone, color, egui::Stroke::NONE));
    let stroke = egui::Stroke::new(1.5_f32, color);
    if muted {
        p.line_segment([c + Vec2::new(4.0, -3.5), c + Vec2::new(10.0, 3.5)], stroke);
        p.line_segment([c + Vec2::new(4.0, 3.5), c + Vec2::new(10.0, -3.5)], stroke);
        return;
    }
    let waves = if level <= 0.01 { 0 } else if level < 0.5 { 1 } else { 2 };
    for i in 0..waves {
        let rad = 4.5 + 3.5 * i as f32;
        let pts: Vec<egui::Pos2> = (0..=8)
            .map(|k| {
                let a = (-50.0 + 100.0 * k as f32 / 8.0_f32).to_radians();
                c + Vec2::new(2.0 + rad * a.cos(), rad * a.sin())
            })
            .collect();
        p.add(egui::Shape::line(pts, stroke));
    }
}

// ---------------------------------------------------------------- painted icons (emoji render badly in egui)

/// ">" (`dir` 1) or "<" (`dir` -1).
fn chevron(p: &egui::Painter, c: Pos2, dir: f32, color: Color32) {
    let s = Stroke::new(1.5_f32, color);
    p.line_segment([c + Vec2::new(-2.0 * dir, -4.0), c + Vec2::new(2.0 * dir, 0.0)], s);
    p.line_segment([c + Vec2::new(2.0 * dir, 0.0), c + Vec2::new(-2.0 * dir, 4.0)], s);
}

/// Arc points from angle `a0` to `a1` (radians), taking the way round that passes `through`.
fn sweep(c: Pos2, r: f32, a0: f32, a1: f32, through: f32) -> Vec<Pos2> {
    use std::f32::consts::TAU;
    let ccw = (a1 - a0).rem_euclid(TAU);
    let delta = if (through - a0).rem_euclid(TAU) < ccw { ccw } else { ccw - TAU };
    (0..=16)
        .map(|k| {
            let a = a0 + delta * k as f32 / 16.0;
            c + Vec2::new(r * a.cos(), r * a.sin())
        })
        .collect()
}

/// Crescent: the part of a circle outside a second, offset circle.
fn paint_moon(p: &egui::Painter, c: Pos2, color: Color32) {
    let (r1, o, r2) = (7.0_f32, Vec2::new(3.8, -3.2), 5.6_f32);
    let d = o.length();
    let a = (r1 * r1 - r2 * r2 + d * d) / (2.0 * d);
    let h = (r1 * r1 - a * a).max(0.0).sqrt();
    let (dir, perp) = (o / d, Vec2::new(-o.y, o.x) / d);
    let (i1, i2) = (dir * a + perp * h, dir * a - perp * h);
    let ang = |v: Vec2| v.y.atan2(v.x);
    let back = ang(-dir);
    let mut pts = sweep(c, r1, ang(i1), ang(i2), back);
    pts.extend(sweep(c + o, r2, ang(i2 - o), ang(i1 - o), back));
    p.add(Shape::closed_line(pts, Stroke::new(1.4_f32, color)));
}

/// Battery outline, filled to `level` (0..=1) when given.
fn paint_battery(p: &egui::Painter, c: Pos2, level: Option<f32>, color: Color32) {
    let body = Rect::from_center_size(c - Vec2::new(1.0, 0.0), Vec2::new(15.0, 8.5));
    p.rect_stroke(body, 2, Stroke::new(1.2_f32, color), egui::StrokeKind::Middle);
    p.rect_filled(Rect::from_center_size(pos2(body.right() + 1.5, c.y), Vec2::new(1.6, 3.8)), 1, color);
    if let Some(level) = level {
        let inner = body.shrink(2.0);
        p.rect_filled(Rect::from_min_size(inner.min, Vec2::new(inner.width() * level.clamp(0.05, 1.0), inner.height())), 1, color);
    }
}

/// A ring with eight spokes: a sun (thin rays) or a gear (thick teeth).
fn paint_rays(p: &egui::Painter, c: Pos2, ring: f32, r0: f32, r1: f32, width: f32, color: Color32) {
    p.circle_stroke(c, ring, Stroke::new(1.5_f32, color));
    for k in 0..8 {
        let a = (k as f32 * 45.0).to_radians();
        let v = Vec2::new(a.cos(), a.sin());
        p.line_segment([c + v * r0, c + v * r1], Stroke::new(width, color));
    }
}

fn paint_sun(p: &egui::Painter, c: Pos2, color: Color32) {
    paint_rays(p, c, 3.4, 5.6, 7.8, 1.4, color);
}

fn paint_gear(p: &egui::Painter, c: Pos2, color: Color32) {
    paint_rays(p, c, 4.4, 5.4, 7.6, 2.6, color);
}

fn paint_lock(p: &egui::Painter, c: Pos2, color: Color32) {
    p.rect_filled(Rect::from_center_size(c + Vec2::new(0.0, 1.5), Vec2::new(6.5, 4.5)), 1, color);
    p.add(Shape::line(arc_points(c + Vec2::new(0.0, -0.5), 2.2, 180.0, 360.0), Stroke::new(1.2_f32, color)));
}

#[derive(Clone, Copy, Hash)]
enum Icon {
    Wifi,
    Bluetooth,
    Airplane,
    Hotspot,
    Moon,
    Focus,
    Saver,
    Access,
}

fn paint_icon(p: &egui::Painter, c: Pos2, icon: Icon, color: Color32) {
    let s = Stroke::new(1.5_f32, color);
    let v = |x: f32, y: f32| c + Vec2::new(x, y);
    match icon {
        Icon::Wifi => netstate::paint_wifi(p, c, 3, color),
        Icon::Bluetooth => {
            p.add(Shape::line(vec![v(-4.5, -4.0), v(4.0, 3.5), v(0.0, 7.5), v(0.0, -7.5), v(4.0, -3.5), v(-4.5, 4.0)], s));
        }
        Icon::Airplane => {
            p.line_segment([v(0.0, -8.0), v(0.0, 6.0)], s);
            p.add(Shape::line(vec![v(-8.0, 2.5), v(0.0, -2.0), v(8.0, 2.5)], s));
            p.add(Shape::line(vec![v(-3.5, 8.0), v(0.0, 6.0), v(3.5, 8.0)], s));
        }
        Icon::Hotspot => {
            p.circle_filled(c, 2.0, color);
            for r in [5.0, 8.5] {
                p.add(Shape::line(arc_points(c, r, 140.0, 220.0), s));
                p.add(Shape::line(arc_points(c, r, -40.0, 40.0), s));
            }
        }
        Icon::Moon => paint_moon(p, c, color),
        Icon::Focus => {
            p.circle_stroke(c, 7.0, s);
            p.line_segment([v(-3.5, 0.0), v(3.5, 0.0)], s);
        }
        Icon::Saver => {
            paint_battery(p, c, None, color);
            // Leaf: a lens between two points, inside the battery.
            let (a, b) = (v(-4.5, 1.8), v(2.5, -1.8));
            let n = (b - a).normalized().rot90();
            let side = |sign: f32| (0..=8).map(move |k| {
                let t = k as f32 / 8.0;
                a + (b - a) * t + n * sign * 1.8 * (t * std::f32::consts::PI).sin()
            });
            let pts: Vec<Pos2> = side(1.0).chain(side(-1.0).collect::<Vec<_>>().into_iter().rev()).collect();
            p.add(Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        Icon::Access => {
            p.circle_filled(v(0.0, -6.0), 1.9, color);
            p.line_segment([v(-6.0, -2.5), v(6.0, -2.5)], s);
            p.line_segment([v(0.0, -2.5), v(0.0, 2.5)], s);
            p.line_segment([v(0.0, 2.5), v(-3.5, 8.0)], s);
            p.line_segment([v(0.0, 2.5), v(3.5, 8.0)], s);
        }
    }
}

/// Dark or white ink, whichever reads on `bg`.
fn ink_on(bg: Color32) -> Color32 {
    let luma = 0.299 * bg.r() as f32 + 0.587 * bg.g() as f32 + 0.114 * bg.b() as f32;
    if luma > 150.0 { Color32::from_gray(20) } else { Color32::WHITE }
}

// ---------------------------------------------------------------- control centre tiles

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Main,
    Wifi,
    Devices,
}

#[derive(Clone, Copy)]
enum Act {
    Wifi(bool),
    Bt(bool),
    Hotspot(bool),
    Open(&'static str),
    Page(Page),
}

struct Tile {
    icon: Icon,
    label: String,
    on: bool,
    click: Act,
    /// The chevron part at the right of the tile.
    more: Option<Act>,
}

const TILE_H: f32 = 48.0;
const RADIUS: u8 = 12;

/// Tiles per row for `n` tiles in at most 3 columns, as even as possible (5 -> [3, 2], 8 -> [3, 3, 2]).
fn row_sizes(n: usize) -> Vec<usize> {
    let rows = n.div_ceil(3);
    (0..rows).map(|i| n / rows + usize::from(i < n % rows)).collect()
}

/// A Windows 11 quick-settings tile (accent-filled when on, optional chevron part) with its
/// label underneath, in a `w` wide cell. Returns the action clicked.
fn qs_tile(ui: &mut egui::Ui, theme: Theme, w: f32, t: &Tile) -> Option<Act> {
    let (cell, _) = ui.allocate_exact_size(Vec2::new(w, TILE_H + 22.0), Sense::hover());
    let btn = Rect::from_min_size(cell.min, Vec2::new(w, TILE_H));
    let split = t.more.map(|_| btn.right() - 32.0);
    let main_r = Rect::from_min_max(btn.min, pos2(split.unwrap_or(btn.right()), btn.bottom()));
    let main = ui.interact(main_r, egui::Id::new(("qs-tile", t.icon, 0)), Sense::click());
    let more = split.map(|x| {
        let r = Rect::from_min_max(pos2(x, btn.top()), btn.max);
        (r, ui.interact(r, egui::Id::new(("qs-tile", t.icon, 1)), Sense::click()))
    });
    let lit = crate::icons::ease(ui, egui::Id::new(("qs-lit", t.icon)), t.on, 0.18);
    let fill = theme.card.lerp_to_gamma(theme.accent, lit);
    let ink = if t.on { ink_on(theme.accent) } else { theme.fg };
    let hover = if t.on { Color32::from_white_alpha(40) } else { Color32::from_white_alpha(18) };
    let p = ui.painter();
    p.rect_filled(btn, RADIUS, fill);
    if !t.on {
        p.rect_stroke(btn, RADIUS, Stroke::new(1.0_f32, theme.fg.gamma_multiply(0.1)), egui::StrokeKind::Inside);
    }
    let left = if split.is_some() { CornerRadius { nw: RADIUS, sw: RADIUS, ne: 0, se: 0 } } else { CornerRadius::same(RADIUS) };
    if main.hovered() {
        p.rect_filled(main_r, left, hover);
    }
    paint_icon(p, main_r.center(), t.icon, ink);
    let mut act = main.on_hover_cursor(egui::CursorIcon::PointingHand).clicked().then_some(t.click);
    if let (Some((r, resp)), Some(more)) = (more, t.more) {
        if resp.hovered() {
            p.rect_filled(r, CornerRadius { nw: 0, sw: 0, ne: RADIUS, se: RADIUS }, hover);
        }
        p.line_segment([pos2(r.left(), btn.top() + 13.0), pos2(r.left(), btn.bottom() - 13.0)], Stroke::new(1.0_f32, ink.gamma_multiply(0.35)));
        chevron(p, r.center(), 1.0, ink);
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            act = Some(more);
        }
    }
    let g = crate::media::one_line(ui, &t.label, 12.0, theme.fg, w - 4.0);
    ui.painter().galley(pos2(cell.center().x - g.size().x / 2.0, btn.bottom() + 12.0 - g.size().y / 2.0), g, theme.fg);
    act
}

/// Rounded on/off switch; true when clicked.
fn switch(ui: &mut egui::Ui, theme: Theme, on: bool) -> bool {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(40.0, 20.0), Sense::click());
    let t = ui.ctx().animate_bool_with_time(resp.id, on, 0.12);
    let p = ui.painter();
    if on {
        p.rect_filled(r, 10, theme.accent);
    } else {
        p.rect_stroke(r, 10, Stroke::new(1.2_f32, theme.fg.gamma_multiply(0.7)), egui::StrokeKind::Inside);
    }
    let x = egui::lerp(r.left() + 10.0..=r.right() - 10.0, t);
    let knob = if on { ink_on(theme.accent) } else { theme.fg.gamma_multiply(0.8) };
    p.circle_filled(pos2(x, r.center().y), if resp.hovered() { 6.5 } else { 5.5 }, knob);
    resp.clicked()
}

/// "<  Title          [switch]"; returns (back clicked, switch clicked).
fn page_header(ui: &mut egui::Ui, theme: Theme, title: &str, on: Option<bool>) -> (bool, bool) {
    ui.horizontal(|ui| {
        let (r, resp) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r, 8, theme.card);
        }
        chevron(ui.painter(), r.center(), -1.0, theme.fg);
        ui.label(RichText::new(title).strong().size(15.0));
        let toggled = on.is_some_and(|on| ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| switch(ui, theme, on)).inner);
        (resp.clicked(), toggled)
    })
    .inner
}

fn footer_link(ui: &mut egui::Ui, theme: Theme, text: &str, uri: &str) {
    ui.add_space(6.0);
    let r = ui.add(egui::Label::new(RichText::new(text).color(theme.accent)).sense(Sense::click()));
    if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        crate::open(uri);
    }
}

/// Regular status reads may update the toggles only when no toggle is in flight and the read
/// started after the last toggle's own read (otherwise it would flip the switch back).
fn toggles_fresh(started: Option<Instant>, hold: Option<Instant>, acting: usize) -> bool {
    acting == 0 && started >= hold
}

enum Lead<'a> {
    Tex(&'a TextureHandle),
    Bell,
    Device(DevKind),
}

#[derive(Default)]
struct RowOut {
    mute: bool,
    /// New level (0..=1) while the slider is moved.
    level: Option<f32>,
}

/// One volume row: lead icon | elided name | mute button | slider | "NN%". Columns line up
/// between rows because every x is fixed from the row's left / right edge.
fn vol_row(ui: &mut egui::Ui, theme: Theme, key: impl std::hash::Hash, lead: Lead, name: &str, level: f32, muted: bool, enabled: bool) -> RowOut {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::hover());
    let id = ui.id().with(("vol-row", key));
    let (p, cy) = (ui.painter().clone(), r.center().y);
    let lead_c = pos2(r.left() + 12.0, cy);
    match lead {
        Lead::Tex(t) => {
            p.image(t.id(), Rect::from_center_size(lead_c, Vec2::splat(20.0)), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        Lead::Bell => paint_bell(&p, lead_c, theme.fg.gamma_multiply(0.85)),
        Lead::Device(k) => paint_device(&p, lead_c, k, theme.fg.gamma_multiply(0.85)),
    }
    let name_x = r.left() + 30.0;
    let name_rect = Rect::from_min_max(pos2(name_x, r.top()), pos2(name_x + 86.0, r.bottom()));
    let cut = text_left(ui, &p, pos2(name_x, cy), name, 12.5, theme.fg, name_rect.width());
    let name_resp = ui.interact(name_rect, id.with("name"), Sense::hover());
    if cut {
        name_resp.on_hover_text(name);
    }
    let mut out = RowOut::default();
    let mute_r = Rect::from_center_size(pos2(name_rect.right() + 16.0, cy), Vec2::new(26.0, 26.0));
    let mresp = ui.interact(mute_r, id.with("mute"), Sense::click());
    if mresp.hovered() {
        p.rect_filled(mute_r, 8, theme.card);
    }
    paint_speaker(&p, mute_r.center(), level, muted, theme.fg);
    out.mute = mresp.on_hover_text(l("Sesi kapat / aç", "Mute / unmute")).clicked();
    let pct_w = 38.0;
    let slider_r = Rect::from_min_max(pos2(mute_r.right() + 4.0, r.top()), pos2(r.right() - pct_w - 2.0, r.bottom()));
    let mut v = level;
    if slider_at(ui, theme, slider_r, id.with("slider"), &mut v, enabled).changed() {
        out.level = Some(v);
    }
    let shown = out.level.unwrap_or(level);
    p.text(pos2(r.right() - 2.0, cy), egui::Align2::RIGHT_CENTER, crate::i18n::pct(shown * 100.0), FontId::proportional(12.5), theme.fg.gamma_multiply(0.8));
    out
}

// ---------------------------------------------------------------- state + UI

pub struct Quick {
    status: Status,
    status_job: Bg<Status>,
    /// Result of the last toggle (action + fresh read) and how many are still running.
    acted: Arc<Mutex<Option<Status>>>,
    acting: Arc<AtomicUsize>,
    /// Start of the read that followed the last toggle.
    hold: Option<Instant>,
    ticks: u32,
    /// Last time the control centre was drawn (it is open while this is recent).
    seen: Option<Instant>,
    /// Same for the volume popup.
    vol_seen: Option<Instant>,
    page: Page,
    displays: Vec<Display>,
    bright_job: Bg<Vec<Display>>,
    bright_at: Option<Instant>,
    /// Last brightness the user set: listings read before it landed are dropped.
    bright_hold: Option<Instant>,
    vol: Option<(f32, bool)>,
    apps: Vec<AppVol>,
    apps_at: Option<Instant>,
    icons: HashMap<String, Option<TextureHandle>>,
    devices: Vec<Device>,
    dev_job: Bg<Vec<Device>>,
    dev_at: Option<Instant>,
    /// Last output-device switch: listings started before it settled are dropped.
    dev_hold: Option<Instant>,
    /// The volume is polled on a worker, with the time it was asked: a stuck audio service must not
    /// freeze the dock.
    vol_job: Bg<(Instant, Option<(f32, bool)>)>,
    /// Last read here, right after a change: polls asked before it are older.
    vol_at: Option<Instant>,
}

/// Connection name and internet state joined by `sep`. A Wi-Fi without internet shows its SSID; a
/// non-Wi-Fi one only says "no internet" once (its label already does).
fn conn_text(c: Conn, nets: &[Net], sep: &str) -> String {
    let ssid = nets.iter().find(|n| n.connected).map(|n| n.ssid.clone());
    let name = match (c, ssid) {
        (Conn::Wifi(_) | Conn::NoInternet, Some(s)) => s,
        (c, _) => netstate::label(c).to_string(),
    };
    match c {
        Conn::Wifi(_) | Conn::Ethernet => format!("{name}{sep}{}", l("İnternet erişimi var", "Internet access")),
        Conn::NoInternet if name != netstate::label(c) => format!("{name}{sep}{}", l("İnternet erişimi yok", "No internet access")),
        Conn::NoInternet | Conn::Disconnected => name,
    }
}

fn older_than(t: Option<Instant>, d: Duration) -> bool {
    t.is_none_or(|t| t.elapsed() > d)
}

impl Quick {
    pub fn new() -> Self {
        let status_job = Bg::new();
        status_job.run(|| read_status(false));
        let dev_job = Bg::new();
        dev_job.run(audiodev::list);
        Self {
            status: Status::default(),
            status_job,
            acted: Arc::default(),
            acting: Arc::default(),
            hold: None,
            ticks: 0,
            seen: None,
            vol_seen: None,
            page: Page::Main,
            displays: Vec::new(),
            bright_job: Bg::new(),
            bright_at: None,
            bright_hold: None,
            vol: master(),
            apps: Vec::new(),
            apps_at: None,
            icons: HashMap::new(),
            devices: Vec::new(),
            dev_job,
            dev_at: Some(Instant::now()),
            dev_hold: None,
            vol_job: Bg::new(),
            vol_at: None,
        }
    }

    /// A made-up PC on a cable, with Wi-Fi and Bluetooth.
    #[cfg(test)]
    pub fn sample() -> Self {
        let mut q = Self::new();
        q.status = Status { toggles: Toggles { wifi: Some(false), bt: Some(true), hotspot: Some(false), airplane: Some(false), ..Default::default() }, conn: Conn::Ethernet, ..Default::default() };
        q.displays = vec![Display { id: String::new(), name: "Monitor".into(), percent: 70 }];
        q.devices = vec![Device { id: String::new(), name: "Speakers".into(), default: true }];
        let app = |name: &str, exe: &str, volume| AppVol { key: name.into(), exe: exe.into(), name: name.into(), volume, muted: false, active: true };
        q.apps = vec![app("System sounds", "", 0.6), app("Explorer", r"C:\Windows\explorer.exe", 0.45)];
        q.vol = Some((0.3, false));
        q
    }

    pub fn tick(&mut self) {
        #[cfg(test)]
        if crate::popup::SAMPLE.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        self.take_status();
        self.ticks += 1;
        let open = !older_than(self.seen, Duration::from_secs(2));
        if open && self.ticks % 2 == 0 {
            let rescan = self.ticks % 10 == 0;
            self.status_job.run(move || read_status(rescan));
        } else if !open && self.ticks % 3 == 0 {
            // Closed: the dock tile only needs the connection. Radios (WinRT), Wi-Fi scan list,
            // tethering and the registry are read in full once a minute (the tile's tooltip shows the
            // SSID) and right away when the popup opens.
            if self.ticks % 60 == 0 {
                self.status_job.run(|| read_status(false));
            } else {
                self.status_job.run(|| Status { conn: netstate::read(), ..Status::default() });
            }
        }
        // The device list feeds the popups; closed, only the volume tile's tooltip (default device).
        let vol_open = !older_than(self.vol_seen, Duration::from_secs(2));
        if open || vol_open || older_than(self.dev_at, Duration::from_secs(30)) {
            self.refresh_devices();
        } else if let Some(d) = self.dev_job.take() {
            self.devices = d;
        }
        self.take_vol();
        if audio_stuck() {
            crate::details::set_volume_ok(false); // Windows gets the volume keys meanwhile
        }
        let was = self.vol;
        self.vol_job.run(move || {
            let at = Instant::now();
            *AUDIO_ASKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(at);
            let vol = master();
            *AUDIO_ASKED.lock().unwrap_or_else(|e| e.into_inner()) = None;
            if vol != was {
                crate::details::wake();
            }
            (at, vol)
        });
    }

    /// The volume right now (after changing it).
    fn read_vol(&mut self) {
        self.vol = master();
        self.vol_at = Some(Instant::now());
    }

    /// The last poll's answer, if it came.
    fn take_vol(&mut self) {
        if let Some((asked, vol)) = self.vol_job.take() {
            if self.vol_at.is_none_or(|t| asked > t) {
                self.vol = vol;
            }
            crate::details::set_volume_ok(self.vol.is_some());
        }
    }

    fn take_status(&mut self) {
        let acted = self.acted.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(s) = acted {
            self.hold = s.started;
            self.status = s;
        }
        if let Some(mut s) = self.status_job.take() {
            if s.started.is_none() {
                // A connection-only read (popup closed): keep the rest.
                s = Status { conn: s.conn, ..std::mem::take(&mut self.status) };
            } else if !toggles_fresh(s.started, self.hold, self.acting.load(Ordering::SeqCst)) {
                s.toggles = self.status.toggles;
            }
            self.status = s;
        }
    }

    /// Run a toggle on a worker, then read the state again, so the tiles show what Windows did.
    fn act(&mut self, f: impl FnOnce() + Send + 'static) {
        self.acting.fetch_add(1, Ordering::SeqCst);
        let (slot, acting) = (self.acted.clone(), self.acting.clone());
        spawn(move || {
            f();
            let s = read_status(false);
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
            acting.fetch_sub(1, Ordering::SeqCst);
        });
    }

    fn refresh_devices(&mut self) {
        #[cfg(test)]
        if crate::popup::SAMPLE.load(Ordering::Relaxed) {
            return;
        }
        if older_than(self.dev_at, Duration::from_secs(2)) {
            self.dev_at = Some(Instant::now());
            self.dev_job.run(audiodev::list);
        }
        if let Some(d) = self.dev_job.take() {
            if older_than(self.dev_hold, Duration::from_secs(1)) {
                self.devices = d;
            }
        }
    }

    /// Network tile: the connection the way the Windows tray shows it; the caller opens the
    /// "quick" popup (control centre) on click.
    pub fn tile(&self, ui: &mut egui::Ui, theme: Theme) -> egui::Response {
        let resp = glyph_tile(ui, theme, 40.0, "");
        netstate::paint(ui.painter(), resp.rect.center(), self.status.conn, theme.fg);
        resp
    }

    /// Windows sees the internet.
    pub fn online(&self) -> bool {
        matches!(self.status.conn, Conn::Wifi(_) | Conn::Ethernet)
    }

    /// Dock tooltip of the network tile: connection name and whether Windows sees internet.
    pub fn net_tip(&self) -> String {
        conn_text(self.status.conn, &self.status.nets, "
")
    }

    /// Dock tooltip of the volume tile: exact level and the default output device.
    pub fn volume_tip(&self) -> String {
        let dev = self.devices.iter().find(|d| d.default).map(|d| d.name.as_str()).unwrap_or_default();
        let lvl = match self.vol {
            None => "—".to_string(),
            Some((_, true)) => l("Sessiz", "Muted").to_string(),
            Some((v, false)) => crate::i18n::pct(v * 100.0),
        };
        if dev.is_empty() { lvl } else { format!("{lvl}
{dev}") }
    }

    /// A hardware volume key (0xAF up, 0xAE down, 0xAD mute): 2 % steps, like Windows.
    /// Volume Up also unmutes, as in Windows. No output we can reach: the key goes back to Windows
    /// and the hook leaves the next ones to it.
    pub fn volume_key(&mut self, vk: u32) {
        match (vk, master()) {
            (_, None) => {
                crate::details::set_volume_ok(false);
                crate::details::pass_volume_key(vk);
            }
            (0xAD, _) => toggle_master_mute(),
            (0xAF, Some((v, muted))) => {
                if muted {
                    toggle_master_mute();
                }
                set_master(v + 0.02);
            }
            (0xAE, Some((v, _))) => set_master(v - 0.02),
            _ => {}
        }
        self.read_vol();
    }

    /// Volume tile: painted speaker, percent and a level bar. Scroll = ±2 %, right click = mute;
    /// the caller opens the "volume" popup on left click.
    pub fn volume_tile(&mut self, ui: &mut egui::Ui, theme: Theme) -> egui::Response {
        self.take_vol();
        let k = crate::icons::tile_k();
        let (r, resp) = ui.allocate_exact_size(Vec2::new(108.0 * k, crate::icons::tile_h()), Sense::click());
        let fill = if resp.hovered() { theme.card.gamma_multiply(1.8) } else { theme.card };
        ui.painter().rect_filled(r, 8, fill);
        let (level, muted) = self.vol.unwrap_or((0.0, true));
        let silent = muted || self.vol.is_none();
        paint_speaker(ui.painter(), pos2(r.left() + 19.0 * k, r.center().y), level, silent, theme.fg);
        let (x0, x1) = (r.left() + 38.0 * k, r.right() - 12.0 * k);
        let text = match self.vol {
            None => "—".to_string(),
            Some((_, true)) => l("Sessiz", "Muted").to_string(),
            Some((v, false)) => crate::i18n::pct(v * 100.0),
        };
        ui.painter().text(pos2(x0, r.center().y - 6.0 * k), egui::Align2::LEFT_CENTER, text, egui::FontId::proportional(13.0 * k), theme.fg);
        let track = Rect::from_min_max(pos2(x0, r.center().y + 7.0 * k), pos2(x1, r.center().y + 10.0 * k));
        ui.painter().rect_filled(track, 1.5, theme.fg.gamma_multiply(0.18));
        let filled = crate::icons::glide(ui, resp.id.with("level"), if silent { 0.0 } else { level.clamp(0.0, 1.0) });
        let bar = Rect::from_min_max(track.min, pos2(x0 + (x1 - x0) * filled, track.max.y));
        ui.painter().rect_filled(bar, 1.5, if silent { theme.fg.gamma_multiply(0.4) } else { theme.accent });
        if resp.hovered() {
            let d = ui.input(|i| i.raw_scroll_delta.y);
            if d != 0.0 {
                let step = if ui.input(|i| i.modifiers.shift) { 0.10 } else { 0.02 };
                set_master(level + if d > 0.0 { step } else { -step });
                self.read_vol();
            }
        }
        if resp.secondary_clicked() {
            toggle_master_mute();
            self.read_vol();
        }
        resp
    }


    /// Popup of the volume tile: output device, master volume and every app playing sound.
    pub fn volume_popup(&mut self, ui: &mut egui::Ui, theme: Theme) {
        if older_than(self.vol_seen, Duration::from_secs(2)) {
            self.dev_at = None; // just opened: list the devices now
        }
        self.vol_seen = Some(Instant::now());
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        self.refresh_audio(ui);
        self.refresh_devices();
        egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
            crate::icons::header(ui, theme, l("Ses", "Sound"), None, |_| {});
            crate::icons::caption(ui, theme, l("Çıkış aygıtı", "Output device"));
            crate::icons::card(ui, theme, |ui| self.device_rows(ui, theme));
            ui.add_space(8.0);
            self.audio_section(ui, theme);
        });
    }

    /// Output devices as rows (icon, elided name, check on the default); a click makes one the
    /// default for every role.
    fn device_rows(&mut self, ui: &mut egui::Ui, theme: Theme) {
        if self.devices.is_empty() {
            ui.label(RichText::new(l("Çıkış aygıtı bulunamadı", "No output devices found")).color(theme.fg.gamma_multiply(0.65)));
            return;
        }
        let mut pick = None;
        for d in &self.devices {
            let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 38.0), Sense::click());
            let p = ui.painter();
            let lit = crate::icons::ease(ui, egui::Id::new(("sound-out", &d.id)), d.default, 0.18);
            if lit > 0.0 {
                p.rect_filled(r, 10, theme.accent.gamma_multiply(0.22 * lit));
            } else if resp.hovered() {
                p.rect_filled(r, 10, theme.card);
            }
            paint_device(p, pos2(r.left() + 22.0, r.center().y), device_kind(&d.name), theme.fg);
            if d.default {
                paint_check(p, pos2(r.right() - 18.0, r.center().y), theme.fg);
            }
            let cut = text_left(ui, p, pos2(r.left() + 44.0, r.center().y), &d.name, 13.0, theme.fg, r.width() - 44.0 - 36.0);
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            let clicked = resp.clicked();
            if cut {
                resp.on_hover_text(&d.name);
            }
            if clicked && !d.default {
                pick = Some(d.id.clone());
            }
        }
        if let Some(id) = pick {
            for d in &mut self.devices {
                d.default = d.id == id;
            }
            self.dev_hold = Some(Instant::now());
            spawn(move || {
                let _ = audiodev::set_default(&id);
            });
        }
    }

    fn refresh_audio(&mut self, ui: &egui::Ui) {
        #[cfg(test)]
        if crate::popup::SAMPLE.load(Ordering::Relaxed) {
            return;
        }
        if ui.ctx().dragged_id().is_none() && older_than(self.apps_at, Duration::from_secs(1)) {
            self.apps_at = Some(Instant::now());
            self.apps = app_volumes();
            self.read_vol();
        }
    }

    fn audio_section(&mut self, ui: &mut egui::Ui, theme: Theme) {
        crate::icons::caption(ui, theme, l("Ses düzeyi", "Volume"));
        // Master: the default device's icon as lead, speaker = mute.
        let kind = self.devices.iter().find(|d| d.default).map_or(DevKind::Speaker, |d| device_kind(&d.name));
        let (level, muted) = self.vol.unwrap_or((0.0, true));
        let row = crate::icons::card(ui, theme, |ui| vol_row(ui, theme, "master", Lead::Device(kind), l("Ana ses", "Master"), level, muted, self.vol.is_some()));
        if row.mute {
            toggle_master_mute();
            self.read_vol();
        }
        if let Some(v) = row.level {
            set_master(v);
            self.read_vol();
        }

        if self.apps.is_empty() {
            return;
        }
        ui.add_space(8.0);
        crate::icons::caption(ui, theme, l("Uygulamalar", "Apps"));
        crate::icons::card(ui, theme, |ui| for a in &mut self.apps {
            let system = a.key == "::system";
            let name = if system { l("Sistem sesleri", "System sounds") } else { a.name.as_str() };
            let tex = (!a.exe.is_empty()).then(|| icon_for(&mut self.icons, ui.ctx(), &a.exe).cloned()).flatten();
            let lead = match (&tex, system) {
                (Some(t), _) => Lead::Tex(t),
                (None, true) => Lead::Bell,
                (None, false) => Lead::Device(DevKind::Speaker),
            };
            let row = vol_row(ui, theme, &a.key, lead, name, a.volume, a.muted, true);
            if row.mute {
                a.muted = !a.muted;
                let m = a.muted;
                for_app(&a.key, |s| unsafe {
                    let _ = s.SetMute(m, std::ptr::null());
                });
            }
            if let Some(v) = row.level {
                a.volume = v;
                for_app(&a.key, |s| unsafe {
                    let _ = s.SetMasterVolume(v, std::ptr::null());
                });
            }
        });
    }

    /// The control centre (the "quick" popup).
    pub fn popup(&mut self, ui: &mut egui::Ui, theme: Theme) {
        #[cfg(test)]
        if crate::popup::SAMPLE.load(Ordering::Relaxed) {
            return self.main_page(ui, theme);
        }
        // Just opened: start on the tiles and read everything now rather than at the next tick.
        if older_than(self.seen, Duration::from_secs(2)) {
            self.page = Page::Main;
            self.status_job.run(|| read_status(true));
            self.dev_at = None;
        }
        self.seen = Some(Instant::now());
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        if older_than(self.bright_at, Duration::from_secs(5)) {
            self.bright_at = Some(Instant::now());
            self.bright_job.run(brightness_list);
        }
        // Don't let a refresh yank a slider out from under the pointer.
        if ui.ctx().dragged_id().is_none() {
            if let Some(d) = self.bright_job.take() {
                if older_than(self.bright_hold, Duration::from_secs(2)) {
                    self.displays = d;
                }
            }
            self.take_status();
        }
        self.refresh_audio(ui);
        self.refresh_devices();
        match self.page {
            Page::Main => self.main_page(ui, theme),
            Page::Wifi => self.wifi_page(ui, theme),
            Page::Devices => {
                if page_header(ui, theme, l("Ses çıkışı", "Sound output"), None).0 {
                    self.page = Page::Main;
                }
                ui.add_space(6.0);
                self.device_rows(ui, theme);
                footer_link(ui, theme, l("Diğer ses ayarları", "More sound settings"), "ms-settings:sound");
            }
        }
    }

    fn tiles(&self) -> Vec<Tile> {
        let t = self.status.toggles;
        let mut out = Vec::new();
        let tile = |icon, label: &str, on, click, more| Tile { icon, label: label.to_string(), on, click, more };
        if let Some(on) = t.wifi {
            let ssid = self.status.nets.iter().find(|n| n.connected && on).map_or("Wi-Fi", |n| n.ssid.as_str());
            out.push(tile(Icon::Wifi, ssid, on, Act::Wifi(!on), Some(Act::Page(Page::Wifi))));
        }
        if let Some(on) = t.bt {
            out.push(tile(Icon::Bluetooth, "Bluetooth", on, Act::Bt(!on), Some(Act::Open("ms-settings:bluetooth"))));
        }
        if let Some(on) = t.airplane {
            out.push(tile(Icon::Airplane, l("Uçak modu", "Airplane mode"), on, Act::Open("ms-settings:network-airplanemode"), None));
        }
        if let Some(on) = t.hotspot {
            out.push(tile(Icon::Hotspot, l("Mobil etkin nokta", "Mobile hotspot"), on, Act::Hotspot(!on), Some(Act::Open("ms-settings:network-mobilehotspot"))));
        }
        out.push(tile(Icon::Moon, l("Gece ışığı", "Night light"), t.night, Act::Open("ms-settings:nightlight"), None));
        if let Some(on) = t.saver {
            out.push(tile(Icon::Saver, l("Pil tasarrufu", "Battery saver"), on, Act::Open("ms-settings:batterysaver"), None));
        }
        out.push(tile(Icon::Focus, l("Odak", "Focus"), false, Act::Open("ms-settings:quiethours"), None));
        out.push(tile(Icon::Access, l("Erişilebilirlik", "Accessibility"), false, Act::Open("ms-settings:easeofaccess"), None));
        out
    }

    fn apply(&mut self, act: Act) {
        let t = &mut self.status.toggles;
        match act {
            Act::Wifi(on) => {
                t.wifi = Some(on);
                if !on {
                    self.status.nets.clear();
                }
                self.act(move || set_radio(RadioKind::WiFi, on));
            }
            Act::Bt(on) => {
                t.bt = Some(on);
                self.act(move || set_radio(RadioKind::Bluetooth, on));
            }
            Act::Hotspot(on) => {
                t.hotspot = Some(on);
                self.act(move || set_hotspot(on));
            }
            Act::Open(uri) => crate::open(uri),
            Act::Page(p) => self.page = p,
        }
    }

    /// "Ethernet · İnternet erişimi var" for the header row.
    fn net_header(&self) -> String {
        conn_text(self.status.conn, &self.status.nets, " · ")
    }

    fn main_page(&mut self, ui: &mut egui::Ui, theme: Theme) {
        let dim = theme.fg.gamma_multiply(0.7);
        let gap = 8.0;
        let full = ui.available_width();

        // Header: connection status.
        let (hr, hresp) = ui.allocate_exact_size(Vec2::new(full, 36.0), Sense::click());
        let fill = if hresp.hovered() { theme.card.gamma_multiply(1.8) } else { theme.card };
        ui.painter().rect_filled(hr, RADIUS, fill);
        netstate::paint(ui.painter(), pos2(hr.left() + 22.0, hr.center().y), self.status.conn, theme.fg);
        let head = self.net_header();
        let cut = text_left(ui, ui.painter(), pos2(hr.left() + 44.0, hr.center().y), &head, 12.5, theme.fg, hr.width() - 44.0 - 28.0);
        chevron(ui.painter(), pos2(hr.right() - 16.0, hr.center().y), 1.0, dim);
        let hresp = hresp.on_hover_cursor(egui::CursorIcon::PointingHand);
        if hresp.clicked() {
            crate::open("ms-settings:network");
        }
        if cut {
            hresp.on_hover_text(&head);
        }
        ui.add_space(gap);

        // Tiles: 3 columns, rows balanced (4 -> 2+2, 5 -> 3+2, 7 -> 3+2+2) so no row is a lone stray tile.
        let tiles = self.tiles();
        let mut act = None;
        let mut rest = tiles.as_slice();
        for k in row_sizes(tiles.len()) {
            let (row, tail) = rest.split_at(k);
            rest = tail;
            let w = ((full - (k as f32 - 1.0) * gap) / k as f32).floor();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for t in row {
                    if let Some(a) = qs_tile(ui, theme, w, t) {
                        act = Some(a);
                    }
                }
            });
            ui.add_space(2.0);
        }
        if let Some(a) = act {
            self.apply(a);
        }
        ui.add_space(6.0);

        // Sliders: [icon][slider][NN%] (volume adds a device chevron).
        let side = 30.0;
        for d in &mut self.displays {
            let (r, _) = ui.allocate_exact_size(Vec2::new(full, 32.0), Sense::hover());
            paint_sun(ui.painter(), pos2(r.left() + side / 2.0, r.center().y), theme.fg);
            let sr = Rect::from_min_max(pos2(r.left() + side + 2.0, r.top()), pos2(r.right() - 44.0, r.bottom()));
            let mut v = d.percent as f32 / 100.0;
            let resp = slider_at(ui, theme, sr, ui.id().with(("bright", &d.id)), &mut v, true);
            if resp.changed() {
                d.percent = (v * 100.0).round() as u32;
            }
            if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                self.bright_at = Some(Instant::now());
                self.bright_hold = self.bright_at;
                set_brightness(d.id.clone(), d.percent);
            }
            resp.on_hover_text(format!("{} · {}", d.name, crate::i18n::pct(d.percent as f32)));
            ui.painter().text(pos2(r.right() - 6.0, r.center().y), egui::Align2::RIGHT_CENTER, crate::i18n::pct(d.percent as f32), FontId::proportional(12.5), dim);
        }
        {
            let (r, _) = ui.allocate_exact_size(Vec2::new(full, 32.0), Sense::hover());
            let (level, muted) = self.vol.unwrap_or((0.0, true));
            let id = ui.id().with("qs-vol");
            let mr = Rect::from_min_size(r.min + Vec2::new(0.0, 2.0), Vec2::splat(28.0));
            let mresp = ui.interact(mr, id.with("mute"), Sense::click());
            if mresp.hovered() {
                ui.painter().rect_filled(mr, 8, theme.card);
            }
            paint_speaker(ui.painter(), mr.center(), level, muted, theme.fg);
            if mresp.on_hover_text(l("Sesi kapat / aç", "Mute / unmute")).clicked() {
                toggle_master_mute();
                self.read_vol();
            }
            let cr = Rect::from_min_size(pos2(r.right() - 28.0, r.top() + 2.0), Vec2::splat(28.0));
            let cresp = ui.interact(cr, id.with("dev"), Sense::click());
            if cresp.hovered() {
                ui.painter().rect_filled(cr, 8, theme.card);
            }
            chevron(ui.painter(), cr.center(), 1.0, theme.fg);
            ui.painter().text(pos2(cr.left() - 4.0, r.center().y), egui::Align2::RIGHT_CENTER, crate::i18n::pct(level * 100.0), FontId::proportional(12.5), dim);
            let sr = Rect::from_min_max(pos2(mr.right() + 2.0, r.top()), pos2(cr.left() - 44.0, r.bottom()));
            let mut v = level;
            let slider = slider_at(ui, theme, sr, id.with("slider"), &mut v, self.vol.is_some());
            if slider.changed() {
                set_master(v);
                self.read_vol();
            }
            let current = self.devices.iter().find(|d| d.default).map_or(l("Ses çıkışı", "Sound output"), |d| d.name.as_str());
            if cresp.on_hover_text(current).clicked() {
                self.page = Page::Devices;
            }
        }

        // Footer: battery (when there is one), settings.
        ui.add_space(8.0);
        let (line, _) = ui.allocate_exact_size(Vec2::new(full, 1.0), Sense::hover());
        ui.painter().rect_filled(line, 0, theme.fg.gamma_multiply(0.12));
        ui.add_space(6.0);
        let (fr, _) = ui.allocate_exact_size(Vec2::new(full, 30.0), Sense::hover());
        if let Some((pct, charging)) = crate::battery() {
            let br = Rect::from_min_size(fr.min, Vec2::new(fr.width() - side - 8.0, fr.height()));
            let resp = ui.interact(br, ui.id().with("qs-batt"), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(br, 8, theme.card);
            }
            paint_battery(ui.painter(), pos2(br.left() + 20.0, br.center().y), Some(pct as f32 / 100.0), theme.fg);
            let text = if charging { format!("{} · {}", crate::i18n::pct(pct as f32), l("Şarj oluyor", "Charging")) } else { crate::i18n::pct(pct as f32) };
            ui.painter().text(pos2(br.left() + 40.0, br.center().y), egui::Align2::LEFT_CENTER, text, FontId::proportional(12.5), theme.fg);
            if resp.on_hover_text(l("Güç ve pil", "Power & battery")).clicked() {
                crate::open("ms-settings:batterysaver");
            }
        }
        let gr = Rect::from_min_size(pos2(fr.right() - side, fr.top()), Vec2::new(side, fr.height()));
        let gresp = ui.interact(gr, ui.id().with("qs-gear"), Sense::click());
        if gresp.hovered() {
            ui.painter().rect_filled(gr, 8, theme.card);
        }
        paint_gear(ui.painter(), gr.center(), theme.fg);
        if gresp.on_hover_text(l("Ayarlar", "Settings")).clicked() {
            crate::open("ms-settings:");
        }
    }

    fn wifi_page(&mut self, ui: &mut egui::Ui, theme: Theme) {
        let on = self.status.toggles.wifi;
        let (back, toggled) = page_header(ui, theme, "Wi-Fi", on);
        if back {
            self.page = Page::Main;
        }
        if let (true, Some(on)) = (toggled, on) {
            self.apply(Act::Wifi(!on));
        }
        ui.add_space(6.0);
        let dim = theme.fg.gamma_multiply(0.65);
        egui::ScrollArea::vertical().max_height(330.0).auto_shrink([false, true]).show(ui, |ui| match self.status.toggles.wifi {
            Some(true) => self.networks(ui, theme),
            Some(false) => {
                ui.label(RichText::new(l("Wi-Fi kapalı", "Wi-Fi is off")).color(dim));
            }
            None => {
                ui.label(RichText::new(l("Wi-Fi bağdaştırıcısı yok", "No Wi-Fi adapter")).color(dim));
            }
        });
        footer_link(ui, theme, l("Diğer Wi-Fi ayarları", "More Wi-Fi settings"), "ms-settings:network-wifi");
    }

    fn networks(&self, ui: &mut egui::Ui, theme: Theme) {
        let dim = theme.fg.gamma_multiply(0.65);
        if let Some(err) = &self.status.net_err {
            if err == NEEDS_LOCATION {
                ui.label(RichText::new(l("Ağları görmek için konum izni gerekli", "Location permission is needed to list networks")).color(dim));
                if ui.button(l("Konum ayarlarını aç", "Open location settings")).clicked() {
                    crate::open("ms-settings:privacy-location");
                }
            } else {
                ui.label(RichText::new(err).color(dim));
            }
            return;
        }
        if self.status.nets.is_empty() {
            ui.label(RichText::new(l("Ağ aranıyor…", "Searching for networks…")).color(dim));
        }
        for n in self.status.nets.iter().take(10) {
            let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), if n.connected { 44.0 } else { 36.0 }), Sense::click());
            let p = ui.painter();
            if n.connected {
                p.rect_filled(r, 8, theme.accent.gamma_multiply(0.22));
            } else if resp.hovered() {
                p.rect_filled(r, 8, theme.card);
            }
            let icon = pos2(r.left() + 20.0, r.center().y - 1.0);
            netstate::paint_wifi(p, icon, 1 + (n.signal >= 40) as u8 + (n.signal >= 70) as u8, theme.fg);
            if n.secured {
                paint_lock(p, icon + Vec2::new(8.0, 4.5), theme.fg);
            }
            let (x, text) = (r.left() + 44.0, p.with_clip_rect(r.shrink(4.0)));
            let left = egui::Align2::LEFT_CENTER;
            if n.connected {
                let sub = if self.status.conn == Conn::NoInternet { l("Bağlı, internet yok", "Connected, no internet") } else { l("Bağlı", "Connected") };
                text.text(pos2(x, r.center().y - 7.0), left, &n.ssid, FontId::proportional(13.5), theme.fg);
                text.text(pos2(x, r.center().y + 9.0), left, sub, FontId::proportional(11.5), dim);
            } else {
                text.text(pos2(x, r.center().y), left, &n.ssid, FontId::proportional(13.5), theme.fg);
            }
            if resp.on_hover_text(crate::i18n::pct(n.signal as f32)).clicked() && !n.connected {
                if n.saved {
                    let ssid = n.ssid.clone();
                    spawn(move || {
                        let _ = connect(&ssid);
                    });
                } else {
                    // A new network needs its password: Windows' own page handles it.
                    crate::open("ms-settings:network-wifi");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(ssid: &str, signal: u32, connected: bool, saved: bool) -> Net {
        Net { ssid: ssid.into(), signal, secured: true, connected, saved }
    }

    #[test]
    fn no_internet_is_said_once() {
        let nets = [n("Home", 80, true, true)];
        assert_eq!(conn_text(Conn::NoInternet, &[], " · "), netstate::label(Conn::NoInternet));
        assert_eq!(conn_text(Conn::NoInternet, &nets, " · "), format!("Home · {}", l("İnternet erişimi yok", "No internet access")));
        assert_eq!(conn_text(Conn::Wifi(3), &nets, "
"), format!("Home
{}", l("İnternet erişimi var", "Internet access")));
        assert_eq!(conn_text(Conn::Disconnected, &nets, " · "), netstate::label(Conn::Disconnected));
    }

    #[test]
    fn tile_rows_are_balanced() {
        assert_eq!(row_sizes(3), vec![3]);
        assert_eq!(row_sizes(4), vec![2, 2]);
        assert_eq!(row_sizes(5), vec![3, 2]);
        assert_eq!(row_sizes(7), vec![3, 2, 2]);
        assert_eq!(row_sizes(8), vec![3, 3, 2]);
        assert_eq!(row_sizes(1), vec![1]);
    }

    #[test]
    fn device_kinds_by_name() {
        assert_eq!(device_kind("1 - Odyssey G61SD (AMD High Definition Audio Device)"), DevKind::Monitor);
        assert_eq!(device_kind("Headphones (Realtek(R) Audio)"), DevKind::Headphones);
        assert_eq!(device_kind("Speakers (Realtek(R) Audio)"), DevKind::Speaker);
    }

    #[test]
    fn duplicate_ssids_merge_and_the_connected_one_leads() {
        let out = merge(vec![n("Cafe", 40, false, false), n("Home", 70, false, true), n("Home", 72, true, false), n("", 99, false, false), n("Cafe", 55, false, false)]);
        assert_eq!(out, vec![n("Home", 72, true, true), n("Cafe", 55, false, false)]);
    }

    #[test]
    fn ddc_ranges_map_onto_percent() {
        assert_eq!(to_percent(0, 50, 100), 50);
        assert_eq!(to_percent(10, 110, 110), 100);
        assert_eq!(to_percent(5, 5, 5), 0);
        assert_eq!(from_percent(10, 110, 50), 60);
        assert_eq!(from_percent(0, 100, 250), 100);
        for p in [0, 1, 33, 50, 99, 100] {
            assert_eq!(to_percent(0, from_percent(0, 255, p), 255), p);
        }
    }

    #[test]
    fn night_light_blob_byte_18() {
        let mut d = vec![0u8; 30];
        assert!(!night_on(&d));
        d[18] = 0x15;
        assert!(night_on(&d));
        d[18] = 0x13;
        assert!(!night_on(&d));
        assert!(!night_on(&[0x15; 5]));
    }

    #[test]
    fn stale_reads_do_not_flip_toggles_back() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(500);
        assert!(toggles_fresh(Some(t0), None, 0));
        assert!(!toggles_fresh(Some(t1), None, 1), "a toggle is still running");
        assert!(!toggles_fresh(Some(t0), Some(t1), 0), "read started before the toggle's read");
        assert!(toggles_fresh(Some(t1), Some(t1), 0));
    }

    #[test]
    fn sweep_takes_the_side_through_the_given_angle() {
        use std::f32::consts::PI;
        let c = pos2(0.0, 0.0);
        // From 0 to PI through PI/2 (down in screen space) vs through -PI/2 (up).
        assert!(sweep(c, 1.0, 0.0, PI, PI / 2.0)[8].y > 0.9);
        assert!(sweep(c, 1.0, 0.0, PI, -PI / 2.0)[8].y < -0.9);
    }

    /// Live: prints this PC's toggle states (read-only).
    #[test]
    #[ignore]
    fn reads_live_toggles() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let t = read_status(false).toggles;
        println!("wifi {:?} bt {:?} hotspot {:?} airplane {:?} night {} saver {:?}", t.wifi, t.bt, t.hotspot, t.airplane, t.night, t.saver);
    }
}
