//! WireGuard endpoint that lets a phone on the same network play through the
//! MITM proxy. See `README.md` in this directory.

mod dns;
mod gateway;
mod keys;
mod portal;
mod routes;
mod tunnel;

pub use boringtun::x25519;
pub use dns::DnsProblem;
pub use keys::PhoneKeys;
pub use routes::{
    HOLO_MAHJONG_NETWORKS, HOLO_MAHJONG_PORT, MAHJONG_SOUL_DOMAINS, RIICHI_CITY_DOMAINS,
    TELEMETRY_DOMAIN, TENHOU_DOMAINS,
};
pub use tunnel::TunnelKeys;

use anyhow::{Context, Result};
use ipnet::Ipv4Net;
use routes::Routes;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{error, info};

/// This PC's address inside the tunnel, where the phone finds its DNS server
/// and the proxy's certificate.
pub const GATEWAY_IP: Ipv4Addr = Ipv4Addr::new(10, 66, 66, 1);

/// The phone's address inside the tunnel. Packets from any other are dropped.
pub const PHONE_IP: Ipv4Addr = Ipv4Addr::new(10, 66, 66, 2);

/// Tunnel MTU, for both ends.
pub const MTU: u16 = 1280;

/// How long a DNS problem is reported after it last came up.
const PROBLEM_LASTS: Duration = Duration::from_secs(60);

pub struct PhoneParams {
    /// UDP address the phone connects to.
    pub listen: SocketAddr,
    pub keys: TunnelKeys,
    /// Domains whose connections go to the proxy, subdomains included. In
    /// lower case.
    pub domains: Vec<String>,
    /// Networks the phone reaches through this PC, by address.
    pub networks: Vec<Ipv4Net>,
    /// TCP port in `networks` whose connections go to the proxy. All other
    /// traffic goes straight to the server.
    pub proxied_port: Option<u16>,
    /// DNS servers for all other names; `None` for the ones this PC uses.
    pub dns: Option<Vec<SocketAddr>>,
    /// HTTP proxy that game connections are handed to.
    pub proxy: SocketAddr,
    /// The proxy's CA certificate, for the phone to download.
    pub certificate: Vec<u8>,
}

/// A running endpoint. Dropping it closes every connection; [`Self::stop`]
/// also waits for the port to be free again.
pub struct PhoneLink {
    local_addr: SocketAddr,
    last_seen: watch::Receiver<Option<Instant>>,
    dns_problem: watch::Receiver<dns::Problem>,
    task: JoinHandle<()>,
}

impl PhoneLink {
    pub async fn start(params: PhoneParams) -> Result<Self> {
        let socket = UdpSocket::bind(params.listen)
            .await
            .with_context(|| format!("cannot listen on UDP {}", params.listen))?;
        let local_addr = socket.local_addr()?;
        let (seen, last_seen) = watch::channel(None);
        let (tunnel, device) = tunnel::Tunnel::new(socket, params.keys, seen);
        let routes = Arc::new(Routes::new(
            params.domains,
            params.networks,
            params.proxied_port,
        ));
        let (problem, dns_problem) = watch::channel(None);
        let dns = dns::Dns::new(routes.clone(), params.dns, problem);
        let services = gateway::Services {
            dns,
            certificate: params.certificate.into(),
            routes,
            proxy: params.proxy,
        };
        let gateway = gateway::run(device, services);
        let task = tokio::spawn(async move {
            tokio::select! {
                () = tunnel.run() => {}
                () = gateway => {}
            }
            error!("phone link stopped unexpectedly");
        });
        info!("phone link listening on UDP {local_addr}");
        Ok(Self {
            local_addr,
            last_seen,
            dns_problem,
            task,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// `false` once it has failed.
    pub fn is_running(&self) -> bool {
        !self.task.is_finished()
    }

    /// Time since the phone last proved it holds the tunnel keys.
    pub fn last_seen(&self) -> Option<Duration> {
        self.last_seen.borrow().map(|at| at.elapsed())
    }

    /// The problem that kept the phone's other apps from resolving names in the
    /// last minute, if it is a known one.
    pub fn dns_problem(&self) -> Option<DnsProblem> {
        let (problem, at) = (*self.dns_problem.borrow())?;
        (at.elapsed() < PROBLEM_LASTS).then_some(problem)
    }

    pub async fn stop(mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

impl Drop for PhoneLink {
    fn drop(&mut self) {
        self.task.abort();
    }
}
