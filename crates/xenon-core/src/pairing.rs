use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub const CLIENT_ID: &[u8] = b"xenon-client";
pub const SERVER_ID: &[u8] = b"xenon-server";
pub const MAX_FAILURES: u32 = 5;
pub const PIN_DIGITS: usize = 6;
pub const DEFAULT_TTL: Duration = Duration::from_secs(120);
pub const MAX_TTL: Duration = Duration::from_secs(600);

type HmacSha256 = Hmac<Sha256>;

pub fn generate_pin() -> Zeroizing<String> {
    let mut bytes = [0_u8; 8];
    getrandom::fill(&mut bytes).expect("system random number generator failed");
    Zeroizing::new(format!("{:06}", u64::from_le_bytes(bytes) % 1_000_000))
}

pub struct ConfirmKeys {
    client: Zeroizing<[u8; 32]>,
    server: Zeroizing<[u8; 32]>,
}

fn transcript(msg_a: &[u8], msg_b: &[u8], server_fp: &str, client_fp: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"xenon-pair-v1");
    for part in [msg_a, msg_b, server_fp.as_bytes(), client_fp.as_bytes()] {
        hash.update((part.len() as u32).to_be_bytes());
        hash.update(part);
    }
    hash.finalize().into()
}

impl ConfirmKeys {
    fn derive(shared: &[u8], transcript: &[u8; 32]) -> Self {
        let mut okm = Zeroizing::new([0_u8; 64]);
        Hkdf::<Sha256>::new(Some(transcript), shared)
            .expand(b"xenon confirm keys", okm.as_mut())
            .expect("64 bytes is a valid HKDF length");
        let mut client = Zeroizing::new([0_u8; 32]);
        let mut server = Zeroizing::new([0_u8; 32]);
        client.copy_from_slice(&okm[..32]);
        server.copy_from_slice(&okm[32..]);
        Self { client, server }
    }

    fn mac(key: &[u8; 32], label: &[u8]) -> Vec<u8> {
        let mut mac = HmacSha256::new_from_slice(key).expect("any key length works");
        mac.update(label);
        mac.finalize().into_bytes().to_vec()
    }

    pub fn client_mac(&self) -> Vec<u8> {
        Self::mac(&self.client, b"client confirms")
    }

    pub fn server_mac(&self) -> Vec<u8> {
        Self::mac(&self.server, b"server confirms")
    }

    fn verify(key: &[u8; 32], label: &[u8], tag: &[u8]) -> bool {
        let mut mac = HmacSha256::new_from_slice(key).expect("any key length works");
        mac.update(label);
        mac.verify_slice(tag).is_ok()
    }

    pub fn verify_client(&self, tag: &[u8]) -> bool {
        Self::verify(&self.client, b"client confirms", tag)
    }

    pub fn verify_server(&self, tag: &[u8]) -> bool {
        Self::verify(&self.server, b"server confirms", tag)
    }
}

pub struct ServerPairing {
    state: Spake2<Ed25519Group>,
    msg_b: Vec<u8>,
}

impl ServerPairing {
    pub fn start(pin: &str) -> Self {
        let (state, msg_b) = Spake2::<Ed25519Group>::start_b(
            &Password::new(pin.as_bytes()),
            &Identity::new(CLIENT_ID),
            &Identity::new(SERVER_ID),
        );
        Self { state, msg_b }
    }

    pub fn message(&self) -> &[u8] {
        &self.msg_b
    }

    pub fn finish(self, msg_a: &[u8], server_fp: &str, client_fp: &str) -> Option<ConfirmKeys> {
        let shared = Zeroizing::new(self.state.finish(msg_a).ok()?);
        let transcript = transcript(msg_a, &self.msg_b, server_fp, client_fp);
        Some(ConfirmKeys::derive(&shared, &transcript))
    }
}

pub struct ClientPairing {
    state: Spake2<Ed25519Group>,
    msg_a: Vec<u8>,
}

impl ClientPairing {
    pub fn start(pin: &str) -> Self {
        let (state, msg_a) = Spake2::<Ed25519Group>::start_a(
            &Password::new(pin.trim().as_bytes()),
            &Identity::new(CLIENT_ID),
            &Identity::new(SERVER_ID),
        );
        Self { state, msg_a }
    }

    pub fn message(&self) -> &[u8] {
        &self.msg_a
    }

    pub fn finish(self, msg_b: &[u8], server_fp: &str, client_fp: &str) -> Option<ConfirmKeys> {
        let shared = Zeroizing::new(self.state.finish(msg_b).ok()?);
        let transcript = transcript(&self.msg_a, msg_b, server_fp, client_fp);
        Some(ConfirmKeys::derive(&shared, &transcript))
    }
}

pub struct PairingWindow {
    pin: Zeroizing<String>,
    expires: Instant,
    failures: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum WindowState {
    Open,
    Closed,
}

impl PairingWindow {
    pub fn open(ttl: Duration) -> Self {
        Self {
            pin: generate_pin(),
            expires: Instant::now() + ttl.min(MAX_TTL),
            failures: 0,
        }
    }

    pub fn pin(&self) -> &str {
        &self.pin
    }

    pub fn remaining(&self) -> Duration {
        self.expires.saturating_duration_since(Instant::now())
    }

    pub fn state(&self, now: Instant) -> WindowState {
        if now >= self.expires || self.failures >= MAX_FAILURES {
            WindowState::Closed
        } else {
            WindowState::Open
        }
    }

    pub fn record_failure(&mut self) -> WindowState {
        self.failures += 1;
        self.state(Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(client_pin: &str, server_pin: &str, client_sees: &str) -> (bool, bool) {
        let server_fp = "server-fp";
        let client_fp = "client-fp";
        let client = ClientPairing::start(client_pin);
        let server = ServerPairing::start(server_pin);
        let msg_a = client.message().to_vec();
        let msg_b = server.message().to_vec();
        let server_keys = server.finish(&msg_a, server_fp, client_fp).unwrap();
        let client_keys = client.finish(&msg_b, client_sees, client_fp).unwrap();
        let server_accepts = server_keys.verify_client(&client_keys.client_mac());
        let client_accepts = client_keys.verify_server(&server_keys.server_mac());
        (server_accepts, client_accepts)
    }

    #[test]
    fn same_pin_pairs() {
        assert_eq!(run("482913", "482913", "server-fp"), (true, true));
    }

    #[test]
    fn wrong_pin_fails_both_ways() {
        assert_eq!(run("482914", "482913", "server-fp"), (false, false));
    }

    #[test]
    fn man_in_the_middle_certificate_fails() {
        // The client saw a different engine certificate than the real one.
        assert_eq!(run("482913", "482913", "attacker-fp"), (false, false));
    }

    #[test]
    fn window_closes_after_failures_or_time() {
        let mut window = PairingWindow::open(DEFAULT_TTL);
        assert_eq!(window.pin().len(), PIN_DIGITS);
        for _ in 1..MAX_FAILURES {
            assert_eq!(window.record_failure(), WindowState::Open);
        }
        assert_eq!(window.record_failure(), WindowState::Closed);
        let short = PairingWindow::open(Duration::from_millis(0));
        assert_eq!(short.state(Instant::now()), WindowState::Closed);
    }
}
