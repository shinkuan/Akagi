//! Lifecycle supervisor for the active capture backend.
//!
//! One supervisor instance multiplexes the two backends
//! (`HudsuckerBackend`, `ChromiumBackend`) — the one that runs is
//! determined by `cfg.capture.mode`. Owns `state.capture_control`
//! (stop signal + force-close `Notify`) and emits onto
//! `state.capture_status_bus`.
//!
//! `state.capture_task` holds the backend's task. Its lock is kept for the
//! whole of a start or restart, so there is never more than one backend.
//!
//! `CaptureStatus::Starting` is reserved for future use but not emitted
//! today: `Running` is set before the backend has started, and a backend
//! that fails to start flips it to `Error`.

use crate::capture::{
    chromium::ChromiumBackend, hudsucker_backend::HudsuckerBackend, phone, CaptureBackend,
    CaptureCtx, CaptureKind as RtCaptureKind, ShutdownToken,
};
use crate::config::CaptureMode;
use crate::ipc::state::AppState;
use crate::schema::{CaptureKind, CaptureStatus, Notification};
use anyhow::Result;
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

fn schema_kind(k: RtCaptureKind) -> CaptureKind {
    match k {
        RtCaptureKind::Mitm => CaptureKind::Mitm,
        RtCaptureKind::Chromium => CaptureKind::Chromium,
    }
}

/// Tell the running backend to stop. Returns `false` if there is none.
pub async fn stop_capture(state: &AppState) -> bool {
    let (stop, force_close) = {
        let mut ctl = state.capture_control.lock().await;
        (ctl.stop.take(), ctl.force_close.clone())
    };
    // Kick in-flight WS flows first so the game client actually
    // disconnects. Without this, hudsucker's graceful shutdown only
    // blocks new connections; existing ones drain naturally and the
    // user sees comm "still working" even after stop. (Chromium backend
    // ignores this — its shutdown closes the browser process directly.)
    force_close.notify_waiters();
    // An error means the task already exited.
    stop.map(|stop| stop.send(())).is_some()
}

/// Stop the running backend (if any) and start a fresh one based on the
/// current `cfg.capture.mode`. Idempotent: safe to call when nothing is
/// running (becomes a plain `spawn`).
pub async fn restart_capture(state: AppState) -> Result<()> {
    let mut task = state.capture_task.lock().await;
    stop_capture(&state).await;
    start(&state, &mut task).await;
    Ok(())
}

/// Spawn the capture supervisor task and wire it into
/// `state.capture_control`. Returns once the task has been spawned (not
/// when the backend is actually live).
pub async fn spawn_capture_supervisor(state: AppState) -> Result<()> {
    let mut task = state.capture_task.lock().await;
    if state.capture_control.lock().await.stop.is_some() {
        warn!("capture supervisor: backend already running, ignoring spawn");
        return Ok(());
    }
    start(&state, &mut task).await;
    Ok(())
}

/// Replace the phone link's keys, so a phone set up before is shut out.
pub async fn reset_phone_keys(state: AppState) -> Result<()> {
    let (mode, proxy) = {
        let cfg = state.config.read().await;
        (cfg.capture.mode, cfg.proxy.clone())
    };
    phone::reset_keys(&proxy)?;
    // Not only if the link is up: the backend may have read the old keys just
    // now, or failed to read them because they were damaged.
    let running = state.capture_control.lock().await.stop.is_some();
    if running && mode == CaptureMode::Mitm && proxy.phone.enabled {
        restart_capture(state).await?;
    }
    Ok(())
}

async fn start(state: &AppState, task: &mut Option<JoinHandle<()>>) {
    let (shutdown_token, stop) = ShutdownToken::new();
    // Before the wait, so a stop during it is not lost.
    state.capture_control.lock().await.stop = Some(stop);
    // The old backend has its ports, or the browser profile, until it is gone.
    if let Some(old) = task.take() {
        let _ = old.await;
    }
    if shutdown_token.is_requested() {
        return;
    }

    let (mode, proxy_cfg, chromium_cfg, http_cfg, platform) = {
        let cfg = state.config.read().await;
        (
            cfg.capture.mode,
            cfg.proxy.clone(),
            cfg.capture.chromium.clone(),
            cfg.capture.http.clone(),
            cfg.platform.kind,
        )
    };

    // Build backend per mode.
    let backend: Box<dyn CaptureBackend> = match mode {
        CaptureMode::Mitm => {
            let force_close = {
                let ctl = state.capture_control.lock().await;
                ctl.force_close.clone()
            };
            Box::new(HudsuckerBackend::new(
                proxy_cfg.clone(),
                http_cfg.clone(),
                force_close,
                state.phone_link.clone(),
            ))
        }
        CaptureMode::Chromium => Box::new(ChromiumBackend::new(chromium_cfg)),
    };
    let descriptor = backend.descriptor();
    let kind = schema_kind(descriptor.kind);

    // Status: emit Running with a descriptive label up front so the UI
    // sees an immediate transition from Stopped → Running. Backends that
    // fail mid-startup will flip back to Error from the spawned task.
    let label = match descriptor.kind {
        RtCaptureKind::Mitm => proxy_cfg.addr.clone(),
        RtCaptureKind::Chromium => format!("chromium ({})", descriptor.label),
    };
    let running_status = CaptureStatus::Running {
        kind,
        descriptor: label.clone(),
    };
    {
        let mut ctl = state.capture_control.lock().await;
        ctl.status = running_status.clone();
    }
    let _ = state.capture_status_bus.send(running_status);

    let ctx = CaptureCtx {
        session: state.log_session.clone(),
        platform,
        mjai_bus: state.mjai_bus.clone(),
        notify_bus: state.notify_bus.clone(),
        autoplay: Some(state.autoplay_context.clone()),
        http: http_cfg,
    };
    let status_bus = state.capture_status_bus.clone();
    let control = state.capture_control.clone();
    let notify_bus = state.notify_bus.clone();

    info!(
        "capture supervisor: starting {} backend ({})",
        descriptor.kind.as_str(),
        label
    );
    *task = Some(tokio::spawn(async move {
        let result = backend.run(ctx, shutdown_token.clone()).await;
        let next = match &result {
            Ok(()) => {
                info!("capture supervisor: stopped cleanly");
                CaptureStatus::Stopped
            }
            Err(e) => {
                let msg = format!("{e:#}");
                error!("capture supervisor: {msg}");
                // Surface via toast so the user sees it without watching
                // the dashboard. Sticky id `capture-error` lets the next
                // restart's Running emission overwrite the same toast.
                let _ = notify_bus.send(
                    Notification::error(format!("{} capture stopped", kind_label(kind)))
                        .body(format!(
                            "{msg} — open Settings → Capture and click Restart."
                        ))
                        .sticky()
                        .id("capture-error"),
                );
                CaptureStatus::Error {
                    kind,
                    descriptor: Some(label.clone()),
                    error: msg,
                }
            }
        };
        {
            let mut ctl = control.lock().await;
            // A restart puts the next backend's there before this one is gone.
            ctl.stop.take_if(|stop| shutdown_token.is_from(stop));
            ctl.status = next.clone();
        }
        let _ = status_bus.send(next);
    }));
}

fn kind_label(k: CaptureKind) -> &'static str {
    match k {
        CaptureKind::Mitm => "MITM",
        CaptureKind::Chromium => "Chromium",
    }
}
