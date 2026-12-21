//! Xenon remote play engine.

pub mod api;
pub mod app;
pub mod bitrate;
pub mod capi;
pub mod client;
pub mod color;
pub mod config;
pub mod discovery;
pub mod engine;
pub mod geometry;
pub mod hub;
pub mod input;
pub mod nal;
pub mod netpolicy;
pub mod pairing;
pub mod protocol;
pub mod secret;
pub mod server;
pub mod store;
pub mod tls;

#[cfg(windows)]
mod win;

pub use config::StreamConfig;
pub use engine::{Engine, EngineOptions, EngineState};

use std::sync::Arc;

pub fn platform_backend() -> Arc<dyn engine::Backend> {
    #[cfg(windows)]
    {
        init_process_dpi_awareness();
        Arc::new(win::WindowsBackend)
    }
    #[cfg(not(windows))]
    {
        Arc::new(engine::UnsupportedBackend)
    }
}

pub fn init_process_dpi_awareness() {
    #[cfg(windows)]
    win::window::init_process_dpi_awareness();
}
