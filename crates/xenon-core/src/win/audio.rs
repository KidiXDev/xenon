use crate::color::{f32_to_s16le_stereo, s16_to_s16le_stereo};
use crate::hub::Hub;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::core::Result;

const BUFFER_100NS: i64 = 2_000_000; // 200 ms
const POLL: Duration = Duration::from_millis(10);
const BATCH: Duration = Duration::from_millis(20);

#[derive(Clone, Copy)]
enum SampleKind {
    Float,
    Int16,
}

struct Format {
    kind: SampleKind,
    channels: usize,
    rate: u32,
}

fn read_format(pointer: *const WAVEFORMATEX) -> Option<Format> {
    // WAVEFORMATEX is packed, so copy it out instead of borrowing fields.
    let base = unsafe { std::ptr::read_unaligned(pointer) };
    let tag = u32::from(base.wFormatTag);
    let float = if tag == WAVE_FORMAT_EXTENSIBLE {
        let extensible =
            unsafe { std::ptr::read_unaligned(pointer.cast::<WAVEFORMATEXTENSIBLE>()) };
        let sub_format = extensible.SubFormat;
        sub_format == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
    } else {
        tag == WAVE_FORMAT_IEEE_FLOAT
    };
    let kind = match (float, base.wBitsPerSample) {
        (true, 32) => SampleKind::Float,
        (false, 16) => SampleKind::Int16,
        _ => return None,
    };
    Some(Format {
        kind,
        channels: usize::from(base.nChannels),
        rate: base.nSamplesPerSec,
    })
}

pub fn run(hub: Arc<Hub>, stop: Arc<AtomicBool>, started: Instant) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    if let Err(error) = capture(&hub, &stop, started) {
        log::warn!("audio capture stopped: {error}");
    }
    unsafe { CoUninitialize() };
}

fn capture(hub: &Hub, stop: &AtomicBool, started: Instant) -> Result<()> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole)? };
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
    let mix = unsafe { client.GetMixFormat()? };
    let format = read_format(mix);
    let init = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            BUFFER_100NS,
            0,
            mix,
            None,
        )
    };
    unsafe { CoTaskMemFree(Some(mix as *const _)) };
    init?;
    let Some(format) = format else {
        log::warn!("audio mix format is not 32-bit float or 16-bit PCM; audio is off");
        return Ok(());
    };
    let capture: IAudioCaptureClient = unsafe { client.GetService()? };
    hub.set_audio_format(format.rate, 2);
    unsafe { client.Start()? };

    let mut pending = Vec::with_capacity(16 * 1024);
    let mut batch_start = Instant::now();
    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(POLL);
        loop {
            let frames_ready = unsafe { capture.GetNextPacketSize()? };
            if frames_ready == 0 {
                break;
            }
            let mut data = std::ptr::null_mut();
            let mut frames = 0_u32;
            let mut flags = 0_u32;
            unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)? };
            let samples = frames as usize * format.channels;
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            if silent || data.is_null() {
                pending.resize(pending.len() + frames as usize * 4, 0);
            } else {
                match format.kind {
                    SampleKind::Float => {
                        let input =
                            unsafe { std::slice::from_raw_parts(data.cast::<f32>(), samples) };
                        f32_to_s16le_stereo(input, format.channels, &mut pending);
                    }
                    SampleKind::Int16 => {
                        let input =
                            unsafe { std::slice::from_raw_parts(data.cast::<i16>(), samples) };
                        s16_to_s16le_stereo(input, format.channels, &mut pending);
                    }
                }
            }
            unsafe { capture.ReleaseBuffer(frames)? };
        }
        if !pending.is_empty() && batch_start.elapsed() >= BATCH {
            let pts_us = started.elapsed().as_micros() as u64;
            hub.publish_audio(pts_us, std::mem::take(&mut pending));
            batch_start = Instant::now();
        }
    }
    unsafe { client.Stop()? };
    Ok(())
}
