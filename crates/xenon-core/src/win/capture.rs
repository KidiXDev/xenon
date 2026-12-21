use super::window::{self, Source};
use crate::color::bgra_to_nv12;
use crate::geometry::client_crop;
use crate::hub::{FrameSlot, Nv12Frame};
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
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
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
    thread_ready: bool,
    slot: Arc<FrameSlot>,
}

// SAFETY: only used from the capture callback, serialized by the mutex.
unsafe impl Send for FrameState {}

pub struct Capture {
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    frame_token: i64,
    closed_token: i64,
}

// SAFETY: WinRT capture objects are agile.
unsafe impl Send for Capture {}

fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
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

impl Capture {
    pub fn start(
        source: Source,
        slot: Arc<FrameSlot>,
        on_closed: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        let (d3d, context) = create_device()?;
        let dxgi: IDXGIDevice = d3d.cast()?;
        let device: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;

        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = match source {
            Source::Window(raw) => unsafe { interop.CreateForWindow(window::hwnd(raw))? },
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

        let state = Arc::new(Mutex::new(FrameState {
            source,
            device,
            d3d,
            context,
            pool_size: size,
            staging: None,
            thread_ready: false,
            slot,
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
        })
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
        Ok(())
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
