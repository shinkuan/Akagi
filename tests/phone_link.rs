//! Drives the phone link with a simulated phone: WireGuard from `boringtun`,
//! TCP and UDP from `smoltcp`, a different stack from the one under test.

use akagi::capture::hudsucker_backend::HudsuckerBackend;
use akagi::capture::phone::{info, SharedPhoneLink};
use akagi::capture::{CaptureBackend, CaptureCtx, ShutdownToken};
use akagi::config::{HttpCaptureConfig, PhoneConfig, Platform, ProxyConfig};
use akagi::event_bus::{mjai_bus, notify_bus};
use akagi::logger::Session;
use akagi::phone::x25519::{PublicKey, StaticSecret};
use akagi::phone::{DnsProblem, PhoneLink, PhoneParams, TunnelKeys, GATEWAY_IP, MTU, PHONE_IP};
use base64::prelude::{Engine, BASE64_STANDARD};
use boringtun::noise::{Tunn, TunnResult};
use hickory_proto::op::{Message, Query, ResponseCode};
use hickory_proto::rr::rdata::{A, CNAME};
use hickory_proto::rr::{Name, RData, Record, RecordType};
use hudsucker::rustls::pki_types::CertificateDer;
use hudsucker::rustls::{ClientConfig, ClientConnection, RootCertStore};
use rand::{rngs::StdRng, Rng, SeedableRng};
use smoltcp::iface::{Config, Interface, SocketSet};
use smoltcp::phy::{self, DeviceCapabilities, Medium};
use smoltcp::socket::{tcp, udp};
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{HardwareAddress, IpCidr};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, Notify};

const SERVER_KEY: [u8; 32] = [1; 32];
const PHONE_KEY: [u8; 32] = [2; 32];
const PRESHARED: [u8; 32] = [3; 32];
const HOST: &str = "game.example.com";

/// Longer than any exchange needs, including a 5 s handshake retry.
const PATIENCE: Duration = Duration::from_secs(40);

/// What the host `download.example.com` sends after the first byte it gets.
/// Then it closes.
const DOWNLOAD: usize = 100_000;

/// An HTTP proxy that reports each `CONNECT` target and echoes what it gets.
struct EchoProxy {
    addr: SocketAddr,
    targets: mpsc::UnboundedReceiver<String>,
    open: Arc<AtomicUsize>,
}

impl EchoProxy {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (report, targets) = mpsc::unbounded_channel();
        let open = Arc::new(AtomicUsize::new(0));
        let counter = open.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (report, open) = (report.clone(), counter.clone());
                tokio::spawn(async move {
                    let mut stream = BufReader::new(stream);
                    let mut request = String::new();
                    while !request.ends_with("\r\n\r\n") {
                        assert_ne!(stream.read_line(&mut request).await.unwrap(), 0);
                    }
                    let target = request.split(' ').nth(1).unwrap().to_owned();
                    let host = target.split('.').next().unwrap().to_owned();
                    let _ = report.send(target);
                    open.fetch_add(1, Ordering::SeqCst);
                    let status: &[u8] = match host.as_str() {
                        "refused" => b"HTTP/1.1 403 Forbidden\r\n\r\n",
                        _ => b"HTTP/1.1 200 OK\r\n\r\n",
                    };
                    let _ = stream.write_all(status).await;
                    if host == "download" {
                        // A server that speaks first may break the `CONNECT`.
                        let _ = stream.read_u8().await;
                        let _ = stream.write_all(&payload(DOWNLOAD)).await;
                    } else {
                        let (mut from, mut to) = tokio::io::split(stream);
                        let _ = tokio::io::copy(&mut from, &mut to).await;
                    }
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Self {
            addr,
            targets,
            open,
        }
    }

    /// The next `CONNECT` target.
    async fn target(&mut self) -> String {
        let next = self.targets.recv();
        let next = tokio::time::timeout(Duration::from_secs(5), next).await;
        next.expect("no CONNECT").unwrap()
    }

    async fn all_closed(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.open.load(Ordering::SeqCst) != 0 {
            assert!(Instant::now() < deadline, "a connection is still open");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// A DNS server that reports each name it is asked about. It takes
/// [`NAMES_DELAY`] to answer.
struct NameServer {
    addr: SocketAddr,
    asked: mpsc::UnboundedReceiver<String>,
}

const NAMES_DELAY: Duration = Duration::from_millis(50);

/// A DNS server that gives every name `address` at once, or says there is none.
async fn instant_name_server(address: Option<Ipv4Addr>) -> SocketAddr {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    tokio::spawn(async move {
        let mut query = [0; 512];
        loop {
            let (len, from) = socket.recv_from(&mut query).await.unwrap();
            let query = Message::from_vec(&query[..len]).unwrap();
            let code = match address {
                Some(_) => ResponseCode::NoError,
                None => ResponseCode::NXDomain,
            };
            let answer = answer(query, code, address);
            socket.send_to(&answer, from).await.unwrap();
        }
    });
    addr
}

fn answer(
    query: Message,
    code: ResponseCode,
    addresses: impl IntoIterator<Item = Ipv4Addr>,
) -> Vec<u8> {
    let name = query.queries[0].name.clone();
    let mut answer = Message::error_msg(query.metadata.id, query.metadata.op_code, code);
    answer.add_queries(query.queries);
    let records = addresses.into_iter();
    answer.add_answers(records.map(|ip| Record::from_rdata(name.clone(), 60, RData::A(A(ip)))));
    answer.to_vec().unwrap()
}

/// Says the name is another one of [`HOST`], whose real address comes with it if
/// that was asked for.
fn alias_of_game(query: Message) -> Vec<u8> {
    let host = Name::from_ascii(format!("{HOST}.")).unwrap();
    let alias = RData::CNAME(CNAME(host.clone()));
    let alias = Record::from_rdata(query.queries[0].name.clone(), 60, alias);
    let id = query.metadata.id;
    let mut answer = Message::error_msg(id, query.metadata.op_code, ResponseCode::NoError);
    answer.add_queries(query.queries);
    answer.add_answer(alias);
    if answer.queries[0].query_type == RecordType::A {
        answer.add_answer(Record::from_rdata(host, 60, RData::A(A(REAL_IP))));
    }
    answer.to_vec().unwrap()
}

impl NameServer {
    async fn start() -> Self {
        let (over_tcp, over_udp, addr) = loop {
            let over_tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = over_tcp.local_addr().unwrap();
            // Another program may have the same port for UDP.
            if let Ok(over_udp) = UdpSocket::bind(addr).await {
                break (over_tcp, over_udp, addr);
            }
        };
        let (report, asked) = mpsc::unbounded_channel();
        let report_udp = report.clone();
        tokio::spawn(async move {
            let mut query = [0; 512];
            loop {
                let (len, from) = over_udp.recv_from(&mut query).await.unwrap();
                let answer = Self::answer(&query[..len], &report_udp);
                tokio::time::sleep(NAMES_DELAY).await;
                over_udp.send_to(&answer, from).await.unwrap();
            }
        });
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = over_tcp.accept().await.unwrap();
                let mut query = vec![0; stream.read_u16().await.unwrap().into()];
                stream.read_exact(&mut query).await.unwrap();
                let answer = Self::answer(&query, &report);
                stream.write_u16(answer.len() as u16).await.unwrap();
                stream.write_all(&answer).await.unwrap();
            }
        });
        Self { addr, asked }
    }

    fn answer(query: &[u8], report: &mpsc::UnboundedSender<String>) -> Vec<u8> {
        let query = Message::from_vec(query).unwrap();
        let name = query.queries[0].name.to_ascii();
        let (code, addresses) = match name.as_str() {
            "www.example.net." => (ResponseCode::NoError, vec![REAL_IP]),
            "big.example.net." => (ResponseCode::NoError, vec![REAL_IP; 200]),
            "fake.example.net." => (ResponseCode::NoError, vec![FAKE_IP]),
            "missing.example.net." => (ResponseCode::NXDomain, vec![]),
            _ => (ResponseCode::Refused, vec![]),
        };
        let alias = name == "alias.example.net.";
        let _ = report.send(name);
        if alias {
            return alias_of_game(query);
        }
        answer(query, code, addresses)
    }
}

/// What the name server gives out.
const REAL_IP: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);

/// What a proxy tool in "fake IP" mode gives out.
const FAKE_IP: Ipv4Addr = Ipv4Addr::new(198, 18, 0, 9);

fn addresses(answer: &Message) -> Vec<Ipv4Addr> {
    let records = answer.answers.iter();
    records
        .map(|record| match record.data {
            RData::A(A(ip)) => ip,
            _ => panic!("not an address: {record}"),
        })
        .collect()
}

fn params(proxy: &EchoProxy) -> PhoneParams {
    PhoneParams {
        listen: "127.0.0.1:0".parse().unwrap(),
        keys: TunnelKeys {
            private: StaticSecret::from(SERVER_KEY),
            phone: PublicKey::from(&StaticSecret::from(PHONE_KEY)),
            preshared: PRESHARED,
        },
        domains: vec!["example.com".into()],
        networks: Vec::new(),
        proxied_port: None,
        dns: Some(Vec::new()),
        proxy: proxy.addr,
        certificate: b"the certificate".to_vec(),
    }
}

/// The phone's IP packets, waiting to go in or out.
#[derive(Default)]
struct Packets {
    received: VecDeque<Vec<u8>>,
    to_send: VecDeque<Vec<u8>>,
}

struct Received(Vec<u8>);
struct ToSend<'a>(&'a mut VecDeque<Vec<u8>>);

impl phy::RxToken for Received {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl phy::TxToken for ToSend<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut packet = vec![0; len];
        let result = f(&mut packet);
        self.0.push_back(packet);
        result
    }
}

impl phy::Device for Packets {
    type RxToken<'a> = Received;
    type TxToken<'a> = ToSend<'a>;

    fn receive(&mut self, _: SmolInstant) -> Option<(Received, ToSend<'_>)> {
        let packet = self.received.pop_front()?;
        Some((Received(packet), ToSend(&mut self.to_send)))
    }

    fn transmit(&mut self, _: SmolInstant) -> Option<ToSend<'_>> {
        Some(ToSend(&mut self.to_send))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ip;
        capabilities.max_transmission_unit = MTU.into();
        capabilities
    }
}

struct Phone {
    socket: UdpSocket,
    tunn: Tunn,
    net: Interface,
    packets: Packets,
    next_port: u16,
    /// Share of datagrams lost in each direction.
    loss: f64,
    rng: StdRng,
}

impl Phone {
    async fn new(link: &PhoneLink) -> Self {
        Self::with(link, PHONE_IP, PHONE_KEY, PRESHARED).await
    }

    async fn with(link: &PhoneLink, ip: Ipv4Addr, key: [u8; 32], preshared: [u8; 32]) -> Self {
        let server = PublicKey::from(&StaticSecret::from(SERVER_KEY));
        Self::connect(link.local_addr(), server, ip, key, preshared).await
    }

    /// Sets the phone up as the WireGuard app does from a QR code.
    async fn from_config(config: &str) -> Self {
        let lines = config.lines().filter_map(|line| line.split_once(" = "));
        let value: HashMap<_, _> = lines.collect();
        let key = |name| -> [u8; 32] {
            let key = BASE64_STANDARD.decode(value[name]).unwrap();
            key.try_into().unwrap()
        };
        assert_eq!(value["DNS"], GATEWAY_IP.to_string());
        assert_eq!(value["MTU"], MTU.to_string());
        Self::connect(
            value["Endpoint"].parse().unwrap(),
            key("PublicKey").into(),
            value["Address"]
                .strip_suffix("/32")
                .unwrap()
                .parse()
                .unwrap(),
            key("PrivateKey"),
            key("PresharedKey"),
        )
        .await
    }

    async fn connect(
        link: SocketAddr,
        server: PublicKey,
        ip: Ipv4Addr,
        key: [u8; 32],
        preshared: [u8; 32],
    ) -> Self {
        let mut packets = Packets::default();
        let mut net = Interface::new(
            Config::new(HardwareAddress::Ip),
            &mut packets,
            SmolInstant::now(),
        );
        net.update_ip_addrs(|addrs| addrs.push(IpCidr::new(ip.into(), 32)).unwrap());
        net.routes_mut().add_default_ipv4_route(ip).unwrap();
        Self {
            socket: connected_socket(link).await,
            tunn: Tunn::new(key.into(), server, Some(preshared), None, 0, None),
            net,
            packets,
            next_port: 50_000,
            loss: 0.0,
            rng: StdRng::seed_from_u64(7),
        }
    }

    /// Asks for `name` over UDP, as often as it takes.
    async fn ask(&mut self, name: &str, record_type: RecordType) -> Message {
        self.ask_all(&[name], record_type).await
    }

    /// Asks for all `names` in one query.
    async fn ask_all(&mut self, names: &[&str], record_type: RecordType) -> Message {
        let query = query(names, record_type);
        let answer = self.ask_datagram((GATEWAY_IP, 53), &query).await;
        Message::from_vec(&answer).unwrap()
    }

    /// Sends `question` over UDP, as often as it takes to get an answer.
    async fn ask_datagram(&mut self, to: (Ipv4Addr, u16), question: &[u8]) -> Vec<u8> {
        let buffer = || {
            let metadata = vec![udp::PacketMetadata::EMPTY; 4];
            udp::PacketBuffer::new(metadata, vec![0; 4096])
        };
        let mut sockets = SocketSet::new(vec![]);
        let handle = sockets.add(udp::Socket::new(buffer(), buffer()));
        self.next_port += 1;
        let socket = sockets.get_mut::<udp::Socket>(handle);
        socket.bind(self.next_port).unwrap();

        let deadline = Instant::now() + PATIENCE;
        let mut send_at = Instant::now();
        while Instant::now() < deadline {
            let socket = sockets.get_mut::<udp::Socket>(handle);
            if let Ok((answer, _)) = socket.recv() {
                return answer.to_vec();
            }
            if Instant::now() >= send_at {
                socket.send_slice(question, to).unwrap();
                send_at += Duration::from_secs(7);
            }
            self.net
                .poll(SmolInstant::now(), &mut self.packets, &mut sockets);
            self.exchange().await;
            self.net
                .poll(SmolInstant::now(), &mut self.packets, &mut sockets);
        }
        panic!("no answer from {to:?}");
    }

    /// Asks for `name` over TCP.
    async fn ask_over_tcp(&mut self, name: &str, record_type: RecordType) -> Message {
        let query = query(&[name], record_type);
        let request = [&(query.len() as u16).to_be_bytes(), &query[..]].concat();
        let whole = |got: &[u8]| {
            let len = got.first_chunk().map(|len| u16::from_be_bytes(*len));
            len.is_some_and(|len| got.len() >= 2 + usize::from(len))
        };
        let to = (GATEWAY_IP, 53).into();
        let answer = self.transfer(to, &request, whole, PATIENCE).await;
        Message::from_vec(&answer[2..]).unwrap()
    }

    /// The address the phone is told to use for `host`.
    async fn resolve(&mut self, host: &str) -> Ipv4Addr {
        addresses(&self.ask(host, RecordType::A).await)[0]
    }

    /// Fetches `path` from the gateway and returns the head and the body.
    async fn get(&mut self, path: &str) -> (String, Vec<u8>) {
        let request = format!("GET {path} HTTP/1.1\r\nHost: {GATEWAY_IP}\r\n\r\n");
        let to = (GATEWAY_IP, 80).into();
        let got = self
            .transfer(to, request.as_bytes(), |_| false, PATIENCE)
            .await;
        let end = got.windows(4).position(|four| four == b"\r\n\r\n").unwrap();
        let head = String::from_utf8(got[..end].to_vec()).unwrap();
        (head, got[end + 4..].to_vec())
    }

    async fn game(&mut self) -> SocketAddr {
        (self.resolve(HOST).await, 443).into()
    }

    /// Opens a connection, sends `payload` and waits for it to come back.
    async fn echo(&mut self, to: SocketAddr, payload: &[u8], patience: Duration) -> Vec<u8> {
        let whole = |got: &[u8]| got.len() >= payload.len();
        self.transfer(to, payload, whole, patience).await
    }

    /// Opens a connection, sends `payload` and returns what came back before
    /// it was `enough`, the connection closed or `patience` ran out.
    async fn transfer(
        &mut self,
        to: SocketAddr,
        payload: &[u8],
        enough: impl Fn(&[u8]) -> bool,
        patience: Duration,
    ) -> Vec<u8> {
        let mut unsent = Some(payload);
        let talk = |got: &[u8], out: &mut Vec<u8>| {
            out.extend_from_slice(unsent.take().unwrap_or_default());
            enough(got)
        };
        self.converse(to, talk, patience).await
    }

    /// Like `transfer`, but `talk` sees all that came in so far, adds to what
    /// goes out, and returns whether that was enough.
    async fn converse(
        &mut self,
        to: SocketAddr,
        mut talk: impl FnMut(&[u8], &mut Vec<u8>) -> bool,
        patience: Duration,
    ) -> Vec<u8> {
        let SocketAddr::V4(to) = to else {
            panic!("the simulated phone only speaks IPv4");
        };
        let buffer = || tcp::SocketBuffer::new(vec![0; 65_536]);
        let mut sockets = SocketSet::new(vec![]);
        let handle = sockets.add(tcp::Socket::new(buffer(), buffer()));
        self.next_port += 1;
        sockets
            .get_mut::<tcp::Socket>(handle)
            .connect(self.net.context(), to, self.next_port)
            .unwrap();

        let deadline = Instant::now() + patience;
        let (mut sent, mut got, mut out) = (0, Vec::new(), Vec::new());
        while !talk(&got, &mut out) && Instant::now() < deadline {
            self.net
                .poll(SmolInstant::now(), &mut self.packets, &mut sockets);
            let socket = sockets.get_mut::<tcp::Socket>(handle);
            if socket.can_send() {
                sent += socket.send_slice(&out[sent..]).unwrap();
            }
            while socket.can_recv() {
                socket
                    .recv(|data| {
                        got.extend_from_slice(data);
                        (data.len(), ())
                    })
                    .unwrap();
            }
            if !socket.is_open() || socket.state() == tcp::State::CloseWait {
                break;
            }
            self.net
                .poll(SmolInstant::now(), &mut self.packets, &mut sockets);
            self.exchange().await;
        }
        got
    }

    /// Sends what is queued, then waits briefly for datagrams.
    async fn exchange(&mut self) {
        let mut out = vec![0; 65_535];
        while let Some(packet) = self.packets.to_send.pop_front() {
            let result = self.tunn.encapsulate(&packet, &mut out);
            transmit(&self.socket, result, self.rng.random_bool(self.loss)).await;
        }
        let result = self.tunn.update_timers(&mut out);
        transmit(&self.socket, result, false).await;

        let mut datagram = vec![0; 65_535];
        let wait = Duration::from_millis(5);
        let Ok(Ok(mut len)) = tokio::time::timeout(wait, self.socket.recv(&mut datagram)).await
        else {
            return;
        };
        loop {
            if !self.rng.random_bool(self.loss) {
                self.unwrap(&datagram[..len], &mut out).await;
            }
            match self.socket.try_recv(&mut datagram) {
                Ok(next) => len = next,
                Err(_) => return,
            }
        }
    }

    async fn unwrap(&mut self, datagram: &[u8], out: &mut [u8]) {
        let mut result = self.tunn.decapsulate(None, datagram, out);
        loop {
            match result {
                TunnResult::WriteToTunnelV4(packet, _) => {
                    self.packets.received.push_back(packet.to_vec());
                    return;
                }
                TunnResult::WriteToNetwork(_) => transmit(&self.socket, result, false).await,
                _ => return,
            }
            result = self.tunn.decapsulate(None, &[], out);
        }
    }
}

async fn connected_socket(link: SocketAddr) -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    socket.connect(link).await.unwrap();
    socket
}

async fn transmit(socket: &UdpSocket, result: TunnResult<'_>, lost: bool) {
    if let TunnResult::WriteToNetwork(datagram) = result {
        if !lost {
            let _ = socket.send(datagram).await;
        }
    }
}

fn query(names: &[&str], record_type: RecordType) -> Vec<u8> {
    let mut query = Message::query();
    query.metadata.recursion_desired = true;
    for name in names {
        query.add_query(Query::query(Name::from_ascii(name).unwrap(), record_type));
    }
    query.to_vec().unwrap()
}

/// Bytes whose order matters, so a reordered or repeated segment shows up.
fn payload(len: usize) -> Vec<u8> {
    StdRng::seed_from_u64(1).random_iter().take(len).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn game_connection_reaches_the_proxy_by_host_name() {
    let mut proxy = EchoProxy::start().await;
    let link = PhoneLink::start(params(&proxy)).await.unwrap();
    assert!(link.last_seen().is_none());

    let mut phone = Phone::new(&link).await;
    let game = phone.game().await;
    let sent = payload(200_000);
    let got = phone.echo(game, &sent, PATIENCE).await;

    assert!(got == sent, "{} of {} bytes intact", got.len(), sent.len());
    assert_eq!(proxy.target().await, "game.example.com:443");
    assert!(link.last_seen().unwrap() < Duration::from_secs(5));
}

#[tokio::test(flavor = "multi_thread")]
async fn transfer_survives_packet_loss() {
    let proxy = EchoProxy::start().await;
    let link = PhoneLink::start(params(&proxy)).await.unwrap();
    let mut phone = Phone::new(&link).await;
    let game = phone.game().await;
    assert_eq!(phone.echo(game, b"hello", PATIENCE).await, b"hello");

    phone.loss = 0.03;
    let sent = payload(100_000);
    let got = phone.echo(game, &sent, PATIENCE).await;
    assert!(got == sent, "{} of {} bytes intact", got.len(), sent.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn other_destinations_are_closed_without_reaching_the_proxy() {
    let mut proxy = EchoProxy::start().await;
    let link = PhoneLink::start(params(&proxy)).await.unwrap();
    let mut phone = Phone::new(&link).await;

    phone.game().await;
    let on_this_pc = TcpListener::bind("127.0.0.1:0").await.unwrap();
    for to in [
        on_this_pc.local_addr().unwrap(),
        proxy.addr,
        "192.168.1.1:80".parse().unwrap(),
        "198.18.0.1:443".parse().unwrap(),
        (GATEWAY_IP, 443).into(),
    ] {
        let started = Instant::now();
        assert!(phone.echo(to, b"hello", PATIENCE).await.is_empty(), "{to}");
        assert!(started.elapsed() < Duration::from_secs(10), "{to} hung");
    }

    let soon = Duration::from_millis(200);
    let reached = tokio::time::timeout(soon, on_this_pc.accept()).await;
    assert!(reached.is_err(), "the phone reached a port on this PC");

    let on_this_pc = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let to = (Ipv4Addr::LOCALHOST, on_this_pc.local_addr().unwrap().port());
    let asked = tokio::time::timeout(soon, phone.ask_datagram(to, b"hello")).await;
    assert!(asked.is_err());
    let reached = on_this_pc.try_recv(&mut [0; 16]);
    assert!(reached.is_err(), "the phone reached a UDP port on this PC");
    assert!(proxy.targets.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn servers_without_a_name_are_reached_by_address() {
    let mut proxy = EchoProxy::start().await;
    let other_app = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let game = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let game = game.local_addr().unwrap();
    let link = PhoneLink::start(PhoneParams {
        networks: vec!["127.0.0.0/8".parse().unwrap()],
        proxied_port: Some(game.port()),
        ..params(&proxy)
    })
    .await
    .unwrap();
    let mut phone = Phone::new(&link).await;

    assert_eq!(phone.echo(game, b"hello", PATIENCE).await, b"hello");
    assert_eq!(proxy.target().await, game.to_string());

    let to = other_app.local_addr().unwrap();
    let answer = async {
        let (mut stream, _) = other_app.accept().await.unwrap();
        let mut question = [0; 5];
        stream.read_exact(&mut question).await.unwrap();
        stream.write_all(b"world").await.unwrap();
        stream
    };
    let (got, _stream) = tokio::join!(phone.echo(to, b"hello", PATIENCE), answer);
    assert_eq!(got, b"world");
    assert!(proxy.targets.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn datagrams_pass_both_ways() {
    let proxy = EchoProxy::start().await;
    let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let to = (Ipv4Addr::LOCALHOST, server.local_addr().unwrap().port());
    tokio::spawn(async move {
        let mut question = [0; 2048];
        while let Ok((len, from)) = server.recv_from(&mut question).await {
            // More than the phone can take in one packet, then just as much.
            for size in [1500, MTU as usize - 27, MTU as usize - 28] {
                let answer = [&question[..len], &payload(size - len)].concat();
                server.send_to(&answer, from).await.unwrap();
            }
        }
    });
    let link = PhoneLink::start(PhoneParams {
        networks: vec!["127.0.0.0/8".parse().unwrap()],
        ..params(&proxy)
    })
    .await
    .unwrap();
    let mut phone = Phone::new(&link).await;

    for question in [&b"hello"[..], b""] {
        let answer = phone.ask_datagram(to, question).await;
        assert!(answer.starts_with(question));
        assert_eq!(answer.len(), MTU as usize - 28);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_refused_by_the_proxy_is_closed() {
    let mut proxy = EchoProxy::start().await;
    let link = PhoneLink::start(params(&proxy)).await.unwrap();
    let mut phone = Phone::new(&link).await;

    let to = (phone.resolve("refused.example.com").await, 443).into();
    let started = Instant::now();
    assert!(phone.echo(to, b"hello", PATIENCE).await.is_empty());
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(proxy.target().await, "refused.example.com:443");
    proxy.all_closed().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_is_closed_when_the_proxy_is_down() {
    let proxy = EchoProxy::start().await;
    let nobody = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = nobody.local_addr().unwrap();
    drop(nobody);
    let link = PhoneLink::start(PhoneParams {
        proxy: addr,
        ..params(&proxy)
    })
    .await
    .unwrap();

    let started = Instant::now();
    let mut phone = Phone::new(&link).await;
    let game = phone.game().await;
    let got = phone.echo(game, b"hello", PATIENCE).await;
    assert!(got.is_empty());
    assert!(started.elapsed() < Duration::from_secs(10), "it hung");
}

#[tokio::test(flavor = "multi_thread")]
async fn everything_sent_before_the_server_closes_arrives() {
    let proxy = EchoProxy::start().await;
    let link = PhoneLink::start(params(&proxy)).await.unwrap();
    let mut phone = Phone::new(&link).await;

    let to = (phone.resolve("download.example.com").await, 80).into();
    let started = Instant::now();
    let got = phone.transfer(to, b"x", |_| false, PATIENCE).await;
    assert!(got == payload(DOWNLOAD), "{} bytes", got.len());
    assert!(started.elapsed() < Duration::from_secs(20), "never closed");
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_keys_do_not_connect() {
    let mut proxy = EchoProxy::start().await;
    let link = PhoneLink::start(params(&proxy)).await.unwrap();
    let game = Phone::new(&link).await.game().await;
    let wait = Duration::from_secs(2);

    for (key, preshared) in [([9; 32], PRESHARED), (PHONE_KEY, [9; 32])] {
        let mut phone = Phone::with(&link, PHONE_IP, key, preshared).await;
        assert!(phone.echo(game, b"hello", wait).await.is_empty());
        assert!(phone.tunn.time_since_last_handshake().is_none());
    }
    assert!(link.last_seen().unwrap() > wait);
    assert!(proxy.targets.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn packets_from_another_address_are_dropped() {
    let mut proxy = EchoProxy::start().await;
    let link = PhoneLink::start(params(&proxy)).await.unwrap();
    let game = Phone::new(&link).await.game().await;
    let other = Ipv4Addr::new(10, 66, 66, 9);
    let mut phone = Phone::with(&link, other, PHONE_KEY, PRESHARED).await;

    let wait = Duration::from_secs(2);
    assert!(phone.echo(game, b"hello", wait).await.is_empty());
    assert!(phone.tunn.time_since_last_handshake().is_some());
    assert!(proxy.targets.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn phone_can_change_networks() {
    let proxy = EchoProxy::start().await;
    let link = PhoneLink::start(params(&proxy)).await.unwrap();
    let mut phone = Phone::new(&link).await;
    let game = phone.game().await;
    assert_eq!(phone.echo(game, b"hello", PATIENCE).await, b"hello");

    phone.socket = connected_socket(link.local_addr()).await;
    let started = Instant::now();
    assert_eq!(phone.echo(game, b"again", PATIENCE).await, b"again");
    assert!(started.elapsed() < Duration::from_secs(3), "needed a rekey");
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_closes_connections_and_frees_the_port() {
    let proxy = EchoProxy::start().await;
    let link = PhoneLink::start(params(&proxy)).await.unwrap();
    let mut phone = Phone::new(&link).await;
    let game = phone.game().await;
    assert_eq!(phone.echo(game, b"hello", PATIENCE).await, b"hello");
    assert_eq!(proxy.open.load(Ordering::SeqCst), 1);

    let listen = link.local_addr();
    link.stop().await;
    proxy.all_closed().await;
    let restarted = PhoneLink::start(PhoneParams {
        listen,
        ..params(&proxy)
    })
    .await
    .unwrap();

    let mut phone = Phone::new(&restarted).await;
    assert_eq!(phone.game().await, game, "the phone may still use it");
    assert_eq!(phone.echo(game, b"again", PATIENCE).await, b"again");
}

#[tokio::test(flavor = "multi_thread")]
async fn game_hosts_only_ever_resolve_to_the_tunnel() {
    let mut proxy = EchoProxy::start().await;
    let mut names = NameServer::start().await;
    let link = PhoneLink::start(PhoneParams {
        dns: Some(vec![names.addr]),
        ..params(&proxy)
    })
    .await
    .unwrap();
    let mut phone = Phone::new(&link).await;

    let game = phone.resolve("Game.Example.com").await;
    assert_eq!(game.octets()[..2], [198, 18]);
    assert_eq!(phone.echo((game, 443).into(), b"hi", PATIENCE).await, b"hi");
    assert_eq!(proxy.target().await, "game.example.com:443");
    let over_tcp = phone.ask_over_tcp(HOST, RecordType::A).await;
    assert_eq!(addresses(&over_tcp), [game]);

    for other in [RecordType::AAAA, RecordType::HTTPS] {
        let answer = phone.ask(HOST, other).await;
        assert_eq!(answer.metadata.response_code, ResponseCode::NoError);
        assert!(answer.answers.is_empty(), "{other}");
    }
    // It may not learn of another server that would answer for the game.
    let other_server = phone.ask("_dns.resolver.arpa", RecordType::SVCB).await;
    assert_eq!(other_server.metadata.response_code, ResponseCode::NoError);
    let two = phone
        .ask_all(&["www.example.net", HOST], RecordType::A)
        .await;
    assert_eq!(two.metadata.response_code, ResponseCode::FormErr);
    assert!(names.asked.try_recv().is_err());
}

/// Regression: one of Riichi City's hosts was missing from the domains. It is an
/// alias of another, whose real address the phone then learned as well.
#[tokio::test(flavor = "multi_thread")]
async fn aliases_of_a_game_host_resolve_to_the_tunnel() {
    let mut proxy = EchoProxy::start().await;
    let names = NameServer::start().await;
    let link = PhoneLink::start(PhoneParams {
        dns: Some(vec![names.addr]),
        ..params(&proxy)
    })
    .await
    .unwrap();
    let mut phone = Phone::new(&link).await;

    let alias = "alias.example.net";
    for record_type in [RecordType::AAAA, RecordType::HTTPS] {
        let answer = phone.ask(alias, record_type).await;
        assert!(answer.answers.is_empty(), "{answer}");
    }
    let ip = phone.resolve(alias).await;
    assert_eq!(ip.octets()[..2], [198, 18]);
    assert_eq!(phone.echo((ip, 443).into(), b"hi", PATIENCE).await, b"hi");
    assert_eq!(proxy.target().await, "alias.example.net:443");
}

#[tokio::test(flavor = "multi_thread")]
async fn other_names_get_the_answer_of_this_pcs_dns_server() {
    let proxy = EchoProxy::start().await;
    let mut names = NameServer::start().await;
    let link = PhoneLink::start(PhoneParams {
        dns: Some(vec![names.addr]),
        ..params(&proxy)
    })
    .await
    .unwrap();
    let mut phone = Phone::new(&link).await;

    assert_eq!(phone.resolve("www.example.net").await, REAL_IP);
    assert_eq!(names.asked.recv().await.unwrap(), "www.example.net.");
    let missing = phone.ask("missing.example.net", RecordType::A).await;
    assert_eq!(missing.metadata.response_code, ResponseCode::NXDomain);

    // More than one packet holds, so the phone is sent to TCP for it.
    let big = phone.ask("big.example.net", RecordType::A).await;
    assert!(big.metadata.truncation && big.answers.is_empty());
    let big = phone.ask_over_tcp("big.example.net", RecordType::A).await;
    assert_eq!(addresses(&big), [REAL_IP; 200]);
    assert_eq!(link.dns_problem(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_working_dns_server_is_enough() {
    let proxy = EchoProxy::start().await;
    let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let names = NameServer::start().await;
    let link = PhoneLink::start(PhoneParams {
        dns: Some(vec![silent.local_addr().unwrap(), names.addr]),
        ..params(&proxy)
    })
    .await
    .unwrap();
    let mut phone = Phone::new(&link).await;
    let started = Instant::now();
    assert_eq!(phone.resolve("www.example.net").await, REAL_IP);
    assert!(started.elapsed() < Duration::from_secs(3));

    let refused = phone.ask("refused.example.net", RecordType::A).await;
    assert_eq!(refused.metadata.response_code, ResponseCode::ServFail);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_useful_dns_answer_beats_a_faster_useless_one() {
    let proxy = EchoProxy::start().await;
    let names = NameServer::start().await;
    for useless in [None, Some(FAKE_IP)] {
        let link = PhoneLink::start(PhoneParams {
            dns: Some(vec![instant_name_server(useless).await, names.addr]),
            ..params(&proxy)
        })
        .await
        .unwrap();
        let mut phone = Phone::new(&link).await;
        assert_eq!(phone.resolve("www.example.net").await, REAL_IP);
        assert_eq!(link.dns_problem(), None);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn silent_dns_server_hardly_delays_a_missing_name() {
    let proxy = EchoProxy::start().await;
    let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let silent = silent.local_addr().unwrap();
    let link = PhoneLink::start(PhoneParams {
        dns: Some(vec![silent, instant_name_server(None).await]),
        ..params(&proxy)
    })
    .await
    .unwrap();
    let mut phone = Phone::new(&link).await;
    let started = Instant::now();
    let missing = phone.ask("www.example.net", RecordType::A).await;
    assert_eq!(missing.metadata.response_code, ResponseCode::NXDomain);
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test(flavor = "multi_thread")]
async fn lookups_from_many_ports_do_not_use_up_the_limit() {
    let proxy = EchoProxy::start().await;
    let link = PhoneLink::start(params(&proxy)).await.unwrap();
    let mut phone = Phone::new(&link).await;
    for count in 0..300 {
        let started = Instant::now();
        phone.ask(HOST, RecordType::AAAA).await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "stuck after {count}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dns_problems_are_reported() {
    let proxy = EchoProxy::start().await;
    let names = NameServer::start().await;
    for (servers, problem) in [
        (vec![], DnsProblem::NoServers),
        (vec![names.addr], DnsProblem::FakeAddresses),
    ] {
        let link = PhoneLink::start(PhoneParams {
            dns: Some(servers),
            ..params(&proxy)
        })
        .await
        .unwrap();
        let mut phone = Phone::new(&link).await;
        let answer = phone.ask("fake.example.net", RecordType::A).await;
        assert_eq!(answer.metadata.response_code, ResponseCode::ServFail);
        assert!(answer.answers.is_empty());
        assert_eq!(link.dns_problem(), Some(problem));
        phone.game().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn phone_can_download_the_certificate() {
    let proxy = EchoProxy::start().await;
    let link = PhoneLink::start(params(&proxy)).await.unwrap();
    let mut phone = Phone::new(&link).await;
    let (head, body) = phone.get("/").await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let media_type = "content-type: application/x-x509-ca-cert";
    assert!(head.contains(media_type), "{head}");
    assert_eq!(body, b"the certificate");

    let (head, _) = phone.get("/favicon.ico").await;
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
}

/// Sends `host` a request over TLS that the proxy blocks as telemetry, so the
/// answer is its own. Trusts only `root`.
async fn beacon_over_tls(phone: &mut Phone, host: &'static str, root: Vec<u8>) -> String {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(root)).unwrap();
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = host.try_into().unwrap();
    let mut client = ClientConnection::new(Arc::new(config), name).unwrap();
    let request = format!("GET /game_manager/TslogServlet HTTP/1.1\r\nHost: {host}\r\n\r\n");
    client.writer().write_all(request.as_bytes()).unwrap();

    let (mut read, mut answer) = (0, Vec::new());
    let talk = |got: &[u8], out: &mut Vec<u8>| {
        let mut new = &got[read..];
        read = got.len();
        while !new.is_empty() {
            client.read_tls(&mut new).unwrap();
            client.process_new_packets().unwrap();
        }
        while client.wants_write() {
            client.write_tls(out).unwrap();
        }
        // It reports `WouldBlock` once it has read what there is.
        let _ = client.reader().read_to_end(&mut answer);
        answer.ends_with(b"\r\n\r\n")
    };
    let to = (phone.resolve(host).await, 443).into();
    phone.converse(to, talk, PATIENCE).await;
    String::from_utf8(answer).unwrap()
}

/// The whole way from the QR code to the real proxy. One test, as a process
/// can only have one `Session`.
#[tokio::test(flavor = "multi_thread")]
async fn capture_backend_runs_the_link_next_to_the_proxy() {
    let tmp = tempfile::tempdir().unwrap();
    let session = Session::init(&tmp.path().join("logs"), "info", "info", &[]).unwrap();
    let notify_bus = notify_bus();
    let mut notices = notify_bus.subscribe();
    let ctx = CaptureCtx {
        session: Arc::new(session),
        platform: Platform::Majsoul,
        mjai_bus: mjai_bus(),
        notify_bus,
        autoplay: None,
        http: HttpCaptureConfig::default(),
    };
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = free.local_addr().unwrap();
    drop(free);
    let taken = UdpSocket::bind("0.0.0.0:0").await.unwrap();
    let config = ProxyConfig {
        addr: proxy_addr.to_string(),
        ca_dir: tmp.path().join("ca"),
        phone: PhoneConfig {
            enabled: true,
            port: taken.local_addr().unwrap().port(),
        },
        ..ProxyConfig::default()
    };
    let link = SharedPhoneLink::default();
    let start = || {
        let force_close = Arc::new(Notify::new());
        let http = HttpCaptureConfig::default();
        let backend = HudsuckerBackend::new(config.clone(), http, force_close, link.clone());
        let (shutdown, stop) = ShutdownToken::new();
        (
            tokio::spawn(Box::new(backend).run(ctx.clone(), shutdown)),
            stop,
        )
    };
    let proxy_listens = || async move {
        while TcpStream::connect(proxy_addr).await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let limit = Duration::from_secs(5);

    // Without its port the link stays off, and the proxy runs all the same.
    let (backend, stop) = start();
    tokio::time::timeout(limit, proxy_listens()).await.unwrap();
    assert!(!info(&config, &link, Some(Ipv4Addr::LOCALHOST)).running);
    let notice = notices.try_recv().unwrap();
    assert_eq!(notice.id.as_deref(), Some("phone-link-error"));
    stop.send(()).unwrap();
    tokio::time::timeout(limit, backend)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    drop(taken);

    let (backend, stop) = start();
    tokio::time::timeout(limit, proxy_listens()).await.unwrap();
    let before = info(&config, &link, Some(Ipv4Addr::LOCALHOST));
    assert!(before.running && before.last_seen_secs.is_none());
    let mut phone = Phone::from_config(&before.phone_config.unwrap()).await;
    let (_, certificate) = phone.get("/").await;
    let answer = beacon_over_tls(&mut phone, "game.maj-soul.com", certificate).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer:?}");
    assert!(info(&config, &link, Some(Ipv4Addr::LOCALHOST))
        .last_seen_secs
        .is_some());

    stop.send(()).unwrap();
    tokio::time::timeout(limit, backend)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!info(&config, &link, Some(Ipv4Addr::LOCALHOST)).running);
    UdpSocket::bind(("0.0.0.0", config.phone.port))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn busy_port_is_reported() {
    let proxy = EchoProxy::start().await;
    let taken = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let listen = taken.local_addr().unwrap();
    let result = PhoneLink::start(PhoneParams {
        listen,
        ..params(&proxy)
    })
    .await;
    let error = result.err().expect("the port is taken").to_string();
    assert!(error.contains(&listen.to_string()), "{error}");
}
