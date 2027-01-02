//! `CaptureBackend` impl that delegates to the hudsucker MITM proxy.

use super::{CaptureBackend, CaptureCtx, CaptureDescriptor, CaptureKind, ShutdownToken};
use crate::config::{HttpCaptureConfig, ProxyConfig};
use anyhow::Result;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, Notify};
use tokio::time::timeout;
use tracing::info;

/// How long open requests may still take once the backend is stopped.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

pub struct HudsuckerBackend {
    proxy_cfg: ProxyConfig,
    http_cfg: HttpCaptureConfig,
    /// Shared with `AppState.capture_control.force_close` — `notify_waiters`
    /// kicks every in-flight WS so existing flows actually disconnect (not
    /// just drain naturally) when the supervisor stops the backend.
    pub force_close: Arc<Notify>,
}

impl HudsuckerBackend {
    pub fn new(
        proxy_cfg: ProxyConfig,
        http_cfg: HttpCaptureConfig,
        force_close: Arc<Notify>,
    ) -> Self {
        Self {
            proxy_cfg,
            http_cfg,
            force_close,
        }
    }
}

#[async_trait]
impl CaptureBackend for HudsuckerBackend {
    async fn run(self: Box<Self>, ctx: CaptureCtx, shutdown: ShutdownToken) -> Result<()> {
        let addr = self.proxy_cfg.addr.clone();
        info!("hudsucker backend starting on {addr}");

        let (stop_proxy, proxy_stopped) = oneshot::channel::<()>();
        let proxy = crate::proxy::start_proxy(
            self.proxy_cfg,
            self.http_cfg,
            ctx.platform,
            ctx.session,
            Some(ctx.mjai_bus),
            Some(ctx.notify_bus),
            self.force_close,
            // Riichi City and HoloMahjong autoplay send through the relays;
            // the click platforms' slots go unused here (no page).
            ctx.autoplay.clone(),
            async {
                let _ = proxy_stopped.await;
            },
        );
        tokio::pin!(proxy);
        let ended = tokio::select! {
            result = &mut proxy => Some(result),
            () = shutdown.wait() => None,
        };

        drop(stop_proxy);
        match ended {
            Some(result) => result,
            // A request without an answer would keep the port for as long.
            None => timeout(DRAIN_TIMEOUT, proxy).await.unwrap_or(Ok(())),
        }
    }

    fn descriptor(&self) -> CaptureDescriptor {
        CaptureDescriptor {
            kind: CaptureKind::Mitm,
            label: self.proxy_cfg.addr.clone(),
        }
    }
}
