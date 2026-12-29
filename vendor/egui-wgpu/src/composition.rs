//! LiqWin's one change to egui-wgpu 0.32.3: a transparent root window is presented through
//! DirectComposition. A DX12 swapchain made for an HWND is always opaque; one made for a
//! composition visual keeps its per-pixel alpha, so the dock's edge needs no window region.
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionTarget, IDCompositionVisual2,
};
use windows::core::Interface as _;

/// The root window is presented with per-pixel alpha.
pub static ACTIVE: AtomicBool = AtomicBool::new(false);

pub struct Composition {
    device: IDCompositionDesktopDevice,
    _target: IDCompositionTarget,
    visual: IDCompositionVisual2,
}

impl Composition {
    pub fn new(hwnd: isize) -> windows::core::Result<Self> {
        unsafe {
            let device: IDCompositionDesktopDevice = DCompositionCreateDevice2(None)?;
            let target = device.CreateTargetForHwnd(HWND(hwnd as _), false)?;
            let visual = device.CreateVisual()?;
            target.SetRoot(&visual)?;
            Ok(Self { device, _target: target, visual })
        }
    }

    pub fn surface(&self, instance: &wgpu::Instance) -> Result<wgpu::Surface<'static>, wgpu::CreateSurfaceError> {
        // wgpu takes its own reference to the visual.
        unsafe { instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CompositionVisual(self.visual.as_raw())) }
    }

    /// wgpu hangs a new swapchain on the visual when it configures; it shows once committed.
    pub fn commit(&self) {
        let ok = unsafe { self.device.Commit() }.is_ok();
        ACTIVE.store(ok, Ordering::Relaxed);
    }
}
