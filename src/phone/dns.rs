//! Answers the phone's DNS queries: a game host with its fake address, any
//! other name with what this PC's own DNS servers say.
//!
//! The phone sends every query here, for all its apps, so names are never logged.

use super::routes::Routes;
use super::MTU;
use anyhow::{bail, Context, Result};
use futures_util::stream::{FuturesUnordered, StreamExt};
use hickory_proto::op::{Message, MessageType, ResponseCode};
use hickory_proto::rr::{rdata::A, Name, RData, Record, RecordType};
use hickory_resolver::config::NameServerConfig;
use hickory_resolver::system_conf::read_system_conf;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::future::ready;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{split, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{watch, Semaphore};
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use tracing::warn;

/// Seconds the phone may keep a fake address. Short, so it is soon back on the
/// real one when the tunnel is turned off.
const FAKE_TTL: u32 = 5;

/// How long the DNS servers have to answer.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// How much longer to wait for a better answer after a useless one.
const GRACE: Duration = Duration::from_millis(500);

/// Lookups forwarded at a time. Each takes a socket per server.
const MAX_FORWARDED: usize = 64;

/// Silence after which the phone's TCP connection is closed.
const TCP_IDLE: Duration = Duration::from_secs(10);

/// Largest answer that fits a packet: the MTU without IPv4 and UDP headers.
const UDP_MAX: usize = MTU as usize - 28;

/// Known reasons why names other than the game's do not resolve on the phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DnsProblem {
    /// This PC has no DNS server, or they cannot be read.
    NoServers,
    /// The servers give out addresses that only work on this PC, as proxy
    /// tools do in "fake IP" mode.
    FakeAddresses,
}

pub(super) type Problem = Option<(DnsProblem, Instant)>;

#[derive(Clone, Copy, PartialEq)]
enum Transport {
    Udp,
    Tcp,
}

/// What an answer without an error is worth.
enum Worth {
    Useful,
    Empty,
    Fake,
}

pub(super) struct Dns {
    routes: Arc<Routes>,
    /// `None` asks this PC's own.
    servers: Option<Vec<SocketAddr>>,
    /// The latest problem and when it last came up.
    problem: watch::Sender<Problem>,
    forwarding: Semaphore,
}

impl Dns {
    pub(super) fn new(
        routes: Arc<Routes>,
        servers: Option<Vec<SocketAddr>>,
        problem: watch::Sender<Problem>,
    ) -> Self {
        Self {
            routes,
            servers,
            problem,
            forwarding: Semaphore::new(MAX_FORWARDED),
        }
    }

    /// Answers what one port of the phone asks, one message per read and write.
    /// Returns as soon as nothing is pending, as the next query usually comes
    /// from another port. One from the same port is accepted anew.
    pub(super) async fn serve_udp(&self, phone: impl AsyncRead + AsyncWrite) {
        let (mut queries, mut replies) = split(phone);
        let mut answers = FuturesUnordered::new();
        let mut query = [0; MTU as usize];
        loop {
            tokio::select! {
                biased;
                read = queries.read(&mut query) => match read {
                    Ok(len) if len > 0 => {
                        let query = query[..len].to_vec();
                        answers.push(async move { self.answer(&query, Transport::Udp).await });
                    }
                    _ => return,
                },
                Some(answer) = answers.next() => {
                    if let Some(answer) = answer {
                        let _ = replies.write(&answer).await;
                    }
                }
                () = ready(()), if answers.is_empty() => return,
            }
        }
    }

    pub(super) async fn serve_tcp(
        &self,
        phone: &mut (impl AsyncRead + AsyncWrite + Unpin),
    ) -> Result<()> {
        loop {
            let query = timeout(TCP_IDLE, read_message(phone)).await??;
            let Some(answer) = self.answer(&query, Transport::Tcp).await else {
                bail!("not a DNS query");
            };
            write_message(phone, &answer).await?;
        }
    }

    /// `None` if `query` is not a query.
    async fn answer(&self, query: &[u8], transport: Transport) -> Option<Vec<u8>> {
        let message = Message::from_vec(query).ok()?;
        if message.metadata.message_type != MessageType::Query {
            return None;
        }
        if let Some(answer) = self.own_answer(&message) {
            return answer.to_vec().ok();
        }
        let forwarded = timeout(LOOKUP_TIMEOUT, self.forward(query, transport)).await;
        match forwarded.unwrap_or_else(|late| Err(late.into())) {
            Ok(answer) if self.names_game_host(&answer) => {
                warn!("refused a name that is an alias of a game host");
                reply(&message, ResponseCode::ServFail).to_vec().ok()
            }
            Ok(answer) if transport == Transport::Udp && answer.len() > UDP_MAX => {
                // Makes the phone ask again over TCP.
                let mut answer = reply(&message, ResponseCode::NoError);
                answer.metadata.truncation = true;
                answer.to_vec().ok()
            }
            Ok(answer) => Some(answer),
            Err(_) => reply(&message, ResponseCode::ServFail).to_vec().ok(),
        }
    }

    /// The answer to a query that must not leave this PC.
    fn own_answer(&self, query: &Message) -> Option<Message> {
        // More than one question could hide a game host, and nobody sends that.
        let [question] = &query.queries[..] else {
            return Some(reply(query, ResponseCode::FormErr));
        };
        let host = host_of(&question.name);
        // Where the phone looks for an encrypted version of this server (RFC
        // 9462). Another server's answer would be about that server.
        if host == "resolver.arpa" || host.ends_with(".resolver.arpa") {
            return Some(reply(query, ResponseCode::NoError));
        }
        self.routes.covers(&host).then(|| self.game_answer(query))
    }

    /// Sends the phone into the tunnel for the host `query` is about.
    fn game_answer(&self, query: &Message) -> Message {
        let mut answer = reply(query, ResponseCode::NoError);
        // Any other type gets an empty answer. An IPv6 address or an HTTPS
        // record would lead the game around the tunnel.
        for question in &query.queries {
            if question.query_type != RecordType::A {
                continue;
            }
            match self.routes.assign(&host_of(&question.name)) {
                Some(ip) => {
                    let ip = RData::A(A(ip));
                    answer.add_answer(Record::from_rdata(question.name.clone(), FAKE_TTL, ip));
                }
                None => answer.metadata.response_code = ResponseCode::ServFail,
            }
        }
        answer
    }

    /// Whether the name asked about is an alias of a game host. The phone would
    /// also remember the real address of that host, and go around the tunnel. It
    /// gets no fake address either: the proxy would look the name up again, and
    /// whoever owns it could then point it at this PC.
    fn names_game_host(&self, answer: &[u8]) -> bool {
        let Ok(answer) = Message::from_vec(answer) else {
            return false;
        };
        let covers = |name| self.routes.covers(&host_of(name));
        answer.answers.iter().any(|record| {
            covers(&record.name) || matches!(&record.data, RData::CNAME(host) if covers(&host.0))
        })
    }

    /// Asks every server and returns the first useful answer, or else an empty
    /// one. Servers can differ: only a VPN's own knows the names inside it.
    async fn forward(&self, query: &[u8], transport: Transport) -> Result<Vec<u8>> {
        let _permit = self.forwarding.acquire().await?;
        let servers = match &self.servers {
            Some(servers) => servers.clone(),
            None => spawn_blocking(system_servers).await?.unwrap_or_default(),
        };
        if servers.is_empty() {
            self.report(DnsProblem::NoServers);
            bail!("no DNS server");
        }
        let asked = servers.into_iter();
        let mut asked: FuturesUnordered<_> =
            asked.map(|server| ask(server, query, transport)).collect();
        let (mut empty, mut fake) = (None, false);
        let mut wait = LOOKUP_TIMEOUT;
        while let Ok(Some(answer)) = timeout(wait, asked.next()).await {
            let Ok(answer) = answer else { continue };
            match worth(&answer) {
                Worth::Useful => return Ok(answer),
                Worth::Empty => empty = Some(answer),
                Worth::Fake => fake = true,
            }
            wait = GRACE;
        }
        if fake && empty.is_none() {
            self.report(DnsProblem::FakeAddresses);
        }
        empty.context("no usable answer")
    }

    fn report(&self, problem: DnsProblem) {
        let previous = self.problem.send_replace(Some((problem, Instant::now())));
        if previous.is_none_or(|(previous, _)| previous != problem) {
            warn!("phone link cannot resolve names for the phone: {problem:?}");
        }
    }
}

/// Read anew for every lookup, as they change with the network or a VPN.
fn system_servers() -> Result<Vec<SocketAddr>> {
    let (config, _) = read_system_conf()?;
    let servers = config.name_servers().iter();
    // A VPN client's local server on macOS may use another port.
    let port = |server: &NameServerConfig| server.connections.first().map_or(53, |c| c.port);
    let servers = servers.map(|server| (server.ip, port(server)).into());
    // Windows names a server once per network adapter.
    Ok(servers.collect::<BTreeSet<_>>().into_iter().collect())
}

async fn ask(server: SocketAddr, query: &[u8], transport: Transport) -> Result<Vec<u8>> {
    let answer = match transport {
        Transport::Udp => ask_udp(server, query).await?,
        Transport::Tcp => {
            let mut stream = TcpStream::connect(server).await?;
            write_message(&mut stream, query).await?;
            read_message(&mut stream).await?
        }
    };
    // The low half of the fourth byte is the response code.
    match answer.get(3).map(|flags| u16::from(flags & 0x0f).into()) {
        Some(ResponseCode::NoError | ResponseCode::NXDomain) => Ok(answer),
        other => bail!("{server} failed: {other:?}"),
    }
}

async fn ask_udp(server: SocketAddr, query: &[u8]) -> io::Result<Vec<u8>> {
    let any: IpAddr = match server {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let socket = UdpSocket::bind((any, 0)).await?;
    socket.connect(server).await?;
    socket.send(query).await?;
    let mut answer = vec![0; usize::from(u16::MAX)];
    loop {
        let len = socket.recv(&mut answer).await?;
        // The same query ID, or it answers something else.
        if answer[..len].starts_with(&query[..2]) {
            answer.truncate(len);
            return Ok(answer);
        }
    }
}

/// Over TCP, each message follows its length.
async fn read_message(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Vec<u8>> {
    let mut message = vec![0; stream.read_u16().await?.into()];
    stream.read_exact(&mut message).await?;
    Ok(message)
}

async fn write_message(stream: &mut (impl AsyncWrite + Unpin), message: &[u8]) -> Result<()> {
    let len = u16::try_from(message.len())?;
    stream
        .write_all(&[&len.to_be_bytes(), message].concat())
        .await?;
    Ok(())
}

fn host_of(name: &Name) -> String {
    let host = name.to_ascii().to_ascii_lowercase();
    host.trim_end_matches('.').to_owned()
}

fn reply(query: &Message, code: ResponseCode) -> Message {
    let mut reply = Message::error_msg(query.metadata.id, query.metadata.op_code, code);
    reply.metadata.recursion_desired = query.metadata.recursion_desired;
    reply.metadata.recursion_available = true;
    reply.add_queries(query.queries.iter().cloned());
    reply
}

/// Addresses from 198.18.0.0/15 are fake: proxy tools use them as we do. On the
/// phone they would lead to this tunnel, or to the wrong game host.
fn worth(answer: &[u8]) -> Worth {
    let Ok(answer) = Message::from_vec(answer) else {
        // The phone may understand it.
        return Worth::Useful;
    };
    let fake = |record: &Record| matches!(record.data, RData::A(A(ip)) if matches!(ip.octets(), [198, 18 | 19, ..]));
    if answer.answers.iter().any(fake) {
        Worth::Fake
    } else if answer.metadata.truncation
        || answer.metadata.response_code == ResponseCode::NoError && !answer.answers.is_empty()
    {
        Worth::Useful
    } else {
        Worth::Empty
    }
}
