use crate::secret;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

const IDENTITY_FILE: &str = "identity.json";
const DEVICES_FILE: &str = "devices.json";
pub const MAX_DEVICES: usize = 32;

pub fn fingerprint(der: &[u8]) -> String {
    to_hex(&Sha256::digest(der))
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

pub struct Identity {
    pub cert_der: Vec<u8>,
    pub key_der: Zeroizing<Vec<u8>>,
    pub fingerprint: String,
}

impl Identity {
    pub fn generate(name: &str) -> Result<Self, String> {
        let key = rcgen::KeyPair::generate().map_err(|error| error.to_string())?;
        let mut params = rcgen::CertificateParams::new(vec![name.to_string()])
            .map_err(|error| error.to_string())?;
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, name);
        let cert = params
            .self_signed(&key)
            .map_err(|error| error.to_string())?;
        let cert_der = cert.der().to_vec();
        Ok(Self {
            fingerprint: fingerprint(&cert_der),
            cert_der,
            key_der: Zeroizing::new(key.serialize_der()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedDevice {
    pub fingerprint: String,
    pub name: String,
    pub paired_at_unix: u64,
    pub last_seen_unix: u64,
}

#[derive(Serialize, Deserialize)]
struct IdentityFile {
    version: u32,
    cert: String,
    key: String,
}

pub struct Store {
    dir: Option<PathBuf>,
    devices: Vec<PairedDevice>,
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temp = path.with_extension("tmp");
    {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temp)
            .map_err(|error| format!("cannot write {}: {error}", temp.display()))?;
        file.write_all(bytes).map_err(|error| error.to_string())?;
        file.sync_all().map_err(|error| error.to_string())?;
    }
    std::fs::rename(&temp, path).map_err(|error| format!("cannot save {}: {error}", path.display()))
}

impl Store {
    pub fn open(dir: Option<PathBuf>, name: &str) -> Result<(Self, Identity), String> {
        let Some(dir) = dir else {
            return Ok((
                Self {
                    dir: None,
                    devices: Vec::new(),
                },
                Identity::generate(name)?,
            ));
        };
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        let identity = Self::load_identity(&dir).or_else(|error| {
            if dir.join(IDENTITY_FILE).exists() {
                log::warn!("identity could not be read ({error}); making a new one");
            }
            let identity = Identity::generate(name)?;
            Self::save_identity(&dir, &identity)?;
            Ok::<_, String>(identity)
        })?;
        let devices = std::fs::read(dir.join(DEVICES_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Ok((
            Self {
                dir: Some(dir),
                devices,
            },
            identity,
        ))
    }

    fn load_identity(dir: &Path) -> Result<Identity, String> {
        let bytes = std::fs::read(dir.join(IDENTITY_FILE)).map_err(|error| error.to_string())?;
        let file: IdentityFile =
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        let cert_der = from_hex(&file.cert).ok_or("bad certificate")?;
        let sealed = from_hex(&file.key).ok_or("bad key")?;
        let key_der = Zeroizing::new(secret::unprotect(&sealed)?);
        rcgen::KeyPair::try_from(key_der.as_slice()).map_err(|error| error.to_string())?;
        Ok(Identity {
            fingerprint: fingerprint(&cert_der),
            cert_der,
            key_der,
        })
    }

    fn save_identity(dir: &Path, identity: &Identity) -> Result<(), String> {
        let file = IdentityFile {
            version: 1,
            cert: to_hex(&identity.cert_der),
            key: to_hex(&secret::protect(&identity.key_der)?),
        };
        let json = serde_json::to_vec_pretty(&file).map_err(|error| error.to_string())?;
        write_private(&dir.join(IDENTITY_FILE), &json)
    }

    fn save_devices(&self) {
        let Some(dir) = &self.dir else { return };
        let saved = serde_json::to_vec_pretty(&self.devices)
            .map_err(|error| error.to_string())
            .and_then(|json| write_private(&dir.join(DEVICES_FILE), &json));
        if let Err(error) = saved {
            log::error!("paired devices could not be saved: {error}");
        }
    }

    pub fn devices(&self) -> &[PairedDevice] {
        &self.devices
    }

    pub fn is_paired(&self, fingerprint: &str) -> bool {
        self.devices
            .iter()
            .any(|device| device.fingerprint == fingerprint)
    }

    pub fn add(&mut self, fingerprint: &str, name: &str) {
        let now = unix_now();
        self.devices
            .retain(|device| device.fingerprint != fingerprint);
        if self.devices.len() >= MAX_DEVICES {
            self.devices.sort_by_key(|device| device.last_seen_unix);
            self.devices.remove(0);
        }
        self.devices.push(PairedDevice {
            fingerprint: fingerprint.to_string(),
            name: name.chars().take(64).collect(),
            paired_at_unix: now,
            last_seen_unix: now,
        });
        self.save_devices();
    }

    pub fn touch(&mut self, fingerprint: &str) {
        if let Some(device) = self
            .devices
            .iter_mut()
            .find(|device| device.fingerprint == fingerprint)
        {
            device.last_seen_unix = unix_now();
            self.save_devices();
        }
    }

    pub fn forget(&mut self, fingerprint: &str) -> bool {
        let before = self.devices.len();
        self.devices
            .retain(|device| device.fingerprint != fingerprint);
        let removed = self.devices.len() != before;
        if removed {
            self.save_devices();
        }
        removed
    }

    pub fn forget_all(&mut self) {
        self.devices.clear();
        self.save_devices();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xenon-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn identity_and_devices_survive_restart() {
        let dir = temp_dir("restart");
        let (mut store, identity) = Store::open(Some(dir.clone()), "Xenon").unwrap();
        assert_eq!(identity.fingerprint.len(), 64);
        store.add("aa", "Phone");
        let (store, again) = Store::open(Some(dir.clone()), "Xenon").unwrap();
        assert_eq!(again.fingerprint, identity.fingerprint);
        assert!(store.is_paired("aa"));
        assert_eq!(store.devices()[0].name, "Phone");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn forget_and_cap() {
        let (mut store, _) = Store::open(None, "Xenon").unwrap();
        for index in 0..MAX_DEVICES + 3 {
            store.add(&format!("{index:02}"), "device");
        }
        assert_eq!(store.devices().len(), MAX_DEVICES);
        assert!(store.forget("34"));
        assert!(!store.forget("34"));
        store.forget_all();
        assert!(store.devices().is_empty());
    }

    #[test]
    fn hex_round_trip() {
        assert_eq!(from_hex(&to_hex(&[0, 255, 16])).unwrap(), vec![0, 255, 16]);
        assert!(from_hex("abc").is_none());
        assert!(from_hex("zz").is_none());
    }
}
