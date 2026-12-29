//! GPU wobble: the dragged window, captured live with Windows.Graphics.Capture, drawn by D3D11 as
//! a real deformed mesh (smooth curves, no strips) into a click-through DirectComposition overlay
//! over the virtual screen. `minanim::wobble` falls back to DWM thumbnail strips when any of this
//! cannot start. Local only: the capture never leaves the GPU.

use windows::core::{s, Interface, PCSTR};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{COLORREF, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_DRIVER_TYPE_HARDWARE};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::{DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Mesh cells across / down.
pub const GX: usize = 22;
pub const GY: usize = 16;

const SHADER: &str = r#"
cbuffer C : register(b0) { float2 screen; float opacity; float pad; };
struct VI { float2 pos : POSITION; float2 uv : TEXCOORD0; };
struct VO { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
VO vs(VI i) {
    VO o;
    o.pos = float4(i.pos.x / screen.x * 2.0 - 1.0, 1.0 - i.pos.y / screen.y * 2.0, 0.0, 1.0);
    o.uv = i.uv;
    return o;
}
Texture2D t : register(t0);
SamplerState sm : register(s0);
float4 ps(VO i) : SV_Target { return t.Sample(sm, i.uv) * opacity; }
"#;

pub struct Cloth {
    hwnd: HWND,
    ctx: ID3D11DeviceContext,
    dev: ID3D11Device,
    swap: IDXGISwapChain1,
    rtv: Option<ID3D11RenderTargetView>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    vb: ID3D11Buffer,
    ib: ID3D11Buffer,
    cb: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    blend: ID3D11BlendState,
    raster: ID3D11RasterizerState,
    _dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    pool: Option<Direct3D11CaptureFramePool>,
    session: Option<GraphicsCaptureSession>,
    /// The off-screen window that is captured and the DWM thumbnail of the dragged one in it.
    mirror: Option<(HWND, isize)>,
    origin: (i32, i32),
    px: (i32, i32),
    winrt_dev: IDirect3DDevice,
    pool_size: SizeInt32,
    /// The window's latest picture and the part of it holding content (0..1).
    tex: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
    pub uv_max: (f32, f32),
    size: (f32, f32),
    n_idx: u32,
}

unsafe extern "system" fn proc_(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, wp, lp) }
}

fn compile(entry: PCSTR, target: PCSTR) -> Option<Vec<u8>> {
    let mut blob: Option<ID3DBlob> = None;
    unsafe {
        D3DCompile(SHADER.as_ptr() as _, SHADER.len(), None, None, None, entry, target, 0, 0, &mut blob, None).ok()?;
        let b = blob?;
        Some(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec())
    }
}

/// The vertex and pixel shaders, compiled once (the compiler is slow to load and run: the first
/// drag would stutter).
fn shaders() -> Option<&'static (Vec<u8>, Vec<u8>)> {
    static S: std::sync::OnceLock<Option<(Vec<u8>, Vec<u8>)>> = std::sync::OnceLock::new();
    S.get_or_init(|| Some((compile(s!("vs"), s!("vs_4_0"))?, compile(s!("ps"), s!("ps_4_0"))?))).as_ref()
}

/// The renderer, kept between drags (making it costs a frame or three: the first drag stuttered).
struct Shared(Option<Cloth>);
// SAFETY: used by one drag at a time (taken out of the mutex for it); D3D11 devices are
// thread-safe and the immediate context is never shared between threads at once.
unsafe impl Send for Shared {}
static SHARED: std::sync::Mutex<Shared> = std::sync::Mutex::new(Shared(None));

fn virtual_screen() -> ((i32, i32), (i32, i32)) {
    unsafe {
        ((GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN)), (GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN)))
    }
}

/// Build the renderer ahead of the first drag, on this thread, which then keeps pumping messages
/// for good: the overlay window lives as long as the thread that made it.
pub fn host() {
    let _ = shaders();
    let (o, s) = virtual_screen();
    if let Some(c) = Cloth::new(o, s) {
        SHARED.lock().unwrap_or_else(|e| e.into_inner()).0 = Some(c);
    }
    unsafe {
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = DispatchMessageW(&m);
        }
    }
}

/// The renderer for one drag; given back (cleared, hidden) when dropped.
pub struct Lease(Option<Cloth>);

impl std::ops::Deref for Lease {
    type Target = Cloth;
    fn deref(&self) -> &Cloth {
        self.0.as_ref().unwrap()
    }
}

impl std::ops::DerefMut for Lease {
    fn deref_mut(&mut self) -> &mut Cloth {
        self.0.as_mut().unwrap()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            c.end();
            SHARED.lock().unwrap_or_else(|e| e.into_inner()).0 = Some(c);
        }
    }
}

/// The renderer, sized to the virtual screen, if it is ready and free.
pub fn lease() -> Option<Lease> {
    let mut c = SHARED.lock().unwrap_or_else(|e| e.into_inner()).0.take()?;
    // A lost GPU (driver update, reset) draws nothing while the window is hidden: dropped too.
    if unsafe { c.dev.GetDeviceRemovedReason() }.is_err() {
        return None;
    }
    let (o, s) = virtual_screen();
    // A renderer that cannot follow the screen is dropped (the strips take over).
    c.fit(o, s)?;
    Some(Lease(Some(c)))
}
impl Cloth {
    /// Overlay over the virtual screen (`origin`, `size`), hidden until `begin`.
    fn new(origin: (i32, i32), size: (i32, i32)) -> Option<Cloth> {
        unsafe {
            let (mut dev, mut ctx) = (None, None);
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx)).ok()?;
            let (dev, ctx): (ID3D11Device, ID3D11DeviceContext) = (dev?, ctx?);
            let dxgi: IDXGIDevice = dev.cast().ok()?;

            let winrt_dev: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi).ok()?.cast().ok()?;

            // Click-through top-most overlay drawn by DirectComposition with per-pixel alpha.
            let inst = GetModuleHandleW(None).ok()?;
            let class = windows::core::w!("LiqWinCloth");
            static REG: std::sync::Once = std::sync::Once::new();
            REG.call_once(|| {
                let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: inst.into(), lpszClassName: class, ..Default::default() };
                RegisterClassW(&wc);
            });
            let ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let hwnd = CreateWindowExW(ex, class, windows::core::w!(""), WS_POPUP, origin.0, origin.1, size.0, size.1, None, None, Some(inst.into()), None).ok()?;
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            let made = (|| -> Option<Cloth> {
                let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
                let desc = DXGI_SWAP_CHAIN_DESC1 {
                    Width: size.0 as u32,
                    Height: size.1 as u32,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                    AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                    ..Default::default()
                };
                let swap = factory.CreateSwapChainForComposition(&dev, &desc, None).ok()?;
                let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi).ok()?;
                let target = dcomp.CreateTargetForHwnd(hwnd, true).ok()?;
                let visual = dcomp.CreateVisual().ok()?;
                visual.SetContent(&swap).ok()?;
                target.SetRoot(&visual).ok()?;
                dcomp.Commit().ok()?;

                let back: ID3D11Texture2D = swap.GetBuffer(0).ok()?;
                let mut rtv = None;
                dev.CreateRenderTargetView(&back, None, Some(&mut rtv)).ok()?;

                let (vsb, psb) = shaders()?;
                let (mut vs, mut ps, mut layout) = (None, None, None);
                dev.CreateVertexShader(vsb, None, Some(&mut vs)).ok()?;
                dev.CreatePixelShader(psb, None, Some(&mut ps)).ok()?;
                let elems = [
                    D3D11_INPUT_ELEMENT_DESC { SemanticName: s!("POSITION"), Format: DXGI_FORMAT_R32G32_FLOAT, AlignedByteOffset: 0, InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA, ..Default::default() },
                    D3D11_INPUT_ELEMENT_DESC { SemanticName: s!("TEXCOORD"), Format: DXGI_FORMAT_R32G32_FLOAT, AlignedByteOffset: 8, InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA, ..Default::default() },
                ];
                dev.CreateInputLayout(&elems, vsb, Some(&mut layout)).ok()?;

                let n = (GX + 1) * (GY + 1);
                let mut vb = None;
                let vdesc = D3D11_BUFFER_DESC { ByteWidth: (n * 16) as u32, Usage: D3D11_USAGE_DYNAMIC, BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32, CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32, ..Default::default() };
                dev.CreateBuffer(&vdesc, None, Some(&mut vb)).ok()?;
                let mut idx: Vec<u32> = Vec::with_capacity(GX * GY * 6);
                for j in 0..GY {
                    for i in 0..GX {
                        let a = (j * (GX + 1) + i) as u32;
                        let (b, c, d) = (a + 1, a + (GX + 1) as u32, a + (GX + 2) as u32);
                        idx.extend_from_slice(&[a, b, c, b, d, c]);
                    }
                }
                let mut ib = None;
                let idesc = D3D11_BUFFER_DESC { ByteWidth: (idx.len() * 4) as u32, Usage: D3D11_USAGE_IMMUTABLE, BindFlags: D3D11_BIND_INDEX_BUFFER.0 as u32, ..Default::default() };
                let init = D3D11_SUBRESOURCE_DATA { pSysMem: idx.as_ptr() as _, ..Default::default() };
                dev.CreateBuffer(&idesc, Some(&init), Some(&mut ib)).ok()?;
                let mut cb = None;
                let cdesc = D3D11_BUFFER_DESC { ByteWidth: 16, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
                dev.CreateBuffer(&cdesc, None, Some(&mut cb)).ok()?;

                let mut sampler = None;
                let sd = D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                };
                dev.CreateSamplerState(&sd, Some(&mut sampler)).ok()?;
                // Premultiplied alpha over a cleared (transparent) target.
                let mut bd = D3D11_BLEND_DESC::default();
                bd.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: true.into(),
                    SrcBlend: D3D11_BLEND_ONE,
                    DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                    BlendOp: D3D11_BLEND_OP_ADD,
                    SrcBlendAlpha: D3D11_BLEND_ONE,
                    DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                    BlendOpAlpha: D3D11_BLEND_OP_ADD,
                    RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
                };
                let mut blend = None;
                dev.CreateBlendState(&bd, Some(&mut blend)).ok()?;
                // A cloth may fold over: draw both faces.
                let rd = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), ..Default::default() };
                let mut raster = None;
                dev.CreateRasterizerState(&rd, Some(&mut raster)).ok()?;

                Some(Cloth {
                    hwnd,
                    ctx: ctx.clone(),
                    dev: dev.clone(),
                    swap,
                    rtv,
                    vs: vs?,
                    ps: ps?,
                    layout: layout?,
                    vb: vb?,
                    ib: ib?,
                    cb: cb?,
                    sampler: sampler?,
                    blend: blend?,
                    raster: raster?,
                    _dcomp: dcomp,
                    _target: target,
                    _visual: visual,
                    pool: None,
                    session: None,
                    mirror: None,
                    winrt_dev: winrt_dev.clone(),
                    pool_size: SizeInt32::default(),
                    origin,
                    px: size,
                    tex: None,
                    uv_max: (1.0, 1.0),
                    size: (size.0 as f32, size.1 as f32),
                    n_idx: idx.len() as u32,
                })
            })();
            if made.is_none() {
                let _ = DestroyWindow(hwnd);
            }
            made
        }
    }

    /// Start capturing `src` and show the overlay. False when the window cannot be captured.
    /// Captured is not the window itself but its DWM thumbnail in an off-screen window: a
    /// thumbnail stays live and opaque while the dragged window is hidden (almost transparent).
    /// `frame` is the visible frame's (offset in the window, size).
    pub fn begin(&mut self, src: HWND, frame: ((i32, i32), (i32, i32))) -> bool {
        self.end_capture();
        self.tex = None;
        let Some(src) = self.make_mirror(src, frame) else { return false };
        let started = (|| -> Option<()> {
            let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().ok()?;
            let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(src).ok()? };
            let size = item.Size().ok()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&self.winrt_dev, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size).ok()?;
            let session = pool.CreateCaptureSession(&item).ok()?;
            let _ = session.SetIsBorderRequired(false);
            let _ = session.SetIsCursorCaptureEnabled(false);
            session.StartCapture().ok()?;
            self.pool_size = size;
            self.pool = Some(pool);
            self.session = Some(session);
            Some(())
        })();
        if started.is_none() {
            self.end_capture();
            return false;
        }
        unsafe {
            // Back on top of every top-most window: a fullscreen app (Chrome, a game) shown after
            // the overlay was made would otherwise cover the wobble.
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        true
    }

    fn make_mirror(&mut self, src: HWND, ((fx, fy), (w, h)): ((i32, i32), (i32, i32))) -> Option<HWND> {
        unsafe {
            let inst = GetModuleHandleW(None).ok()?;
            let ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let m = CreateWindowExW(ex, windows::core::w!("LiqWinCloth"), windows::core::w!(""), WS_POPUP, self.origin.0 - w - 200, self.origin.1, w, h, None, None, Some(inst.into()), None).ok()?;
            let Ok(thumb) = DwmRegisterThumbnail(m, src) else {
                let _ = DestroyWindow(m);
                return None;
            };
            self.mirror = Some((m, thumb));
            let size = DwmQueryThumbnailSourceSize(thumb).ok()?;
            // With the invisible resize borders in the thumbnail, they are pushed out of the mirror.
            let (l, t) = if size.cx > w { (-fx, -fy) } else { (0, 0) };
            let p = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: RECT { left: l, top: t, right: l + size.cx, bottom: t + size.cy },
                opacity: 255,
                fVisible: true.into(),
                fSourceClientAreaOnly: false.into(),
                ..Default::default()
            };
            DwmUpdateThumbnailProperties(thumb, &p).ok()?;
            let _ = ShowWindow(m, SW_SHOWNOACTIVATE);
            Some(m)
        }
    }

    /// On the thread that called `begin` (it owns the mirror window).
    fn end_capture(&mut self) {
        if let Some(s) = self.session.take() {
            let _ = s.Close();
        }
        if let Some((m, thumb)) = self.mirror.take() {
            unsafe {
                let _ = DwmUnregisterThumbnail(thumb);
                let _ = DestroyWindow(m);
            }
        }
        if let Some(p) = self.pool.take() {
            let _ = p.Close();
        }
    }

    /// Done with this drag: clear and hide the overlay, keep everything for the next one.
    pub fn end(&mut self) {
        self.end_capture();
        self.tex = None;
        unsafe {
            if let Some(rtv) = &self.rtv {
                self.ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
                self.ctx.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 0.0]);
                let _ = self.swap.Present(0, DXGI_PRESENT(0));
            }
            let _ = ShowWindowAsync(self.hwnd, SW_HIDE);
        }
    }

    /// Follow a change of the virtual screen (monitors added, resolution).
    fn fit(&mut self, origin: (i32, i32), size: (i32, i32)) -> Option<()> {
        if origin == self.origin && size == self.px {
            return Some(());
        }
        unsafe {
            // Every view of the back buffers must go before ResizeBuffers.
            self.rtv = None;
            self.ctx.ClearState();
            self.ctx.Flush();
            let mut rtv = None;
            self.swap.ResizeBuffers(2, size.0 as u32, size.1 as u32, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0)).ok()?;
            let back: ID3D11Texture2D = self.swap.GetBuffer(0).ok()?;
            self.dev.CreateRenderTargetView(&back, None, Some(&mut rtv)).ok()?;
            self.rtv = rtv;
            let _ = SetWindowPos(self.hwnd, None, origin.0, origin.1, size.0, size.1, SWP_NOACTIVATE | SWP_NOZORDER | SWP_ASYNCWINDOWPOS);
            self.origin = origin;
            self.px = size;
            self.size = (size.0 as f32, size.1 as f32);
        }
        Some(())
    }

    /// Take the newest captured frame, if one came. True when there is a picture to draw.
    pub fn poll(&mut self) -> bool {
        unsafe {
            let Some(pool) = self.pool.clone() else { return self.tex.is_some() };
            let mut newest = None;
            while let Ok(f) = pool.TryGetNextFrame() {
                newest = Some(f);
            }
            let Some(frame) = newest else { return self.tex.is_some() };
            let content = frame.ContentSize().unwrap_or(self.pool_size);
            let got = (|| -> Option<()> {
                let access: IDirect3DDxgiInterfaceAccess = frame.Surface().ok()?.cast().ok()?;
                let src: ID3D11Texture2D = access.GetInterface().ok()?;
                let mut d = D3D11_TEXTURE2D_DESC::default();
                src.GetDesc(&mut d);
                let same = self.tex.as_ref().is_some_and(|(t, _)| {
                    let mut e = D3D11_TEXTURE2D_DESC::default();
                    t.GetDesc(&mut e);
                    e.Width == d.Width && e.Height == d.Height
                });
                if !same {
                    let desc = D3D11_TEXTURE2D_DESC { MipLevels: 1, ArraySize: 1, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, CPUAccessFlags: 0, MiscFlags: 0, ..d };
                    let mut t = None;
                    self.dev.CreateTexture2D(&desc, None, Some(&mut t)).ok()?;
                    let t = t?;
                    let mut v = None;
                    self.dev.CreateShaderResourceView(&t, None, Some(&mut v)).ok()?;
                    self.tex = Some((t, v?));
                }
                let (t, _) = self.tex.as_ref()?;
                self.ctx.CopyResource(t, &src);
                self.uv_max = ((content.Width as f32 / d.Width as f32).min(1.0), (content.Height as f32 / d.Height as f32).min(1.0));
                Some(())
            })();
            let _ = frame.Close();
            // The window changed size: the pool follows.
            if content.Width > 0 && (content.Width != self.pool_size.Width || content.Height != self.pool_size.Height) {
                self.pool_size = content;
                let _ = pool.Recreate(&self.winrt_dev, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, content);
            }
            got.is_some() || self.tex.is_some()
        }
    }

    /// Draw the window on the mesh: `pos` are the (GX+1) x (GY+1) node places in overlay pixels,
    /// row by row from the top left.
    pub fn draw(&self, pos: &[(f32, f32)], opacity: f32) {
        let (Some((_, srv)), Some(rtv)) = (&self.tex, &self.rtv) else { return };
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            if self.ctx.Map(&self.vb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m)).is_err() {
                return;
            }
            let out = std::slice::from_raw_parts_mut(m.pData as *mut f32, pos.len() * 4);
            for (k, p) in pos.iter().enumerate() {
                let (i, j) = (k % (GX + 1), k / (GX + 1));
                out[k * 4] = p.0;
                out[k * 4 + 1] = p.1;
                out[k * 4 + 2] = i as f32 / GX as f32 * self.uv_max.0;
                out[k * 4 + 3] = j as f32 / GY as f32 * self.uv_max.1;
            }
            self.ctx.Unmap(&self.vb, 0);
            let cb = [self.size.0, self.size.1, opacity, 0.0];
            self.ctx.UpdateSubresource(&self.cb, 0, None, cb.as_ptr() as _, 0, 0);
            self.ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            self.ctx.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 0.0]);
            let vp = D3D11_VIEWPORT { Width: self.size.0, Height: self.size.1, MaxDepth: 1.0, ..Default::default() };
            self.ctx.RSSetViewports(Some(&[vp]));
            self.ctx.RSSetState(&self.raster);
            self.ctx.IASetInputLayout(&self.layout);
            self.ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let (stride, offset) = (16u32, 0u32);
            self.ctx.IASetVertexBuffers(0, 1, Some(&Some(self.vb.clone())), Some(&stride), Some(&offset));
            self.ctx.IASetIndexBuffer(&self.ib, DXGI_FORMAT_R32_UINT, 0);
            self.ctx.VSSetShader(&self.vs, None);
            self.ctx.VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            self.ctx.PSSetShader(&self.ps, None);
            self.ctx.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            self.ctx.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
            self.ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.ctx.OMSetBlendState(&self.blend, None, 0xffff_ffff);
            self.ctx.DrawIndexed(self.n_idx, 0, 0);
            // Vsync paces the animation.
            let _ = self.swap.Present(1, DXGI_PRESENT(0));
        }
    }
}

impl Drop for Cloth {
    fn drop(&mut self) {
        self.end_capture();
        unsafe {
            // Dropped on a drag's thread: only the host thread that made the window may destroy it.
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Rest places of the mesh nodes over the rectangle (left, top, w, h), row by row.
pub fn grid(left: f32, top: f32, w: f32, h: f32) -> Vec<(f32, f32)> {
    let mut v = Vec::with_capacity((GX + 1) * (GY + 1));
    for j in 0..=GY {
        for i in 0..=GX {
            v.push((left + w * i as f32 / GX as f32, top + h * j as f32 / GY as f32));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::*;

    fn pixel(c: &Cloth) -> [u8; 4] {
        unsafe {
            let (t, _) = c.tex.as_ref().unwrap();
            let mut d = D3D11_TEXTURE2D_DESC::default();
            t.GetDesc(&mut d);
            let sd = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..d };
            let mut s = None;
            c.dev.CreateTexture2D(&sd, None, Some(&mut s)).unwrap();
            let s = s.unwrap();
            c.ctx.CopyResource(&s, t);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            c.ctx.Map(&s, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
            let p = (m.pData as *const u8).add((d.Height / 2 * m.RowPitch + d.Width / 2 * 4) as usize);
            let v = [*p, *p.add(1), *p.add(2), *p.add(3)];
            c.ctx.Unmap(&s, 0);
            println!("tex {}x{} {v:?}", d.Width, d.Height);
            v
        }
    }

    /// Needs a desktop. A window hidden by alpha 1 stays visible, live, on the cloth, and its
    /// frame fills the picture (no invisible resize borders).
    #[test]
    #[ignore]
    fn a_hidden_window_stays_live() {
        unsafe {
            let (o, s) = virtual_screen();
            let mut c = Cloth::new(o, s).unwrap();
            for style in [WS_POPUP, WS_OVERLAPPEDWINDOW] {
                let src = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, windows::core::w!("STATIC"), windows::core::w!(""), style | WS_VISIBLE, 200, 200, 400, 300, None, None, None, None).unwrap();
                SetLayeredWindowAttributes(src, COLORREF(0), 1, LWA_ALPHA).unwrap();
                let (mut r, mut f) = (RECT::default(), RECT::default());
                GetWindowRect(src, &mut r).unwrap();
                DwmGetWindowAttribute(src, DWMWA_EXTENDED_FRAME_BOUNDS, &mut f as *mut _ as _, 16).unwrap();
                assert!(c.begin(src, ((f.left - r.left, f.top - r.top), (f.right - f.left, f.bottom - f.top))));
                println!("window {r:?} frame {f:?} thumb {:?}", DwmQueryThumbnailSourceSize(c.mirror.unwrap().1));
                for (col, want) in [(0x0000ffu32, [0, 0, 255, 255]), (0x00ff00, [0, 255, 0, 255]), (0xff0000, [255, 0, 0, 255])] {
                    let dc = GetDC(Some(src));
                    let b = CreateSolidBrush(COLORREF(col));
                    FillRect(dc, &RECT { left: 0, top: 0, right: 400, bottom: 300 }, b);
                    let _ = DeleteObject(b.into());
                    ReleaseDC(Some(src), dc);
                    let _ = GdiFlush();
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    assert!(c.poll());
                    assert_eq!(pixel(&c), want);
                }
                c.end_capture();
                let _ = DestroyWindow(src);
            }
        }
    }
}
