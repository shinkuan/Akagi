//! The WireGuard half: UDP datagrams on one side, IP packets on the other.

use super::{MTU, PHONE_IP};
use boringtun::noise::{Tunn, TunnResult};
use boringtun::x25519::{PublicKey, StaticSecret};
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{ready, Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::UdpSocket;
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;
use tracing::{info, warn};

/// Largest UDP datagram; boringtun panics on a destination that is too small.
const DATAGRAM_MAX: usize = 65_535;

/// Packets waiting in each direction. Beyond this they are dropped and TCP
/// resends them.
const QUEUE: usize = 1024;

/// WireGuard message type of a transport packet.
const TRANSPORT_DATA: u8 = 4;

/// The phone sends a keepalive every 25 s, so a longer gap is a new visit.
const ABSENT_AFTER: Duration = Duration::from_secs(60);

/// Secrets, so deliberately not `Debug`.
#[derive(Clone)]
pub struct TunnelKeys {
    pub private: StaticSecret,
    pub phone: PublicKey,
    pub preshared: [u8; 32],
}

pub(super) struct Tunnel {
    socket: UdpSocket,
    tunn: Tunn,
    /// Where the phone last sent an authenticated packet from.
    endpoint: Option<SocketAddr>,
    seen: watch::Sender<Option<Instant>>,
    incoming: mpsc::Sender<Vec<u8>>,
    outgoing: mpsc::Receiver<Vec<u8>>,
}

impl Tunnel {
    pub(super) fn new(
        socket: UdpSocket,
        keys: TunnelKeys,
        seen: watch::Sender<Option<Instant>>,
    ) -> (Self, TunnelDevice) {
        let (incoming, device_rx) = mpsc::channel(QUEUE);
        let (device_tx, outgoing) = mpsc::channel(QUEUE);
        let tunn = Tunn::new(
            keys.private,
            keys.phone,
            Some(keys.preshared),
            None,
            0,
            None,
        );
        let tunnel = Self {
            socket,
            tunn,
            endpoint: None,
            seen,
            incoming,
            outgoing,
        };
        let device = TunnelDevice {
            incoming: device_rx,
            outgoing: device_tx,
        };
        (tunnel, device)
    }

    /// Runs until the TCP stack drops its end.
    pub(super) async fn run(mut self) {
        let mut datagram = vec![0; DATAGRAM_MAX];
        let mut out = vec![0; DATAGRAM_MAX];
        let mut timers = tokio::time::interval(Duration::from_millis(250));
        timers.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                received = self.socket.recv_from(&mut datagram) => match received {
                    Ok((len, from)) => self.receive(&datagram[..len], from, &mut out).await,
                    // Windows reports an unreachable phone on the next receive.
                    Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
                    Err(e) => {
                        warn!("phone link receive failed: {e}");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                },
                packet = self.outgoing.recv() => {
                    let Some(packet) = packet else { return };
                    if let Some(endpoint) = self.endpoint {
                        let result = self.tunn.encapsulate(&packet, &mut out);
                        send(&self.socket, result, endpoint).await;
                    }
                }
                _ = timers.tick() => self.update_timers(&mut out).await,
            }
        }
    }

    async fn update_timers(&mut self, out: &mut [u8]) {
        let result = self.tunn.update_timers(out);
        if let Some(endpoint) = self.endpoint {
            send(&self.socket, result, endpoint).await;
        }
    }

    async fn receive(&mut self, datagram: &[u8], from: SocketAddr, out: &mut [u8]) {
        // To boringtun an empty datagram is a request for queued packets.
        let Some(&kind) = datagram.first() else {
            return;
        };
        if kind != TRANSPORT_DATA {
            // boringtun dates a new session by its last timer update, which is
            // long ago when this PC has just woken up.
            self.update_timers(out).await;
        }
        let has_session = match self.tunn.decapsulate(Some(from.ip()), datagram, out) {
            TunnResult::Err(_) => return,
            TunnResult::WriteToTunnelV4(packet, source) => {
                if source == PHONE_IP {
                    let _ = self.incoming.try_send(packet.to_vec());
                }
                true
            }
            TunnResult::WriteToNetwork(reply) => {
                // Data in reply completes a handshake we began. Any other reply
                // may be to a message someone else replayed.
                let completes = reply[0] == TRANSPORT_DATA;
                let _ = self.socket.send_to(reply, from).await;
                completes
            }
            _ => kind == TRANSPORT_DATA,
        };
        if !has_session {
            return;
        }
        self.endpoint = Some(from);
        let previous = self.seen.send_replace(Some(Instant::now()));
        if previous.is_none_or(|at| at.elapsed() > ABSENT_AFTER) {
            info!("phone connected");
        }
        // Packets that were waiting for a session.
        while let result @ TunnResult::WriteToNetwork(_) = self.tunn.decapsulate(None, &[], out) {
            send(&self.socket, result, from).await;
        }
    }
}

/// A failed send is a lost datagram, which WireGuard and TCP both recover from.
async fn send(socket: &UdpSocket, result: TunnResult<'_>, to: SocketAddr) {
    if let TunnResult::WriteToNetwork(datagram) = result {
        let _ = socket.send_to(datagram, to).await;
    }
}

/// The IP side of the tunnel, shaped like a TUN device: one packet per read or
/// write.
pub(super) struct TunnelDevice {
    incoming: mpsc::Receiver<Vec<u8>>,
    outgoing: mpsc::Sender<Vec<u8>>,
}

impl AsyncRead for TunnelDevice {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            match ready!(self.incoming.poll_recv(cx)) {
                // An empty read would mean the device is gone.
                Some(packet) if packet.is_empty() || packet.len() > usize::from(MTU) => continue,
                Some(packet) => buf.put_slice(&packet),
                None => {}
            }
            return Poll::Ready(Ok(()));
        }
    }
}

impl AsyncWrite for TunnelDevice {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        packet: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(match self.outgoing.try_send(packet.to_vec()) {
            Err(TrySendError::Closed(_)) => Err(io::ErrorKind::BrokenPipe.into()),
            _ => Ok(packet.len()),
        })
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// One end of the tunnel as the phone sees it.
    struct Peer {
        socket: UdpSocket,
        tunn: Tunn,
        out: Vec<u8>,
    }

    impl Peer {
        async fn new(server: SocketAddr) -> Self {
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            socket.connect(server).await.unwrap();
            let server = PublicKey::from(&StaticSecret::from([1; 32]));
            Self {
                socket,
                tunn: Tunn::new([2; 32].into(), server, Some([3; 32]), None, 0, None),
                out: vec![0; DATAGRAM_MAX],
            }
        }

        async fn send(&mut self, packet: &[u8]) {
            let result = self.tunn.encapsulate(packet, &mut self.out);
            let TunnResult::WriteToNetwork(datagram) = result else {
                panic!("nothing to send: {result:?}");
            };
            self.socket.send(datagram).await.unwrap();
        }

        /// Answers handshakes until a packet arrives or a second passes.
        async fn receive(&mut self) -> Option<Vec<u8>> {
            let mut datagram = vec![0; DATAGRAM_MAX];
            loop {
                let received = self.socket.recv(&mut datagram);
                let len = tokio::time::timeout(Duration::from_secs(1), received)
                    .await
                    .ok()?
                    .unwrap();
                let mut next = &datagram[..len];
                loop {
                    match self.tunn.decapsulate(None, next, &mut self.out) {
                        TunnResult::WriteToTunnelV4(packet, _) => return Some(packet.to_vec()),
                        TunnResult::WriteToNetwork(reply) => {
                            self.socket.send(reply).await.unwrap();
                        }
                        _ => break,
                    }
                    next = &[];
                }
            }
        }
    }

    async fn tunnel() -> (Tunnel, TunnelDevice, SocketAddr) {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let keys = TunnelKeys {
            private: [1; 32].into(),
            phone: PublicKey::from(&StaticSecret::from([2; 32])),
            preshared: [3; 32],
        };
        let (tunnel, device) = Tunnel::new(socket, keys, watch::channel(None).0);
        (tunnel, device, address)
    }

    /// A bare IPv4 header from the phone, told apart by `id`.
    fn packet(id: u8) -> Vec<u8> {
        let mut header = vec![0x45, 0, 0, 20, 0, id, 0, 0, 64, 6, 0, 0];
        header.extend(PHONE_IP.octets());
        header.extend([198, 18, 0, 1]);
        header
    }

    #[tokio::test]
    async fn empty_datagram_from_a_stranger_is_ignored() {
        let (mut tunnel, _device, address) = tunnel().await;
        let mut phone = Peer::new(address).await;
        let endpoint = phone.socket.local_addr().unwrap();
        tunnel.endpoint = Some(endpoint);
        let mut out = vec![0; DATAGRAM_MAX];
        for id in [1, 2] {
            let result = tunnel.tunn.encapsulate(&packet(id), &mut out);
            send(&tunnel.socket, result, endpoint).await;
        }

        let stranger = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let from = stranger.local_addr().unwrap();
        tunnel.receive(&[], from, &mut out).await;
        assert_eq!(tunnel.endpoint, Some(endpoint));
        assert!(stranger.try_recv(&mut out).is_err());

        tokio::spawn(tunnel.run());
        assert_eq!(phone.receive().await, Some(packet(1)));
        assert_eq!(phone.receive().await, Some(packet(2)));
    }

    #[tokio::test]
    async fn answering_our_handshake_from_a_new_address_moves_the_endpoint() {
        let (mut tunnel, mut device, address) = tunnel().await;
        let old = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        tunnel.endpoint = Some(old.local_addr().unwrap());
        tokio::spawn(tunnel.run());

        device.write_all(&packet(1)).await.unwrap();
        let mut handshake = vec![0; DATAGRAM_MAX];
        let len = old.recv(&mut handshake).await.unwrap();
        let mut phone = Peer::new(address).await;
        let answer = phone
            .tunn
            .decapsulate(None, &handshake[..len], &mut phone.out);
        let TunnResult::WriteToNetwork(answer) = answer else {
            panic!("no answer: {answer:?}");
        };
        phone.socket.send(answer).await.unwrap();
        assert_eq!(phone.receive().await, Some(packet(1)));

        device.write_all(&packet(2)).await.unwrap();
        assert_eq!(phone.receive().await, Some(packet(2)));
    }

    #[tokio::test]
    async fn packet_claiming_no_length_does_not_end_the_stream() {
        let (tunnel, mut device, address) = tunnel().await;
        tokio::spawn(tunnel.run());
        let mut phone = Peer::new(address).await;
        let mut empty = packet(1);
        empty[3] = 0;
        phone.send(&empty).await;
        assert_eq!(phone.receive().await, None);
        phone.send(&packet(2)).await;

        let mut buffer = [0; MTU as usize];
        let len = device.read(&mut buffer).await.unwrap();
        assert_eq!(buffer[..len], packet(2));
    }

    #[tokio::test]
    async fn waiting_packet_is_sent_once_the_phone_answers_the_handshake() {
        let (mut tunnel, mut device, address) = tunnel().await;
        let mut phone = Peer::new(address).await;
        tunnel.endpoint = Some(phone.socket.local_addr().unwrap());
        tokio::spawn(tunnel.run());

        device.write_all(&packet(1)).await.unwrap();
        assert_eq!(phone.receive().await, Some(packet(1)));
    }

    #[tokio::test]
    async fn handshake_alone_does_not_take_over_the_tunnel() {
        let (tunnel, mut device, address) = tunnel().await;
        tokio::spawn(tunnel.run());
        let mut phone = Peer::new(address).await;
        phone.send(&packet(1)).await;
        assert_eq!(phone.receive().await, None);

        // Same keys, but it stops after the first message, as a replay would.
        let mut replay = Peer::new(address).await;
        replay.send(&packet(2)).await;
        let mut reply = [0; 256];
        replay.socket.recv(&mut reply).await.unwrap();

        device.write_all(&packet(3)).await.unwrap();
        assert_eq!(phone.receive().await, Some(packet(3)));
    }
}
