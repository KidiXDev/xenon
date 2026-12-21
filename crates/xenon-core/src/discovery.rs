use crate::netpolicy;
use crate::protocol::{DISCOVERY_PROBE, PROTOCOL_VERSION};
use crate::server::ServerStatus;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAX_REPLIES_PER_SECOND: u32 = 20;

pub struct Discovery {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    local_addr: SocketAddr,
}

impl Discovery {
    pub fn start(
        bind: SocketAddr,
        stream_port: u16,
        server_name: String,
        id: String,
        status: Arc<ServerStatus>,
    ) -> io::Result<Self> {
        let socket = UdpSocket::bind(bind)?;
        socket.set_read_timeout(Some(Duration::from_millis(200)))?;
        let local_addr = socket.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("xenon-discovery".into())
                .spawn(move || {
                    let mut buffer = [0_u8; 64];
                    let mut window = Instant::now();
                    let mut replies = 0;
                    while !stop.load(Ordering::Acquire) {
                        let Ok((size, peer)) = socket.recv_from(&mut buffer) else {
                            continue;
                        };
                        if &buffer[..size] != DISCOVERY_PROBE
                            || !netpolicy::is_local_peer(peer.ip())
                        {
                            continue;
                        }
                        if window.elapsed() >= Duration::from_secs(1) {
                            window = Instant::now();
                            replies = 0;
                        }
                        if replies >= MAX_REPLIES_PER_SECOND {
                            continue;
                        }
                        replies += 1;
                        let reply = serde_json::json!({
                            "service": "xenon",
                            "version": PROTOCOL_VERSION,
                            "name": server_name,
                            "id": id,
                            "port": stream_port,
                            "busy": status.client().is_some(),
                        })
                        .to_string();
                        let _ = socket.send_to(reply.as_bytes(), peer);
                    }
                })?
        };
        Ok(Self {
            stop,
            thread: Some(thread),
            local_addr,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub fn lan_address() -> Option<std::net::IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified() && netpolicy::is_local_peer(ip)).then_some(ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_probe() {
        let status = Arc::new(ServerStatus::default());
        let discovery = Discovery::start(
            "127.0.0.1:0".parse().unwrap(),
            48010,
            "PC".into(),
            "abcd".into(),
            status,
        )
        .unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client.send_to(b"hello?", discovery.local_addr()).unwrap();
        client
            .send_to(DISCOVERY_PROBE, discovery.local_addr())
            .unwrap();
        let mut buffer = [0_u8; 512];
        let (size, _) = client.recv_from(&mut buffer).unwrap();
        let reply: serde_json::Value = serde_json::from_slice(&buffer[..size]).unwrap();
        assert_eq!(reply["port"], 48010);
        assert_eq!(reply["id"], "abcd");
        assert_eq!(reply["busy"], false);
    }
}
