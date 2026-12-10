//! Export a recorded end-entity certificate.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use time::OffsetDateTime;

use crate::clock::parse_timestamp;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::store::{self, KeySource};
use crate::util::{
    normalize_serial, require_absent_path, sha256_hex, validate_destination_path, write_new_file,
    PUBLIC_FILE_MODE,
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

/// Export the certificate recorded for `serial`.
///
/// Only certificates listed in `metadata.json` are exportable.  Expired and
/// revoked certificates are still exported (their files are retained for audit)
/// but the returned status makes that explicit.  The destination is created with
/// `O_EXCL`, so an existing file is never replaced, and a failure while writing
/// removes the partially written certificate again so no half-written file is
/// left behind.
///
/// The export is read-only with respect to the CA database and the audit chain,
/// so the caller only needs the shared runtime lock.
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

    validate_destination_path(destination)?;
    require_absent_path(destination)?;

    if let Err(error) = write_new_file(destination, &certificate_pem, PUBLIC_FILE_MODE) {
        // `write_new_file` creates the file before writing, so a failure can
        // leave a half-written certificate behind.  A file we never created
        // stays untouched.
        if !matches!(
            &error,
            Error::Io {
                source,
                ..
            } if source.kind() == io::ErrorKind::AlreadyExists
        ) {
            let _ = fs::remove_file(destination);
        }
        return Err(error);
    }

    Ok(ExportOutcome {
        serial,
        status,
        not_after: record.not_after.clone(),
        revoked_at: revoked.map(|record| record.revoked_at.clone()),
        key_source: record.key_source,
        certificate: destination.to_path_buf(),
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
            let active = sign_certificate(&temp, &config, now, "export.example");
            let revoked = sign_certificate(&temp, &config, now, "revoked.example");
            ca::revoke(&config, now, &revoked, "unspecified").expect("revoke certificate");
            TestCa {
                temp,
                config,
                active_serial: active,
                revoked_serial: revoked,
            }
        })
    }

    /// Sign a certificate for `common_name` from a freshly generated CSR and
    /// return its serial.
    fn sign_certificate(temp: &TempDir, config: &Config, now: OffsetDateTime, cn: &str) -> String {
        let csr_path = temp.path().join(format!("{cn}.csr"));
        write_csr(&csr_path, cn, cn);
        let outcome = sign::sign_csr(
            config,
            now,
            &csr_path,
            &temp.path().join(format!("{cn}.crt")),
        )
        .expect("sign the certificate signing request");
        assert!(!store::issued_cert_path(config, &outcome.serial)
            .with_extension("key")
            .exists());
        outcome.serial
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
    fn exports_the_certificate() {
        let ca = fresh_ca();
        let destination = ca.temp.path().join("certificate-only.crt");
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
        assert_eq!(outcome.key_source, KeySource::Csr);
        assert_eq!(outcome.certificate, destination);
        assert!(outcome.revoked_at.is_none());

        let exported = fs::read(&destination).expect("read exported certificate");
        assert!(exported.starts_with(b"-----BEGIN CERTIFICATE-----"));
        assert!(exported.ends_with(b"-----END CERTIFICATE-----\n"));
        assert_eq!(
            exported,
            fs::read(store::issued_cert_path(&ca.config, &ca.active_serial))
                .expect("read stored certificate")
        );
        assert_eq!(mode_of(&destination), 0o644);
        assert!(!destination.with_extension("key").exists());
        assert!(!store::issued_cert_path(&ca.config, &ca.active_serial)
            .with_extension("key")
            .exists());

        // Exporting neither writes a private key nor touches the audit chain.
        let audit = fs::read_to_string(ca.config.audit_file()).expect("read audit log");
        assert!(!audit.contains("export-key"));
    }

    #[test]
    fn csr_signed_certificate_exports_only_the_certificate() {
        let ca = fresh_ca();
        let csr_path = ca.temp.path().join("requester.csr");
        write_csr(&csr_path, "csr.example", "csr.example");
        let signed = sign::sign_csr(
            &ca.config,
            OffsetDateTime::now_utc(),
            &csr_path,
            &ca.temp.path().join("requester.crt"),
        )
        .expect("sign the CSR");
        assert!(!store::issued_cert_path(&ca.config, &signed.serial)
            .with_extension("key")
            .exists());

        let destination = ca.temp.path().join("csr-certificate.crt");
        let outcome = export_certificate(
            &ca.config,
            &signed.serial,
            &destination,
            OffsetDateTime::now_utc(),
        )
        .expect("the certificate itself is exportable");

        assert_eq!(outcome.key_source, KeySource::Csr);
        assert_eq!(outcome.certificate, destination);
        assert!(destination.is_file());
        assert!(!destination.with_extension("key").exists());
        let audit = fs::read_to_string(ca.config.audit_file()).expect("read audit log");
        assert!(!audit.contains("export-key"));
    }

    #[test]
    fn revoked_certificate_is_exported_with_explicit_status() {
        let ca = baseline();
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
        let ca = baseline();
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
        let ca = baseline();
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
