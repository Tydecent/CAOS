//! Export a recorded end-entity certificate, and optionally its private key.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use time::OffsetDateTime;

use crate::audit;
use crate::ca::key_pem_matches_certificate;
use crate::clock::parse_timestamp;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::store::{self, KeySource};
use crate::util::{
    normalize_serial, require_absent_path, sha256_hex, validate_destination_path, write_new_file,
    PRIVATE_FILE_MODE, PUBLIC_FILE_MODE,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertificateStatus {
    Active,
    Expired,
    Revoked,
}

impl fmt::Display for CertificateStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Active => "active",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
        })
    }
}

#[derive(Debug)]
pub struct ExportOutcome {
    pub serial: String,
    pub status: CertificateStatus,
    pub not_after: String,
    pub revoked_at: Option<String>,
    pub key_source: KeySource,
    pub certificate: PathBuf,
    pub private_key: Option<PathBuf>,
}

fn classify_status(
    not_after: OffsetDateTime,
    revoked: bool,
    now: OffsetDateTime,
) -> CertificateStatus {
    if revoked {
        CertificateStatus::Revoked
    } else if not_after <= now {
        CertificateStatus::Expired
    } else {
        CertificateStatus::Active
    }
}

/// Export the certificate recorded for `serial`, and its private key when
/// `key_destination` is given.
///
/// Only certificates listed in `metadata.json` are exportable.  Expired and
/// revoked certificates are still exported (their files are retained for audit)
/// but the returned status makes that explicit.  Both destinations are created
/// with `O_EXCL`, so an existing file is never replaced, and a failure after the
/// first file was written removes it again so no half-written key is left
/// behind.
///
/// A certificate signed from a CSR has no local private key: asking for one is
/// an error.  Exporting a private key is recorded in the audit chain as
/// `export-key`, so the caller must hold the exclusive CA lock.
pub fn export_certificate(
    config: &Config,
    serial: &str,
    destination: &Path,
    key_destination: Option<&Path>,
    now: OffsetDateTime,
) -> Result<ExportOutcome> {
    let serial = normalize_serial(serial)?;
    store::require_initialized(config)?;
    store::check_integrity(config)?;

    let metadata = store::load_metadata(config)?;
    let revocations = store::load_revocations(config)?;
    let record = metadata
        .issued
        .iter()
        .find(|record| record.serial == serial)
        .ok_or_else(|| Error::InvalidInput(format!("no issued certificate has serial {serial}")))?;
    if record.key_source == KeySource::Csr && key_destination.is_some() {
        return Err(Error::InvalidInput(format!(
            "certificate {serial} was signed from a certificate signing request; this CA holds no private key for it"
        )));
    }
    let revoked = revocations
        .revoked
        .iter()
        .find(|record| record.serial == serial);
    let not_after = parse_timestamp(&record.not_after)?;
    let status = classify_status(not_after, revoked.is_some(), now);

    let source = store::issued_cert_path(config, &serial);
    let certificate_pem = store::read_public_cert(config, &source)?;
    if sha256_hex(&certificate_pem) != record.certificate_sha256 {
        return Err(Error::Integrity(format!(
            "issued certificate {} does not match the SHA-256 recorded in metadata.json",
            source.display()
        )));
    }

    validate_destination_path(destination)?;
    require_absent_path(destination)?;
    if let Some(key_path) = key_destination {
        validate_destination_path(key_path)?;
        require_absent_path(key_path)?;
    }

    let mut written: Vec<PathBuf> = Vec::new();
    let result = (|| -> Result<Option<PathBuf>> {
        let private_key = match key_destination {
            Some(key_path) => {
                let key_secret = store::read_secret_file(&store::issued_key_path(config, &serial))?;
                key_pem_matches_certificate(
                    key_secret.as_slice(),
                    &certificate_pem,
                    &format!("issued certificate {serial}"),
                )?;
                write_new_file(destination, &certificate_pem, PUBLIC_FILE_MODE)?;
                written.push(destination.to_path_buf());
                write_new_file(key_path, key_secret.as_slice(), PRIVATE_FILE_MODE)?;
                written.push(key_path.to_path_buf());
                audit::append(
                    &config.audit_file(),
                    "export-key",
                    &serial,
                    &record.subject,
                    now,
                )?;
                Some(key_path.to_path_buf())
            }
            None => {
                write_new_file(destination, &certificate_pem, PUBLIC_FILE_MODE)?;
                written.push(destination.to_path_buf());
                None
            }
        };
        Ok(private_key)
    })();

    let private_key = match result {
        Ok(private_key) => private_key,
        Err(error) => {
            for path in &written {
                let _ = fs::remove_file(path);
            }
            return Err(error);
        }
    };

    Ok(ExportOutcome {
        serial,
        status,
        not_after: record.not_after.clone(),
        revoked_at: revoked.map(|record| record.revoked_at.clone()),
        key_source: record.key_source,
        certificate: destination.to_path_buf(),
        private_key,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::OnceLock;

    use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair};
    use tempfile::TempDir;
    use time::{Duration, OffsetDateTime};

    use super::{classify_status, export_certificate, CertificateStatus};
    use crate::ca;
    use crate::config::Config;
    use crate::sign;
    use crate::store::{self, KeySource};

    const CA_NAME: &str = "CAOS Export Test CA";

    /// A fully populated CA that is built once.  Tests that only read from it
    /// share this instance; tests that mutate the CA data use `fresh_ca()`.
    struct TestCa {
        temp: TempDir,
        config: Config,
        active_serial: String,
        revoked_serial: String,
    }

    fn baseline() -> &'static TestCa {
        static CA: OnceLock<TestCa> = OnceLock::new();
        CA.get_or_init(|| {
            let temp = TempDir::new().expect("tempdir");
            let data_dir = temp.path().join("data");
            fs::create_dir(&data_dir).expect("create data directory");
            let config = Config {
                ca_name: CA_NAME.to_string(),
                data_dir,
                runtime_dir: temp.path().join("run"),
            };
            let now = OffsetDateTime::now_utc();
            ca::initialize(&config, now, "test-passphrase-1234").expect("initialize CA");
            let active = ca::issue(
                &config,
                now,
                "export.example",
                &["export.example".to_string()],
            )
            .expect("issue active certificate");
            let revoked = ca::issue(
                &config,
                now,
                "revoked.example",
                &["revoked.example".to_string()],
            )
            .expect("issue revoked certificate");
            ca::revoke(&config, now, &revoked.serial, "unspecified").expect("revoke certificate");
            TestCa {
                temp,
                config,
                active_serial: active.serial,
                revoked_serial: revoked.serial,
            }
        })
    }

    fn copy_tree(source: &Path, destination: &Path) {
        fs::create_dir_all(destination).expect("create destination directory");
        for entry in fs::read_dir(source).expect("read source directory") {
            let entry = entry.expect("directory entry");
            let target = destination.join(entry.file_name());
            if entry.file_type().expect("file type").is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), &target).expect("copy file");
            }
        }
    }

    /// An isolated copy of the baseline for tests that write to the CA data.
    fn fresh_ca() -> TestCa {
        let base = baseline();
        let temp = TempDir::new().expect("tempdir");
        let data_dir = temp.path().join("data");
        let runtime_dir = temp.path().join("run");
        copy_tree(&base.config.data_dir, &data_dir);
        TestCa {
            temp,
            config: Config {
                ca_name: base.config.ca_name.clone(),
                data_dir,
                runtime_dir,
            },
            active_serial: base.active_serial.clone(),
            revoked_serial: base.revoked_serial.clone(),
        }
    }

    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path)
            .expect("file metadata")
            .permissions()
            .mode()
            & 0o777
    }

    /// Write a PEM CSR for `common_name` into `path`.
    fn write_csr(path: &Path, common_name: &str, san: &str) {
        let key = KeyPair::generate().expect("generate requester key");
        let mut params = CertificateParams::new(vec![san.to_string()]).expect("certificate params");
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, common_name);
        params.distinguished_name = name;
        let request = params.serialize_request(&key).expect("serialize request");
        fs::write(path, request.pem().expect("CSR PEM")).expect("write CSR");
    }

    #[test]
    fn exports_the_certificate_and_its_private_key() {
        let ca = fresh_ca();
        let destination = ca.temp.path().join("active-export.crt");
        let key_destination = ca.temp.path().join("active-export.key");
        let serial_argument = format!("0x{}", ca.active_serial.to_uppercase());

        let outcome = export_certificate(
            &ca.config,
            &serial_argument,
            &destination,
            Some(&key_destination),
            OffsetDateTime::now_utc(),
        )
        .expect("export succeeds");

        assert_eq!(outcome.serial, ca.active_serial);
        assert_eq!(outcome.status, CertificateStatus::Active);
        assert_eq!(outcome.key_source, KeySource::Ca);
        assert_eq!(outcome.certificate, destination);
        assert_eq!(
            outcome.private_key.as_deref(),
            Some(key_destination.as_path())
        );

        let exported = fs::read(&destination).expect("read exported certificate");
        assert!(exported.starts_with(b"-----BEGIN CERTIFICATE-----"));
        assert!(exported.ends_with(b"-----END CERTIFICATE-----\n"));
        assert_eq!(
            exported,
            fs::read(store::issued_cert_path(&ca.config, &ca.active_serial))
                .expect("read stored certificate")
        );
        assert_eq!(mode_of(&destination), 0o644);

        let exported_key = fs::read(&key_destination).expect("read exported private key");
        assert!(exported_key.starts_with(b"-----BEGIN PRIVATE KEY-----"));
        assert_eq!(
            exported_key,
            fs::read(store::issued_key_path(&ca.config, &ca.active_serial))
                .expect("read stored private key")
        );
        assert_eq!(mode_of(&key_destination), 0o600);

        // Leaving the CA with a private key is an audited event.
        let audit = fs::read_to_string(ca.config.audit_file()).expect("read audit log");
        assert!(audit.contains("\"action\":\"export-key\""));
    }

    #[test]
    fn exports_the_certificate_alone_when_no_key_is_requested() {
        let ca = fresh_ca();
        let destination = ca.temp.path().join("certificate-only.crt");

        let outcome = export_certificate(
            &ca.config,
            &ca.active_serial,
            &destination,
            None,
            OffsetDateTime::now_utc(),
        )
        .expect("export succeeds");

        assert!(outcome.private_key.is_none());
        assert!(!destination.with_extension("key").exists());
        let audit = fs::read_to_string(ca.config.audit_file()).expect("read audit log");
        assert!(!audit.contains("export-key"));
    }

    #[test]
    fn csr_signed_certificate_exports_without_a_private_key() {
        let ca = fresh_ca();
        let csr_path = ca.temp.path().join("requester.csr");
        write_csr(&csr_path, "csr.example", "csr.example");
        let destination = ca.temp.path().join("csr-signed.crt");
        let key_destination = ca.temp.path().join("csr-signed.key");

        let signed = sign::sign_csr(
            &ca.config,
            OffsetDateTime::now_utc(),
            &csr_path,
            &destination,
        )
        .expect("sign the CSR");
        assert!(!store::issued_key_path(&ca.config, &signed.serial).exists());

        let error = export_certificate(
            &ca.config,
            &signed.serial,
            &ca.temp.path().join("csr-again.crt"),
            Some(&key_destination),
            OffsetDateTime::now_utc(),
        )
        .expect_err("a CSR-signed certificate has no local private key");
        assert!(error.to_string().contains("no private key"));
        assert!(!key_destination.exists());

        let outcome = export_certificate(
            &ca.config,
            &signed.serial,
            &ca.temp.path().join("csr-certificate.crt"),
            None,
            OffsetDateTime::now_utc(),
        )
        .expect("the certificate itself is still exportable");
        assert_eq!(outcome.key_source, KeySource::Csr);
        assert!(outcome.private_key.is_none());
    }

    #[test]
    fn revoked_certificate_is_exported_with_explicit_status() {
        let ca = baseline();
        let destination = ca.temp.path().join("revoked-export.crt");

        let outcome = export_certificate(
            &ca.config,
            &ca.revoked_serial,
            &destination,
            None,
            OffsetDateTime::now_utc(),
        )
        .expect("revoked certificates remain retrievable");

        assert_eq!(outcome.status, CertificateStatus::Revoked);
        assert!(outcome.revoked_at.is_some());
        assert!(fs::read(&destination)
            .expect("read exported certificate")
            .starts_with(b"-----BEGIN CERTIFICATE-----"));
    }

    #[test]
    fn status_prefers_revocation_and_detects_expiry() {
        let now = OffsetDateTime::now_utc();
        assert_eq!(
            classify_status(now + Duration::days(1), false, now),
            CertificateStatus::Active
        );
        assert_eq!(
            classify_status(now - Duration::days(1), false, now),
            CertificateStatus::Expired
        );
        assert_eq!(
            classify_status(now - Duration::days(1), true, now),
            CertificateStatus::Revoked
        );
    }

    #[test]
    fn rejects_unknown_serials() {
        let ca = baseline();
        let destination = ca.temp.path().join("unknown-serial.crt");

        let error = export_certificate(
            &ca.config,
            &"ab".repeat(16),
            &destination,
            None,
            OffsetDateTime::now_utc(),
        )
        .expect_err("unknown serial is rejected");

        assert!(error.to_string().contains("no issued certificate"));
        assert!(!destination.exists());
    }

    #[test]
    fn refuses_to_overwrite_an_existing_target() {
        let ca = baseline();
        let destination = ca.temp.path().join("existing-target.crt");
        fs::write(&destination, b"do not replace").expect("seed existing file");

        let error = export_certificate(
            &ca.config,
            &ca.active_serial,
            &destination,
            None,
            OffsetDateTime::now_utc(),
        )
        .expect_err("existing target is rejected");

        assert!(error.to_string().contains("already exists"));
        assert_eq!(
            fs::read(&destination).expect("read existing file"),
            b"do not replace"
        );
    }

    #[test]
    fn refuses_to_overwrite_an_existing_key_target() {
        let ca = baseline();
        let destination = ca.temp.path().join("fresh-target.crt");
        let key_destination = ca.temp.path().join("existing-target.key");
        fs::write(&key_destination, b"do not replace").expect("seed existing key file");

        let error = export_certificate(
            &ca.config,
            &ca.active_serial,
            &destination,
            Some(&key_destination),
            OffsetDateTime::now_utc(),
        )
        .expect_err("an existing key target is rejected");

        assert!(error.to_string().contains("already exists"));
        assert!(!destination.exists());
        assert_eq!(
            fs::read(&key_destination).expect("read existing key file"),
            b"do not replace"
        );
    }
}
