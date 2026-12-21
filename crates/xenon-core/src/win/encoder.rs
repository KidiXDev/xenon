use crate::hub::Nv12Frame;
use crate::nal;
use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate,
    IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform, METransformHaveOutput,
    METransformNeedInput, MF_E_NO_EVENTS_AVAILABLE, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT,
    MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_END_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_Main,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};
use windows::core::{Error, Interface, PWSTR, Result};

#[derive(Debug, Clone, Copy)]
pub struct EncoderSpec {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub gop_frames: u32,
    pub try_hardware: bool,
}

pub struct H264Encoder {
    transform: IMFTransform,
    activate: IMFActivate,
    events: Option<IMFMediaEventGenerator>,
    codec: Option<ICodecAPI>,
    input_id: u32,
    output_id: u32,
    provides_samples: bool,
    output_size: u32,
    frame_duration: i64,
    input_credits: u32,
    sequence_header: Option<Vec<u8>>,
    name: String,
}

// SAFETY: used only on the encoder thread that created it.
unsafe impl Send for H264Encoder {}

fn variant_u32(value: u32) -> VARIANT {
    let mut variant = VARIANT::default();
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_UI4;
        inner.Anonymous.ulVal = value;
    }
    variant
}

fn variant_bool(value: bool) -> VARIANT {
    let mut variant = VARIANT::default();
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = if value { VARIANT_TRUE } else { VARIANT_FALSE };
    }
    variant
}

fn pack(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

fn enumerate(flags: MFT_ENUM_FLAG) -> Vec<IMFActivate> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut array: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0_u32;
    let found = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut array,
            &mut count,
        )
    };
    if found.is_err() || array.is_null() {
        return Vec::new();
    }
    let activates = unsafe { std::slice::from_raw_parts_mut(array, count as usize) }
        .iter_mut()
        .filter_map(Option::take)
        .collect();
    unsafe { CoTaskMemFree(Some(array as *const _)) };
    activates
}

fn friendly_name(activate: &IMFActivate) -> String {
    let mut text = PWSTR::null();
    let mut length = 0_u32;
    unsafe {
        if activate
            .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut length)
            .is_err()
            || text.is_null()
        {
            return "H.264 encoder".into();
        }
        let name = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0 as *const _));
        name
    }
}

impl H264Encoder {
    pub fn open(spec: &EncoderSpec) -> Result<Self> {
        let mut candidates = Vec::new();
        if spec.try_hardware {
            candidates.extend(enumerate(MFT_ENUM_FLAG_HARDWARE));
        }
        candidates.extend(enumerate(MFT_ENUM_FLAG_SYNCMFT));
        let mut last_error = Error::from_hresult(windows::Win32::Foundation::E_FAIL);
        for activate in candidates {
            let name = friendly_name(&activate);
            match Self::configure(activate, name.clone(), spec) {
                Ok(encoder) => {
                    log::info!("using encoder {name} for {}x{}", spec.width, spec.height);
                    return Ok(encoder);
                }
                Err(error) => {
                    log::warn!("encoder {name} could not be set up: {error}");
                    last_error = error;
                }
            }
        }
        Err(last_error)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Changes the bitrate of the running encoder. Fails when the MFT refuses.
    pub fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        let codec = self.codec.as_ref().ok_or_else(|| {
            Error::new(
                windows::Win32::Foundation::E_NOINTERFACE,
                "encoder has no ICodecAPI",
            )
        })?;
        unsafe { codec.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &variant_u32(kbps * 1000)) }
    }

    fn configure(activate: IMFActivate, name: String, spec: &EncoderSpec) -> Result<Self> {
        let transform: IMFTransform = unsafe { activate.ActivateObject()? };
        let result = Self::setup(&transform, spec);
        if result.is_err() {
            let _ = unsafe { activate.ShutdownObject() };
        }
        let events = result?;

        let (mut inputs, mut outputs) = ([0_u32], [0_u32]);
        // E_NOTIMPL means fixed stream IDs, which are 0.
        let (input_id, output_id) =
            match unsafe { transform.GetStreamIDs(&mut inputs, &mut outputs) } {
                Ok(()) => (inputs[0], outputs[0]),
                Err(_) => (0, 0),
            };
        let codec = transform.cast::<ICodecAPI>().ok();
        if let Some(codec) = &codec {
            unsafe {
                let _ = codec.SetValue(&CODECAPI_AVLowLatencyMode, &variant_bool(true));
                let _ = codec.SetValue(
                    &CODECAPI_AVEncCommonRateControlMode,
                    &variant_u32(eAVEncCommonRateControlMode_CBR.0 as u32),
                );
                let _ = codec.SetValue(
                    &CODECAPI_AVEncCommonMeanBitRate,
                    &variant_u32(spec.bitrate_kbps * 1000),
                );
                let _ = codec.SetValue(&CODECAPI_AVEncMPVGOPSize, &variant_u32(spec.gop_frames));
            }
        }
        Self::set_types(&transform, input_id, output_id, spec)?;
        let info = unsafe { transform.GetOutputStreamInfo(output_id)? };
        unsafe {
            transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        Ok(Self {
            transform,
            activate,
            events,
            codec,
            input_id,
            output_id,
            provides_samples: info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0,
            output_size: info.cbSize.max(spec.width * spec.height),
            frame_duration: 10_000_000 / i64::from(spec.fps.max(1)),
            input_credits: 0,
            sequence_header: None,
            name,
        })
    }

    fn setup(
        transform: &IMFTransform,
        _spec: &EncoderSpec,
    ) -> Result<Option<IMFMediaEventGenerator>> {
        let Ok(attributes) = (unsafe { transform.GetAttributes() }) else {
            return Ok(None);
        };
        let _ = unsafe { attributes.SetUINT32(&MF_LOW_LATENCY, 1) };
        let is_async = unsafe { attributes.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0) != 0;
        if !is_async {
            return Ok(None);
        }
        unsafe { attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)? };
        Ok(Some(transform.cast()?))
    }

    fn video_type(subtype: &windows::core::GUID, spec: &EncoderSpec) -> Result<IMFMediaType> {
        let media_type = unsafe { MFCreateMediaType()? };
        unsafe {
            media_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            media_type.SetGUID(&MF_MT_SUBTYPE, subtype)?;
            media_type.SetUINT64(&MF_MT_FRAME_SIZE, pack(spec.width, spec.height))?;
            media_type.SetUINT64(&MF_MT_FRAME_RATE, pack(spec.fps, 1))?;
            media_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            media_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        }
        Ok(media_type)
    }

    fn set_types(
        transform: &IMFTransform,
        input_id: u32,
        output_id: u32,
        spec: &EncoderSpec,
    ) -> Result<()> {
        // Encoders want the output type before the input type.
        let output = Self::video_type(&MFVideoFormat_H264, spec)?;
        unsafe {
            output.SetUINT32(&MF_MT_AVG_BITRATE, spec.bitrate_kbps * 1000)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)?;
            transform.SetOutputType(output_id, &output, 0)?;
        }
        let input = Self::video_type(&MFVideoFormat_NV12, spec)?;
        if unsafe { transform.SetInputType(input_id, &input, 0) }.is_ok() {
            return Ok(());
        }
        // Some hardware MFTs only take one of their own listed input types.
        let mut index = 0;
        while let Ok(available) = unsafe { transform.GetInputAvailableType(input_id, index) } {
            index += 1;
            if unsafe { available.GetGUID(&MF_MT_SUBTYPE) }.ok() != Some(MFVideoFormat_NV12) {
                continue;
            }
            unsafe {
                available.SetUINT64(&MF_MT_FRAME_SIZE, pack(spec.width, spec.height))?;
                available.SetUINT64(&MF_MT_FRAME_RATE, pack(spec.fps, 1))?;
                if transform.SetInputType(input_id, &available, 0).is_ok() {
                    return Ok(());
                }
            }
        }
        Err(Error::new(
            MF_E_NOTACCEPTING,
            "encoder does not accept NV12 input at this size",
        ))
    }

    fn input_sample(&self, frame: &Nv12Frame, pts: i64) -> Result<IMFSample> {
        let length = frame.data.len() as u32;
        unsafe {
            let buffer = MFCreateMemoryBuffer(length)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            std::ptr::copy_nonoverlapping(frame.data.as_ptr(), data, frame.data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(length)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(self.frame_duration)?;
            Ok(sample)
        }
    }

    pub fn encode(
        &mut self,
        frame: &Nv12Frame,
        pts_100ns: i64,
        keyframe: bool,
        out: &mut Vec<Vec<u8>>,
    ) -> Result<()> {
        let sample = self.input_sample(frame, pts_100ns)?;
        if keyframe && let Some(codec) = &self.codec {
            let _ = unsafe { codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &variant_u32(1)) };
        }
        if self.events.is_some() {
            self.encode_async(&sample, out)
        } else {
            self.encode_sync(&sample, out)
        }
    }

    fn encode_sync(&mut self, sample: &IMFSample, out: &mut Vec<Vec<u8>>) -> Result<()> {
        if let Err(error) = unsafe { self.transform.ProcessInput(self.input_id, sample, 0) } {
            if error.code() != MF_E_NOTACCEPTING {
                return Err(error);
            }
            while self.drain_one(out)? {}
            unsafe { self.transform.ProcessInput(self.input_id, sample, 0)? };
        }
        while self.drain_one(out)? {}
        Ok(())
    }

    fn encode_async(&mut self, sample: &IMFSample, out: &mut Vec<Vec<u8>>) -> Result<()> {
        let input_deadline = Instant::now() + Duration::from_millis(500);
        while self.input_credits == 0 {
            if !self.poll_event(out)? {
                if Instant::now() > input_deadline {
                    return Err(Error::new(
                        windows::Win32::Foundation::E_FAIL,
                        "hardware encoder stopped asking for input",
                    ));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        unsafe { self.transform.ProcessInput(self.input_id, sample, 0)? };
        self.input_credits -= 1;

        // Wait briefly so this frame goes out now, not with the next one.
        let produced = out.len();
        let output_deadline = Instant::now() + Duration::from_millis(20);
        while out.len() == produced && Instant::now() < output_deadline {
            if !self.poll_event(out)? {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        while self.poll_event(out)? {}
        Ok(())
    }

    fn poll_event(&mut self, out: &mut Vec<Vec<u8>>) -> Result<bool> {
        let Some(events) = &self.events else {
            return Ok(false);
        };
        let event = match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
            Ok(event) => event,
            Err(error) if error.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(false),
            Err(error) => return Err(error),
        };
        let kind = unsafe { event.GetType()? };
        if kind == METransformNeedInput.0 as u32 {
            self.input_credits += 1;
        } else if kind == METransformHaveOutput.0 as u32 {
            self.drain_one(out)?;
        }
        Ok(true)
    }

    fn drain_one(&mut self, out: &mut Vec<Vec<u8>>) -> Result<bool> {
        let provided = if self.provides_samples {
            None
        } else {
            unsafe {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(self.output_size)?)?;
                Some(sample)
            }
        };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: self.output_id,
            pSample: ManuallyDrop::new(provided),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0_u32;
        let result = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
        let sample = unsafe { ManuallyDrop::take(&mut buffers[0].pSample) };
        drop(unsafe { ManuallyDrop::take(&mut buffers[0].pEvents) });
        match result {
            Ok(()) => {
                if let Some(sample) = sample {
                    let bytes = Self::read_sample(&sample)?;
                    out.push(self.with_parameter_sets(bytes));
                }
                Ok(true)
            }
            Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(false),
            Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                let output = unsafe { self.transform.GetOutputAvailableType(self.output_id, 0)? };
                unsafe { self.transform.SetOutputType(self.output_id, &output, 0)? };
                self.sequence_header = None;
                Ok(true)
            }
            Err(error) => Err(error),
        }
    }

    fn with_parameter_sets(&mut self, bytes: Vec<u8>) -> Vec<u8> {
        if !nal::is_keyframe(&bytes) || nal::has_parameter_sets(&bytes) {
            return bytes;
        }
        if self.sequence_header.is_none() {
            self.sequence_header = self.read_sequence_header();
        }
        match &self.sequence_header {
            Some(header) => [header.as_slice(), &bytes].concat(),
            None => bytes,
        }
    }

    fn read_sequence_header(&self) -> Option<Vec<u8>> {
        unsafe {
            let media_type = self.transform.GetOutputCurrentType(self.output_id).ok()?;
            let size = media_type.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).ok()?;
            let mut header = vec![0_u8; size as usize];
            media_type
                .GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None)
                .ok()?;
            nal::parameter_sets(&header)
        }
    }

    fn read_sample(sample: &IMFSample) -> Result<Vec<u8>> {
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut data = std::ptr::null_mut();
            let mut length = 0_u32;
            buffer.Lock(&mut data, None, Some(&mut length))?;
            let bytes = std::slice::from_raw_parts(data, length as usize).to_vec();
            buffer.Unlock()?;
            Ok(bytes)
        }
    }
}

impl Drop for H264Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.activate.ShutdownObject();
        }
    }
}
