//! The tunnel's keys, and the configuration that brings the phone its share.

use super::tunnel::TunnelKeys;
use super::{GATEWAY_IP, HOLO_MAHJONG_NETWORKS, MTU, PHONE_IP};
use anyhow::{Context, Result};
use base64::prelude::{Engine, BASE64_STANDARD};
use boringtun::x25519::{PublicKey, StaticSecret};
use serde::{Deserialize, Serialize};
use serde_with::{base64::Base64, serde_as};
use std::fs;
use std::io::{ErrorKind, Write};
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

/// Keeps two callers from each making their own keys.
static FILE: Mutex<()> = Mutex::new(());

/// Both ends' private keys, as the phone gets its own from us. No `Debug`, so
/// they cannot end up in a log.
#[serde_as]
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct PhoneKeys {
    #[serde_as(as = "Base64")]
    server: [u8; 32],
    #[serde_as(as = "Base64")]
    phone: [u8; 32],
    #[serde_as(as = "Base64")]
    preshared: [u8; 32],
}

impl PhoneKeys {
    /// Reads the keys at `path`. Makes new ones if there is no such file.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        let _guard = FILE.lock().unwrap_or_else(PoisonError::into_inner);
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text)
                // Without the source, which quotes the file.
                .map_err(|_| anyhow::anyhow!("the keys in {} are damaged", path.display())),
            Err(e) if e.kind() == ErrorKind::NotFound => Self::create(path),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    /// Replaces the keys at `path`, which shuts out a phone set up with the old.
    pub fn reset(path: &Path) -> Result<Self> {
        let _guard = FILE.lock().unwrap_or_else(PoisonError::into_inner);
        Self::create(path)
    }

    fn create(path: &Path) -> Result<Self> {
        let keys = Self {
            server: rand::random(),
            phone: rand::random(),
            preshared: rand::random(),
        };
        write_private(path, &toml::to_string(&keys)?)
            .with_context(|| format!("cannot write {}", path.display()))?;
        Ok(keys)
    }

    /// The server's share.
    pub fn tunnel(&self) -> TunnelKeys {
        TunnelKeys {
            private: StaticSecret::from(self.server),
            phone: PublicKey::from(&StaticSecret::from(self.phone)),
            preshared: self.preshared,
        }
    }

    /// The phone's share, as the WireGuard app reads it from a QR code. The
    /// phone finds this PC at `ip`. One configuration serves every game.
    pub fn phone_config(&self, ip: Ipv4Addr, port: u16) -> String {
        let private = BASE64_STANDARD.encode(self.phone);
        let public = PublicKey::from(&StaticSecret::from(self.server));
        let public = BASE64_STANDARD.encode(public);
        let preshared = BASE64_STANDARD.encode(self.preshared);
        let networks = HOLO_MAHJONG_NETWORKS.map(|network| network.to_string());
        let networks = networks.join(", ");
        format!(
            "[Interface]
PrivateKey = {private}
Address = {PHONE_IP}/32
DNS = {GATEWAY_IP}
MTU = {MTU}

[Peer]
PublicKey = {public}
PresharedKey = {preshared}
Endpoint = {ip}:{port}
AllowedIPs = {GATEWAY_IP}/32, 198.18.0.0/16, {networks}
PersistentKeepalive = 25
"
        )
    }
}

/// Writes a file that only this user can read, in one step.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(text.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_kept_until_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/keys.toml");
        let keys = PhoneKeys::load_or_create(&path).unwrap();
        assert!(PhoneKeys::load_or_create(&path).unwrap() == keys);

        let reset = PhoneKeys::reset(&path).unwrap();
        assert!(reset.server != keys.server && reset.phone != keys.phone);
        assert!(reset.preshared != keys.preshared);
        assert!(PhoneKeys::load_or_create(&path).unwrap() == reset);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_the_keys() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys.toml");
        fs::write(&path, "readable by all").unwrap();
        PhoneKeys::reset(&path).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn damaged_file_is_an_error_that_does_not_quote_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("keys.toml");
        fs::write(&path, "server = \"c2VjcmV0\"").unwrap();
        let error = PhoneKeys::load_or_create(&path).err().unwrap();
        let error = format!("{error:#}");
        assert!(
            error.contains("keys.toml") && !error.contains("c2VjcmV0"),
            "{error}"
        );
        PhoneKeys::reset(&path).unwrap();
        PhoneKeys::load_or_create(&path).unwrap();
    }

    #[test]
    fn phone_config_is_what_the_app_expects() {
        let keys = PhoneKeys {
            server: [1; 32],
            phone: [2; 32],
            preshared: [3; 32],
        };
        // The public key was computed with OpenSSL.
        assert_eq!(
            keys.phone_config(Ipv4Addr::new(192, 168, 1, 5), 23411),
            "[Interface]
PrivateKey = AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=
Address = 10.66.66.2/32
DNS = 10.66.66.1
MTU = 1280

[Peer]
PublicKey = pOCSkrZRwni5dyxWn1+puxPZBrRqtoyd+dwrRAn4ogk=
PresharedKey = AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=
Endpoint = 192.168.1.5:23411
AllowedIPs = 10.66.66.1/32, 198.18.0.0/16, 43.128.0.0/11, 43.160.0.0/13, 101.32.96.0/23, 124.156.192.0/18, 150.109.140.0/23, 150.109.192.0/20, 210.171.232.0/21
PersistentKeepalive = 25
"
        );
    }
}
