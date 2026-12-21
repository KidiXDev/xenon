mod audio;
mod capture;
mod encoder;
mod inject;
pub mod window;

use crate::config::{InputMode, StreamConfig};
use crate::engine::{Backend, Pipeline, Target};
use crate::hub::{FramePump, FrameSlot, Hub, Next, VideoFormat};
use crate::input::InputFactory;
use encoder::{EncoderSpec, H264Encoder};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use window::Source;
use windows::Graphics::Capture::GraphicsCaptureSession;
use windows::Win32::Media::MediaFoundation::{
    MF_VERSION, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

const SOURCE_CHECK: Duration = Duration::from_millis(500);
const MAX_ENCODE_FAILURES: u32 = 3;

pub struct WindowsBackend;

type Failure = Arc<Mutex<Option<String>>>;

fn fail(failure: &Failure, slot: &FrameSlot, message: String) {
    log::error!("{message}");
    failure.lock().unwrap().get_or_insert(message);
    slot.close();
}

struct ComGuard;

impl ComGuard {
    fn new() -> Self {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct WindowsPipeline {
    stop: Arc<AtomicBool>,
    slot: Arc<FrameSlot>,
    failure: Failure,
    encoder_name: Arc<Mutex<String>>,
    threads: Vec<JoinHandle<()>>,
}

impl Pipeline for WindowsPipeline {
    fn failure(&self) -> Option<String> {
        self.failure.lock().unwrap().clone()
    }

    fn encoder(&self) -> String {
        self.encoder_name.lock().unwrap().clone()
    }

    fn stop(mut self: Box<Self>) {
        self.stop.store(true, Ordering::Release);
        self.slot.close();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Backend for WindowsBackend {
    fn start(
        &self,
        target: Target,
        config: &StreamConfig,
        hub: Arc<Hub>,
    ) -> Result<Box<dyn Pipeline>, String> {
        let source = Source::resolve(target)?;
        if matches!(source, Source::Monitor(_)) && config.input_mode == InputMode::PostMessage {
            return Err("postMessage input needs a window, use sendInput for a monitor".into());
        }
        let stop = Arc::new(AtomicBool::new(false));
        let slot = Arc::new(FrameSlot::default());
        let failure: Failure = Arc::default();
        let encoder_name = Arc::new(Mutex::new(String::new()));
        let started = Instant::now();
        let mut threads = Vec::new();

        threads.push(spawn_capture(
            source,
            slot.clone(),
            stop.clone(),
            failure.clone(),
        )?);
        let encoder = {
            let (slot, hub, stop, failure, name) = (
                slot.clone(),
                hub.clone(),
                stop.clone(),
                failure.clone(),
                encoder_name.clone(),
            );
            let config = config.clone();
            std::thread::Builder::new()
                .name("xenon-encoder".into())
                .spawn(move || encode_loop(slot, hub, stop, failure, name, config, started))
        };
        match encoder {
            Ok(thread) => threads.push(thread),
            Err(error) => {
                stop.store(true, Ordering::Release);
                slot.close();
                threads.into_iter().for_each(|thread| drop(thread.join()));
                return Err(error.to_string());
            }
        }
        if config.audio {
            let (hub, stop) = (hub.clone(), stop.clone());
            match std::thread::Builder::new()
                .name("xenon-audio".into())
                .spawn(move || audio::run(hub, stop, started))
            {
                Ok(thread) => threads.push(thread),
                Err(error) => log::warn!("audio thread did not start: {error}"),
            }
        }
        Ok(Box::new(WindowsPipeline {
            stop,
            slot,
            failure,
            encoder_name,
            threads,
        }))
    }

    fn input_factory(&self, target: Target, config: &StreamConfig) -> InputFactory {
        let mode = config.input_mode;
        Box::new(move || Box::new(inject::WindowsInput::new(target, mode)))
    }
}

fn spawn_capture(
    source: Source,
    slot: Arc<FrameSlot>,
    stop: Arc<AtomicBool>,
    failure: Failure,
) -> Result<JoinHandle<()>, String> {
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let thread = std::thread::Builder::new()
        .name("xenon-capture".into())
        .spawn(move || {
            let _com = ComGuard::new();
            window::init_thread_dpi_awareness();
            if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
                let _ = ready_tx.send(Err("screen capture needs Windows 10 1903 or newer".into()));
                return;
            }
            let on_closed = {
                let (slot, failure) = (slot.clone(), failure.clone());
                move || fail(&failure, &slot, source.gone_message().into())
            };
            let capture = match capture::Capture::start(source, slot.clone(), on_closed) {
                Ok(capture) => capture,
                Err(error) => {
                    let _ = ready_tx.send(Err(format!("screen capture failed: {error}")));
                    return;
                }
            };
            let _ = ready_tx.send(Ok(()));
            while !stop.load(Ordering::Acquire) && !slot.is_closed() {
                if !source.exists() {
                    fail(&failure, &slot, source.gone_message().into());
                    break;
                }
                std::thread::sleep(SOURCE_CHECK);
            }
            capture.stop();
        })
        .map_err(|error| error.to_string())?;
    match ready_rx.recv() {
        Ok(Ok(())) => Ok(thread),
        Ok(Err(error)) => {
            let _ = thread.join();
            Err(error)
        }
        Err(_) => {
            let _ = thread.join();
            Err("the capture thread stopped while starting".into())
        }
    }
}

fn encode_loop(
    slot: Arc<FrameSlot>,
    hub: Arc<Hub>,
    stop: Arc<AtomicBool>,
    failure: Failure,
    name: Arc<Mutex<String>>,
    config: StreamConfig,
    started: Instant,
) {
    let _com = ComGuard::new();
    if let Err(error) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) } {
        fail(
            &failure,
            &slot,
            format!("Media Foundation is not available: {error}"),
        );
        return;
    }
    let mut pump = FramePump::new(
        slot.clone(),
        hub.clone(),
        stop,
        config.fps,
        Duration::from_secs(config.keyframe_interval_secs.into()),
    );
    let mut try_hardware = config.hardware_encoder;
    let mut encoder: Option<(H264Encoder, u32, u32)> = None;
    let mut packets = Vec::new();
    let mut failures = 0;

    while let Next::Encode { frame, keyframe } = pump.wait_next() {
        let size = (frame.width, frame.height);
        if encoder.as_ref().map(|(_, w, h)| (*w, *h)) != Some(size) {
            encoder = None;
            hub.set_video_format(VideoFormat {
                width: frame.width,
                height: frame.height,
                fps: config.fps,
            });
        }
        let mut keyframe = keyframe;
        if encoder.is_none() {
            let spec = EncoderSpec {
                width: frame.width,
                height: frame.height,
                fps: config.fps,
                bitrate_kbps: config.bitrate_kbps,
                gop_frames: config.fps * config.keyframe_interval_secs,
                try_hardware,
            };
            match H264Encoder::open(&spec) {
                Ok(opened) => {
                    *name.lock().unwrap() = opened.name().to_string();
                    encoder = Some((opened, frame.width, frame.height));
                    keyframe = true;
                }
                Err(error) => {
                    fail(
                        &failure,
                        &slot,
                        format!(
                            "no H.264 encoder works for {}x{}: {error}",
                            frame.width, frame.height
                        ),
                    );
                    break;
                }
            }
        }
        let (active, _, _) = encoder.as_mut().expect("encoder is open");
        let elapsed = started.elapsed();
        let pts_100ns = (elapsed.as_nanos() / 100) as i64;
        match active.encode(&frame, pts_100ns, keyframe, &mut packets) {
            Ok(()) => {
                failures = 0;
                for packet in packets.drain(..) {
                    hub.publish_video(elapsed.as_micros() as u64, packet);
                }
            }
            Err(error) => {
                failures += 1;
                log::warn!("encoding failed ({failures}): {error}");
                packets.clear();
                encoder = None;
                // A GPU encoder that breaks mid-stream: fall back to software.
                try_hardware = false;
                if failures >= MAX_ENCODE_FAILURES {
                    fail(
                        &failure,
                        &slot,
                        format!("video encoding keeps failing: {error}"),
                    );
                    break;
                }
            }
        }
    }
    drop(encoder);
    let _ = unsafe { MFShutdown() };
}
