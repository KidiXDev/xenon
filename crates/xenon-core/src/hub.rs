use crate::nal;
use crate::protocol::{AUDIO_PCM_S16LE, ServerMessage, StreamSettings};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub struct Nv12Frame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

#[derive(Default)]
struct SlotState {
    latest: Option<Arc<Nv12Frame>>,
    fresh: bool,
    closed: bool,
}

#[derive(Default)]
pub struct FrameSlot {
    state: Mutex<SlotState>,
    ready: Condvar,
}

pub enum SlotWait {
    Fresh(Arc<Nv12Frame>),
    Timeout(Option<Arc<Nv12Frame>>),
    Closed,
}

impl FrameSlot {
    pub fn push(&self, frame: Nv12Frame) {
        let mut state = self.state.lock().unwrap();
        state.latest = Some(Arc::new(frame));
        state.fresh = true;
        self.ready.notify_all();
    }

    pub fn close(&self) {
        self.state.lock().unwrap().closed = true;
        self.ready.notify_all();
    }

    pub fn is_closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }

    pub fn wait(&self, timeout: Duration) -> SlotWait {
        let state = self.state.lock().unwrap();
        let (mut state, _) = self
            .ready
            .wait_timeout_while(state, timeout, |state| !state.fresh && !state.closed)
            .unwrap();
        if state.closed {
            return SlotWait::Closed;
        }
        if state.fresh {
            state.fresh = false;
            return SlotWait::Fresh(state.latest.clone().expect("fresh frame"));
        }
        SlotWait::Timeout(state.latest.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFormat {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

pub enum Outgoing {
    Video {
        pts_us: u64,
        keyframe: bool,
        data: Arc<[u8]>,
    },
    Audio {
        pts_us: u64,
        data: Arc<[u8]>,
    },
    Control(ServerMessage),
}

#[derive(Default)]
struct HubState {
    video: Option<VideoFormat>,
    audio: Option<(u32, u8)>,
    parameter_sets: Option<Arc<[u8]>>,
    subscriber: Option<SyncSender<Outgoing>>,
    waiting_for_keyframe: bool,
}

#[derive(Default)]
pub struct Hub {
    state: Mutex<HubState>,
    settings: Mutex<StreamSettings>,
    keyframe_wanted: AtomicBool,
    congested: AtomicBool,
    paused: AtomicBool,
    streaming: AtomicBool,
    bitrate_kbps: AtomicU32,
    frames_sent: std::sync::atomic::AtomicU64,
}

fn video_format_message(format: VideoFormat) -> Outgoing {
    Outgoing::Control(ServerMessage::VideoFormat {
        width: format.width.min(u16::MAX.into()) as u16,
        height: format.height.min(u16::MAX.into()) as u16,
        fps: format.fps.min(255) as u8,
    })
}

fn audio_format_message((sample_rate, channels): (u32, u8)) -> Outgoing {
    Outgoing::Control(ServerMessage::AudioFormat {
        encoding: AUDIO_PCM_S16LE,
        sample_rate,
        channels,
    })
}

impl Hub {
    pub fn attach(&self, sender: SyncSender<Outgoing>) {
        let mut state = self.state.lock().unwrap();
        if self.streaming() {
            let _ = sender.try_send(Outgoing::Control(ServerMessage::StreamActive {
                active: true,
            }));
        }
        if let Some(format) = state.video {
            let _ = sender.try_send(video_format_message(format));
        }
        if let Some(format) = state.audio {
            let _ = sender.try_send(audio_format_message(format));
        }
        state.subscriber = Some(sender);
        state.waiting_for_keyframe = true;
        self.request_keyframe();
    }

    pub fn detach(&self) {
        self.state.lock().unwrap().subscriber = None;
        *self.settings.lock().unwrap() = StreamSettings::default();
        self.paused.store(false, Ordering::Release);
    }

    pub fn streaming(&self) -> bool {
        self.streaming.load(Ordering::Acquire)
    }

    /// Tells the subscriber video started or stopped. Stopping forgets the formats so the
    /// next stream announces its own.
    pub fn set_streaming(&self, streaming: bool) {
        let mut state = self.state.lock().unwrap();
        if self.streaming.swap(streaming, Ordering::AcqRel) == streaming {
            return;
        }
        if !streaming {
            state.video = None;
            state.audio = None;
            state.parameter_sets = None;
        }
        state.waiting_for_keyframe = true;
        if let Some(sender) = &state.subscriber {
            let _ = sender.try_send(Outgoing::Control(ServerMessage::StreamActive {
                active: streaming,
            }));
        }
    }

    pub fn settings(&self) -> StreamSettings {
        *self.settings.lock().unwrap()
    }

    pub fn set_settings(&self, settings: StreamSettings) {
        *self.settings.lock().unwrap() = settings;
    }

    /// True once after the subscriber's queue overflowed.
    pub fn take_congestion(&self) -> bool {
        self.congested.swap(false, Ordering::AcqRel)
    }

    /// While paused nothing is published; resuming restarts from a keyframe.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        if !paused {
            self.state.lock().unwrap().waiting_for_keyframe = true;
            self.request_keyframe();
        }
    }

    pub fn bitrate_kbps(&self) -> u32 {
        self.bitrate_kbps.load(Ordering::Relaxed)
    }

    pub fn set_bitrate_kbps(&self, kbps: u32) {
        self.bitrate_kbps.store(kbps, Ordering::Relaxed);
    }

    pub fn has_subscriber(&self) -> bool {
        self.state.lock().unwrap().subscriber.is_some()
    }

    pub fn request_keyframe(&self) {
        self.keyframe_wanted.store(true, Ordering::Release);
    }

    pub fn keyframe_requested(&self) -> bool {
        self.keyframe_wanted.load(Ordering::Acquire)
    }

    pub fn take_keyframe_request(&self) -> bool {
        self.keyframe_wanted.swap(false, Ordering::AcqRel)
    }

    pub fn frames_sent(&self) -> u64 {
        self.frames_sent.load(Ordering::Relaxed)
    }

    pub fn video_format(&self) -> Option<VideoFormat> {
        self.state.lock().unwrap().video
    }

    pub fn set_video_format(&self, format: VideoFormat) {
        let mut state = self.state.lock().unwrap();
        if state.video == Some(format) {
            return;
        }
        state.video = Some(format);
        state.parameter_sets = None;
        state.waiting_for_keyframe = true;
        if let Some(sender) = &state.subscriber {
            let _ = sender.try_send(video_format_message(format));
        }
        self.request_keyframe();
    }

    pub fn set_audio_format(&self, sample_rate: u32, channels: u8) {
        let mut state = self.state.lock().unwrap();
        state.audio = Some((sample_rate, channels));
        if let Some(sender) = &state.subscriber {
            let _ = sender.try_send(audio_format_message((sample_rate, channels)));
        }
    }

    pub fn publish_video(&self, pts_us: u64, data: Vec<u8>) {
        let keyframe = nal::is_keyframe(&data);
        let mut state = self.state.lock().unwrap();
        let has_parameter_sets = nal::has_parameter_sets(&data);
        if has_parameter_sets && let Some(sets) = nal::parameter_sets(&data) {
            state.parameter_sets = Some(sets.into());
        }
        let Some(sender) = state.subscriber.clone() else {
            return;
        };
        if self.paused.load(Ordering::Acquire) {
            return;
        }
        if state.waiting_for_keyframe && !keyframe {
            self.request_keyframe();
            return;
        }
        let data: Arc<[u8]> = match (&state.parameter_sets, keyframe && !has_parameter_sets) {
            (Some(sets), true) => [sets.as_ref(), &data].concat().into(),
            _ => data.into(),
        };
        match sender.try_send(Outgoing::Video {
            pts_us,
            keyframe,
            data,
        }) {
            Ok(()) => {
                self.frames_sent.fetch_add(1, Ordering::Relaxed);
                if keyframe {
                    state.waiting_for_keyframe = false;
                }
            }
            Err(TrySendError::Full(_)) => {
                // Skip to the next keyframe so the client never decodes a broken reference.
                state.waiting_for_keyframe = true;
                self.congested.store(true, Ordering::Release);
                self.request_keyframe();
            }
            Err(TrySendError::Disconnected(_)) => state.subscriber = None,
        }
    }

    pub fn publish_audio(&self, pts_us: u64, data: Vec<u8>) {
        if self.paused.load(Ordering::Acquire) {
            return;
        }
        let state = self.state.lock().unwrap();
        if let Some(sender) = &state.subscriber {
            let _ = sender.try_send(Outgoing::Audio {
                pts_us,
                data: data.into(),
            });
        }
    }
}

pub enum Next {
    Encode {
        frame: Arc<Nv12Frame>,
        keyframe: bool,
    },
    Stop,
}

pub struct FramePump {
    slot: Arc<FrameSlot>,
    hub: Arc<Hub>,
    stop: Arc<AtomicBool>,
    interval: Duration,
    keyframe_every: Duration,
    next_due: Instant,
    last_keyframe: Instant,
    repeats_left: u32,
}

const POLL: Duration = Duration::from_millis(50);
const FLUSH_REPEATS: u32 = 4;

impl FramePump {
    pub fn new(
        slot: Arc<FrameSlot>,
        hub: Arc<Hub>,
        stop: Arc<AtomicBool>,
        fps: u32,
        keyframe_every: Duration,
    ) -> Self {
        let now = Instant::now();
        Self {
            slot,
            hub,
            stop,
            interval: Duration::from_secs(1) / fps.max(1),
            keyframe_every,
            next_due: now,
            last_keyframe: now,
            repeats_left: 0,
        }
    }

    pub fn set_fps(&mut self, fps: u32) {
        self.interval = Duration::from_secs(1) / fps.max(1);
    }

    pub fn wait_next(&mut self) -> Next {
        loop {
            if self.stop.load(Ordering::Acquire) {
                return Next::Stop;
            }
            let now = Instant::now();
            if now < self.next_due {
                std::thread::sleep(self.next_due - now);
            }
            let wait = if self.repeats_left > 0 {
                self.interval
            } else {
                POLL
            };
            let (frame, repeat) = match self.slot.wait(wait) {
                SlotWait::Closed => return Next::Stop,
                SlotWait::Fresh(frame) => (frame, false),
                // Static screen: re-encode the last frame for a client that just joined.
                SlotWait::Timeout(Some(frame)) if self.hub.keyframe_requested() => (frame, false),
                SlotWait::Timeout(Some(frame)) if self.repeats_left > 0 => (frame, true),
                SlotWait::Timeout(_) => continue,
            };
            if !self.hub.has_subscriber() {
                self.repeats_left = 0;
                continue;
            }
            self.repeats_left = if repeat {
                self.repeats_left - 1
            } else {
                FLUSH_REPEATS
            };
            let now = Instant::now();
            let keyframe = self.hub.take_keyframe_request()
                || now.duration_since(self.last_keyframe) >= self.keyframe_every;
            if keyframe {
                self.last_keyframe = now;
            }
            self.next_due = now + self.interval;
            return Next::Encode { frame, keyframe };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::sync_channel;

    const IDR: &[u8] = &[
        0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3,
    ];
    const IDR_ONLY: &[u8] = &[0, 0, 0, 1, 0x65, 4];
    const P: &[u8] = &[0, 0, 0, 1, 0x41, 5];

    fn frame() -> Nv12Frame {
        Nv12Frame {
            width: 2,
            height: 2,
            data: vec![0; 6],
        }
    }

    #[test]
    fn new_subscriber_waits_for_keyframe_with_parameter_sets() {
        let hub = Hub::default();
        hub.set_video_format(VideoFormat {
            width: 2,
            height: 2,
            fps: 30,
        });
        hub.publish_video(0, IDR.to_vec()); // caches SPS/PPS, nobody listening
        let (tx, rx) = sync_channel(8);
        hub.attach(tx);
        assert!(matches!(
            rx.try_recv().unwrap(),
            Outgoing::Control(ServerMessage::VideoFormat { width: 2, .. })
        ));
        assert!(hub.take_keyframe_request());
        hub.publish_video(1, P.to_vec());
        assert!(rx.try_recv().is_err(), "P-frame before keyframe is dropped");
        hub.publish_video(2, IDR_ONLY.to_vec());
        match rx.try_recv().unwrap() {
            Outgoing::Video { keyframe, data, .. } => {
                assert!(keyframe);
                assert!(nal::has_parameter_sets(&data), "SPS/PPS prepended");
            }
            _ => panic!("expected video"),
        }
        hub.publish_video(3, P.to_vec());
        assert!(matches!(
            rx.try_recv().unwrap(),
            Outgoing::Video {
                keyframe: false,
                ..
            }
        ));
        assert_eq!(hub.frames_sent(), 2);
    }

    #[test]
    fn full_queue_drops_until_keyframe() {
        let hub = Hub::default();
        let (tx, rx) = sync_channel(1);
        hub.attach(tx);
        hub.take_keyframe_request();
        hub.publish_video(0, IDR.to_vec());
        hub.publish_video(1, P.to_vec()); // queue full -> dropped
        assert!(hub.take_keyframe_request());
        rx.try_recv().unwrap();
        hub.publish_video(2, P.to_vec());
        assert!(rx.try_recv().is_err());
        assert!(hub.take_congestion(), "overflow is reported once");
        assert!(!hub.take_congestion());
    }

    #[test]
    fn paused_hub_publishes_nothing_and_resumes_with_a_keyframe() {
        let hub = Hub::default();
        let (tx, rx) = sync_channel(8);
        hub.attach(tx);
        hub.publish_video(0, IDR.to_vec());
        assert!(matches!(rx.try_recv().unwrap(), Outgoing::Video { .. }));
        hub.set_paused(true);
        hub.take_keyframe_request();
        hub.publish_video(1, P.to_vec());
        hub.publish_audio(1, vec![0; 4]);
        assert!(rx.try_recv().is_err());
        hub.set_paused(false);
        assert!(hub.take_keyframe_request());
        hub.publish_video(2, P.to_vec());
        assert!(rx.try_recv().is_err(), "waits for the keyframe");
        hub.publish_video(3, IDR.to_vec());
        assert!(matches!(
            rx.try_recv().unwrap(),
            Outgoing::Video { keyframe: true, .. }
        ));
    }

    #[test]
    fn detach_resets_settings() {
        let hub = Hub::default();
        let (tx, _rx) = sync_channel(8);
        hub.attach(tx);
        hub.set_settings(StreamSettings {
            bitrate_kbps: 5_000,
            ..StreamSettings::default()
        });
        hub.set_paused(true);
        hub.detach();
        assert_eq!(hub.settings(), StreamSettings::default());
        assert!(!hub.paused.load(Ordering::Acquire));
    }

    #[test]
    fn pump_repeats_last_frame_for_new_client() {
        let slot = Arc::new(FrameSlot::default());
        let hub = Arc::new(Hub::default());
        let stop = Arc::new(AtomicBool::new(false));
        let mut pump = FramePump::new(
            slot.clone(),
            hub.clone(),
            stop.clone(),
            60,
            Duration::from_secs(60),
        );
        slot.push(frame());
        let (tx, _rx) = sync_channel(8);
        hub.attach(tx);
        match pump.wait_next() {
            Next::Encode { keyframe, .. } => assert!(keyframe),
            Next::Stop => panic!("stopped"),
        }
        // Static screen, new keyframe request: the old frame is reused.
        hub.request_keyframe();
        match pump.wait_next() {
            Next::Encode { keyframe, .. } => assert!(keyframe),
            Next::Stop => panic!("stopped"),
        }
        slot.close();
        assert!(matches!(pump.wait_next(), Next::Stop));
    }

    #[test]
    fn static_keyframe_is_followed_by_flush_repeats_then_nothing() {
        let slot = Arc::new(FrameSlot::default());
        let hub = Arc::new(Hub::default());
        let stop = Arc::new(AtomicBool::new(false));
        let mut pump = FramePump::new(
            slot.clone(),
            hub.clone(),
            stop.clone(),
            120,
            Duration::from_secs(60),
        );
        let (tx, _rx) = sync_channel(8);
        hub.attach(tx);
        slot.push(frame());
        let keyframes: Vec<bool> = (0..=FLUSH_REPEATS)
            .map(|_| match pump.wait_next() {
                Next::Encode { keyframe, .. } => keyframe,
                Next::Stop => panic!("stopped"),
            })
            .collect();
        assert!(keyframes[0], "the requested keyframe comes first");
        assert!(keyframes[1..].iter().all(|keyframe| !keyframe));

        let stopper = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                stop.store(true, Ordering::Release);
            })
        };
        assert!(
            matches!(pump.wait_next(), Next::Stop),
            "nothing more on a static screen"
        );
        stopper.join().unwrap();
    }
}
