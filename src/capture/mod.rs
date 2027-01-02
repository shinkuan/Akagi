//! Capture transports — the layer that supplies WebSocket frames to the
//! [`crate::bridge::Bridge`] parser.
//!
//! Two backends today:
//! - [`hudsucker_backend::HudsuckerBackend`] — MITM proxy (legacy, requires
//!   system proxy + CA cert install).
//! - [`chromium::ChromiumBackend`] — controlled Chromium browser, intercepts
//!   WebSocket frames via CDP. No proxy/CA setup.
//!
//! Both implement [`CaptureBackend`] and feed frames through [`flow::FlowBridges`]
//! into the platform bridge, which emits mjai events on [`crate::event_bus::MjaiBus`].

pub mod chromium;
pub mod flow;
pub mod http;
pub mod hudsucker_backend;
pub mod phone;
pub mod telemetry;

use crate::autoplay::AutoplayContext;
use crate::config::Platform;
use crate::event_bus::{MjaiBus, NotifyBus};
use crate::logger::Session;
use anyhow::Result;
use async_trait::async_trait;
use std::sync::Arc;
use tokio::sync::watch;

/// Discriminant exposed in [`CaptureStatus`] / IPC payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureKind {
    Mitm,
    Chromium,
}

impl CaptureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CaptureKind::Mitm => "mitm",
            CaptureKind::Chromium => "chromium",
        }
    }
}

/// Static per-backend descriptor. The supervisor surfaces this in
/// status messages so the UI can show "Running (Chromium @ /usr/bin/google-chrome)"
/// or similar.
#[derive(Debug, Clone)]
pub struct CaptureDescriptor {
    pub kind: CaptureKind,
    /// Human-readable description (listen addr for MITM, executable path
    /// for Chromium). Surface in UI; do not parse.
    pub label: String,
}

/// Long-lived shutdown signal. The supervisor holds the sender and uses or
/// drops it when the user (or a config swap) wants the backend gone.
/// Backends should treat the future returned by [`ShutdownToken::wait`]
/// as a cooperative cancellation point.
#[derive(Clone)]
pub struct ShutdownToken(watch::Receiver<()>);

impl ShutdownToken {
    pub fn new() -> (Self, watch::Sender<()>) {
        let (stop, stopped) = watch::channel(());
        (Self(stopped), stop)
    }

    pub fn is_requested(&self) -> bool {
        self.0.has_changed().unwrap_or(true)
    }

    /// Whether `stop` is the sender for this token.
    pub fn is_from(&self, stop: &watch::Sender<()>) -> bool {
        stop.subscribe().same_channel(&self.0)
    }

    /// Resolves once shutdown has been requested, also if that was before
    /// this call.
    pub async fn wait(&self) {
        let _ = self.0.clone().changed().await;
    }
}

/// Everything a backend needs to push parsed mjai events into the rest of
/// the app. Cheap to clone (all `Arc`/`Sender`/`Notify`).
#[derive(Clone)]
pub struct CaptureCtx {
    pub session: Arc<Session>,
    pub platform: Platform,
    pub mjai_bus: MjaiBus,
    pub notify_bus: NotifyBus,
    /// Shared with the autoplay manager. The chromium backend writes the
    /// per-tab `Page` handle here when it observes a Majsoul WS;
    /// autoplay reads it to dispatch `Input.dispatchMouseEvent`. The
    /// MITM backend simply ignores this — it has no `Page`.
    pub autoplay: Option<Arc<AutoplayContext>>,
    /// What to record of the HTTP traffic this backend intercepts. Both
    /// backends honour it; `static_assets` is chromium-only.
    pub http: crate::config::HttpCaptureConfig,
}

/// A capture transport. Implementors run a long-lived I/O loop until
/// `shutdown` resolves or a fatal error occurs, pushing frames into the
/// bridge layer along the way.
#[async_trait]
pub trait CaptureBackend: Send {
    /// Run the backend. Must end soon after `shutdown`, as the next backend
    /// is only started once this one is gone.
    /// Returns `Ok(())` on clean exit, `Err` otherwise.
    async fn run(self: Box<Self>, ctx: CaptureCtx, shutdown: ShutdownToken) -> Result<()>;

    /// Static description for status reporting. Called once at spawn time
    /// (and again after restart) — must not block.
    fn descriptor(&self) -> CaptureDescriptor;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    #[tokio::test]
    async fn shutdown_requested_before_anyone_waits_is_not_lost() {
        let (shutdown, stop) = ShutdownToken::new();
        let limit = Duration::from_millis(50);
        assert!(timeout(limit, shutdown.wait()).await.is_err());
        assert!(!shutdown.is_requested() && shutdown.is_from(&stop));
        stop.send(()).unwrap();
        assert!(shutdown.is_requested());
        timeout(limit, shutdown.wait()).await.unwrap();
    }
}
