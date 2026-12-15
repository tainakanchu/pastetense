//! Transport abstraction: moves opaque encrypted envelopes between devices.

use std::future::Future;

use serde::{Deserialize, Serialize};

/// One sealed op. Everything a server / shared folder ever sees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    /// Sender device id.
    pub d: String,
    /// Sender's sequence number (strictly increasing per device).
    pub s: u64,
    /// base64(nonce || ciphertext).
    pub c: String,
}

#[derive(Debug, Default)]
pub struct Incoming {
    pub envelopes: Vec<Envelope>,
    /// Opaque position to persist once `envelopes` are applied; passed back to the
    /// transport's constructor on the next start.
    pub checkpoint: Option<String>,
    /// Peers asked everyone to re-send full state (relay retention was exceeded).
    pub resync_requested: bool,
    /// Transport (re)connected: a good moment to retry pending pushes.
    pub connected: bool,
}

pub trait Transport: Send + 'static {
    /// Stable short name; used for per-transport bookkeeping keys.
    fn name(&self) -> &'static str;

    /// Durably hand over envelopes. On `Ok`, all of them are stored remotely.
    fn push(&mut self, envelopes: Vec<Envelope>)
        -> impl Future<Output = Result<(), String>> + Send;

    /// Wait for the next incoming batch. Must be cancel-safe (used in `select!`).
    fn recv(&mut self) -> impl Future<Output = Result<Incoming, String>> + Send;
}
