//! Audio output devices: the active render endpoints, and switching the default one for every
//! role through the shell's `IPolicyConfig` (the interface the Sound control panel uses).
//!
//! Portions adapted from WinGlass (https://github.com/Ayoub-Yone/WinGlass), Copyright (c) 2026 Ayoub-Yone, MIT License — see LICENSE-WinGlass.
//!
//! Call from worker threads (`tray::spawn` initialises COM).

use std::ffi::c_void;

use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    eCommunications, eConsole, eMultimedia, eRender, ERole, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};

/// PKEY_Device_FriendlyName ("Speakers (Realtek(R) Audio)").
const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// The current default output (console role).
    pub default: bool,
}

fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn id_of(d: &IMMDevice) -> String {
    unsafe { d.GetId().map(take_pwstr).unwrap_or_default() }
}

fn name_of(d: &IMMDevice) -> String {
    unsafe { d.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&FRIENDLY_NAME)).map(|v| v.to_string()).unwrap_or_default() }
}

/// Active output devices in Windows' order, the default flagged.
pub fn list() -> Vec<Device> {
    let mut out = Vec::new();
    unsafe {
        let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return out };
        let default = en.GetDefaultAudioEndpoint(eRender, eConsole).map(|d| id_of(&d)).unwrap_or_default();
        let Ok(all) = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else { return out };
        for i in 0..all.GetCount().unwrap_or(0) {
            let Ok(d) = all.Item(i) else { continue };
            let id = id_of(&d);
            if id.is_empty() {
                continue;
            }
            let name = name_of(&d);
            out.push(Device { default: id == default, name: if name.is_empty() { id.clone() } else { name }, id });
        }
    }
    out
}

/// CLSID_PolicyConfigClient.
const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
/// IID_IPolicyConfig (undocumented; the Sound control panel's own interface).
const IID_POLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);

/// IPolicyConfig's vtable up to SetDefaultEndpoint (written out by hand: the `interface` macro
/// needs the separate `windows-core` crate).
#[repr(C)]
struct PolicyConfigVtbl {
    base: IUnknown_Vtbl,
    /// GetMixFormat .. SetPropertyValue.
    _before: [usize; 10],
    set_default_endpoint: unsafe extern "system" fn(this: *mut c_void, device: PCWSTR, role: ERole) -> HRESULT,
}

/// Make `id` the default output for console, multimedia and communications.
pub fn set_default(id: &str) -> windows::core::Result<()> {
    let wid = crate::wide(id);
    unsafe {
        let unknown: IUnknown = CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)?;
        let mut raw: *mut c_void = std::ptr::null_mut();
        unknown.query(&IID_POLICY_CONFIG, &mut raw).ok()?;
        let _release = IUnknown::from_raw(raw);
        let vtbl = &**(raw as *const *const PolicyConfigVtbl);
        for role in [eConsole, eMultimedia, eCommunications] {
            (vtbl.set_default_endpoint)(raw, PCWSTR(wid.as_ptr()), role).ok()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Live: lists this PC's outputs (read-only; never switches the default).
    #[test]
    #[ignore]
    fn lists_live_outputs() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let all = super::list();
        println!("{all:#?}");
        assert!(all.iter().filter(|d| d.default).count() <= 1);
    }
}
