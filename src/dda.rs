//! DXGI Desktop Duplication: the composed desktop as a GPU texture, delivered by the compositor
//! only when it changes and at up to the display's refresh rate, with the rects that changed.
//! Replaces GDI BitBlt for liquid glass: no screen-DC readback stalls, no 4 fps cap, and glass
//! windows are left out with `WCA_EXCLUDED_FROM_DDA` (they still show in screenshots).
//!
//! ponytail: the default D3D11 adapter only; outputs on another GPU (hybrid laptops) are not
//! duplicated and the caller falls back to GDI. Rotated outputs are read unrotated.

use std::time::{Duration, Instant};

use windows::core::{s, Interface};
use windows::Win32::Foundation::{E_ACCESSDENIED, HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

struct Output {
    rect: RECT,
    dup: Option<IDXGIOutputDuplication>,
    out: IDXGIOutput1,
    /// Last full desktop image of this output (frames are released right after copying).
    copy: Option<ID3D11Texture2D>,
    /// `sdr_white`, read again every few seconds (the user can move that slider any time).
    white: f32,
    /// Rotated: the image is unrotated, so its dirty rects are not copied box by box.
    rotated: bool,
}

/// One window's GPU region with 3 mips (full, half, quarter), its two readback buffers, and the
/// rect of a read queued on them.
struct Region {
    format: DXGI_FORMAT,
    white: f32,
    key: isize,
    pending: Option<RECT>,
    w: u32,
    h: u32,
    tex: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    half: ID3D11Texture2D,
    quarter: ID3D11Texture2D,
}

pub struct Dup {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    outputs: Vec<Output>,
    regions: Vec<Region>,
    meta: Vec<u8>,
    /// Its `IsCurrent` turns false when monitors are plugged or unplugged.
    factory: IDXGIFactory1,
    /// Last `reopen` check (None: never).
    checked: Option<Instant>,
    /// The outputs changed since `new`: the caller builds a new `Dup`.
    stale: bool,
    /// `half_to_srgb` of the white last used.
    lut: (f32, Vec<u8>),
    white_at: Instant,
}

/// A region read back, box-filtered by the GPU (mips) to half resolution (the clear rim) and a
/// quarter (the frost), both BGRA.
pub struct Read {
    pub half: Vec<u8>,
    pub hw: u32,
    pub hh: u32,
    pub quarter: Vec<u8>,
    pub qw: u32,
    pub qh: u32,
}

fn tex_desc(w: u32, h: u32, mips: u32, usage: D3D11_USAGE, bind: u32, cpu: u32, misc: u32, format: DXGI_FORMAT) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: mips,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: misc,
    }
}

/// Duplicate an output in linear FP16 where Windows can: on a monitor in HDR mode the 8-bit image
/// comes out tone mapped, so the glass showed other colours than the desktop beside it. `DuplicateOutput1` needs a per-monitor-v2 thread.
unsafe fn duplicate(out: &IDXGIOutput1, device: &ID3D11Device) -> windows::core::Result<IDXGIOutputDuplication> {
    use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    if let Ok(o) = out.cast::<IDXGIOutput5>() {
        let before = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let dup = o.DuplicateOutput1(device, 0, &[DXGI_FORMAT_R16G16B16A16_FLOAT]);
        SetThreadDpiAwarenessContext(before);
        if dup.is_ok() {
            return dup;
        }
    }
    out.DuplicateOutput(device)
}

impl Dup {
    pub fn new() -> Option<Dup> {
        unsafe {
            let (mut device, mut ctx) = (None, None);
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut ctx)).ok()?;
            let (device, ctx) = (device?, ctx?);
            let adapter = device.cast::<IDXGIDevice>().ok()?.GetAdapter().ok()?;
            let factory = adapter.GetParent::<IDXGIFactory1>().ok()?;
            let mut outputs = Vec::new();
            let mut i = 0;
            while let Ok(o) = adapter.EnumOutputs(i) {
                i += 1;
                let Ok(desc) = o.GetDesc() else { continue };
                let rotated = desc.Rotation != DXGI_MODE_ROTATION_IDENTITY && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED;
                if let Ok(out) = o.cast::<IDXGIOutput1>() {
                    outputs.push(Output { rect: desc.DesktopCoordinates, dup: None, out, copy: None, white: sdr_white(&desc.DeviceName), rotated });
                }
            }
            let mut d = Dup { device, ctx, outputs, regions: Vec::new(), meta: Vec::new(), factory, checked: None, stale: false, lut: (0.0, Vec::new()), white_at: Instant::now() };
            // Denied: the secure desktop (lock screen after resume, UAC) is up; `next` retries
            // until it goes instead of the caller giving up on duplication for good.
            let denied = d.reopen();
            (denied || d.outputs.iter().any(|o| o.dup.is_some())).then_some(d)
        }
    }

    /// (Re)create lost duplications (mode change, secure desktop, fullscreen exclusive app), at most
    /// every 250 ms: on the lock screen or UAC prompt `DuplicateOutput` fails for as long as it lasts.
    /// Marks the `Dup` stale when monitors were plugged or a lost output's place on the desktop
    /// changed (resolution, arrangement, unplugged): its rects are read only once, in `new`.
    /// True when an output was refused with E_ACCESSDENIED (secure desktop).
    fn reopen(&mut self) -> bool {
        if self.checked.is_some_and(|t| t.elapsed() < Duration::from_millis(250)) {
            return false;
        }
        self.checked = Some(Instant::now());
        self.stale |= unsafe { !self.factory.IsCurrent().as_bool() };
        // Driver update / TDR: DuplicateOutput fails with DEVICE_REMOVED forever on this device.
        self.stale |= unsafe { self.device.GetDeviceRemovedReason() }.is_err();
        let mut denied = false;
        for o in &mut self.outputs {
            if o.dup.is_none() {
                match unsafe { o.out.GetDesc() } {
                    Ok(d) if d.AttachedToDesktop.as_bool() && d.DesktopCoordinates == o.rect => {}
                    _ => self.stale = true,
                }
                o.dup = match unsafe { duplicate(&o.out, &self.device) } {
                    Ok(d) => Some(d),
                    Err(e) => {
                        denied |= e.code() == E_ACCESSDENIED;
                        None
                    }
                };
            }
        }
        denied
    }

    /// The outputs changed (monitor plugged, mode or arrangement): build a new `Dup`.
    pub fn stale(&self) -> bool {
        self.stale
    }

    /// Wait up to `timeout_ms` for the first duplicated output to change, poll the others. Returns
    /// the screen rects that changed (dirty and moved), whole outputs when Windows gives no detail.
    /// Waits the timeout even when no output could block (all lost: lock screen, UAC), so the
    /// caller's loop never spins.
    pub fn next(&mut self, timeout_ms: u32) -> Vec<RECT> {
        self.reopen();
        if self.white_at.elapsed() > Duration::from_secs(5) {
            self.white_at = Instant::now();
            for o in &mut self.outputs {
                if let Ok(d) = unsafe { o.out.GetDesc() } {
                    o.white = sdr_white(&d.DeviceName);
                }
            }
        }
        let wait = self.outputs.iter().position(|o| o.dup.is_some());
        let mut waited = false;
        let mut dirty = Vec::new();
        for (i, o) in self.outputs.iter_mut().enumerate() {
            let Some(dup) = &o.dup else { continue };
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res = None;
            let first = wait == Some(i);
            match unsafe { dup.AcquireNextFrame(if first { timeout_ms } else { 0 }, &mut info, &mut res) } {
                Ok(()) => waited |= first,
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    waited |= first;
                    continue;
                }
                Err(_) => {
                    // Access lost: duplicate again on the next call.
                    o.dup = None;
                    o.copy = None;
                    continue;
                }
            }
            // LastPresentTime 0: only the mouse moved.
            if info.LastPresentTime != 0 {
                if let Some(tex) = res.and_then(|r| r.cast::<ID3D11Texture2D>().ok()) {
                    unsafe {
                        let fresh = o.copy.is_none();
                        if fresh {
                            let mut desc = D3D11_TEXTURE2D_DESC::default();
                            tex.GetDesc(&mut desc);
                            (desc.Usage, desc.BindFlags, desc.CPUAccessFlags, desc.MiscFlags) = (D3D11_USAGE_DEFAULT, 0, 0, 0);
                            let mut t = None;
                            let _ = self.device.CreateTexture2D(&desc, None, Some(&mut t));
                            o.copy = t;
                        }
                        if let Some(c) = &o.copy {
                            let n = dirty.len();
                            let ok = !fresh && rects(dup, info.TotalMetadataBufferSize, &mut self.meta, &mut dirty);
                            if ok && !o.rotated {
                                // Only the boxes that changed (a whole 4K output is 33 MB per frame).
                                // Move destinations are in the list and a move's uncovered source
                                // comes as a dirty rect; the new frame already holds the final
                                // pixels of both, so the copy stays a complete image.
                                let (w, h) = (o.rect.right - o.rect.left, o.rect.bottom - o.rect.top);
                                for r in &dirty[n..] {
                                    if let Some(b) = clip_box(r, w, h) {
                                        self.ctx.CopySubresourceRegion(c, 0, b.left, b.top, 0, &tex, 0, Some(&b));
                                    }
                                }
                            } else {
                                self.ctx.CopyResource(c, &tex);
                            }
                            if ok {
                                for r in &mut dirty[n..] {
                                    *r = RECT { left: r.left + o.rect.left, top: r.top + o.rect.top, right: r.right + o.rect.left, bottom: r.bottom + o.rect.top };
                                }
                            } else {
                                dirty.truncate(n);
                                dirty.push(o.rect);
                            }
                        }
                    }
                } else {
                    // Missed frame: the copy is behind; start over with a full one.
                    o.copy = None;
                }
            }
            let _ = unsafe { dup.ReleaseFrame() };
        }
        if !waited {
            std::thread::sleep(Duration::from_millis(timeout_ms as u64));
        }
        dirty
    }

    /// The output holding the centre of `win` (screen px), as its desktop rect.
    pub fn output_rect(&self, win: &RECT) -> Option<RECT> {
        let (cx, cy) = ((win.left + win.right) / 2, (win.top + win.bottom) / 2);
        self.outputs.iter().find(|o| o.copy.is_some() && cx >= o.rect.left && cx < o.rect.right && cy >= o.rect.top && cy < o.rect.bottom).map(|o| o.rect)
    }

    /// Queue a read of `cap` (screen px, inside one output) for window `key`, at half (the clear
    /// rim: a quarter of the bytes of full resolution) and quarter resolution. The GPU does the
    /// copy and mips; `collect` picks the result up later without stalling on it. False when a
    /// read of this window is still queued, or the rect is not on a duplicated output.
    pub fn submit(&mut self, key: isize, cap: &RECT) -> bool {
        let Some(o) = self.outputs.iter().find(|o| cap.left >= o.rect.left && cap.right <= o.rect.right && cap.top >= o.rect.top && cap.bottom <= o.rect.bottom) else { return false };
        let Some(src) = &o.copy else { return false };
        let (w, h) = ((cap.right - cap.left) as u32, (cap.bottom - cap.top) as u32);
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src.GetDesc(&mut desc) };
        let format = desc.Format;
        let i = match self.regions.iter().position(|r| r.key == key) {
            Some(i) if self.regions[i].pending.is_some() => return false,
            Some(i) if (self.regions[i].w, self.regions[i].h, self.regions[i].format) == (w, h, format) => i,
            found => {
                if let Some(i) = found {
                    self.regions.remove(i);
                }
                let Some(r) = (unsafe { Region::new(&self.device, key, w, h, format) }) else { return false };
                self.regions.push(r);
                self.regions.len() - 1
            }
        };
        let r = &mut self.regions[i];
        r.white = o.white;
        let b = D3D11_BOX { left: (cap.left - o.rect.left) as u32, top: (cap.top - o.rect.top) as u32, front: 0, right: (cap.right - o.rect.left) as u32, bottom: (cap.bottom - o.rect.top) as u32, back: 1 };
        unsafe {
            self.ctx.CopySubresourceRegion(&r.tex, 0, 0, 0, 0, src, 0, Some(&b));
            self.ctx.GenerateMips(&r.srv);
            self.ctx.CopySubresourceRegion(&r.half, 0, 0, 0, 0, &r.tex, 1, None);
            self.ctx.CopySubresourceRegion(&r.quarter, 0, 0, 0, 0, &r.tex, 2, None);
            self.ctx.Flush();
        }
        r.pending = Some(*cap);
        true
    }

    /// The queued read of window `key` once the GPU has finished it (never waits), with its rect.
    pub fn collect(&mut self, key: isize) -> Option<(RECT, Read)> {
        let r = self.regions.iter_mut().find(|r| r.key == key)?;
        let cap = r.pending?;
        let (hw, hh, qw, qh) = ((r.w >> 1).max(1), (r.h >> 1).max(1), (r.w >> 2).max(1), (r.h >> 2).max(1));
        if r.format == DXGI_FORMAT_R16G16B16A16_FLOAT && self.lut.0 != r.white {
            self.lut = (r.white, half_to_srgb(r.white));
        }
        let lut = (r.format == DXGI_FORMAT_R16G16B16A16_FLOAT).then_some(&self.lut.1[..]);
        unsafe {
            // The quarter is copied last: once it is ready, so is the half.
            let quarter = map(&self.ctx, &r.quarter, qw, qh, lut)?;
            let half = map(&self.ctx, &r.half, hw, hh, lut)?;
            r.pending = None;
            Some((cap, Read { half, hw, hh, quarter, qw, qh }))
        }
    }

    /// Free the regions of windows no longer backed with glass.
    pub fn retain(&mut self, keys: &[isize]) {
        self.regions.retain(|r| keys.contains(&r.key));
    }
}

impl Region {
    unsafe fn new(device: &ID3D11Device, key: isize, w: u32, h: u32, format: DXGI_FORMAT) -> Option<Region> {
        let mk = |d: D3D11_TEXTURE2D_DESC| {
            let mut t = None;
            device.CreateTexture2D(&d, None, Some(&mut t)).ok().and(t)
        };
        let bind = (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32;
        let tex = mk(tex_desc(w, h, 3, D3D11_USAGE_DEFAULT, bind, 0, D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32, format))?;
        let read = D3D11_CPU_ACCESS_READ.0 as u32;
        let half = mk(tex_desc((w >> 1).max(1), (h >> 1).max(1), 1, D3D11_USAGE_STAGING, 0, read, 0, format))?;
        let quarter = mk(tex_desc((w >> 2).max(1), (h >> 2).max(1), 1, D3D11_USAGE_STAGING, 0, read, 0, format))?;
        let mut srv = None;
        device.CreateShaderResourceView(&tex, None, Some(&mut srv)).ok()?;
        Some(Region { key, w, h, format, white: 1.0, tex, srv: srv?, half, quarter, pending: None })
    }
}

/// Dirty and moved rects of the acquired frame, in output px. False when unavailable.
unsafe fn rects(dup: &IDXGIOutputDuplication, size: u32, meta: &mut Vec<u8>, out: &mut Vec<RECT>) -> bool {
    if size == 0 {
        return false;
    }
    meta.resize(size as usize + 16, 0);
    let ptr = meta.as_mut_ptr();
    let mut used = 0u32;
    // Moved rects: their destination changed.
    if dup.GetFrameMoveRects(size, ptr as *mut DXGI_OUTDUPL_MOVE_RECT, &mut used).is_err() {
        return false;
    }
    let moves = std::slice::from_raw_parts(ptr as *const DXGI_OUTDUPL_MOVE_RECT, used as usize / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>());
    let mut list: Vec<RECT> = moves.iter().map(|m| m.DestinationRect).collect();
    if dup.GetFrameDirtyRects(size, ptr as *mut RECT, &mut used).is_err() {
        return false;
    }
    list.extend_from_slice(std::slice::from_raw_parts(ptr as *const RECT, used as usize / std::mem::size_of::<RECT>()));
    out.extend(list);
    true
}

/// `r` (output px) clipped to a `w` x `h` output as a copy box; None when nothing is left.
fn clip_box(r: &RECT, w: i32, h: i32) -> Option<D3D11_BOX> {
    let (l, t, rr, b) = (r.left.max(0), r.top.max(0), r.right.min(w), r.bottom.min(h));
    (l < rr && t < b).then_some(D3D11_BOX { left: l as u32, top: t as u32, front: 0, right: rr as u32, bottom: b as u32, back: 1 })
}

/// Copy a mapped staging texture's rows into a packed BGRA buffer; None while the GPU is still
/// writing it (never waits).
unsafe fn map(ctx: &ID3D11DeviceContext, t: &ID3D11Texture2D, w: u32, h: u32, lut: Option<&[u8]>) -> Option<Vec<u8>> {
    let mut m = D3D11_MAPPED_SUBRESOURCE::default();
    ctx.Map(t, 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut m)).ok()?;
    let mut buf = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        let src = (m.pData as *const u8).add(y * m.RowPitch as usize);
        if let Some(lut) = lut {
            for p in std::slice::from_raw_parts(src as *const [u16; 4], w as usize) {
                buf.extend_from_slice(&[lut[p[2] as usize], lut[p[1] as usize], lut[p[0] as usize], 255]);
            }
        } else {
            buf.extend_from_slice(std::slice::from_raw_parts(src, (w * 4) as usize));
        }
    }
    ctx.Unmap(t, 0);
    Some(buf)
}

/// For every linear half float (its 16 bits): the sRGB byte, `white` being the desktop's white.
fn half_to_srgb(white: f32) -> Vec<u8> {
        (0..=u16::MAX)
            .map(|h| {
                let (e, m) = ((h >> 10 & 31) as i32, (h & 1023) as f32 / 1024.0);
                let v = match (h >> 15, e) {
                    (1, _) => 0.0,
                    (_, 0) => m * 2f32.powi(-14),
                    _ => (1.0 + m) * 2f32.powi(e - 15),
                }
                .min(white)
                    / white;
                let s = if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
                (s * 255.0).round() as u8
            })
 .collect()
}

/// Desktop white of the monitor with GDI name `device`, in FP16 units: 1 unless it is in HDR mode.
fn sdr_white(device: &[u16; 32]) -> f32 {
    use windows::Win32::Devices::Display::*;
    unsafe {
        let (mut np, mut nm) = (0, 0);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() {
            return 1.0;
        }
        let (mut paths, mut modes) = (vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize], vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize]);
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).is_err() {
            return 1.0;
        }
        for p in &paths[..np as usize] {
            let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            name.header = DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, size: std::mem::size_of_val(&name) as u32, adapterId: p.sourceInfo.adapterId, id: p.sourceInfo.id };
            if DisplayConfigGetDeviceInfo(&mut name.header) != 0 || &name.viewGdiDeviceName != device {
                continue;
            }
            let mut level = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
            level.header = DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, size: std::mem::size_of_val(&level) as u32, adapterId: p.targetInfo.adapterId, id: p.targetInfo.id };
            if DisplayConfigGetDeviceInfo(&mut level.header) == 0 && level.SDRWhiteLevel > 0 {
                return level.SDRWhiteLevel as f32 / 1000.0;
            }
        }
    }
    1.0
}

/// True when the two rects overlap.
pub fn overlap(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// Leave `hwnd` out of Desktop Duplication only (`WCA_EXCLUDED_FROM_DDA`, Windows 10 1709+): its
/// glass never sees itself, yet it still shows in screenshots and GDI / WGC captures.
pub fn exclude(hwnd: HWND) -> bool {
    #[repr(C)]
    struct Data {
        attrib: u32,
        data: *mut core::ffi::c_void,
        size: usize,
    }
    type SetWca = unsafe extern "system" fn(HWND, *mut Data) -> i32;
    unsafe {
        let Ok(user32) = GetModuleHandleW(windows::core::w!("user32.dll")) else { return false };
        let Some(f) = GetProcAddress(user32, s!("SetWindowCompositionAttribute")) else { return false };
        let f: SetWca = std::mem::transmute(f);
        let mut on: i32 = 1;
        let mut d = Data { attrib: 24, data: &mut on as *mut i32 as _, size: 4 };
        f(hwnd, &mut d) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_half_floats_become_srgb_bytes() {
        let lut = half_to_srgb(1.0);
        assert_eq!((lut[0], lut[0x3C00], lut[0x7BFF], lut[0x8001], lut[0x3800]), (0, 255, 255, 0, 188)); // 0, 1, max, <0, 0.5
        assert_eq!(half_to_srgb(2.0)[0x3C00], 188); // HDR mode: white is brighter than 1
    }

    #[test]
    fn rects_overlap_only_when_sharing_area() {
        let r = |l, t, rr, b| RECT { left: l, top: t, right: rr, bottom: b };
        assert!(overlap(&r(0, 0, 10, 10), &r(5, 5, 20, 20)));
        assert!(!overlap(&r(0, 0, 10, 10), &r(10, 0, 20, 10))); // touching edge
        assert!(!overlap(&r(0, 0, 10, 10), &r(0, 20, 10, 30)));
    }

    #[test]
    fn dirty_rects_clip_to_the_output() {
        let r = |l, t, rr, b| RECT { left: l, top: t, right: rr, bottom: b };
        let b = clip_box(&r(-5, 10, 50, 200), 40, 100).unwrap();
        assert_eq!((b.left, b.top, b.right, b.bottom, b.front, b.back), (0, 10, 40, 100, 0, 1));
        assert!(clip_box(&r(40, 0, 60, 10), 40, 100).is_none());
        assert!(clip_box(&r(5, 5, 5, 10), 40, 100).is_none());
    }

    /// Writes what duplication gives for `LGW_RECT` (l,t,r,b) at half size, BGRA, to `LGW_OUT`.
    #[test]
    #[ignore]
    fn dump_capture() {
        let v: Vec<i32> = std::env::var("LGW_RECT").unwrap().split(',').map(|n| n.parse().unwrap()).collect();
        let cap = RECT { left: v[0], top: v[1], right: v[2], bottom: v[3] };
        let mut d = Dup::new().unwrap();
        for _ in 0..100 {
            d.next(50);
            d.submit(1, &cap);
            std::thread::sleep(Duration::from_millis(20));
            if let Some((_, r)) = d.collect(1) {
                println!("{} {}", r.hw, r.hh);
                std::fs::write(std::env::var("LGW_OUT").unwrap(), r.half).unwrap();
                return;
            }
        }
        panic!("no frame");
    }
}
