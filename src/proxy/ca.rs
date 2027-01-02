use anyhow::{Context, Result};
use http::uri::Authority;
use hudsucker::{
    certificate_authority::CertificateAuthority,
    rcgen::{
        string::Ia5String, BasicConstraints, CertificateParams, DistinguishedName, DnType,
        ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, SanType,
    },
    rustls::{
        self,
        crypto::CryptoProvider,
        pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
        ServerConfig,
    },
};
use rand::{rng, Rng};
use std::{
    collections::HashMap,
    io::Write,
    net::IpAddr,
    path::Path,
    sync::{Arc, Mutex},
};
use time::{Duration, OffsetDateTime};
use tracing::info;

/// Leaf-cert validity window. Mirrors hudsucker's defaults.
const LEAF_TTL_SECS: i64 = 365 * 24 * 60 * 60;
const NOT_BEFORE_OFFSET_SECS: i64 = 60;

const BASENAME: &str = "akagi-ca";
const CERT_PEM_EXTS: &[&str] = &["cer", "crt", "pem"];
const CERT_DER_EXT: &str = "der";
const KEY_PEM_EXT: &str = "key";
const KEY_DER_EXT: &str = "key.der";

pub fn load_or_generate(dir: &Path) -> Result<IpAwareAuthority> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("Failed to create CA dir {}", dir.display()))?;

    restrict_keys(dir);

    let cert_pem_path = dir.join(format!("{BASENAME}.cer"));
    let key_pem_path = dir.join(format!("{BASENAME}.{KEY_PEM_EXT}"));

    let (cert_pem, key_pem) = if cert_pem_path.exists() && key_pem_path.exists() {
        info!("Loading CA from {}", dir.display());
        let cert_pem = std::fs::read_to_string(&cert_pem_path).context("Failed to read CA cert")?;
        let cert_pem = certificate_only(&cert_pem).to_owned();
        let key_pem = std::fs::read_to_string(&key_pem_path).context("Failed to read CA key")?;
        let key_pair_for_der = KeyPair::from_pem(&key_pem).context("Failed to parse CA key")?;
        write_extra_pem_formats(dir, &cert_pem)?;
        write_extra_key_der(dir, &key_pair_for_der.serialize_der())?;
        (cert_pem, key_pem)
    } else {
        info!("Generating new CA at {}", dir.display());
        let (cert_pem, key_pem, cert_der, key_der) = generate_ca()?;
        std::fs::write(&cert_pem_path, &cert_pem).context("Failed to write CA cert")?;
        write_private(&key_pem_path, key_pem.as_bytes()).context("Failed to write CA key")?;
        write_extra_pem_formats(dir, &cert_pem)?;
        write_cert_der(dir, &cert_der)?;
        write_extra_key_der(dir, &key_der)?;
        (cert_pem, key_pem)
    };

    let key_pair = KeyPair::from_pem(&key_pem).context("Failed to parse CA key")?;
    let issuer =
        Issuer::from_ca_cert_pem(&cert_pem, key_pair).context("Failed to parse CA certificate")?;

    Ok(IpAwareAuthority::new(
        issuer,
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
}

/// The CA certificate in `dir` as DER, which is made if there is none.
pub fn ca_certificate(dir: &Path) -> Result<Vec<u8>> {
    load_or_generate(dir)?;
    // Only the certificate, in case the user's file also holds the key.
    let certificate = CertificateDer::from_pem_file(dir.join(format!("{BASENAME}.cer")))
        .context("Failed to read CA cert")?;
    Ok(certificate.to_vec())
}

/// The certificate in `pem`, without a key that the user's file may also hold.
fn certificate_only(pem: &str) -> &str {
    const END: &str = "-----END CERTIFICATE-----";
    let start = pem.find("-----BEGIN CERTIFICATE-----").unwrap_or(0);
    let end = pem[start..].find(END);
    &pem[start..end.map_or(pem.len(), |end| start + end + END.len())]
}

fn write_extra_pem_formats(dir: &Path, cert_pem: &str) -> Result<()> {
    for ext in CERT_PEM_EXTS {
        let p = dir.join(format!("{BASENAME}.{ext}"));
        if !p.exists() {
            std::fs::write(&p, cert_pem)
                .with_context(|| format!("Failed to write CA cert {}", p.display()))?;
        }
    }
    Ok(())
}

fn write_cert_der(dir: &Path, cert_der: &[u8]) -> Result<()> {
    let p = dir.join(format!("{BASENAME}.{CERT_DER_EXT}"));
    if !p.exists() {
        std::fs::write(&p, cert_der)
            .with_context(|| format!("Failed to write CA cert {}", p.display()))?;
    }
    Ok(())
}

fn write_extra_key_der(dir: &Path, key_der: &[u8]) -> Result<()> {
    let p = dir.join(format!("{BASENAME}.{KEY_DER_EXT}"));
    if p.exists() {
        return Ok(());
    }
    write_private(&p, key_der).with_context(|| format!("Failed to write CA key {}", p.display()))
}

/// Writes a file that, on Unix, only this user can read.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.persist(path)?;
    Ok(())
}

/// Keeps the keys in `dir` from other users of this PC, as older versions did not.
fn restrict_keys(dir: &Path) {
    for ext in [KEY_PEM_EXT, KEY_DER_EXT] {
        restrict_to_user(&dir.join(format!("{BASENAME}.{ext}")));
    }
    for ext in CERT_PEM_EXTS {
        let path = dir.join(format!("{BASENAME}.{ext}"));
        if std::fs::read_to_string(&path).is_ok_and(|pem| pem.contains("PRIVATE KEY")) {
            restrict_to_user(&path);
        }
    }
}

#[cfg(unix)]
fn restrict_to_user(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if !path.exists() {
        return;
    }
    if let Err(e) = std::fs::set_permissions(path, PermissionsExt::from_mode(0o600)) {
        tracing::warn!("other users may be able to read {}: {e}", path.display());
    }
}

/// Windows has no such mode: the key has the permissions of its folder.
#[cfg(not(unix))]
fn restrict_to_user(_: &Path) {}

fn generate_ca() -> Result<(String, String, Vec<u8>, Vec<u8>)> {
    let key_pair = KeyPair::generate().context("Failed to generate CA key pair")?;

    let mut params = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "Akagi Proxy CA");
    dn.push(DnType::OrganizationName, "Akagi");
    params.distinguished_name = dn;
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
    ];

    let cert = params
        .self_signed(&key_pair)
        .context("Failed to self-sign CA certificate")?;

    let cert_pem = cert.pem();
    let cert_der = cert.der().to_vec();
    let key_pem = key_pair.serialize_pem();
    let key_der = key_pair.serialize_der();
    Ok((cert_pem, key_pem, cert_der, key_der))
}

/// Build the parameters for a per-host leaf certificate.
///
/// The crucial difference from hudsucker's built-in `RcgenAuthority`: when the
/// host is an IP literal we emit an `iPAddress` SAN, not a `DnsName`. A DNS SAN
/// holding an IP string is rejected by RFC-6125-compliant TLS clients, so
/// MITMing a server reached by raw IP (Riichi City's game server connects to
/// `<ip>:443`) would otherwise fail the handshake.
fn leaf_params(host: &str) -> CertificateParams {
    // `Authority::host()` keeps the brackets around an IPv6 literal.
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    let mut params = CertificateParams::default();
    params.serial_number = Some(rng().random::<u64>().into());

    let not_before = OffsetDateTime::now_utc() - Duration::seconds(NOT_BEFORE_OFFSET_SECS);
    params.not_before = not_before;
    params.not_after = not_before + Duration::seconds(LEAF_TTL_SECS);

    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, host);
    params.distinguished_name = dn;

    let san = match host.parse::<IpAddr>() {
        Ok(ip) => SanType::IpAddress(ip),
        Err(_) => {
            SanType::DnsName(Ia5String::try_from(host).expect("host is not a valid IA5 string"))
        }
    };
    params.subject_alt_names.push(san);
    // iOS 13 and macOS 10.15 refuse a server certificate without it.
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params
}

/// A hudsucker [`CertificateAuthority`] that issues leaf certs with the correct
/// SAN type for both hostnames and IP literals (the latter is why we can't use
/// the built-in `RcgenAuthority`). Generated configs are cached per host for the
/// lifetime of the proxy.
pub struct IpAwareAuthority {
    issuer: Issuer<'static, KeyPair>,
    private_key: PrivateKeyDer<'static>,
    cache: Mutex<HashMap<String, Arc<ServerConfig>>>,
    provider: Arc<CryptoProvider>,
}

impl IpAwareAuthority {
    pub fn new(issuer: Issuer<'static, KeyPair>, provider: CryptoProvider) -> Self {
        let private_key =
            PrivateKeyDer::from(PrivatePkcs8KeyDer::from(issuer.key().serialize_der()));
        Self {
            issuer,
            private_key,
            cache: Mutex::new(HashMap::new()),
            provider: Arc::new(provider),
        }
    }

    fn gen_cert(&self, host: &str) -> CertificateDer<'static> {
        leaf_params(host)
            .signed_by(self.issuer.key(), &self.issuer)
            .expect("failed to sign leaf certificate")
            .into()
    }
}

impl CertificateAuthority for IpAwareAuthority {
    async fn gen_server_config(&self, authority: &Authority) -> Arc<ServerConfig> {
        let host = authority.host().to_string();
        if let Some(cfg) = self
            .cache
            .lock()
            .expect("CA cache poisoned")
            .get(&host)
            .cloned()
        {
            return cfg;
        }

        let certs = vec![self.gen_cert(&host)];
        let mut server_cfg = ServerConfig::builder_with_provider(Arc::clone(&self.provider))
            .with_safe_default_protocol_versions()
            .expect("failed to set protocol versions")
            .with_no_client_auth()
            .with_single_cert(certs, self.private_key.clone_key())
            .expect("failed to build ServerConfig");
        // hudsucker is built with the http2 feature, so advertise h2 too.
        server_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let server_cfg = Arc::new(server_cfg);

        self.cache
            .lock()
            .expect("CA cache poisoned")
            .insert(host, Arc::clone(&server_cfg));
        server_cfg
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ip_host_gets_ip_san_not_dns() {
        // Regression: Riichi City's game server is reached by raw IP. A DnsName
        // SAN holding an IP would be rejected by the client, dropping the
        // gameplay WebSocket.
        let p = leaf_params("13.112.183.79");
        assert!(
            matches!(p.subject_alt_names.as_slice(), [SanType::IpAddress(_)]),
            "IP host must get an iPAddress SAN, got {:?}",
            p.subject_alt_names
        );
    }

    #[test]
    fn ipv6_host_gets_ip_san() {
        let p = leaf_params("2001:db8::1");
        assert!(matches!(
            p.subject_alt_names.as_slice(),
            [SanType::IpAddress(_)]
        ));
    }

    #[test]
    fn bracketed_ipv6_from_authority_gets_ip_san() {
        // Regression: `gen_server_config` passes `Authority::host()`, which is
        // `[2001:db8::1]` for an IPv6 CONNECT, and that used to become a DnsName SAN.
        let authority: Authority = "[2001:db8::1]:443".parse().unwrap();
        let p = leaf_params(authority.host());
        let expected: IpAddr = "2001:db8::1".parse().unwrap();
        assert!(
            matches!(p.subject_alt_names.as_slice(), [SanType::IpAddress(ip)] if *ip == expected),
            "bracketed IPv6 host must get an iPAddress SAN, got {:?}",
            p.subject_alt_names
        );
    }

    #[test]
    fn hostname_gets_dns_san() {
        let p = leaf_params("game.maj-soul.com");
        assert!(matches!(
            p.subject_alt_names.as_slice(),
            [SanType::DnsName(_)]
        ));
    }

    #[test]
    fn leaf_certificate_says_it_is_for_a_server() {
        let (cert_pem, key_pem, ..) = generate_ca().unwrap();
        let key = KeyPair::from_pem(&key_pem).unwrap();
        let issuer = Issuer::from_ca_cert_pem(&cert_pem, key).unwrap();
        let ca = IpAwareAuthority::new(issuer, rustls::crypto::aws_lc_rs::default_provider());

        let leaf = ca.gen_cert("game.example.com");
        let (_, leaf) = x509_parser::parse_x509_certificate(&leaf).unwrap();
        let usage = leaf.extended_key_usage().unwrap();
        assert!(usage.expect("no extended key usage").value.server_auth);
        let valid = leaf.validity();
        let seconds = valid.not_after.timestamp() - valid.not_before.timestamp();
        assert!(seconds <= 825 * 24 * 60 * 60, "{seconds}");
    }

    #[test]
    fn ca_certificate_leaves_out_a_key_in_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let (cert_pem, key_pem, cert_der, _) = generate_ca().unwrap();
        std::fs::write(dir.path().join("akagi-ca.key"), &key_pem).unwrap();
        std::fs::write(dir.path().join("akagi-ca.cer"), cert_pem + &key_pem).unwrap();
        assert_eq!(ca_certificate(dir.path()).unwrap(), cert_der);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_the_ca_keys() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let keys = ["akagi-ca.key", "akagi-ca.key.der"].map(|name| dir.path().join(name));
        let check = || {
            load_or_generate(dir.path()).unwrap();
            for key in &keys {
                let mode = std::fs::metadata(key).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600, "{}", key.display());
            }
        };
        check();
        // As older versions wrote them.
        for key in &keys {
            std::fs::set_permissions(key, PermissionsExt::from_mode(0o644)).unwrap();
        }
        check();
        // The user's own certificate and key, without the DER copy.
        std::fs::remove_file(&keys[1]).unwrap();
        check();
    }

    #[cfg(unix)]
    #[test]
    fn a_key_in_the_certificate_file_stays_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| dir.path().join(name);
        let (cert_pem, key_pem, ..) = generate_ca().unwrap();
        let both = format!("{key_pem}{cert_pem}");
        // The user's own file, and a copy that an older version made of it.
        for name in ["akagi-ca.cer", "akagi-ca.crt"] {
            std::fs::write(file(name), &both).unwrap();
            std::fs::set_permissions(file(name), PermissionsExt::from_mode(0o644)).unwrap();
        }
        std::fs::write(file("akagi-ca.key"), &key_pem).unwrap();
        load_or_generate(dir.path()).unwrap();

        for name in ["akagi-ca.cer", "akagi-ca.crt"] {
            let mode = std::fs::metadata(file(name)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
        let copy = std::fs::read_to_string(file("akagi-ca.pem")).unwrap();
        assert_eq!(copy.trim(), cert_pem.trim());
    }

    #[cfg(unix)]
    #[test]
    fn the_keys_are_private_even_if_the_ca_does_not_load() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let old = ["akagi-ca.cer", "akagi-ca.key", "akagi-ca.key.der"];
        for name in old {
            let path = dir.path().join(name);
            std::fs::write(&path, "damaged").unwrap();
            std::fs::set_permissions(&path, PermissionsExt::from_mode(0o644)).unwrap();
        }
        assert!(load_or_generate(dir.path()).is_err());
        for name in &old[1..] {
            let mode = std::fs::metadata(dir.path().join(name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
    }
}
