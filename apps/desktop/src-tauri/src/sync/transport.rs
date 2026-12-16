//! Transport abstraction: moves opaque encrypted envelopes between devices.

use std::future::Future;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// One sealed op. Everything the relay / Google Drive ever sees.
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
    /// Transport (re)connected / reached its server: a good moment to retry pending pushes.
    pub connected: bool,
    /// A full poll completed (polling transports): counts as "last synced".
    pub synced: bool,
}

pub trait Transport: Send + 'static {
    /// Stable short name; used for per-transport bookkeeping keys.
    fn name(&self) -> &'static str;

    /// Durably hand over envelopes. On `Ok`, all of them are stored remotely.
    fn push(&mut self, envelopes: Vec<Envelope>)
        -> impl Future<Output = Result<(), String>> + Send;

    /// Wait this long after a local change before pushing (coalesces bursts).
    fn push_debounce(&self) -> Duration {
        Duration::ZERO
    }

    /// The engine queued a full-state snapshot as outbox seqs `first..=last`
    /// (after `Incoming::resync_requested`, or at start). `None`: nothing to send.
    fn snapshot_queued(&mut self, _range: Option<(u64, u64)>) {}

    /// Wait for the next incoming batch. Must be cancel-safe (used in `select!`).
    fn recv(&mut self) -> impl Future<Output = Result<Incoming, String>> + Send;

    /// Whether this transport stores image blobs (Drive only; the relay's
    /// messages are capped at 1 MiB).
    fn blobs(&self) -> bool {
        false
    }

    /// Store a sealed blob under `id` unless one is there already. Returns
    /// true if this call created it (the caller then owns it).
    fn put_blob(
        &mut self,
        _id: &str,
        _sealed: Vec<u8>,
    ) -> impl Future<Output = Result<bool, String>> + Send {
        async { Err("blobs unsupported".to_string()) }
    }

    /// The sealed blob `id`, or `None` if it does not exist (yet / any more).
    fn get_blob(
        &mut self,
        _id: &str,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, String>> + Send {
        async { Ok(None) }
    }

    /// Delete blob `id` if this device created it.
    fn delete_blob(&mut self, _id: &str) -> impl Future<Output = Result<(), String>> + Send {
        async { Ok(()) }
    }
}
