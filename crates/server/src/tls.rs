//! The certificate for the HTTPS port.
//!
//! Like the reference service, each install makes its own self-signed
//! certificate, which the user trusts once in their browser. The private key
//! never leaves the data directory.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use rcgen::{CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, KeyPair, KeyUsagePurpose};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;

const CERTIFICATE_FILE: &str = "certificate.pem";
const PRIVATE_KEY_FILE: &str = "private-key.pem";
const CERTIFICATE_NAME: &str = "label-print-bridge (this computer only)";
const CERTIFICATE_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "::1"];
/// macOS and iOS refuse server certificates valid for longer than 825 days,
/// counted from the start date, so the backdated day below is part of it.
const VALID_DAYS: i64 = 825;
/// The start date is set this far back so a clock that runs slightly behind
/// does not see a certificate from the future.
const BACKDATED_DAYS: i64 = 1;
/// A certificate this close to expiry is replaced at start-up.
const RENEW_BEFORE_DAYS: u64 = 30;
const SECONDS_PER_DAY: u64 = 24 * 60 * 60;
const ALPN_HTTP_1_1: &[u8] = b"http/1.1";
/// The encoded "TLS server authentication" purpose (1.3.6.1.5.5.7.3.1).
/// macOS and iOS refuse a server certificate that does not carry it, even one
/// the user has chosen to trust.
const SERVER_AUTH_PURPOSE: [u8; 10] = [0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];

fn other(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

/// The first and last moment a certificate made at `now` is valid.
fn validity(now: time::OffsetDateTime) -> (time::OffsetDateTime, time::OffsetDateTime) {
    let not_before = now - time::Duration::days(BACKDATED_DAYS);
    (not_before, not_before + time::Duration::days(VALID_DAYS))
}

fn generate() -> io::Result<(String, String)> {
    let hosts = CERTIFICATE_HOSTS.iter().map(|host| host.to_string()).collect::<Vec<_>>();
    let mut params = CertificateParams::new(hosts).map_err(other)?;
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, CERTIFICATE_NAME);
    params.distinguished_name = name;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    (params.not_before, params.not_after) = validity(time::OffsetDateTime::now_utc());
    let key = KeyPair::generate().map_err(other)?;
    let certificate = params.self_signed(&key).map_err(other)?;
    Ok((certificate.pem(), key.serialize_pem()))
}

fn write_private(path: &Path, contents: &str) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(contents.as_bytes())?;
        // The mode above only applies to a new file; tighten an existing one.
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        fs::write(path, contents)
    }
}

/// Whether the stored certificate says it is for a TLS server. Certificates
/// made before that purpose was added do not, and are replaced.
fn names_server_purpose(certificate: &Path) -> bool {
    CertificateDer::pem_file_iter(certificate)
        .ok()
        .and_then(|mut certificates| certificates.next())
        .and_then(Result::ok)
        .is_some_and(|der| der.windows(SERVER_AUTH_PURPOSE.len()).any(|window| window == SERVER_AUTH_PURPOSE))
}

fn needs_new_certificate(certificate: &Path, key: &Path) -> bool {
    let days = (VALID_DAYS - BACKDATED_DAYS) as u64 - RENEW_BEFORE_DAYS;
    let lifetime = Duration::from_secs(days * SECONDS_PER_DAY);
    let age = fs::metadata(certificate)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok());
    !key.exists() || age.is_none_or(|age| age > lifetime) || !names_server_purpose(certificate)
}

fn restrict_to_owner(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    let _ = path;
    Ok(())
}

fn named(path: &Path, error: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("{}: {error}", path.display()))
}

fn load(certificate_path: &Path, key_path: &Path) -> io::Result<Arc<ServerConfig>> {
    restrict_to_owner(key_path).map_err(|error| named(key_path, error))?;
    let certificates = CertificateDer::pem_file_iter(certificate_path)
        .map_err(|error| named(certificate_path, error))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| named(certificate_path, error))?;
    if certificates.is_empty() {
        return Err(named(certificate_path, "no certificate found"));
    }
    let key = PrivateKeyDer::from_pem_file(key_path).map_err(|error| named(key_path, error))?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(other)?
        .with_no_client_auth()
        .with_single_cert(certificates, key)
        .map_err(|error| named(certificate_path, error))?;
    config.alpn_protocols = vec![ALPN_HTTP_1_1.to_vec()];
    Ok(Arc::new(config))
}

fn create(certificate_path: &Path, key_path: &Path) -> io::Result<()> {
    let (certificate, key) = generate()?;
    write_private(key_path, &key).map_err(|error| named(key_path, error))?;
    fs::write(certificate_path, certificate).map_err(|error| named(certificate_path, error))
}

/// Loads the certificate from `data_dir`, creating it first if it is missing
/// or due for renewal. A pair that cannot be loaded (damaged, or a
/// certificate and key that do not belong together) is replaced once; the
/// user then has to trust the new certificate.
pub fn load_or_create(data_dir: &Path) -> io::Result<Arc<ServerConfig>> {
    fs::create_dir_all(data_dir).map_err(|error| named(data_dir, error))?;
    let certificate_path = data_dir.join(CERTIFICATE_FILE);
    let key_path = data_dir.join(PRIVATE_KEY_FILE);
    if needs_new_certificate(&certificate_path, &key_path) {
        create(&certificate_path, &key_path)?;
    }
    match load(&certificate_path, &key_path) {
        Ok(config) => Ok(config),
        Err(_) => {
            create(&certificate_path, &key_path)?;
            load(&certificate_path, &key_path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("label-print-bridge-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn creates_a_certificate_once_and_reuses_it() {
        let dir = temp_dir("tls-reuse");
        load_or_create(&dir).unwrap();
        let first = fs::read(dir.join(CERTIFICATE_FILE)).unwrap();
        load_or_create(&dir).unwrap();
        assert_eq!(first, fs::read(dir.join(CERTIFICATE_FILE)).unwrap());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_private_key_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("tls-mode");
        load_or_create(&dir).unwrap();
        let mode = fs::metadata(dir.join(PRIVATE_KEY_FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_key_with_loose_permissions_is_tightened() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("tls-loose");
        load_or_create(&dir).unwrap();
        let key = dir.join(PRIVATE_KEY_FILE);
        fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
        load_or_create(&dir).unwrap();
        assert_eq!(fs::metadata(&key).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_damaged_or_mismatched_pair_is_replaced() {
        let dir = temp_dir("tls-damaged");
        load_or_create(&dir).unwrap();
        fs::write(dir.join(CERTIFICATE_FILE), "not a certificate").unwrap();
        load_or_create(&dir).unwrap();

        // A key from another pair.
        let other_dir = temp_dir("tls-damaged-other");
        load_or_create(&other_dir).unwrap();
        fs::copy(other_dir.join(PRIVATE_KEY_FILE), dir.join(PRIVATE_KEY_FILE)).unwrap();
        load_or_create(&dir).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&other_dir).unwrap();
    }

    #[test]
    fn an_unusable_data_directory_is_named_in_the_error() {
        let dir = temp_dir("tls-file");
        fs::write(&dir, "a file where the directory should be").unwrap();
        let error = load_or_create(&dir).err().unwrap().to_string();
        assert!(error.contains(dir.to_str().unwrap()), "{error}");
        fs::remove_file(&dir).unwrap();
    }

    #[test]
    fn a_certificate_is_never_valid_for_longer_than_the_limit() {
        let now = time::OffsetDateTime::now_utc();
        let (not_before, not_after) = validity(now);
        assert!(not_before < now && now < not_after);
        assert_eq!(not_after - not_before, time::Duration::days(VALID_DAYS));
        assert_eq!(VALID_DAYS, 825);
    }

    #[test]
    fn a_new_certificate_names_the_server_purpose() {
        let dir = temp_dir("tls-purpose");
        load_or_create(&dir).unwrap();
        assert!(names_server_purpose(&dir.join(CERTIFICATE_FILE)));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_certificate_without_the_server_purpose_is_replaced() {
        let dir = temp_dir("tls-no-purpose");
        fs::create_dir_all(&dir).unwrap();
        let hosts = CERTIFICATE_HOSTS.iter().map(|host| host.to_string()).collect::<Vec<_>>();
        let key = KeyPair::generate().unwrap();
        let old = CertificateParams::new(hosts).unwrap().self_signed(&key).unwrap().pem();
        fs::write(dir.join(CERTIFICATE_FILE), &old).unwrap();
        fs::write(dir.join(PRIVATE_KEY_FILE), key.serialize_pem()).unwrap();
        assert!(!names_server_purpose(&dir.join(CERTIFICATE_FILE)));

        load_or_create(&dir).unwrap();
        assert_ne!(old, fs::read_to_string(dir.join(CERTIFICATE_FILE)).unwrap());
        assert!(names_server_purpose(&dir.join(CERTIFICATE_FILE)));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_key_forces_a_new_pair() {
        let dir = temp_dir("tls-missing-key");
        load_or_create(&dir).unwrap();
        let first = fs::read(dir.join(CERTIFICATE_FILE)).unwrap();
        fs::remove_file(dir.join(PRIVATE_KEY_FILE)).unwrap();
        load_or_create(&dir).unwrap();
        assert_ne!(first, fs::read(dir.join(CERTIFICATE_FILE)).unwrap());
        fs::remove_dir_all(&dir).unwrap();
    }
}
