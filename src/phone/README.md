# Phone link

Lets a phone on the same network play through the MITM proxy. The phone runs
the official WireGuard app; this module is the other end of that tunnel.

`src/capture/phone.rs` starts it next to the proxy when `[proxy.phone] enabled`
is set.

```
phone ──UDP──▶ tunnel.rs ──IP packets──▶ gateway.rs ──CONNECT host:port──▶ proxy
               (boringtun)               (ipstack) ├──▶ other servers in the routed networks
                                                   ├──port 53──▶ dns.rs ──▶ this PC's DNS servers
                                                   └──port 80──▶ portal.rs
```

Nothing here needs administrator rights or a network adapter: the packets are
turned back into TCP streams inside the process.

## Files

- `mod.rs`: `PhoneLink::start` / `stop`, and the tunnel's addresses and MTU.
- `tunnel.rs`: the UDP socket and the WireGuard session.
- `routes.rs`: the games' domains and networks, and where a connection leads.
- `dns.rs`: answers the phone's DNS queries.
- `gateway.rs`: accepts the phone's connections and relays them.
- `portal.rs`: gives the phone the proxy's CA certificate.
- `keys.rs`: the keys of both ends, their file, and the phone's configuration.

Apart from the parameters of `PhoneLink::start`, the module uses nothing else
from Akagi. Keep it that way, so it can be reused in a build for the phone.

## Setting up a phone

The settings page has a dialog for this, `PhoneLinkDialog.tsx`, which polls the
`phone_link_info` command. The steps on an iPhone or iPad:

1. Scan the QR code of `PhoneKeys::phone_config` with the WireGuard app and turn
   the tunnel on.
2. Open `http://10.66.66.1/` in Safari and allow the download. It answers with
   the certificate itself, so there is no page to get through first.
3. Install it under Settings → General → VPN & Device Management, then turn it
   on under General → About → Certificate Trust Settings.

HoloMahjong needs only the first step, as it plays over cleartext HTTP/2. The
other games play over TLS, which is why the phone needs the certificate.

### Android

The tunnel is the same, but an Android app that leaves the check to the system
only accepts a certificate the user installed if its network security
configuration says so. Chrome's does. The packages on the games' own sites
(Mahjong Soul 4.0.16, Riichi City 2.2.8.5) have none that does, so the dialog
suggests the web version of Mahjong Soul and Tenhou, and warns that Riichi City,
which has no web version, probably does not work. None of this has been tried on
a device yet.

## Supporting another game

Add its domains to `routes.rs`, name them in `domains` in
`src/capture/phone.rs`, and set `supportsPhone` and `phoneNeedsCertificate` in
`frontend/src/lib/platforms.ts`. To find them, play on a phone through a proxy
that lists every connection, such as mitmproxy in WireGuard mode, and cover the
lobby, friend matches and ranked matches. Leave out hosts that only serve
downloads. Look at every host from the start of the game on, not only at the one
it plays on: Riichi City measures four and chooses one, and a host that is not
in the list may win just because it is not slowed down by the tunnel.

For a game that connects to a bare IP address, as HoloMahjong does, list the
networks and the port of its servers in `routes.rs`, add the networks to
`AllowedIPs` in `keys.rs` and name the port in `params` in
`src/capture/phone.rs`. Phones then have to scan the code again.

## Behaviour worth knowing

- **Game traffic is picked out by DNS.** The WireGuard app makes `10.66.66.1`
  the phone's DNS server. A game host gets a fake address, which leads into the
  tunnel. Any other name gets the answer of this PC's DNS servers, so the phone
  connects to it directly, without this PC.
- **HoloMahjong's servers are picked out by address.** They have no name. The
  phone sends everything for Tencent Cloud's networks in Japan (and, for the
  sake of a short list, some elsewhere) through the tunnel, other apps' traffic
  included. The gateway passes that on unread, TCP and UDP, whichever game is
  chosen, so the same code serves every game. Only TCP port 5001 goes to the
  proxy, and only for HoloMahjong. If that game shows no suggestions, check
  whether its server is in `HOLO_MAHJONG_NETWORKS` and on that port. UDP
  datagrams too large for the tunnel are dropped.
- **An alias of a game host gets no address.** The answer for the alias would
  also tell the phone the real address of the host behind it, and connections to
  either would go around the tunnel. Nor does it get a fake address. Anyone can
  make such an alias, and the proxy looks the name up again when it connects, so
  its owner could lead the phone to this PC or its network. The log then says
  that an alias was refused; if a game stops working, its domain is missing from
  `routes.rs`.
- **A DNS provider of the phone's own goes around the link.** With a provider
  set under "Private DNS" on Android, or as secure DNS in a browser, the phone
  shows as connected but the game never reaches the proxy.
- **The keys are in `akagi-phone.toml`** in `ca_dir`. On Linux and macOS only
  the user can read it; on Windows it has the permissions of that folder. They
  must not reach a log or the config, which goes to the frontend whole.
- **The names the phone looks up are never logged**, as they come from every app
  on it. The proxy does log the game hosts it connects to.
- **A game host has no IPv6 address and no HTTPS record.** Either would let the
  game connect around the tunnel, so those queries get an empty answer.
- **All of this PC's DNS servers are asked at once.** The first answer with
  records wins. An empty one waits half a second for the others, as only a VPN's
  own server knows the names inside it.
- **This PC's DNS servers must give out real addresses.** Proxy tools in "fake
  IP" mode answer with addresses from `198.18.0.0/15` that only work on this PC.
  Such a query fails, and `PhoneLink::dns_problem` says why. There is no
  fallback to a public DNS server.
- **Connections go to the proxy by host name.** The proxy tunnels a Majsoul
  `CONNECT` to port 443 of an IP address unread, so the gateway turns the fake
  address back into the name. The address is derived from the name, so after a
  restart a host gets the same one again (barring a collision, which the order
  of lookups decides).
- **Everything else is refused.** A destination without a route is closed, so
  the phone cannot reach this PC or its network through the tunnel. The proxy
  has to hold the same line for requests inside a connection; see "A tunnel
  serves one host" in `src/proxy/README.md`. ICMP is dropped, and so is UDP that
  is neither DNS nor for one of the networks above.
- **A refused connection is shut down, not dropped.** `ipstack` leaves the SYN
  unanswered when a stream is dropped right after `accept`, and the phone then
  hangs instead of failing.
- **The phone's handshake does not move the endpoint.** Someone else on the
  network can replay it. A transport packet, or an answer to our own handshake,
  proves the sender holds the session key.
- **Connections are not spawned.** They run inside the link's own task, so
  `stop` returns only after every one of them is gone.
- **A zero-length read ends the stack.** `ipstack` takes it for a closed
  device, so `TunnelDevice` must never pass on an empty packet.
- **One phone per key pair.** Two phones with the same configuration take the
  tunnel from each other.
- **After a restart the phone may need about 15 seconds.** WireGuard stays
  silent about sessions it does not know, so the phone keeps using the old one
  until its own timeout.

## Tests

`cargo test --test phone_link` runs a simulated phone (`boringtun` and
`smoltcp`) against a real `PhoneLink`, with a fake proxy and a fake DNS server on
loopback. It resolves each host before connecting, as a phone does, and also
runs with 3% packet loss. One test goes the whole way: it sets the phone up from
the configuration text, downloads the certificate, and uses it for a TLS
connection through the real proxy.
