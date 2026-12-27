//! The local certificate authority used to terminate TLS for Cursor's hosts
//! (Go `internal/certs`). Existing Go-generated CA material is reused as is.

use std::{
    collections::HashMap,
    fmt, fs,
    io::{self, Write},
    net::IpAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, PKCS_RSA_SHA256, PublicKeyData, SanType,
};
use rsa::{
    RsaPrivateKey,
    pkcs1::{DecodeRsaPrivateKey, EncodeRsaPrivateKey},
    pkcs8::{EncodePrivateKey, LineEnding},
};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use time::{Duration, OffsetDateTime};

#[derive(Debug)]
pub enum CertError {
    /// Only one of certificate and key exists. Nothing is overwritten, because a
    /// new CA would silently invalidate the trust the user already granted.
    Incomplete {
        cert_path: PathBuf,
        key_path: PathBuf,
        cert_exists: bool,
    },
    Io(io::Error),
    Invalid(String),
}

impl fmt::Display for CertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Incomplete {
                cert_path,
                key_path,
                cert_exists,
            } => {
                let (present, missing) = if *cert_exists {
                    ("CA 证书(cert)", "CA 私钥(key)")
                } else {
                    ("CA 私钥(key)", "CA 证书(cert)")
                };
                write!(
                    f,
                    "检测到 CA 材料不完整（{present} 存在、{missing} 缺失），为避免覆盖既有 CA 导致信任失效，\
                     本地代理已停用，请在应用中执行「一键修复」重新生成：cert={} key={}",
                    cert_path.display(),
                    key_path.display()
                )
            }
            Self::Io(e) => write!(f, "CA file: {e}"),
            Self::Invalid(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for CertError {}

impl From<io::Error> for CertError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<rcgen::Error> for CertError {
    fn from(e: rcgen::Error) -> Self {
        Self::Invalid(format!("certificate: {e}"))
    }
}

/// A leaf certificate chain and its key, ready for a TLS server.
pub struct LeafCertificate {
    /// Leaf first, then the CA.
    pub chain: Vec<CertificateDer<'static>>,
    pub key: PrivateKeyDer<'static>,
    not_after: OffsetDateTime,
}

pub struct CertificateAuthority {
    cert_pem: String,
    cert_der: CertificateDer<'static>,
    issuer: Issuer<'static, KeyPair>,
    cache: Mutex<HashMap<String, Arc<LeafCertificate>>>,
    /// Set when this process had to replace damaged CA material, so the UI can ask
    /// the user to restart Cursor.
    pub repaired_at: Option<SystemTime>,
}

impl fmt::Debug for CertificateAuthority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print key material.
        f.debug_struct("CertificateAuthority")
            .field("repaired_at", &self.repaired_at)
            .finish_non_exhaustive()
    }
}

impl CertificateAuthority {
    /// Reuses the CA on disk, creating one only on first run. A certificate and key
    /// that do not belong together are backed up and replaced.
    pub fn load_or_create(cert_path: &Path, key_path: &Path) -> Result<Self, CertError> {
        match (read_optional(cert_path)?, read_optional(key_path)?) {
            (Some(cert), Some(key)) => match Self::from_pem(&cert, &key) {
                Ok(authority) => Ok(authority),
                Err(error) => {
                    tracing::warn!(%error, "CA material unusable, backing up and regenerating");
                    backup(cert_path, key_path)?;
                    let mut authority = Self::generate(cert_path, key_path)?;
                    authority.repaired_at = Some(SystemTime::now());
                    Ok(authority)
                }
            },
            (None, None) => Self::generate(cert_path, key_path),
            (cert, _) => Err(CertError::Incomplete {
                cert_path: cert_path.to_owned(),
                key_path: key_path.to_owned(),
                cert_exists: cert.is_some(),
            }),
        }
    }

    /// The user-confirmed repair of [`CertError::Incomplete`].
    pub fn repair(cert_path: &Path, key_path: &Path) -> Result<Self, CertError> {
        let rebuilt = !(cert_path.is_file() && key_path.is_file());
        if rebuilt {
            backup(cert_path, key_path)?;
        }
        let mut authority = Self::load_or_create(cert_path, key_path)?;
        if rebuilt {
            authority.repaired_at = Some(SystemTime::now());
        }
        Ok(authority)
    }

    pub fn from_pem(cert_pem: &str, key_pem: &str) -> Result<Self, CertError> {
        let block =
            pem::parse(cert_pem).map_err(|_| CertError::Invalid("invalid CA cert PEM".into()))?;
        let cert_der = CertificateDer::from(block.into_contents());
        let key = load_key(key_pem)?;

        let (_, parsed) = x509_parser::parse_x509_certificate(&cert_der)
            .map_err(|e| CertError::Invalid(format!("invalid CA certificate: {e}")))?;
        if parsed.public_key().raw != key.subject_public_key_info().as_slice() {
            return Err(CertError::Invalid(
                "CA certificate and key do not match".into(),
            ));
        }

        let issuer = Issuer::from_ca_cert_der(&cert_der, key)?;
        Ok(Self {
            cert_pem: cert_pem.to_string(),
            cert_der,
            issuer,
            cache: Mutex::new(HashMap::new()),
            repaired_at: None,
        })
    }

    fn generate(cert_path: &Path, key_path: &Path) -> Result<Self, CertError> {
        let private = new_rsa_key()?;
        let key_pem = private
            .to_pkcs1_pem(LineEnding::LF)
            .map_err(|e| CertError::Invalid(format!("encode CA key: {e}")))?;
        let key = key_pair(&private)?;

        let mut params = CertificateParams::default();
        params.distinguished_name = name("Cursor Local Proxy CA", "Cursor Local Assistant");
        let now = OffsetDateTime::now_utc();
        params.not_before = now - Duration::hours(1);
        params.not_after = now + Duration::days(3652);
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(1));
        let cert_pem = params.self_signed(&key)?.pem();

        write_private(cert_path, cert_pem.as_bytes())?;
        if let Err(error) = write_private(key_path, key_pem.as_bytes()) {
            // Never leave half a pair behind.
            let _ = fs::remove_file(cert_path);
            return Err(error.into());
        }
        Self::from_pem(&cert_pem, &key_pem)
    }

    /// The public certificate, for trust installation and `NODE_EXTRA_CA_CERTS`.
    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    /// A certificate for `server_name` (host, or `host:port`), cached until expiry.
    pub fn leaf_for(&self, server_name: &str) -> Result<Arc<LeafCertificate>, CertError> {
        let host = normalize_host(server_name);
        if host.is_empty() {
            return Err(CertError::Invalid("empty server name".into()));
        }
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(leaf) = cache.get(host)
            && leaf.not_after > OffsetDateTime::now_utc()
        {
            return Ok(leaf.clone());
        }
        let leaf = Arc::new(self.issue(host)?);
        cache.insert(host.to_string(), leaf.clone());
        Ok(leaf)
    }

    fn issue(&self, host: &str) -> Result<LeafCertificate, CertError> {
        let key = key_pair(&new_rsa_key()?)?;
        let mut params = CertificateParams::default();
        params.distinguished_name = name(host, "Cursor Local Proxy");
        let now = OffsetDateTime::now_utc();
        params.not_before = now - Duration::hours(1);
        params.not_after = now + Duration::days(365);
        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.use_authority_key_identifier_extension = true;
        params.subject_alt_names = vec![match host.parse::<IpAddr>() {
            Ok(ip) => SanType::IpAddress(ip),
            Err(_) => SanType::DnsName(host.try_into()?),
        }];
        let cert = params.signed_by(&key, &self.issuer)?;
        Ok(LeafCertificate {
            chain: vec![cert.der().clone(), self.cert_der.clone()],
            key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
            not_after: params.not_after,
        })
    }
}

fn name(common_name: &str, organization: &str) -> DistinguishedName {
    let mut name = DistinguishedName::new();
    name.push(DnType::OrganizationName, organization);
    name.push(DnType::CommonName, common_name);
    name
}

fn normalize_host(server_name: &str) -> &str {
    let trimmed = server_name.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        return rest.split_once(']').map_or(trimmed, |(host, _)| host);
    }
    match trimmed.split_once(':') {
        // A second colon means a bare IPv6 address rather than a port.
        Some((host, port)) if !port.contains(':') => host,
        _ => trimmed,
    }
}

fn new_rsa_key() -> Result<RsaPrivateKey, CertError> {
    RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048)
        .map_err(|e| CertError::Invalid(format!("generate RSA key: {e}")))
}

fn key_pair(private: &RsaPrivateKey) -> Result<KeyPair, CertError> {
    let der = private
        .to_pkcs8_der()
        .map_err(|e| CertError::Invalid(format!("encode RSA key: {e}")))?;
    let der = PrivatePkcs8KeyDer::from(der.as_bytes().to_vec());
    Ok(KeyPair::from_pkcs8_der_and_sign_algo(
        &der,
        &PKCS_RSA_SHA256,
    )?)
}

/// Accepts the PKCS#1 keys the Go app wrote as well as PKCS#8.
fn load_key(key_pem: &str) -> Result<KeyPair, CertError> {
    let block = pem::parse(key_pem).map_err(|_| CertError::Invalid("invalid CA key PEM".into()))?;
    match block.tag() {
        "RSA PRIVATE KEY" => {
            let private = RsaPrivateKey::from_pkcs1_der(block.contents())
                .map_err(|e| CertError::Invalid(format!("invalid CA key: {e}")))?;
            key_pair(&private)
        }
        "PRIVATE KEY" => Ok(KeyPair::from_pem(key_pem)?),
        _ => Err(CertError::Invalid("unsupported CA key format".into())),
    }
}

fn read_optional(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Renames existing CA files to `*.corrupt-<unix time>.bak`.
fn backup(cert_path: &Path, key_path: &Path) -> io::Result<()> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    for path in [cert_path, key_path] {
        if path.is_file() {
            let mut renamed = path.as_os_str().to_owned();
            renamed.push(format!(".corrupt-{stamp}.bak"));
            fs::rename(path, renamed)?;
        }
    }
    Ok(())
}

/// Temp file plus rename, owner-only on Unix.
fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension("tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temp)?;
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    fs::rename(temp, path)
}
