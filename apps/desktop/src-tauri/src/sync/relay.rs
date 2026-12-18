//! WebSocket relay transport (instant sync via `packages/sync-relay`).
//!
//! Protocol (JSON text frames):
//! - client → `hello{v, cursor, device, auth}`, `push{id, envelopes}`, `pull{cursor}`, `resync`
//! - server → `deliver{envelopes, cursor, more?, truncated?, resync_at?}`, `ack{id, cursor}`,
//!   `resync{at}`, `error{code, message}`
//! - text `ping` → `pong` is answered by the platform without waking the room.
//!
//! The server only ever sees `group_id`, device ids, sequence numbers and
//! ciphertext. One struct owns the socket (no background task): `recv`
//! (re)connects with exponential backoff, `push` waits for the server's ack.

use std::collections::VecDeque;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::time::{sleep_until, timeout, Instant};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::transport::{Envelope, Incoming, Transport};

const PROTOCOL_VERSION: u32 = 1;
pub const NOT_CONNECTED: &str = "relay: not connected";
const PING_EVERY: Duration = Duration::from_secs(45);
/// No frame (not even a pong) for this long → assume the connection is dead.
const DEAD_AFTER: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const ACK_TIMEOUT: Duration = Duration::from_secs(20);
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// Largest frame we accept from the server.
const MAX_INCOMING: usize = 4 * 1024 * 1024;

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Serialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum ClientMsg<'a> {
    Hello {
        v: u32,
        cursor: u64,
        device: &'a str,
        auth: &'a str,
    },
    Push {
        id: u64,
        envelopes: &'a [Envelope],
    },
    Pull {
        cursor: u64,
    },
    Resync,
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum ServerMsg {
    Deliver {
        envelopes: Vec<Envelope>,
        cursor: u64,
        #[serde(default)]
        more: bool,
        #[serde(default)]
        truncated: bool,
        #[serde(default)]
        resync_at: u64,
    },
    Ack {
        id: u64,
    },
    Resync {
        at: u64,
    },
    Error {
        code: String,
        message: String,
    },
}

#[derive(Serialize, Deserialize, Default)]
struct Checkpoint {
    cursor: u64,
    resync: u64,
}

pub struct RelayTransport {
    url: String,
    device: String,
    auth: String,
    ws: Option<Ws>,
    ckpt: Checkpoint,
    /// Frames received while waiting for an ack, handed out by `recv`.
    queued: VecDeque<Incoming>,
    need_pull: bool,
    next_push_id: u64,
    backoff: Duration,
    retry_at: Option<Instant>,
    last_rx: Instant,
    next_ping: Instant,
}

/// `wss://host[/prefix]` (or http/https) → `wss://host[/prefix]/v1/rooms/<group>/ws`.
pub fn room_url(base: &str, group_id: &str) -> Result<String, String> {
    let base = base.trim().trim_end_matches('/');
    let base = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base.to_string()
    };
    if !(base.starts_with("wss://") || base.starts_with("ws://")) || base.len() < 7 {
        return Err(format!("リレー URL が不正です: {base}"));
    }
    Ok(format!("{base}/v1/rooms/{group_id}/ws"))
}

impl RelayTransport {
    pub fn new(
        base_url: &str,
        group_id: &str,
        device: &str,
        auth: String,
        checkpoint: Option<String>,
    ) -> Result<Self, String> {
        let now = Instant::now();
        Ok(Self {
            url: room_url(base_url, group_id)?,
            device: device.to_string(),
            auth,
            ws: None,
            ckpt: checkpoint
                .and_then(|c| serde_json::from_str(&c).ok())
                .unwrap_or_default(),
            queued: VecDeque::new(),
            need_pull: false,
            next_push_id: 1,
            backoff: BACKOFF_MIN,
            retry_at: None,
            last_rx: now,
            next_ping: now + PING_EVERY,
        })
    }

    fn checkpoint_string(&self) -> Option<String> {
        serde_json::to_string(&self.ckpt).ok()
    }

    async fn send(&mut self, msg: &ClientMsg<'_>) -> Result<(), String> {
        let text = serde_json::to_string(msg).map_err(|e| e.to_string())?;
        let ws = self.ws.as_mut().ok_or(NOT_CONNECTED)?;
        if let Err(e) = ws.send(Message::text(text)).await {
            self.disconnect();
            return Err(format!("relay: {e}"));
        }
        Ok(())
    }

    fn disconnect(&mut self) {
        self.ws = None;
        self.need_pull = false;
        self.retry_at = Some(Instant::now() + self.backoff);
        self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
    }

    async fn connect(&mut self) -> Result<(), String> {
        if let Some(at) = self.retry_at {
            sleep_until(at).await;
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_INCOMING))
            .max_frame_size(Some(MAX_INCOMING));
        let res = timeout(
            CONNECT_TIMEOUT,
            tokio_tungstenite::connect_async_with_config(self.url.as_str(), Some(config), false),
        )
        .await;
        let ws = match res {
            Ok(Ok((ws, _))) => ws,
            Ok(Err(e)) => {
                self.disconnect();
                return Err(format!("relay: {e}"));
            }
            Err(_) => {
                self.disconnect();
                return Err("relay: connect timeout".into());
            }
        };
        self.ws = Some(ws);
        let now = Instant::now();
        self.last_rx = now;
        self.next_ping = now + PING_EVERY;
        let (cursor, device, auth) = (self.ckpt.cursor, self.device.clone(), self.auth.clone());
        self.send(&ClientMsg::Hello {
            v: PROTOCOL_VERSION,
            cursor,
            device: &device,
            auth: &auth,
        })
        .await
    }

    /// Read one frame. Ok(None) = nothing for the caller (pong, ack, ...).
    async fn read_frame(&mut self) -> Result<Option<ServerMsg>, String> {
        enum Ev<T> {
            Frame(T),
            Ping,
            Dead,
        }
        let ws = self.ws.as_mut().ok_or(NOT_CONNECTED)?;
        let deadline = self.last_rx + DEAD_AFTER;
        let ev = tokio::select! {
            f = ws.next() => Ev::Frame(f),
            _ = sleep_until(self.next_ping) => Ev::Ping,
            _ = sleep_until(deadline) => Ev::Dead,
        };
        let frame = match ev {
            Ev::Frame(f) => f,
            Ev::Ping => {
                self.next_ping = Instant::now() + PING_EVERY;
                // Answered by the room's auto-response without waking it up.
                if let Err(e) = ws.send(Message::text("ping")).await {
                    self.disconnect();
                    return Err(format!("relay: {e}"));
                }
                return Ok(None);
            }
            Ev::Dead => {
                self.disconnect();
                return Err("relay: connection timed out".into());
            }
        };
        self.last_rx = Instant::now();
        let text = match frame {
            Some(Ok(Message::Text(t))) => t,
            Some(Ok(Message::Close(_))) | None => {
                self.disconnect();
                return Err("relay: disconnected".into());
            }
            Some(Ok(_)) => return Ok(None),
            Some(Err(e)) => {
                self.disconnect();
                return Err(format!("relay: {e}"));
            }
        };
        if text.as_str() == "pong" {
            return Ok(None);
        }
        match serde_json::from_str::<ServerMsg>(&text) {
            Ok(ServerMsg::Error { code, message }) => {
                self.disconnect();
                if code == "auth" {
                    // Wrong key (sync code) for this room: don't hammer the server.
                    self.retry_at = Some(Instant::now() + BACKOFF_MAX);
                }
                Err(format!("relay: {code}: {message}"))
            }
            Ok(msg) => Ok(Some(msg)),
            Err(e) => Err(format!("relay: bad message: {e}")),
        }
    }

    /// Turn a server message into an `Incoming` (or None if it is not one).
    async fn handle(&mut self, msg: ServerMsg) -> Option<Incoming> {
        match msg {
            ServerMsg::Deliver {
                envelopes,
                cursor,
                more,
                truncated,
                resync_at,
            } => {
                // Successful exchange: the connection is healthy.
                self.backoff = BACKOFF_MIN;
                self.ckpt.cursor = self.ckpt.cursor.max(cursor);
                self.need_pull = more;
                let mut resync_requested = false;
                if resync_at > self.ckpt.resync {
                    self.ckpt.resync = resync_at;
                    resync_requested = true;
                }
                if truncated {
                    // Ops older than the room's retention are gone: ask peers to
                    // re-send their state.
                    let _ = self.send(&ClientMsg::Resync).await;
                }
                Some(Incoming {
                    envelopes,
                    checkpoint: self.checkpoint_string(),
                    resync_requested,
                    ..Default::default()
                })
            }
            ServerMsg::Resync { at } => {
                self.ckpt.resync = self.ckpt.resync.max(at);
                Some(Incoming {
                    checkpoint: self.checkpoint_string(),
                    resync_requested: true,
                    ..Default::default()
                })
            }
            ServerMsg::Ack { .. } | ServerMsg::Error { .. } => None,
        }
    }
}

impl Transport for RelayTransport {
    fn name(&self) -> &'static str {
        "relay"
    }

    async fn push(&mut self, envelopes: Vec<Envelope>) -> Result<(), String> {
        if envelopes.is_empty() {
            return Ok(());
        }
        if self.ws.is_none() {
            return Err(NOT_CONNECTED.into());
        }
        let id = self.next_push_id;
        self.next_push_id += 1;
        self.send(&ClientMsg::Push {
            id,
            envelopes: &envelopes,
        })
        .await?;
        let deadline = Instant::now() + ACK_TIMEOUT;
        loop {
            let msg = match timeout(
                deadline.saturating_duration_since(Instant::now()),
                self.read_frame(),
            )
            .await
            {
                Ok(r) => r?,
                Err(_) => {
                    self.disconnect();
                    return Err("relay: no ack".into());
                }
            };
            match msg {
                Some(ServerMsg::Ack { id: got }) if got == id => return Ok(()),
                Some(other) => {
                    if let Some(inc) = self.handle(other).await {
                        self.queued.push_back(inc);
                    }
                }
                None => {}
            }
        }
    }

    async fn recv(&mut self) -> Result<Incoming, String> {
        if let Some(inc) = self.queued.pop_front() {
            return Ok(inc);
        }
        if self.ws.is_none() {
            self.connect().await?;
            return Ok(Incoming {
                connected: true,
                ..Default::default()
            });
        }
        if self.need_pull {
            self.need_pull = false;
            let cursor = self.ckpt.cursor;
            self.send(&ClientMsg::Pull { cursor }).await?;
        }
        loop {
            if let Some(msg) = self.read_frame().await? {
                if let Some(inc) = self.handle(msg).await {
                    return Ok(inc);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_url_normalizes() {
        assert_eq!(
            room_url("https://relay.example.workers.dev/", "abc").unwrap(),
            "wss://relay.example.workers.dev/v1/rooms/abc/ws"
        );
        assert_eq!(
            room_url("ws://127.0.0.1:8787", "g").unwrap(),
            "ws://127.0.0.1:8787/v1/rooms/g/ws"
        );
        assert!(room_url("relay.example.com", "g").is_err());
        assert!(room_url("", "g").is_err());
    }
}
