use crate::protocol::ServerMessage;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;

pub const MAX_IN_FLIGHT: usize = 16;
pub const REPLY_CHUNK: usize = 64 * 1024;
const MAX_WAITING_REQUESTS: usize = 64;

/// A phone request waiting for the controlling app.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AppRequest {
    pub id: u32,
    pub client: String,
    pub body: Value,
}

#[derive(Default)]
struct Link {
    client: String,
    in_flight: HashSet<u32>,
    requests: VecDeque<AppRequest>,
    outgoing: VecDeque<ServerMessage>,
}

/// Relays app JSON between the connected phone and the controlling app.
/// Xenon never looks inside the bodies.
#[derive(Default)]
pub struct AppChannel {
    link: Mutex<Option<Link>>,
}

fn chunks(id: u32, body: &[u8]) -> impl Iterator<Item = ServerMessage> + '_ {
    let count = body.len().div_ceil(REPLY_CHUNK).max(1);
    (0..count).map(move |index| {
        let start = index * REPLY_CHUNK;
        ServerMessage::AppReply {
            id,
            more: index + 1 < count,
            chunk: body[start..(start + REPLY_CHUNK).min(body.len())].to_vec(),
        }
    })
}

impl AppChannel {
    pub fn open(&self, client: &str) {
        *self.link.lock().unwrap() = Some(Link {
            client: client.to_string(),
            ..Link::default()
        });
    }

    pub fn close(&self) {
        *self.link.lock().unwrap() = None;
    }

    /// Queues a phone request for the app, or answers it at once when it can't be relayed.
    pub fn request(&self, id: u32, body: &[u8]) {
        let mut guard = self.link.lock().unwrap();
        let Some(link) = guard.as_mut() else { return };
        let refusal = match serde_json::from_slice::<Value>(body) {
            Err(_) => Some("bad request"),
            Ok(_) if link.in_flight.contains(&id) => Some("duplicate id"),
            Ok(_) if link.in_flight.len() >= MAX_IN_FLIGHT => Some("busy"),
            Ok(body) if link.requests.len() < MAX_WAITING_REQUESTS => {
                link.in_flight.insert(id);
                link.requests.push_back(AppRequest {
                    id,
                    client: link.client.clone(),
                    body,
                });
                None
            }
            Ok(_) => Some("busy"),
        };
        if let Some(code) = refusal {
            let reply = json!({ "error": { "code": code, "message": code } }).to_string();
            link.outgoing.extend(chunks(id, reply.as_bytes()));
        }
    }

    pub fn take_requests(&self) -> Vec<AppRequest> {
        self.link
            .lock()
            .unwrap()
            .as_mut()
            .map(|link| link.requests.drain(..).collect())
            .unwrap_or_default()
    }

    /// Returns false when the request is unknown: answered, late, or from a phone that left.
    pub fn reply(&self, id: u32, body: &Value) -> bool {
        let mut guard = self.link.lock().unwrap();
        let Some(link) = guard.as_mut() else {
            return false;
        };
        if !link.in_flight.remove(&id) {
            return false;
        }
        link.outgoing
            .extend(chunks(id, body.to_string().as_bytes()));
        true
    }

    pub fn event(&self, body: &Value) -> bool {
        let mut guard = self.link.lock().unwrap();
        let Some(link) = guard.as_mut() else {
            return false;
        };
        link.outgoing.push_back(ServerMessage::AppEvent {
            body: body.to_string().into_bytes(),
        });
        true
    }

    pub fn next_message(&self) -> Option<ServerMessage> {
        self.link.lock().unwrap().as_mut()?.outgoing.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply_bytes(channel: &AppChannel) -> (Vec<u8>, usize) {
        let mut body = Vec::new();
        let mut parts = 0;
        while let Some(ServerMessage::AppReply { more, chunk, .. }) = channel.next_message() {
            body.extend(chunk);
            parts += 1;
            if !more {
                break;
            }
        }
        (body, parts)
    }

    #[test]
    fn relays_requests_and_chunks_large_replies() {
        let channel = AppChannel::default();
        channel.open("phone");
        channel.request(1, br#"{"method":"game.get","id":"x"}"#);
        let requests = channel.take_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].client, "phone");
        assert_eq!(requests[0].body["method"], "game.get");

        let big = json!({ "text": "a".repeat(REPLY_CHUNK * 2) });
        assert!(channel.reply(1, &big));
        let (body, parts) = reply_bytes(&channel);
        assert_eq!(parts, 3);
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), big);
        assert!(!channel.reply(1, &big), "a second reply is dropped");
    }

    #[test]
    fn answers_busy_past_the_in_flight_cap() {
        let channel = AppChannel::default();
        channel.open("phone");
        for id in 0..=MAX_IN_FLIGHT as u32 {
            channel.request(id, b"{}");
        }
        assert_eq!(channel.take_requests().len(), MAX_IN_FLIGHT);
        let (body, _) = reply_bytes(&channel);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
            "busy"
        );

        assert!(channel.reply(0, &json!(null)));
        channel.request(99, b"{}");
        assert_eq!(
            channel.take_requests().len(),
            1,
            "a slot frees up after a reply"
        );
    }

    #[test]
    fn rejects_bad_json_and_drops_everything_when_the_phone_leaves() {
        let channel = AppChannel::default();
        assert!(!channel.event(&json!({})));
        channel.request(1, b"{}");
        assert!(
            channel.take_requests().is_empty(),
            "no phone, nothing relayed"
        );

        channel.open("phone");
        channel.request(2, b"not json");
        let (body, _) = reply_bytes(&channel);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["error"]["code"],
            "bad request"
        );

        channel.request(3, b"{}");
        channel.close();
        assert!(
            !channel.reply(3, &json!({})),
            "late reply for a phone that left"
        );
        assert!(channel.next_message().is_none());
    }
}
