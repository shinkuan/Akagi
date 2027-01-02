//! The proxy answers `/ping` itself, but only when it is the one being asked.
//! Riichi City chooses among its servers with a `/ping` of their own, which has
//! to reach them.

mod common;

use akagi::config::HttpCaptureConfig;
use common::{get_through_proxy, Harness, UPSTREAM_BODY};

#[tokio::test(flavor = "multi_thread")]
async fn a_game_servers_ping_is_forwarded() {
    let h = Harness::start(HttpCaptureConfig::default()).await;

    let own = get_through_proxy(h.proxy_port, "/ping", "127.0.0.1").await;
    assert!(own.ends_with("pong"), "{own}");

    let servers = get_through_proxy(h.proxy_port, &h.url("/ping"), &h.host()).await;
    assert!(servers.contains(UPSTREAM_BODY), "{servers}");
}
