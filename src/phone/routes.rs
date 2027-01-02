//! Which addresses inside the tunnel stand for which game host.

use ipnet::Ipv4Net;
use std::collections::hash_map::{DefaultHasher, Entry};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Mutex;

/// Usable addresses in 198.18.0.0/16, a range reserved for benchmarking
/// (RFC 2544), so no host on the Internet has one.
const FAKE_IPS: u32 = 65_534;

/// Seen on iOS, where the lobby and games use ports 443 and 8443 of
/// `maj-soul.com`; the others are the international servers'. The hosts that
/// serve updates (`catmajsoul.com`, `catmjstudio.com`) are left out, as the
/// download would only get slower.
pub const MAHJONG_SOUL_DOMAINS: &[&str] = &[
    "maj-soul.com",
    "mahjongsoul.com",
    "majsoul.com",
    "yo-star.com",
];

/// Seen on iOS. The game measures hosts of all three and plays on one of them, so
/// a domain that is missing here can take the whole game around the tunnel.
pub const RIICHI_CITY_DOMAINS: &[&str] = &["mahjong-jp.net", "riichimj.com", "sanbeiman.com"];

/// The web version and the app, which shows the same page, play over WebSockets to
/// different hosts of this domain.
pub const TENHOU_DOMAINS: &[&str] = &["mjv.jp"];

/// HoloMahjong plays on a server without a name, a different one each time. Its
/// 35 servers seen so far were all in Tencent Cloud's networks in Japan, which
/// these cover as of January 2027.
pub const HOLO_MAHJONG_NETWORKS: [Ipv4Net; 7] = [
    Ipv4Net::new_assert(Ipv4Addr::new(43, 128, 0, 0), 11),
    Ipv4Net::new_assert(Ipv4Addr::new(43, 160, 0, 0), 13),
    Ipv4Net::new_assert(Ipv4Addr::new(101, 32, 96, 0), 23),
    Ipv4Net::new_assert(Ipv4Addr::new(124, 156, 192, 0), 18),
    Ipv4Net::new_assert(Ipv4Addr::new(150, 109, 140, 0), 23),
    Ipv4Net::new_assert(Ipv4Addr::new(150, 109, 192, 0), 20),
    Ipv4Net::new_assert(Ipv4Addr::new(210, 171, 232, 0), 21),
];

/// The port of all those servers.
pub const HOLO_MAHJONG_PORT: u16 = 5001;

/// Where Mahjong Soul reports the certificates it was shown. It has to pass the
/// proxy, which blocks or corrects the reports.
pub const TELEMETRY_DOMAIN: &str = "log.aliyuncs.com";

/// Where a connection of the phone leads.
#[derive(Debug, PartialEq)]
pub(super) enum Route {
    /// To the proxy, which is asked for this `host:port`.
    Proxy(String),
    /// Straight to the address the phone asked for.
    Direct,
}

/// Maps host names to fake addresses the phone routes into the tunnel, so a
/// connection can be handed to the proxy by name. Names are in lower case.
pub(super) struct Routes {
    domains: Vec<String>,
    networks: Vec<Ipv4Net>,
    proxied_port: Option<u16>,
    hosts: Mutex<HashMap<Ipv4Addr, Box<str>>>,
}

impl Routes {
    pub(super) fn new(
        domains: Vec<String>,
        networks: Vec<Ipv4Net>,
        proxied_port: Option<u16>,
    ) -> Self {
        Self {
            domains,
            networks,
            proxied_port,
            hosts: Mutex::default(),
        }
    }

    /// Whether `host` is one of the domains or below one.
    pub(super) fn covers(&self, host: &str) -> bool {
        self.domains.iter().any(|domain| {
            let rest = host.strip_suffix(domain.as_str());
            rest.is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        })
    }

    /// The fake address for `host`. Derived from the name, so a restart
    /// normally gives the same one and the phone may keep using it.
    pub(super) fn assign(&self, host: &str) -> Option<Ipv4Addr> {
        let mut hosts = self.hosts.lock().unwrap();
        let start = first_slot(host);
        for step in 0..FAKE_IPS {
            let ip = fake_ip((start + step) % FAKE_IPS);
            match hosts.entry(ip) {
                Entry::Occupied(taken) if **taken.get() == *host => return Some(ip),
                Entry::Occupied(_) => {}
                Entry::Vacant(free) => {
                    free.insert(host.into());
                    return Some(ip);
                }
            }
        }
        None
    }

    /// `None` when the phone has no business connecting to `dst`.
    pub(super) fn route(&self, dst: SocketAddr) -> Option<Route> {
        if self.in_networks(dst.ip()) {
            return Some(if self.proxied_port == Some(dst.port()) {
                Route::Proxy(dst.to_string())
            } else {
                Route::Direct
            });
        }
        let IpAddr::V4(ip) = dst.ip() else {
            return None;
        };
        let hosts = self.hosts.lock().unwrap();
        let host = hosts.get(&ip)?;
        Some(Route::Proxy(format!("{host}:{}", dst.port())))
    }

    /// Whether `ip` is in one of the networks the phone reaches through this PC.
    pub(super) fn in_networks(&self, ip: IpAddr) -> bool {
        matches!(ip, IpAddr::V4(ip) if self.networks.iter().any(|network| network.contains(&ip)))
    }
}

fn first_slot(host: &str) -> u32 {
    let mut hasher = DefaultHasher::new();
    host.hash(&mut hasher);
    (hasher.finish() % u64::from(FAKE_IPS)) as u32
}

fn fake_ip(slot: u32) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(Ipv4Addr::new(198, 18, 0, 1)) + slot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routes() -> Routes {
        let domains = vec!["example.com".into(), "game.test".into()];
        Routes::new(domains, vec!["203.0.113.0/24".parse().unwrap()], Some(5001))
    }

    #[test]
    fn domains_are_matched_on_their_boundary() {
        let routes = routes();
        for host in [
            "example.com",
            "a.example.com",
            "b.a.example.com",
            "x.game.test",
        ] {
            assert!(routes.covers(host), "{host}");
        }
        for host in [
            "",
            "com",
            "notexample.com",
            "example.com.evil.test",
            "example.org",
        ] {
            assert!(!routes.covers(host), "{host}");
        }
    }

    /// The hosts Riichi City chooses from when it starts.
    #[test]
    fn riichi_city_cannot_choose_a_host_outside() {
        let domains = RIICHI_CITY_DOMAINS.iter().map(|d| d.to_string()).collect();
        let routes = Routes::new(domains, Vec::new(), None);
        for host in [
            "aga-alb.mahjong-jp.net",
            "cn2aws.mahjong-jp.net",
            "cn2aws.riichimj.com",
            "cn2aws.sanbeiman.com",
        ] {
            assert!(routes.covers(host), "{host}");
        }
    }

    fn at(ip: Ipv4Addr, port: u16) -> SocketAddr {
        (ip, port).into()
    }

    #[test]
    fn assigned_address_leads_back_to_the_host() {
        let routes = routes();
        let ip = routes.assign("game.example.com").unwrap();
        assert_eq!(routes.assign("game.example.com"), Some(ip));
        let to_host = Route::Proxy("game.example.com:443".into());
        assert_eq!(routes.route(at(ip, 443)), Some(to_host));
    }

    #[test]
    fn address_survives_a_restart() {
        let before = routes();
        before.assign("other.example.com").unwrap();
        let ip = before.assign("game.example.com").unwrap();
        assert_eq!(routes().assign("game.example.com"), Some(ip));
    }

    #[test]
    fn hosts_that_collide_get_different_addresses() {
        let routes = routes();
        let taken = fake_ip(first_slot("game.example.com"));
        routes
            .hosts
            .lock()
            .unwrap()
            .insert(taken, "other.example.com".into());
        let ip = routes.assign("game.example.com").unwrap();
        assert_ne!(ip, taken);
        let to_host = Route::Proxy("game.example.com:443".into());
        assert_eq!(routes.route(at(ip, 443)), Some(to_host));
    }

    #[test]
    fn fake_addresses_stay_inside_the_routed_range() {
        assert_eq!(fake_ip(0), Ipv4Addr::new(198, 18, 0, 1));
        assert_eq!(fake_ip(FAKE_IPS - 1), Ipv4Addr::new(198, 18, 255, 254));
    }

    #[test]
    fn unassigned_destinations_have_no_route() {
        let routes = routes();
        routes.assign("game.example.com").unwrap();
        for dst in [
            "127.0.0.1:443",
            "192.168.1.1:80",
            "10.66.66.1:443",
            "[::1]:443",
        ] {
            assert_eq!(routes.route(dst.parse().unwrap()), None, "{dst}");
        }
    }

    #[test]
    fn only_one_port_in_the_networks_leads_to_the_proxy() {
        let routes = routes();
        let route = |dst: &str| routes.route(dst.parse().unwrap());
        let game = Route::Proxy("203.0.113.7:5001".into());
        assert_eq!(route("203.0.113.7:5001"), Some(game));
        assert_eq!(route("203.0.113.7:443"), Some(Route::Direct));
        assert_eq!(route("203.0.114.7:5001"), None);
    }
}
