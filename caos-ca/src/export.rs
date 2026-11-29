//! Export a recorded end-entity certificate as public PEM.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use time::OffsetDateTime;

use crate::clock::parse_timestamp;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::store;
use crate::util::{normalize_serial, sha256_hex, write_new_file, PUBLIC_FILE_MODE};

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
    pub certificate: PathBuf,
}

fn validate_destination(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty() {
        return Err(Error::InvalidInput("export path must not be empty".into()));
    }
    if path.file_name().is_none() {
        return Err(Error::InvalidInput(format!(
            "export path {} does not name a file",
            path.display()
        )));
    }
    Ok(())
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

/// Export the public certificate recorded for `serial`.
///
/// Only certificates listed in `metadata.json` are exportable.  Expired and
/// revoked certificates are still exported (their files are retained for audit)
/// but the returned status makes that explicit.  The destination is created
/// with `O_EXCL`, so an existing file is never replaced.
pub fn export_certificate(
    config: &Config,
    serial: &str,
    destination: &Path,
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

    validate_destination(destination)?;
    match fs::symlink_metadata(destination) {
        Ok(_) => {
            return Err(Error::InvalidInput(format!(
                "export target {} already exists; refusing to overwrite",
                destination.display()
            )));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(Error::io(destination, error)),
    }
    write_new_file(destination, &certificate_pem, PUBLIC_FILE_MODE)?;

    Ok(ExportOutcome {
        serial,
        status,
        not_after: record.not_after.clone(),
        revoked_at: revoked.map(|record| record.revoked_at.clone()),
        certificate: destination.to_path_buf(),
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::OnceLock;

    use tempfile::TempDir;
    use time::{Duration, OffsetDateTime};

    use super::{classify_status, export_certificate, CertificateStatus};
    use crate::ca;
    use crate::config::Config;
    use crate::store;

    struct TestCa {
        temp: TempDir,
        config: Config,
        active_serial: String,
        revoked_serial: String,
    }

    fn test_ca() -> &'static TestCa {
        static CA: OnceLock<TestCa> = OnceLock::new();
        CA.get_or_init(|| {
            let temp = TempDir::new().expect("tempdir");
            let data_dir = temp.path().join("data");
            fs::create_dir(&data_dir).expect("create data directory");
            let config = Config {
                ca_name: "CAOS Export Test CA".to_string(),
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

    #[test]
    fn exports_only_the_public_certificate() {
        let ca = test_ca();
        let destination = ca.temp.path().join("active-export.crt");
        let serial_argument = format!("0x{}", ca.active_serial.to_uppercase());

        let outcome = export_certificate(
            &ca.config,
            &serial_argument,
            &destination,
            OffsetDateTime::now_utc(),
        )
        .expect("export succeeds");

        assert_eq!(outcome.serial, ca.active_serial);
        assert_eq!(outcome.status, CertificateStatus::Active);
        assert_eq!(outcome.certificate, destination);

        let exported = fs::read(&destination).expect("read exported certificate");
        assert!(exported.starts_with(b"-----BEGIN CERTIFICATE-----"));
        assert!(exported.ends_with(b"-----END CERTIFICATE-----\n"));
        assert!(!exported.windows(11).any(|window| window == b"PRIVATE KEY"));

        let source = store::issued_cert_path(&ca.config, &ca.active_serial);
        assert_eq!(
            exported,
            fs::read(&source).expect("read stored certificate")
        );
        assert!(store::issued_key_path(&ca.config, &ca.active_serial).is_file());

        let mode = fs::metadata(&destination)
            .expect("export metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o644);
    }

    #[test]
    fn revoked_certificate_is_exported_with_explicit_status() {
        let ca = test_ca();
        let destination = ca.temp.path().join("revoked-export.crt");

        let outcome = export_certificate(
            &ca.config,
            &ca.revoked_serial,
            &destination,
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
        let ca = test_ca();
        let destination = ca.temp.path().join("unknown-serial.crt");

        let error = export_certificate(
            &ca.config,
            &"ab".repeat(16),
            &destination,
            OffsetDateTime::now_utc(),
        )
        .expect_err("unknown serial is rejected");

        assert!(error.to_string().contains("no issued certificate"));
        assert!(!destination.exists());
    }

    #[test]
    fn refuses_to_overwrite_an_existing_target() {
        let ca = test_ca();
        let destination = ca.temp.path().join("existing-target.crt");
        fs::write(&destination, b"do not replace").expect("seed existing file");

        let error = export_certificate(
            &ca.config,
            &ca.active_serial,
            &destination,
            OffsetDateTime::now_utc(),
        )
        .expect_err("existing target is rejected");

        assert!(error.to_string().contains("already exists"));
        assert_eq!(
            fs::read(&destination).expect("read existing file"),
            b"do not replace"
        );
    }
}
