//! Accepts the phone's connections and hands them to the proxy.

use super::dns::Dns;
use super::portal;
use super::routes::{Route, Routes};
use super::tunnel::TunnelDevice;
use super::{GATEWAY_IP, MTU};
use anyhow::{Context, Result};
use futures_util::stream::{FuturesUnordered, StreamExt};
use http::Uri;
use hyper::body::Bytes;
use hyper_util::client::legacy::connect::proxy::Tunnel as ConnectTunnel;
use hyper_util::client::legacy::connect::HttpConnector;
use ipstack::{IpStack, IpStackConfig, IpStackStream, IpStackTcpStream, TcpConfig, TcpOptions};
use std::future::poll_fn;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{copy, split, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::{sleep, timeout};
use tower_service::Service;
use tracing::debug;

/// Connections at a time; far more than a few apps open. The phone retries the
/// ones left unanswered.
const MAX_CONNECTIONS: usize = 256;

/// Ports of the phone with a DNS lookup running. Opening a web page takes dozens.
const MAX_LOOKUPS: usize = 256;

/// UDP exchanges at a time with servers in the networks.
const MAX_EXCHANGES: usize = 256;

/// Silence after which a UDP exchange ends, as long as a router waits at least
/// (RFC 4787).
const UDP_TIMEOUT: Duration = Duration::from_secs(2 * 60);

/// Silence after which a connection is reset. The stack's default of one
/// minute would cut a game socket that is merely idle.
const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How long the server may go on sending once the phone is done.
const LINGER: Duration = Duration::from_secs(60);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Largest TCP payload: the MTU without the IPv4 and TCP headers. Unless told,
/// the phone assumes 536 bytes.
const MSS: u16 = MTU - 40;

/// Largest UDP payload the phone can be sent.
const MAX_DATAGRAM: usize = MTU as usize - 28;

/// Where the phone's connections can lead.
pub(super) struct Services {
    pub(super) dns: Dns,
    pub(super) certificate: Bytes,
    pub(super) routes: Arc<Routes>,
    pub(super) proxy: SocketAddr,
}

/// Runs until the tunnel drops its end.
pub(super) async fn run(device: TunnelDevice, services: Services) {
    let mut tcp = TcpConfig::default();
    tcp.timeout = IDLE_TIMEOUT;
    tcp.options = Some(vec![TcpOptions::MaximumSegmentSize(MSS)]);
    let mut config = IpStackConfig::default();
    config.mtu = MTU;
    config.with_tcp_config(tcp);
    config.udp_timeout(UDP_TIMEOUT);
    let mut stack = IpStack::new(config, device);
    // Not spawned, so stopping the link closes them before it returns.
    let mut connections = FuturesUnordered::new();
    let mut lookups = FuturesUnordered::new();
    let mut exchanges = FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = stack.accept() => match accepted {
                Ok(IpStackStream::Tcp(phone)) if connections.len() < MAX_CONNECTIONS => {
                    connections.push(serve(phone, &services));
                }
                Ok(IpStackStream::Udp(phone))
                    if is_dns(phone.peer_addr()) && lookups.len() < MAX_LOOKUPS =>
                {
                    lookups.push(services.dns.serve_udp(phone));
                }
                Ok(IpStackStream::Udp(phone))
                    if services.routes.in_networks(phone.peer_addr().ip())
                        && exchanges.len() < MAX_EXCHANGES =>
                {
                    let to = phone.peer_addr();
                    exchanges.push(relay_datagrams(phone, to));
                }
                Ok(_) => {}
                Err(_) => return,
            },
            Some(()) = connections.next() => {}
            Some(()) = lookups.next() => {}
            Some(_) = exchanges.next() => {}
        }
    }
}

fn is_dns(to: SocketAddr) -> bool {
    to == (GATEWAY_IP, 53).into()
}

async fn serve(mut phone: IpStackTcpStream, services: &Services) {
    let to = phone.peer_addr();
    if is_dns(to) {
        let _ = services.dns.serve_tcp(&mut phone).await;
        let _ = phone.shutdown().await;
        return;
    }
    if to == (GATEWAY_IP, 80).into() {
        return portal::serve(phone, &services.certificate).await;
    }
    match open(&services.routes, to, services.proxy).await {
        Ok(server) => relay(phone, server).await,
        Err(e) => {
            debug!("phone link refused TCP to {to}: {e:#}");
            // Dropped this early, the stack would leave the phone's SYN unanswered.
            let _ = phone.shutdown().await;
        }
    }
}

/// Connects to the host behind `to`, with a `CONNECT` tunnel if it leads through
/// the proxy.
async fn open(routes: &Routes, to: SocketAddr, proxy: SocketAddr) -> Result<TcpStream> {
    let authority = match routes.route(to).context("no route")? {
        Route::Proxy(authority) => authority,
        Route::Direct => {
            let server = timeout(CONNECT_TIMEOUT, TcpStream::connect(to)).await??;
            server.set_nodelay(true)?;
            return Ok(server);
        }
    };
    let uri = |authority: &str| {
        Uri::builder()
            .scheme("http")
            .authority(authority)
            .path_and_query("/")
            .build()
    };
    let mut connector = HttpConnector::new();
    connector.set_nodelay(true);
    let mut tunnel = ConnectTunnel::new(uri(&proxy.to_string())?, connector);
    poll_fn(|cx| tunnel.poll_ready(cx)).await?;
    let server = timeout(CONNECT_TIMEOUT, tunnel.call(uri(&authority)?)).await??;
    Ok(server.into_inner())
}

/// Copies both ways until the server is done, or the phone is and the server
/// had its time to finish.
async fn relay(phone: impl AsyncRead + AsyncWrite, server: impl AsyncRead + AsyncWrite) {
    let (mut phone_rx, mut phone_tx) = split(phone);
    let (mut server_rx, mut server_tx) = split(server);
    let upload = async {
        if copy(&mut phone_rx, &mut server_tx).await.is_ok() {
            let _ = server_tx.shutdown().await;
            sleep(LINGER).await;
        }
    };
    let download = async {
        let _ = copy(&mut server_rx, &mut phone_tx).await;
        let _ = phone_tx.shutdown().await;
    };
    tokio::select! {
        () = upload => {}
        () = download => {}
    }
}

/// Passes datagrams on both ways until the stack gives up on the phone or the
/// server is gone.
async fn relay_datagrams(phone: impl AsyncRead + AsyncWrite, to: SocketAddr) -> Result<()> {
    let server = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    server.connect(to).await?;
    let (mut phone_rx, mut phone_tx) = split(phone);
    // Room for any datagram, as Windows fails to receive one that does not fit.
    let (mut up, mut down) = ([0; MTU as usize], vec![0; 65_535]);
    loop {
        tokio::select! {
            // The stack gives up with an error, so a length of 0 is a datagram.
            len = phone_rx.read(&mut up) => server.send(&up[..len?]).await?,
            len = server.recv(&mut down) => match len? {
                // The stack would cut it short.
                len if len > MAX_DATAGRAM => continue,
                len => phone_tx.write(&down[..len]).await?,
            },
        };
    }
}

#[cfg(test)]
mod tests {
    use super::super::PHONE_IP;
    use super::*;
    use ipstack::IpStackUdpStream;
    use tokio::io::duplex;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;
    use tokio::time::Instant;

    // Paused time jumps to the next timer whenever everything is waiting.

    #[tokio::test(start_paused = true)]
    async fn silent_proxy_is_given_up_on() {
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let routes = Routes::new(Vec::new(), Vec::new(), None);
        let to = (routes.assign("game.example.com").unwrap(), 443).into();
        let started = Instant::now();
        let opening = open(&routes, to, proxy.local_addr().unwrap());
        let opened = timeout(2 * CONNECT_TIMEOUT, opening).await;
        assert!(opened.expect("still waiting").is_err());
        assert!(started.elapsed() >= CONNECT_TIMEOUT, "it was not silent");
    }

    #[tokio::test(start_paused = true)]
    async fn silent_udp_exchange_ends() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let to = server.local_addr().unwrap();
        let (packets, _sent) = mpsc::unbounded_channel();
        let phone = (PHONE_IP, 50_000).into();
        let first = b"hello".to_vec();
        let phone = IpStackUdpStream::new(phone, to, first, packets, MTU, UDP_TIMEOUT, None);
        let started = Instant::now();
        let ended = timeout(2 * UDP_TIMEOUT, relay_datagrams(phone, to)).await;
        assert!(ended.is_ok(), "it never ended");
        assert!(started.elapsed() >= UDP_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn server_that_never_closes_is_dropped_after_the_phone_is_done() {
        let (mut phone, near) = duplex(64);
        let (mut server, far) = duplex(64);
        let relaying = tokio::spawn(relay(near, far));

        phone.write_all(b"bye").await.unwrap();
        phone.shutdown().await.unwrap();
        let mut got = Vec::new();
        server.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"bye");

        // It may still answer for a while.
        sleep(LINGER / 2).await;
        server.write_all(b"ok").await.unwrap();
        let mut answer = [0; 2];
        phone.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"ok");

        let relayed = timeout(LINGER, relaying).await;
        relayed.expect("still open").unwrap();
    }
}
