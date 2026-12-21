use crate::protocol::StreamSettings;
use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 48010;

/// Fields fixed while the server listens. `attach` can change every other field.
const LISTEN_FIELDS: [&str; 6] = [
    "bind",
    "port",
    "serverName",
    "discovery",
    "allowKeyboard",
    "allowSystemKeys",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum InputMode {
    #[default]
    SendInput,
    PostMessage,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct StreamConfig {
    pub bind: String,
    pub port: u16,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub keyframe_interval_secs: u32,
    pub server_name: String,
    pub discovery: bool,
    pub audio: bool,
    pub allow_keyboard: bool,
    pub allow_system_keys: bool,
    pub input_mode: InputMode,
    pub hardware_encoder: bool,
    pub follow_magpie: bool,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            bind: "0.0.0.0".into(),
            port: DEFAULT_PORT,
            fps: 60,
            bitrate_kbps: 12_000,
            keyframe_interval_secs: 4,
            server_name: default_server_name(),
            discovery: true,
            audio: true,
            allow_keyboard: true,
            allow_system_keys: false,
            input_mode: InputMode::SendInput,
            hardware_encoder: true,
            follow_magpie: false,
        }
    }
}

fn default_server_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "Xenon".into())
}

impl StreamConfig {
    /// The phone's fps and bitrate, clamped to the valid range; zero keeps this config's value.
    pub fn resolve(&self, settings: StreamSettings) -> (u32, u32) {
        let fps = match settings.fps {
            0 => self.fps,
            fps => u32::from(fps).clamp(1, 120),
        };
        let bitrate = match settings.bitrate_kbps {
            0 => self.bitrate_kbps,
            kbps => kbps.clamp(500, 100_000),
        };
        (fps, bitrate)
    }

    pub fn from_json(json: Option<&str>) -> Result<Self, String> {
        let config: Self = match json.map(str::trim).filter(|json| !json.is_empty()) {
            Some(json) => serde_json::from_str(json).map_err(|error| error.to_string())?,
            None => Self::default(),
        };
        config.validate()?;
        Ok(config)
    }

    /// This listen config with the attach-time fields from `json` laid over it.
    pub fn for_attach(&self, json: Option<&str>) -> Result<Self, String> {
        let Some(json) = json.map(str::trim).filter(|json| !json.is_empty()) else {
            return Ok(self.clone());
        };
        let overrides: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(json).map_err(|error| error.to_string())?;
        if let Some(field) = overrides
            .keys()
            .find(|key| LISTEN_FIELDS.contains(&key.as_str()))
        {
            return Err(format!("{field} is set by listen, not attach"));
        }
        let mut merged = serde_json::to_value(self).map_err(|error| error.to_string())?;
        merged
            .as_object_mut()
            .expect("config is an object")
            .extend(overrides);
        let config: Self = serde_json::from_value(merged).map_err(|error| error.to_string())?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(1..=120).contains(&self.fps) {
            return Err("fps must be between 1 and 120".into());
        }
        if !(500..=100_000).contains(&self.bitrate_kbps) {
            return Err("bitrateKbps must be between 500 and 100000".into());
        }
        if !(1..=60).contains(&self.keyframe_interval_secs) {
            return Err("keyframeIntervalSecs must be between 1 and 60".into());
        }
        if self.port == u16::MAX {
            return Err("port must leave room for the discovery port".into());
        }
        if self.server_name.trim().is_empty() || self.server_name.len() > 64 {
            return Err("serverName must be 1 to 64 bytes".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_partial_json() {
        let config =
            StreamConfig::from_json(Some(r#"{"fps":30,"inputMode":"postMessage"}"#)).unwrap();
        assert_eq!(config.fps, 30);
        assert_eq!(config.input_mode, InputMode::PostMessage);
        assert_eq!(config.port, DEFAULT_PORT);
        assert_eq!(StreamConfig::from_json(None).unwrap().fps, 60);
        assert_eq!(StreamConfig::from_json(Some("  ")).unwrap().fps, 60);
    }

    #[test]
    fn resolves_phone_settings_within_bounds() {
        let config = StreamConfig::default();
        assert_eq!(config.resolve(StreamSettings::default()), (60, 12_000));
        let phone = StreamSettings {
            fps: 30,
            bitrate_kbps: 6_000,
            ..StreamSettings::default()
        };
        assert_eq!(config.resolve(phone), (30, 6_000));
        let wild = StreamSettings {
            fps: 255,
            bitrate_kbps: 10,
            ..StreamSettings::default()
        };
        assert_eq!(config.resolve(wild), (120, 500));
    }

    #[test]
    fn attach_overrides_only_stream_fields() {
        let listen = StreamConfig::from_json(Some(r#"{"port":5000,"fps":30}"#)).unwrap();
        assert_eq!(listen.for_attach(None).unwrap(), listen);
        let attached = listen
            .for_attach(Some(r#"{"bitrateKbps":8000,"audio":false}"#))
            .unwrap();
        assert_eq!(attached.port, 5000);
        assert_eq!(attached.fps, 30, "unset fields keep the listen value");
        assert_eq!(attached.bitrate_kbps, 8000);
        assert!(!attached.audio);
        assert!(!attached.follow_magpie, "Magpie following is opt-in");
        assert!(
            listen
                .for_attach(Some(r#"{"followMagpie":true}"#))
                .unwrap()
                .follow_magpie
        );
        assert!(listen.for_attach(Some(r#"{"port":1}"#)).is_err());
        assert!(listen.for_attach(Some(r#"{"fps":0}"#)).is_err());
        assert!(listen.for_attach(Some(r#"{"typo":1}"#)).is_err());
    }

    #[test]
    fn rejects_bad_values() {
        assert!(StreamConfig::from_json(Some(r#"{"fps":0}"#)).is_err());
        assert!(StreamConfig::from_json(Some(r#"{"serverName":""}"#)).is_err());
        assert!(StreamConfig::from_json(Some(r#"{"typo":1}"#)).is_err());
        assert!(StreamConfig::from_json(Some("not json")).is_err());
    }
}
