//! Starting, stopping and restarting the capture, with the real MITM backend.
//! One test, as a process can only have one `Session`.

mod common;

use akagi::capture::phone::LinkState;
use akagi::config::AppConfig;
use akagi::ipc::capture_supervisor::{
    reset_phone_keys, restart_capture, spawn_capture_supervisor, stop_capture,
};
use akagi::ipc::AppState;
use akagi::logger::Session;
use akagi::schema::{CaptureStatus, Platform};
use akagi::{event_bus, game_state, history};
use common::{free_port, get_through_proxy, wait_until_listening};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::time::timeout;

fn state(dir: &Path, config: AppConfig) -> AppState {
    let session = Session::init(&dir.join("logs"), "info", "info", &[]).unwrap();
    AppState::new(
        config,
        dir.join("config.toml"),
        Arc::new(session),
        event_bus::mjai_bus(),
        event_bus::post_tracker_bus(),
        event_bus::bot_response_bus(),
        event_bus::bot_status_bus(),
        event_bus::capture_status_bus(),
        event_bus::notify_bus(),
        event_bus::analysis_bus(),
        event_bus::history_bus(),
        game_state::tracker::new_handle(),
        Arc::default(),
        Arc::new(history::HistoryStore::new(dir.join("history")).unwrap()),
        history::recorder::shared_platform(Platform::Majsoul),
        None,
    )
}

fn link_runs(state: &AppState) -> bool {
    matches!(*state.phone_link.lock().unwrap(), LinkState::Running(_))
}

/// Waits until the backend that was started last has the proxy port.
async fn ping(port: u16) {
    wait_until_listening(port).await;
    let answer = get_through_proxy(port, "/ping", "127.0.0.1").await;
    assert!(answer.ends_with("pong"), "{answer}");
}

/// Waits for the backend to end, then checks that both its ports are free.
async fn ended(state: &AppState, proxy: u16, phone: u16) {
    if let Some(task) = state.capture_task.lock().await.take() {
        timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
    }
    TcpListener::bind(("127.0.0.1", proxy)).await.unwrap();
    UdpSocket::bind(("0.0.0.0", phone)).await.unwrap();
    assert!(!link_runs(state));
    let status = state.capture_control.lock().await.status.clone();
    assert!(matches!(status, CaptureStatus::Stopped), "{status:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn one_backend_runs_at_a_time() {
    let tmp = tempfile::tempdir().unwrap();
    let proxy = free_port().await;
    let free = UdpSocket::bind("0.0.0.0:0").await.unwrap();
    let phone = free.local_addr().unwrap().port();
    drop(free);
    let mut config = AppConfig::default();
    config.proxy.addr = format!("127.0.0.1:{proxy}");
    config.proxy.ca_dir = tmp.path().join("ca");
    config.proxy.phone.enabled = true;
    config.proxy.phone.port = phone;
    let state = state(tmp.path(), config);
    let mut statuses = state.capture_status_bus.subscribe();

    // Stopping right away is not too early for the backend to notice.
    spawn_capture_supervisor(state.clone()).await.unwrap();
    assert!(stop_capture(&state).await);
    ended(&state, proxy, phone).await;
    assert!(!stop_capture(&state).await);

    // A request that gets no answer does not keep the port from the next one.
    spawn_capture_supervisor(state.clone()).await.unwrap();
    ping(proxy).await;
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", silent.local_addr().unwrap());
    let mut client = TcpStream::connect(("127.0.0.1", proxy)).await.unwrap();
    let request = format!("GET {url} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    client.write_all(request.as_bytes()).await.unwrap();
    let _request = silent.accept().await.unwrap();
    restart_capture(state.clone()).await.unwrap();
    ping(proxy).await;
    assert!(link_runs(&state));

    // The old backend waits for a request without an answer. Stopping meanwhile
    // also stops the one that comes next.
    let mut client = TcpStream::connect(("127.0.0.1", proxy)).await.unwrap();
    client.write_all(request.as_bytes()).await.unwrap();
    let _request = silent.accept().await.unwrap();
    let restart = tokio::spawn(restart_capture(state.clone()));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(stop_capture(&state).await);
    restart.await.unwrap().unwrap();
    ended(&state, proxy, phone).await;
    spawn_capture_supervisor(state.clone()).await.unwrap();

    // Restarts at the same time, as from two changes to the settings.
    let restarts = [(); 3].map(|()| tokio::spawn(restart_capture(state.clone())));
    for restart in restarts {
        restart.await.unwrap().unwrap();
    }
    ping(proxy).await;
    assert!(link_runs(&state));

    // New keys bring back a link that could not read the old ones.
    let keys = tmp.path().join("ca/akagi-phone.toml");
    std::fs::write(&keys, "damaged").unwrap();
    restart_capture(state.clone()).await.unwrap();
    ping(proxy).await;
    assert!(!link_runs(&state));
    reset_phone_keys(state.clone()).await.unwrap();
    ping(proxy).await;
    assert!(link_runs(&state));

    assert!(stop_capture(&state).await);
    ended(&state, proxy, phone).await;
    while let Ok(status) = statuses.try_recv() {
        assert!(!matches!(status, CaptureStatus::Error { .. }), "{status:?}");
    }
}
