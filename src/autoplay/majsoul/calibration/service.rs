//! Long-lived task feeding the session. Runs whatever `autoplay.enabled`
//! says: calibrating is the user playing with autoplay off. Also raises
//! `MouseFeed::page_hidden` when the page autoplay acts on stays hidden.

use crate::autoplay::majsoul::calibration::majsoul_gate;
use crate::autoplay::majsoul::visibility::HiddenWatch;
use crate::autoplay::AutoplayContext;
use crate::config::{AppConfig, Platform};
use crate::event_bus::MjaiBus;
use crate::schema::{GameEndReason, MjaiEvent};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::RwLock;
use tracing::{info, warn};

/// How often our decision window is sampled for the phase split.
const PHASE_POLL: Duration = Duration::from_millis(50);

pub fn now_ms() -> f64 {
    chrono::Local::now().timestamp_millis() as f64
}

pub async fn run(ctx: Arc<AutoplayContext>, mjai_bus: MjaiBus, cfg: Arc<RwLock<AppConfig>>) {
    let feed = &ctx.majsoul_mouse;
    let mut hidden = HiddenWatch::default();
    let mut mjai_rx = mjai_bus.subscribe();
    let mut input_rx = feed.input.subscribe();
    let mut report_rx = feed.reports.subscribe();
    let mut tick = tokio::time::interval(PHASE_POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    feed.publish();

    loop {
        tokio::select! {
            ev = mjai_rx.recv() => match ev {
                Ok(ev) => {
                    let changed = feed.with(|s| match &ev {
                        MjaiEvent::StartGame { game_meta, .. } => {
                            let meta = game_meta.as_ref();
                            s.on_start_game(meta.and_then(|m| m.game_id), meta.and_then(|m| m.match_mode));
                            true
                        }
                        MjaiEvent::StartKyoku { bakaze, kyoku, honba, .. } => {
                            s.on_start_kyoku(bakaze, *kyoku, *honba, now_ms());
                            true
                        }
                        MjaiEvent::EndGame { reason, .. } => {
                            s.on_end_game(matches!(reason, GameEndReason::Confirmed));
                            save(s);
                            true
                        }
                        _ => false,
                    });
                    if changed {
                        feed.publish();
                    }
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            },
            batch = input_rx.recv() => match batch {
                Ok(b) => {
                    if let Some(h) = b.hidden {
                        hidden.on_state(h, now_ms());
                    }
                    feed.with(|s| s.on_input(&b));
                }
                Err(RecvError::Lagged(n)) => warn!("mouse: input lagged {n}"),
                Err(RecvError::Closed) => return,
            },
            report = report_rx.recv() => match report {
                Ok(r) => {
                    feed.with(|s| {
                        s.on_report(&r);
                        save(s);
                    });
                    feed.publish();
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            },
            _ = tick.tick() => {
                let own = ctx.time_budget.read().ok().and_then(|g| *g).is_some();
                feed.with(|s| s.on_phase(own, now_ms()));
                let now = now_ms();
                if hidden.hidden() {
                    if let Ok(page) = ctx.page.try_read() {
                        hidden.on_bound(page.as_ref().map(|p| p.target_id().inner().as_str()), now);
                    }
                }
                if hidden.due(now) && hidden.take_alert(autoplay_acting(&ctx, &cfg).await, now) {
                    info!("autoplay: the Majsoul page is hidden during a kyoku");
                    let _ = feed.page_hidden.send(());
                }
            }
        }
    }
}

/// Majsoul autoplay is allowed and a kyoku is being played.
async fn autoplay_acting(ctx: &AutoplayContext, cfg: &RwLock<AppConfig>) -> bool {
    let (in_kyoku, calibrating) = ctx.majsoul_mouse.with(|s| (s.live().in_kyoku, s.active()));
    if !in_kyoku {
        return false;
    }
    let cfg = cfg.read().await;
    cfg.autoplay.enabled
        && cfg.platform.kind == Platform::Majsoul
        && majsoul_gate(&cfg.autoplay.majsoul.mouse, calibrating).is_ok()
}

fn save(s: &super::Session) {
    if let Err(e) = s.save() {
        warn!("mouse calibration: could not save state: {e}");
    }
}
