use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 48010;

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
        }
    }
}

fn default_server_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "Xenon".into())
}

impl StreamConfig {
    pub fn from_json(json: Option<&str>) -> Result<Self, String> {
        let config: Self = match json.map(str::trim).filter(|json| !json.is_empty()) {
            Some(json) => serde_json::from_str(json).map_err(|error| error.to_string())?,
            None => Self::default(),
        };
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
    fn rejects_bad_values() {
        assert!(StreamConfig::from_json(Some(r#"{"fps":0}"#)).is_err());
        assert!(StreamConfig::from_json(Some(r#"{"serverName":""}"#)).is_err());
        assert!(StreamConfig::from_json(Some(r#"{"typo":1}"#)).is_err());
        assert!(StreamConfig::from_json(Some("not json")).is_err());
    }
}
