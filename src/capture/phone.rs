//! Runs the phone link next to the MITM proxy. The link itself, [`crate::phone`],
//! knows nothing of Akagi; what it needs from the config is worked out here.

use crate::config::{Platform, ProxyConfig};
use crate::phone::{
    PhoneKeys, PhoneLink, PhoneParams, GATEWAY_IP, HOLO_MAHJONG_NETWORKS, HOLO_MAHJONG_PORT,
    MAHJONG_SOUL_DOMAINS, RIICHI_CITY_DOMAINS, TELEMETRY_DOMAIN, TENHOU_DOMAINS,
};
use crate::proxy::ca_certificate;
use crate::schema::{LanAddress, PhoneLinkInfo};
use crate::util::resolve_dir;
use anyhow::{ensure, Context, Result};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// What became of the link of the running capture backend.
#[derive(Default)]
pub enum LinkState {
    #[default]
    Off,
    Running(PhoneLink),
    /// It did not start, for this reason.
    Failed(String),
}

/// Written by the capture backend and read for the UI.
pub type SharedPhoneLink = Arc<Mutex<LinkState>>;

/// Starts the link if the config asks for it.
pub async fn start(config: &ProxyConfig, platform: Platform) -> Result<Option<PhoneLink>> {
    if !config.phone.enabled {
        return Ok(None);
    }
    PhoneLink::start(params(config, platform)?).await.map(Some)
}

fn params(config: &ProxyConfig, platform: Platform) -> Result<PhoneParams> {
    ensure!(config.phone.port != 0, "the port must not be 0");
    Ok(PhoneParams {
        listen: (Ipv4Addr::UNSPECIFIED, config.phone.port).into(),
        keys: PhoneKeys::load_or_create(&keys_path(config))?.tunnel(),
        domains: domains(platform, config.block_telemetry),
        // In the configuration of every phone, and other apps use them too.
        networks: HOLO_MAHJONG_NETWORKS.to_vec(),
        proxied_port: (platform == Platform::HoloMahjong).then_some(HOLO_MAHJONG_PORT),
        dns: None,
        proxy: proxy_address(config)?,
        certificate: ca_certificate(&resolve_dir(&config.ca_dir))?,
    })
}

/// The hosts the phone has to reach through the proxy.
fn domains(platform: Platform, block_telemetry: bool) -> Vec<String> {
    let game = match platform {
        Platform::Majsoul => MAHJONG_SOUL_DOMAINS,
        Platform::RiichiCity => RIICHI_CITY_DOMAINS,
        Platform::Tenhou => TENHOU_DOMAINS,
        // Its servers have no names.
        Platform::HoloMahjong => &[],
    };
    let telemetry = match platform {
        // It would report our certificate if its beacons went around us.
        Platform::Majsoul => true,
        Platform::RiichiCity => block_telemetry,
        Platform::Tenhou | Platform::HoloMahjong => false,
    };
    let telemetry = telemetry.then_some(&TELEMETRY_DOMAIN);
    let domains = game.iter().chain(telemetry);
    domains.map(|domain| domain.to_string()).collect()
}

/// Where this PC itself reaches the proxy.
fn proxy_address(config: &ProxyConfig) -> Result<SocketAddr> {
    let mut address: SocketAddr = config
        .addr
        .parse()
        .with_context(|| format!("invalid proxy address {}", config.addr))?;
    ensure!(address.port() != 0, "the proxy needs a fixed port");
    match address.ip() {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED) => address.set_ip(Ipv4Addr::LOCALHOST.into()),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED) => address.set_ip(Ipv6Addr::LOCALHOST.into()),
        _ => {}
    }
    Ok(address)
}

fn keys_path(config: &ProxyConfig) -> PathBuf {
    resolve_dir(&config.ca_dir).join("akagi-phone.toml")
}

/// Everything the UI shows about the link. `ip` is the address of this PC that
/// the phone shall use, or `None` for the likeliest. Blocks while it asks the
/// system for this PC's addresses.
pub fn info(config: &ProxyConfig, link: &SharedPhoneLink, ip: Option<Ipv4Addr>) -> PhoneLinkInfo {
    let addresses = lan_addresses();
    let ip = ip.or_else(|| Some(addresses.first()?.ip));
    let (phone_config, error) = match phone_config(config, ip) {
        Ok(phone_config) => (Some(phone_config), None),
        Err(e) => (None, Some(format!("{e:#}"))),
    };
    let state = link.lock().expect("phone link lock poisoned");
    let (link, start_error) = match &*state {
        LinkState::Running(link) => (Some(link).filter(|link| link.is_running()), None),
        LinkState::Failed(reason) => (None, Some(reason.clone())),
        LinkState::Off => (None, None),
    };
    PhoneLinkInfo {
        phone_config,
        error,
        certificate_url: format!("http://{GATEWAY_IP}/"),
        addresses,
        running: link.is_some(),
        start_error,
        last_seen_secs: link.and_then(|link| Some(link.last_seen()?.as_secs())),
        dns_problem: link.and_then(PhoneLink::dns_problem),
    }
}

fn phone_config(config: &ProxyConfig, ip: Option<Ipv4Addr>) -> Result<String> {
    let port = config.phone.port;
    ensure!(port != 0, "the port must not be 0");
    let ip = ip.context("this PC has no network address")?;
    let keys = PhoneKeys::load_or_create(&keys_path(config))?;
    Ok(keys.phone_config(ip, port))
}

/// Makes new keys. A running link keeps the old ones until it is restarted.
pub fn reset_keys(config: &ProxyConfig) -> Result<()> {
    PhoneKeys::reset(&keys_path(config)).map(drop)
}

struct Adapter {
    name: String,
    ips: Vec<Ipv4Addr>,
    physical: bool,
    gateway: bool,
    /// It has the default route.
    default: bool,
}

/// This PC's addresses a phone may reach, the likeliest first.
fn lan_addresses() -> Vec<LanAddress> {
    let adapters = netdev::get_interfaces().into_iter().map(|adapter| Adapter {
        ips: adapter.ipv4.iter().map(|net| net.addr()).collect(),
        physical: adapter.is_physical(),
        gateway: adapter.gateway.is_some(),
        default: adapter.default,
        name: adapter.friendly_name.unwrap_or(adapter.name),
    });
    rank(adapters)
}

fn rank(adapters: impl IntoIterator<Item = Adapter>) -> Vec<LanAddress> {
    let mut ranked = Vec::new();
    for adapter in adapters {
        for ip in adapter.ips {
            // 198.18.0.0/15 belongs to proxy tools' virtual adapters.
            let proxy_tool = matches!(ip.octets(), [198, 18 | 19, ..]);
            if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || proxy_tool {
                continue;
            }
            // A VPN takes the default route, but the phone is on the real network.
            let order = (
                !(adapter.physical && adapter.gateway),
                !adapter.default,
                !adapter.physical,
                !ip.is_private(),
            );
            let interface = adapter.name.clone();
            ranked.push((order, LanAddress { ip, interface }));
        }
    }
    ranked.sort_by_key(|(order, _)| *order);
    ranked.into_iter().map(|(_, address)| address).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(dir: &std::path::Path) -> ProxyConfig {
        ProxyConfig {
            ca_dir: dir.to_path_buf(),
            ..ProxyConfig::default()
        }
    }

    #[test]
    fn telemetry_passes_the_proxy_where_it_matters() {
        let has_telemetry = |platform, block| {
            let domains = domains(platform, block);
            domains.iter().any(|domain| domain == "log.aliyuncs.com")
        };
        assert!(has_telemetry(Platform::Majsoul, true));
        assert!(has_telemetry(Platform::Majsoul, false));
        assert!(has_telemetry(Platform::RiichiCity, true));
        assert!(!has_telemetry(Platform::RiichiCity, false));
        assert!(!has_telemetry(Platform::Tenhou, true));
        assert!(!has_telemetry(Platform::HoloMahjong, true));
    }

    #[test]
    fn every_game_reaches_the_proxy() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        for (platform, domain, port) in [
            (Platform::Majsoul, Some("maj-soul.com"), None),
            (Platform::RiichiCity, Some("mahjong-jp.net"), None),
            (Platform::Tenhou, Some("mjv.jp"), None),
            (Platform::HoloMahjong, None, Some(5001)),
        ] {
            let params = params(&config, platform).unwrap();
            let first = params.domains.first().map(String::as_str);
            assert_eq!((first, params.proxied_port), (domain, port));
            // The phone keeps its configuration when the game changes.
            assert_eq!(params.networks, HOLO_MAHJONG_NETWORKS);
        }
    }

    #[tokio::test]
    async fn link_only_starts_when_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path());
        assert!(start(&config, Platform::Majsoul).await.unwrap().is_none());
        assert!(
            !keys_path(&config).exists(),
            "no keys until they are needed"
        );

        config.phone.enabled = true;
        config.phone.port = 0;
        assert!(start(&config, Platform::Majsoul).await.is_err());
    }

    #[test]
    fn proxy_on_every_interface_is_reached_over_loopback() {
        let mut config = ProxyConfig::default();
        for (addr, expected) in [
            ("0.0.0.0:23410", "127.0.0.1:23410"),
            ("[::]:23410", "[::1]:23410"),
            ("192.168.1.5:1", "192.168.1.5:1"),
        ] {
            config.addr = addr.into();
            assert_eq!(proxy_address(&config).unwrap().to_string(), expected);
        }
        config.addr = "127.0.0.1:0".into();
        assert!(proxy_address(&config).is_err());
    }

    const IP: Option<Ipv4Addr> = Some(Ipv4Addr::new(192, 168, 1, 5));

    #[test]
    fn info_has_the_chosen_address_and_follows_new_keys() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let info = || info(&config, &SharedPhoneLink::default(), IP);
        let before = info();
        assert!(!before.running && before.error.is_none());
        let text = before.phone_config.unwrap();
        assert!(text.contains("Endpoint = 192.168.1.5:23411\n"), "{text}");

        reset_keys(&config).unwrap();
        assert_ne!(info().phone_config.unwrap(), text);
    }

    #[test]
    fn unusable_settings_give_an_error_instead_of_a_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path());
        assert!(phone_config(&config, IP).is_ok());
        assert!(phone_config(&config, None).is_err());

        config.phone.port = 0;
        let info = info(&config, &SharedPhoneLink::default(), IP);
        assert!(info.phone_config.is_none() && info.error.is_some());
    }

    /// Each adapter is its name, its address and what applies to it.
    fn ranked(adapters: &[(&str, &str, &str)]) -> Vec<String> {
        let adapters = adapters.iter().map(|(name, ip, traits)| Adapter {
            name: name.to_string(),
            ips: vec![ip.parse().unwrap()],
            physical: traits.contains("physical"),
            gateway: traits.contains("gateway"),
            default: traits.contains("default"),
        });
        let ranked = rank(adapters).into_iter();
        ranked.map(|address| address.interface).collect()
    }

    #[test]
    fn address_on_the_phones_network_comes_first() {
        let docker = ("docker0", "172.17.0.1", "");
        let wifi = ("wifi", "192.168.1.5", "physical gateway default");
        let second = ("second", "192.168.2.5", "physical gateway");
        let adapters = [docker, second, wifi, ("lo", "127.0.0.1", "")];
        assert_eq!(ranked(&adapters), ["wifi", "second", "docker0"]);

        // With a VPN or a proxy tool, which take the default route.
        let wifi = ("wifi", "192.168.1.5", "physical gateway");
        let vpn = ("vpn", "10.8.0.2", "gateway default");
        assert_eq!(ranked(&[docker, vpn, wifi]), ["wifi", "vpn", "docker0"]);
        let proxy_tool = ("tun0", "198.18.0.1", "default");
        assert_eq!(ranked(&[docker, proxy_tool, wifi]), ["wifi", "docker0"]);

        // The network card has no address of its own if it is part of a bridge.
        let bridge = ("br0", "192.168.1.5", "gateway default");
        let spare = ("spare", "192.168.9.9", "physical");
        assert_eq!(
            ranked(&[docker, spare, bridge]),
            ["br0", "spare", "docker0"]
        );
    }
}
