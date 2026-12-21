use super::scaler::Scaler;
use super::window::{self, Source};
use crate::color::bgra_to_nv12;
use crate::geometry::{Rect, client_crop, fit_size};
use crate::hub::{FrameSlot, Hub, Nv12Frame};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{IInspectable, Interface, Result};

const PIXEL_FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const BUFFERS: i32 = 2;

struct FrameState {
    source: Source,
    device: IDirect3DDevice,
    d3d: ID3D11Device,
    context: ID3D11DeviceContext,
    pool_size: SizeInt32,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    scaler: ScalerState,
    thread_ready: bool,
    slot: Arc<FrameSlot>,
    hub: Arc<Hub>,
    frames: Arc<AtomicU64>,
}

enum ScalerState {
    Untried,
    Ready(Scaler),
    Unavailable,
}

// SAFETY: only used from the capture callback, serialized by the mutex.
unsafe impl Send for FrameState {}

pub struct Capture {
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    frame_token: i64,
    closed_token: i64,
    frames: Arc<AtomicU64>,
}

// SAFETY: WinRT capture objects are agile.
unsafe impl Send for Capture {}

fn create_device_with(
    flags: D3D11_CREATE_DEVICE_FLAG,
) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    Ok((
        device.expect("D3D11 device"),
        context.expect("D3D11 context"),
    ))
}

fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    create_device_with(D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT)
        .or_else(|error| {
            log::warn!("no video-capable D3D11 device, scaling stays on the CPU: {error}");
            create_device_with(D3D11_CREATE_DEVICE_BGRA_SUPPORT)
        })
}

impl Capture {
    pub fn start(
        source: Source,
        slot: Arc<FrameSlot>,
        hub: Arc<Hub>,
        on_closed: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        let (d3d, context) = create_device()?;
        let dxgi: IDXGIDevice = d3d.cast()?;
        let device: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;

        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = match source {
            Source::Window(raw) | Source::Scaled { scaling: raw, .. } => unsafe {
                interop.CreateForWindow(window::hwnd(raw))?
            },
            Source::Monitor(raw) => unsafe { interop.CreateForMonitor(window::monitor(raw))? },
        };
        let size = item.Size()?;
        let pool =
            Direct3D11CaptureFramePool::CreateFreeThreaded(&device, PIXEL_FORMAT, BUFFERS, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        if let Err(error) = session.SetIsCursorCaptureEnabled(false) {
            log::debug!("cannot hide the cursor in capture: {error}");
        }
        if let Err(error) = session.SetIsBorderRequired(false) {
            log::debug!("cannot hide the capture border: {error}");
        }

        let frames = Arc::new(AtomicU64::new(0));
        let state = Arc::new(Mutex::new(FrameState {
            source,
            device,
            d3d,
            context,
            pool_size: size,
            staging: None,
            scaler: ScalerState::Untried,
            thread_ready: false,
            slot,
            hub,
            frames: frames.clone(),
        }));
        let frame_token = pool.FrameArrived(&TypedEventHandler::<
            Direct3D11CaptureFramePool,
            IInspectable,
        >::new(move |pool, _| {
            let pool = pool.ok()?;
            let frame = pool.TryGetNextFrame()?;
            let mut state = state.lock().unwrap_or_else(|poison| poison.into_inner());
            if let Err(error) = state.on_frame(pool, &frame) {
                log::debug!("dropped a frame: {error}");
            }
            let _ = frame.Close();
            Ok(())
        }))?;
        let closed_token = item.Closed(
            &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                on_closed();
                Ok(())
            }),
        )?;
        session.StartCapture()?;
        Ok(Self {
            item,
            pool,
            session,
            frame_token,
            closed_token,
            frames,
        })
    }

    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Acquire)
    }

    pub fn stop(self) {
        let _ = self.pool.RemoveFrameArrived(self.frame_token);
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

impl FrameState {
    fn on_frame(
        &mut self,
        pool: &Direct3D11CaptureFramePool,
        frame: &Direct3D11CaptureFrame,
    ) -> Result<()> {
        if !self.thread_ready {
            window::init_thread_dpi_awareness();
            self.thread_ready = true;
        }
        let size = frame.ContentSize()?;
        if size != self.pool_size {
            // The window was resized: new buffers for the next frames.
            pool.Recreate(&self.device, PIXEL_FORMAT, BUFFERS, size)?;
            self.pool_size = size;
        }
        if self.source.is_minimized() {
            return Ok(());
        }
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let width = desc.Width.min(size.Width.max(0) as u32);
        let height = desc.Height.min(size.Height.max(0) as u32);

        let (Some(bounds), Some(client)) = (self.source.bounds(), self.source.area()) else {
            return Ok(());
        };
        let Some(crop) = client_crop(bounds, client, width, height) else {
            return Ok(());
        };
        let (crop_width, crop_height) = (crop.width() as u32, crop.height() as u32);
        let settings = self.hub.settings();
        let (target_width, target_height) = fit_size(
            crop_width,
            crop_height,
            settings.max_width.into(),
            settings.max_height.into(),
        );
        if let Some(nv12) = self.gpu_nv12(
            &texture,
            (desc.Width, desc.Height),
            crop,
            (target_width, target_height),
        ) {
            self.slot.push(Nv12Frame {
                width: target_width,
                height: target_height,
                data: nv12,
            });
            self.frames.fetch_add(1, Ordering::AcqRel);
            return Ok(());
        }
        let staging = self.staging(crop_width, crop_height)?;
        unsafe {
            self.context.CopySubresourceRegion(
                &staging,
                0,
                0,
                0,
                0,
                &texture,
                0,
                Some(&D3D11_BOX {
                    left: crop.left as u32,
                    top: crop.top as u32,
                    front: 0,
                    right: crop.right as u32,
                    bottom: crop.bottom as u32,
                    back: 1,
                }),
            );
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        let pitch = mapped.RowPitch as usize;
        let pixels = unsafe {
            std::slice::from_raw_parts(mapped.pData as *const u8, pitch * crop_height as usize)
        };
        let mut nv12 = Vec::new();
        bgra_to_nv12(
            pixels,
            pitch,
            crop_width as usize,
            crop_height as usize,
            &mut nv12,
        );
        unsafe { self.context.Unmap(&staging, 0) };
        self.slot.push(Nv12Frame {
            width: crop_width,
            height: crop_height,
            data: nv12,
        });
        self.frames.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    /// None when the GPU path is unavailable; the caller then converts at native size.
    fn gpu_nv12(
        &mut self,
        texture: &ID3D11Texture2D,
        texture_size: (u32, u32),
        crop: Rect,
        size: (u32, u32),
    ) -> Option<Vec<u8>> {
        if matches!(self.scaler, ScalerState::Untried) {
            self.scaler = match Scaler::new(&self.d3d, &self.context) {
                Ok(scaler) => ScalerState::Ready(scaler),
                Err(error) => {
                    log::warn!("GPU scaling is unavailable, converting on the CPU: {error}");
                    ScalerState::Unavailable
                }
            };
        }
        let ScalerState::Ready(scaler) = &mut self.scaler else {
            return None;
        };
        match scaler.convert(texture, texture_size, crop, size) {
            Ok(nv12) => Some(nv12),
            Err(error) => {
                log::warn!("GPU scaling failed, converting on the CPU from now on: {error}");
                self.scaler = ScalerState::Unavailable;
                None
            }
        }
    }

    fn staging(&mut self, width: u32, height: u32) -> Result<ID3D11Texture2D> {
        if let Some((texture, w, h)) = &self.staging
            && *w == width
            && *h == height
        {
            return Ok(texture.clone());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut texture = None;
        unsafe { self.d3d.CreateTexture2D(&desc, None, Some(&mut texture))? };
        let texture = texture.expect("staging texture");
        self.staging = Some((texture.clone(), width, height));
        Ok(texture)
    }
}
