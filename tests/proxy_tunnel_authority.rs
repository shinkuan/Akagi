//! A request inside a `CONNECT` tunnel may only go to the host the tunnel was
//! opened for. Over HTTP/2 a request names its own host, so without this check
//! whoever may open one tunnel can reach anything this PC can.

mod common;

use akagi::config::HttpCaptureConfig;
use common::{Harness, TIMEOUT};
use http_body_util::Empty;
use hudsucker::hyper::body::Bytes;
use hudsucker::hyper::client::conn::http2::{handshake, SendRequest};
use hudsucker::hyper::{Method, Request, StatusCode};
use hudsucker::rustls::pki_types::{CertificateDer, ServerName};
use hudsucker::rustls::{ClientConfig, RootCertStore};
use hyper_util::rt::{TokioExecutor, TokioIo};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

/// Never resolves (RFC 2606), so reaching it fails with a 502.
const HOST: &str = "game.example.test";

/// Opens an intercepted HTTP/2 connection to `host` through the proxy.
async fn tunnel(harness: &Harness, host: &'static str, port: u16) -> SendRequest<Empty<Bytes>> {
    let mut stream = TcpStream::connect(("127.0.0.1", harness.proxy_port))
        .await
        .unwrap();
    let to = format!("{host}:{port}");
    let connect = format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n\r\n");
    stream.write_all(connect.as_bytes()).await.unwrap();
    let mut reply = [0; 256];
    let len = stream.read(&mut reply).await.unwrap();
    assert!(reply[..len].starts_with(b"HTTP/1.1 200"));

    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(harness.ca())).unwrap();
    let mut config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec()];
    let name = ServerName::try_from(host).unwrap();
    let stream = TlsConnector::from(Arc::new(config))
        .connect(name, stream)
        .await
        .unwrap();

    let (sender, connection) = handshake(TokioExecutor::new(), TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(connection);
    sender
}

async fn status(sender: &mut SendRequest<Empty<Bytes>>, method: Method, uri: &str) -> StatusCode {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .body(Empty::new())
        .unwrap();
    tokio::time::timeout(TIMEOUT, sender.send_request(request))
        .await
        .expect("the proxy never answered")
        .unwrap()
        .status()
}

#[tokio::test]
async fn request_for_another_host_inside_a_tunnel_is_refused() {
    let harness = Harness::start(HttpCaptureConfig::default()).await;
    let mut sender = tunnel(&harness, HOST, 443).await;

    let other = format!("http://{}/", harness.host());
    let misdirected = StatusCode::MISDIRECTED_REQUEST;
    assert_eq!(status(&mut sender, Method::GET, &other).await, misdirected);
    let other_port = format!("https://{HOST}:8443/");
    assert_eq!(
        status(&mut sender, Method::GET, &other_port).await,
        misdirected
    );
    for nested in ["lan.example.test:22", "game.example.test:443"] {
        assert_eq!(
            status(&mut sender, Method::CONNECT, nested).await,
            misdirected,
            "{nested}"
        );
    }

    // With and without the default port, in any case.
    for own in [
        "https://game.example.test/",
        "https://Game.Example.Test:443/",
    ] {
        assert_eq!(
            status(&mut sender, Method::GET, own).await,
            StatusCode::BAD_GATEWAY,
            "{own}"
        );
    }

    // A redirector only knows the address, so the client's own name counts.
    let mut sender = tunnel(&harness, "203.0.113.1", 8443).await;
    assert_eq!(status(&mut sender, Method::GET, &other).await, 200);
}
