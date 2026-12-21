use crate::geometry::Rect;
use std::mem::ManuallyDrop;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT, D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext1, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::core::{Error, Interface, Result};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    input: (u32, u32),
    output: (u32, u32),
}

struct Setup {
    shape: Shape,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    output: ID3D11Texture2D,
    output_view: ID3D11VideoProcessorOutputView,
    staging: ID3D11Texture2D,
}

/// Crops, scales and converts BGRA capture frames to BT.709 limited-range NV12
/// on the GPU, so only the final NV12 picture is copied to the CPU.
pub struct Scaler {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext1,
    setup: Option<Setup>,
}

fn texture(
    device: &ID3D11Device,
    (width, height): (u32, u32),
    staging: bool,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: if staging {
            D3D11_USAGE_STAGING
        } else {
            D3D11_USAGE_DEFAULT
        },
        BindFlags: if staging {
            0
        } else {
            D3D11_BIND_RENDER_TARGET.0 as u32
        },
        CPUAccessFlags: if staging {
            D3D11_CPU_ACCESS_READ.0 as u32
        } else {
            0
        },
        MiscFlags: 0,
    };
    let mut created = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut created))? };
    Ok(created.expect("NV12 texture"))
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

impl Scaler {
    pub fn new(device: &ID3D11Device, context: &ID3D11DeviceContext) -> Result<Self> {
        Ok(Self {
            device: device.clone(),
            context: context.clone(),
            video_device: device.cast()?,
            video_context: context.cast()?,
            setup: None,
        })
    }

    fn setup(&mut self, shape: Shape) -> Result<&Setup> {
        if self
            .setup
            .as_ref()
            .is_some_and(|setup| setup.shape == shape)
        {
            return Ok(self.setup.as_ref().expect("current setup"));
        }
        self.setup = None;
        let rate = DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: shape.input.0,
            InputHeight: shape.input.1,
            OutputFrameRate: rate,
            OutputWidth: shape.output.0,
            OutputHeight: shape.output.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let enumerator = unsafe { self.video_device.CreateVideoProcessorEnumerator(&content)? };
        let input_support =
            unsafe { enumerator.CheckVideoProcessorFormat(DXGI_FORMAT_B8G8R8A8_UNORM)? };
        let output_support = unsafe { enumerator.CheckVideoProcessorFormat(DXGI_FORMAT_NV12)? };
        if input_support & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT.0 as u32 == 0
            || output_support & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT.0 as u32 == 0
        {
            return Err(Error::new(
                windows::Win32::Foundation::E_NOTIMPL,
                "the video processor cannot convert BGRA to NV12",
            ));
        }
        let processor = unsafe { self.video_device.CreateVideoProcessor(&enumerator, 0)? };
        let output = texture(&self.device, shape.output, false)?;
        let staging = texture(&self.device, shape.output, true)?;
        let view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut output_view = None;
        unsafe {
            self.video_device.CreateVideoProcessorOutputView(
                &output,
                &enumerator,
                &view_desc,
                Some(&mut output_view),
            )?;
            let context = &self.video_context;
            context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            context.VideoProcessorSetStreamColorSpace1(
                &processor,
                0,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
            context.VideoProcessorSetOutputColorSpace1(
                &processor,
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            );
            let (width, height) = shape.output;
            context.VideoProcessorSetStreamDestRect(
                &processor,
                0,
                true,
                Some(&rect(0, 0, width as i32, height as i32)),
            );
            context.VideoProcessorSetOutputTargetRect(&processor, false, None);
        }
        log::info!(
            "GPU scaling {}x{} to {}x{} NV12",
            shape.input.0,
            shape.input.1,
            shape.output.0,
            shape.output.1
        );
        Ok(self.setup.insert(Setup {
            shape,
            enumerator,
            processor,
            output,
            output_view: output_view.expect("output view"),
            staging,
        }))
    }

    /// `crop` is in `source` texture pixels, `size` is the even NV12 output size.
    pub fn convert(
        &mut self,
        source: &ID3D11Texture2D,
        source_size: (u32, u32),
        crop: Rect,
        size: (u32, u32),
    ) -> Result<Vec<u8>> {
        let shape = Shape {
            input: source_size,
            output: size,
        };
        let (video_device, video_context, context) = (
            self.video_device.clone(),
            self.video_context.clone(),
            self.context.clone(),
        );
        let setup = self.setup(shape)?;
        let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };
        let mut input_view: Option<ID3D11VideoProcessorInputView> = None;
        unsafe {
            video_device.CreateVideoProcessorInputView(
                source,
                &setup.enumerator,
                &input_desc,
                Some(&mut input_view),
            )?;
            video_context.VideoProcessorSetStreamSourceRect(
                &setup.processor,
                0,
                true,
                Some(&rect(crop.left, crop.top, crop.right, crop.bottom)),
            );
        }
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(input_view),
            ..Default::default()
        };
        let blit = unsafe {
            video_context.VideoProcessorBlt(
                &setup.processor,
                &setup.output_view,
                0,
                std::slice::from_ref(&stream),
            )
        };
        unsafe { ManuallyDrop::drop(&mut stream.pInputSurface) };
        blit?;
        unsafe { context.CopyResource(&setup.staging, &setup.output) };
        read_nv12(&context, &setup.staging, size)
    }
}

fn read_nv12(
    context: &ID3D11DeviceContext,
    staging: &ID3D11Texture2D,
    (width, height): (u32, u32),
) -> Result<Vec<u8>> {
    let (width, height) = (width as usize, height as usize);
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))? };
    let pitch = mapped.RowPitch as usize;
    // NV12 staging layout: `height` luma rows, then `height / 2` interleaved chroma rows.
    let mapped_rows = height + height / 2;
    let bytes =
        unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, pitch * mapped_rows) };
    let mut nv12 = Vec::with_capacity(width * mapped_rows);
    for row in bytes.chunks_exact(pitch).take(mapped_rows) {
        nv12.extend_from_slice(&row[..width]);
    }
    unsafe { context.Unmap(staging, 0) };
    Ok(nv12)
}
