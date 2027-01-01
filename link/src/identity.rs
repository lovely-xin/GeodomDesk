use crate::store;
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use rand::{rngs::OsRng, RngCore};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    RootCertStore,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::Arc,
};

pub const DOMAIN: &str = "session.geodomlink.invalid";
pub const CAP: usize = 128;
// Keep one explicit provider on the Windows and Linux builds, including MinGW.
#[expect(
    deprecated,
    reason = "ring is retained for GeodomDesk's Windows GNU toolchain; no PQ capability is claimed"
)]
pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    static PROVIDER: std::sync::OnceLock<Arc<rustls::crypto::CryptoProvider>> =
        std::sync::OnceLock::new();
    PROVIDER
        .get_or_init(|| Arc::new(rustls::crypto::ring::default_provider()))
        .clone()
}

pub fn token() -> String {
    let mut b = [0u8; 24];
    OsRng.fill_bytes(&mut b);
    B64.encode(b)
}
pub fn fingerprint(cert: &[u8]) -> String {
    format!("{:x}", Sha256::digest(cert))
}
pub fn is_private(addr: Ipv4Addr) -> bool {
    addr.is_private() || addr.is_loopback()
}
pub fn nics() -> Vec<Ipv4Addr> {
    interfaces().0
}

pub fn interfaces() -> (Vec<Ipv4Addr>, BTreeMap<Ipv4Addr, String>) {
    let mut names = BTreeMap::new();
    for iface in if_addrs::get_if_addrs().unwrap_or_default() {
        if let std::net::IpAddr::V4(addr) = iface.ip() {
            if addr.is_private() {
                names.entry(addr).or_insert(iface.name);
            }
        }
    }
    let mut ips = names.keys().copied().collect::<Vec<_>>();
    ips.push(Ipv4Addr::LOCALHOST);
    (ips, names)
}
pub fn check_name(s: &str) -> Result<()> {
    ensure!(!s.trim().is_empty()&&s.trim()==s&&s.chars().count()<=40&&
 s.chars().all(|c|!c.is_control()&&!matches!(c,'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{feff}')),"设备名称需要 1 到 40 个可见字符");
    Ok(())
}
fn default_name() -> String {
    let hostname = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| std::fs::read_to_string("/etc/hostname").unwrap_or_default());
    let name = hostname.trim();
    if check_name(name).is_ok() {
        name.to_string()
    } else {
        format!("GeodomLink-{}", &token()[..5])
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Peer {
    pub name: String,
    pub cert: String,
    pub os: String,
    pub addr: Option<SocketAddrV4>,
}
impl Peer {
    pub fn verify(&self) -> Result<String> {
        check_name(&self.name)?;
        ensure!(matches!(self.os.as_str(), "windows" | "linux"), "未知平台");
        if let Some(addr) = self.addr {
            valid_address(addr)?
        }
        let bytes = decode_cert(&self.cert)?;
        Ok(fingerprint(&bytes))
    }
}

#[derive(PartialEq, Serialize, Deserialize)]
struct Material {
    name: String,
    key: String,
    cert: String,
    #[serde(default)]
    reopen: Option<SocketAddrV4>,
    peers: BTreeMap<String, Peer>,
}
impl Drop for Material {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.key.zeroize();
    }
}
pub struct Identity {
    path: PathBuf,
    pub id: String,
    pub cert: CertificateDer<'static>,
    pub key: Arc<PrivateKeyDer<'static>>,
    profile: Material,
    /// Changes only after a successful device directory update.
    pub(crate) directory_revision: u64,
    pub(crate) sync_pending: bool,
}

pub fn decode_cert(s: &str) -> Result<CertificateDer<'static>> {
    ensure!(s.len() <= 1500, "凭据过长");
    let der = CertificateDer::from(B64.decode(s).context("设备凭据格式有误")?);
    let mut roots = RootCertStore::empty();
    roots.add(der.clone()).context("设备凭据不可用")?;
    Ok(der)
}

impl Identity {
    pub fn load(dir: &Path) -> Result<Self> {
        let path = dir.join("identity.bin");
        let mut sync_pending = false;
        let profile: Material = match store::read(&path)? {
            Some(p) => p,
            None => {
                let mut params = rcgen::CertificateParams::new(vec![DOMAIN.into()])?;
                params.distinguished_name = rcgen::DistinguishedName::new();
                // An opaque unique subject prevents collisions in a client trust store.
                params
                    .distinguished_name
                    .push(rcgen::DnType::CommonName, token());
                params.extended_key_usages = vec![
                    rcgen::ExtendedKeyUsagePurpose::ClientAuth,
                    rcgen::ExtendedKeyUsagePurpose::ServerAuth,
                ];
                let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519)?;
                let leaf = params.self_signed(&key)?;
                let profile = Material {
                    name: default_name(),
                    cert: B64.encode(leaf.der()),
                    key: B64.encode(key.serialize_der()),
                    reopen: None,
                    peers: BTreeMap::new(),
                };
                sync_pending = store::write(&path, &profile)?.sync_pending;
                profile
            }
        };
        let cert = decode_cert(&profile.cert)?;
        let id = fingerprint(&cert);
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(B64.decode(&profile.key)?));
        rustls::ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_single_cert(vec![cert.clone()], key.clone_key())
            .context("本机身份与私钥不匹配")?;
        check_name(&profile.name)?;
        ensure!(profile.peers.len() <= CAP, "设备记录异常");
        for (peer_id, peer) in &profile.peers {
            ensure!(
                peer_id != &id && peer.verify()? == *peer_id,
                "设备记录校验失败"
            )
        }
        Ok(Self {
            path,
            id,
            cert,
            key: Arc::new(key),
            profile,
            directory_revision: 0,
            sync_pending,
        })
    }
    fn save(&mut self) -> Result<()> {
        self.sync_pending = store::write(&self.path, &self.profile)?.sync_pending;
        Ok(())
    }
    pub fn name(&self) -> &str {
        &self.profile.name
    }
    pub fn certificate(&self) -> &str {
        &self.profile.cert
    }
    pub fn peers(&self) -> &BTreeMap<String, Peer> {
        &self.profile.peers
    }
    pub fn reopen(&self) -> Option<SocketAddrV4> {
        self.profile.reopen
    }
    pub fn set_reopen(&mut self, addr: Option<SocketAddrV4>) -> Result<()> {
        if let Some(target) = addr {
            valid_address(target)?;
        }
        if self.profile.reopen == addr {
            return Ok(());
        }
        let old = std::mem::replace(&mut self.profile.reopen, addr);
        if let Err(e) = self.save() {
            self.profile.reopen = old;
            return Err(e);
        }
        Ok(())
    }
    pub fn rename(&mut self, name: &str) -> Result<()> {
        check_name(name)?;
        if self.profile.name == name {
            return Ok(());
        }
        let old = std::mem::replace(&mut self.profile.name, name.to_owned());
        if let Err(e) = self.save() {
            self.profile.name = old;
            return Err(e);
        }
        Ok(())
    }
    pub fn trust(&mut self, id: &str, mut peer: Peer) -> Result<()> {
        ensure!(id != self.id && peer.verify()? == id, "设备身份变化");
        if let Some(old) = self.profile.peers.get(id) {
            peer.addr = peer.addr.or(old.addr);
            if peer.addr == old.addr && peer.name == old.name && peer.os == old.os {
                return Ok(());
            }
        } else {
            ensure!(
                self.profile.peers.len() < CAP,
                "设备目录已满，请先移除不用的记录"
            )
        }
        let previous = self.profile.peers.insert(id.into(), peer);
        if let Err(e) = self.save() {
            self.profile.peers.remove(id);
            if let Some(p) = previous {
                self.profile.peers.insert(id.into(), p);
            }
            return Err(e);
        }
        self.directory_revision = self.directory_revision.wrapping_add(1);
        Ok(())
    }
    // Never publish stale state over a profile that was replaced while storage
    // was unavailable. One atomic write covers all outstanding revocations.
    pub(crate) fn retry_revocations(&mut self, pending: &HashSet<String>) -> Result<()> {
        let mut next = store::read::<Material>(&self.path)?
            .filter(|saved| saved == &self.profile)
            .context("本机配置已变化，无法自动保存撤销")?;
        next.peers.retain(|id, _| !pending.contains(id));
        self.sync_pending = store::write(&self.path, &next)?.sync_pending;
        self.profile = next;
        self.directory_revision = self.directory_revision.wrapping_add(1);
        Ok(())
    }
    pub fn forget(&mut self, id: &str) -> Result<()> {
        if let Some(p) = self.profile.peers.remove(id) {
            if let Err(e) = self.save() {
                self.profile.peers.insert(id.into(), p);
                return Err(e);
            }
            self.directory_revision = self.directory_revision.wrapping_add(1);
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Invite {
    pub addr: SocketAddrV4,
    pub cert: String,
    pub ticket: String,
}
pub fn valid_address(addr: SocketAddrV4) -> Result<()> {
    ensure!(
        is_private(*addr.ip()) && addr.port() >= 1024,
        "仅支持已选择的内网或回环地址及有效端口"
    );
    Ok(())
}
impl Invite {
    pub fn encode(&self) -> Result<String> {
        Ok(format!("GL1.{}", B64.encode(serde_json::to_vec(self)?)))
    }
    pub fn parse(code: &str) -> Result<Self> {
        let s = code.trim();
        ensure!(s.len() < 2600, "邀请长度不正确");
        let body = B64
            .decode(
                s.strip_prefix("GL1.")
                    .context("请粘贴完整的 GeodomLink 邀请")?,
            )
            .context("邀请无效")?;
        let v: Self = serde_json::from_slice(&body).context("邀请信息不完整")?;
        valid_address(v.addr)?;
        ensure!(B64.decode(&v.ticket)?.len() == 24, "邀请信息不完整");
        decode_cert(&v.cert)?;
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn device_roundtrip() -> Result<()> {
        let home = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        let mut first = Identity::load(home.path())?;
        let second = Identity::load(other.path())?;
        let id = first.id.clone();
        let peer = Peer {
            name: "现场 B".into(),
            os: "windows".into(),
            addr: None,
            cert: second.certificate().into(),
        };
        assert!(first.trust(&id, peer.clone()).is_err());
        first.trust(&second.id, peer)?;
        first.rename("新名称")?;
        drop(first);
        let mut fresh = Identity::load(home.path())?;
        assert_eq!(id, fresh.id);
        assert_eq!(fresh.name(), "新名称");
        assert!(fresh.peers().contains_key(&second.id));
        fresh.forget(&second.id)?;
        assert!(Identity::load(home.path())?.peers().is_empty());
        Ok(())
    }
    #[test]
    fn no_replacing_broken_identity() -> Result<()> {
        let home = tempfile::tempdir()?;
        let p = home.path().join("identity.bin");
        std::fs::write(&p, b"bad")?;
        assert!(Identity::load(home.path()).is_err());
        assert_eq!(std::fs::read(p)?, b"bad");
        Ok(())
    }
    #[test]
    fn invalid_invites() {
        assert!(Invite::parse("GL1.").is_err());
        for addr in [
            "1.1.1.1:24111",
            "127.0.0.1:80",
            "0.0.0.0:5858",
            "255.255.255.255:9999",
        ] {
            assert!(valid_address(addr.parse().unwrap()).is_err());
        }
        assert!(check_name("a\u{202e}b").is_err());
    }
}
