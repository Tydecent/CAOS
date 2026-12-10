//! Read-only integrity verification.

use std::collections::HashSet;

use rcgen::KeyPair;
use time::OffsetDateTime;
use x509_parser::certificate::X509Certificate;
use x509_parser::pem::parse_x509_pem;
use x509_parser::prelude::parse_x509_certificate;
use zeroize::Zeroizing;

use crate::audit;
use crate::clock::ensure_reasonable_clock;
use crate::config::Config;
use crate::crypto::validate_envelope;
use crate::error::{Error, Result};
use crate::store::{self, KeySource};
use crate::util::{
    normalize_serial, read_public_file, require_private_mode, serial_hex, sha256_file,
};

const MAX_ROOT_KEY_ENVELOPE_BYTES: u64 = 1024 * 1024;

#[derive(Debug)]
pub struct VerifyReport {
    pub root_subject: String,
    pub intermediate_subject: String,
    pub issued_certificates: usize,
    pub revoked_certificates: usize,
    pub audit_entries: usize,
}

fn extract<'a>(der: &'a [u8], description: &str) -> Result<X509Certificate<'a>> {
    let (_, certificate) = parse_x509_certificate(der).map_err(|error| {
        Error::Verification(format!("cannot parse {description} certificate: {error}"))
    })?;
    Ok(certificate)
}

fn decode_certificate_pem(pem_bytes: &[u8], description: &str) -> Result<Vec<u8>> {
    let (_, pem) = parse_x509_pem(pem_bytes)
        .map_err(|error| Error::Verification(format!("cannot parse {description} PEM: {error}")))?;
    Ok(pem.contents)
}

fn check_certificate_time(certificate: &X509Certificate<'_>, description: &str) -> Result<()> {
    if !certificate.validity().is_valid() {
        return Err(Error::Verification(format!(
            "{description} is outside its validity period"
        )));
    }
    Ok(())
}

fn check_private_key_matches_certificate(
    key_pem: &[u8],
    certificate: &X509Certificate<'_>,
    description: &str,
) -> Result<()> {
    let key_text = std::str::from_utf8(key_pem)
        .map_err(|_| Error::Verification(format!("{description} key is not UTF-8 PEM")))?;
    let key = Zeroizing::new(KeyPair::from_pem(key_text).map_err(|error| {
        Error::Verification(format!("cannot parse {description} private key: {error}"))
    })?);
    if certificate.public_key().subject_public_key.data.as_ref() != key.public_key_raw() {
        return Err(Error::Verification(format!(
            "{description} key and certificate do not match"
        )));
    }
    Ok(())
}

/// Verify all static CA material, every issued certificate, the revocation
/// list and the audit chain.
pub fn verify(config: &Config, now: OffsetDateTime) -> Result<VerifyReport> {
    ensure_reasonable_clock(now)?;
    store::require_initialized(config)?;

    // 1. File hashes recorded after CA initialization / last mutation.
    let _manifest = store::check_integrity(config)?;

    // 2. Permission checks for private material.
    require_private_mode(&config.root_key_path())?;
    require_private_mode(&config.intermediate_key_path())?;
    require_private_mode(&config.audit_file())?;

    // 3. Structural validation of the encrypted root key envelope.
    let root_envelope = read_public_file(&config.root_key_path(), MAX_ROOT_KEY_ENVELOPE_BYTES)?;
    validate_envelope(&root_envelope)?;

    let metadata = store::load_metadata(config)?;
    let revocations = store::load_revocations(config)?;

    // 4. Parse and cryptographically validate the CA chain.
    let root_pem = store::read_public_cert(config, &config.root_cert_path())?;
    let intermediate_pem = store::read_public_cert(config, &config.intermediate_cert_path())?;
    let root_der = decode_certificate_pem(&root_pem, "root CA")?;
    let intermediate_der = decode_certificate_pem(&intermediate_pem, "intermediate CA")?;
    let root = extract(&root_der, "root CA")?;
    let intermediate = extract(&intermediate_der, "intermediate CA")?;

    check_certificate_time(&root, "root CA")?;
    check_certificate_time(&intermediate, "intermediate CA")?;
    if !root.is_ca() {
        return Err(Error::Verification(
            "root certificate is not marked as a CA".into(),
        ));
    }
    if !intermediate.is_ca() {
        return Err(Error::Verification(
            "intermediate certificate is not marked as a CA".into(),
        ));
    }
    root.verify_signature(None)
        .map_err(|error| Error::Verification(format!("root CA self-signature: {error}")))?;
    intermediate
        .verify_signature(Some(root.public_key()))
        .map_err(|error| {
            Error::Verification(format!(
                "intermediate CA signature does not verify against the root CA: {error}"
            ))
        })?;

    let root_serial = serial_hex(root.raw_serial());
    let intermediate_serial = serial_hex(intermediate.raw_serial());
    if normalize_serial(&metadata.root.serial)? != root_serial {
        return Err(Error::Verification(
            "root certificate serial does not match the CA metadata".into(),
        ));
    }
    if normalize_serial(&metadata.intermediate.serial)? != intermediate_serial {
        return Err(Error::Verification(
            "intermediate certificate serial does not match the CA metadata".into(),
        ));
    }

    let intermediate_key_pem = store::read_secret_file(&config.intermediate_key_path())?;
    check_private_key_matches_certificate(
        intermediate_key_pem.as_slice(),
        &intermediate,
        "intermediate CA",
    )?;

    // 5. Every issued certificate must have a matching hash, serial and
    //    signature, and the revocation list may only reference issued serials.
    let mut issued_serials = HashSet::new();
    for issued in &metadata.issued {
        let serial = normalize_serial(&issued.serial)?;
        if !issued_serials.insert(serial.clone()) {
            return Err(Error::Verification(format!(
                "duplicate issued serial {serial} in metadata"
            )));
        }
        let cert_path = store::issued_cert_path(config, &serial);
        let (hash, _) = sha256_file(&cert_path)?;
        if hash != issued.certificate_sha256 {
            return Err(Error::Verification(format!(
                "issued certificate {} does not match its recorded hash",
                cert_path.display()
            )));
        }
        let cert_pem = store::read_public_cert(config, &cert_path)?;
        let der = decode_certificate_pem(&cert_pem, "issued certificate")?;
        let certificate = extract(&der, "issued certificate")?;
        if serial_hex(certificate.raw_serial()) != serial {
            return Err(Error::Verification(format!(
                "issued certificate {} has a different serial number",
                cert_path.display()
            )));
        }
        certificate
            .verify_signature(Some(intermediate.public_key()))
            .map_err(|error| {
                Error::Verification(format!(
                    "issued certificate {serial} is not signed by the intermediate CA: {error}"
                ))
            })?;
        if certificate.is_ca() {
            return Err(Error::Verification(format!(
                "issued end-entity certificate {serial} is marked as a CA"
            )));
        }
        check_certificate_time(&certificate, &format!("issued certificate {serial}"))?;
        if issued.key_source == KeySource::Csr {
            // The requester keeps the private key; there is nothing local to
            // match.  Hash, serial, signature and validity are still checked.
            continue;
        }
        let key_path = store::issued_key_path(config, &serial);
        require_private_mode(&key_path)?;
        let leaf_key = store::read_secret_file(&key_path)?;
        check_private_key_matches_certificate(
            leaf_key.as_slice(),
            &certificate,
            &format!("issued certificate {serial}"),
        )?;
    }

    let mut revoked_serials = HashSet::new();
    for revoked in &revocations.revoked {
        let serial = normalize_serial(&revoked.serial)?;
        if !revoked_serials.insert(serial.clone()) {
            return Err(Error::Verification(format!(
                "duplicate revoked serial {serial}"
            )));
        }
        if !issued_serials.contains(&serial) {
            return Err(Error::Verification(format!(
                "revocation list references unknown serial {serial}"
            )));
        }
    }

    // 6. Audit hash chain, time source and monotonic timestamps.
    let audit_summary = audit::verify_chain(&config.audit_file(), now)?;

    Ok(VerifyReport {
        root_subject: root.tbs_certificate.subject.to_string(),
        intermediate_subject: intermediate.tbs_certificate.subject.to_string(),
        issued_certificates: metadata.issued.len(),
        revoked_certificates: revocations.revoked.len(),
        audit_entries: audit_summary.entries,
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
    use x509_parser::pem::parse_x509_pem;
    use x509_parser::prelude::parse_x509_certificate;

    use super::{
        check_certificate_time, check_private_key_matches_certificate, decode_certificate_pem,
        extract, verify,
    };
    use crate::ca;
    use crate::clock::build_timestamp;
    use crate::config::Config;
    use crate::sign;
    use crate::store;

    const CA_NAME: &str = "CAOS Verify Test CA";
    const FIXED_TIME: &str = "2026-11-29T00:00:00Z";

    /// A fully populated CA that is built once and never mutated.  Expensive
    /// Argon2 key derivation therefore happens once for the whole test suite.
    struct Baseline {
        _temp: TempDir,
        config: Config,
        active_serial: String,
    }

    fn baseline() -> &'static Baseline {
        static BASELINE: OnceLock<Baseline> = OnceLock::new();
        BASELINE.get_or_init(|| {
            let temp = TempDir::new().expect("tempdir");
            let data_dir = temp.path().join("data");
            fs::create_dir(&data_dir).expect("create data directory");
            let config = Config {
                ca_name: CA_NAME.to_string(),
                data_dir,
                runtime_dir: temp.path().join("run"),
            };
            let now = OffsetDateTime::now_utc();
            ca::initialize(&config, now, "verify-test-passphrase").expect("initialize CA");
            let active = sign_certificate(&temp, &config, now, "active.example");
            let revoked = sign_certificate(&temp, &config, now, "revoked.example");
            ca::revoke(&config, now, &revoked, "unspecified").expect("revoke certificate");
            Baseline {
                _temp: temp,
                config,
                active_serial: active,
            }
        })
    }

    /// Sign a certificate for `common_name` from a freshly generated CSR and
    /// return its serial.
    fn sign_certificate(temp: &TempDir, config: &Config, now: OffsetDateTime, cn: &str) -> String {
        let key = KeyPair::generate().expect("generate requester key");
        let mut params = CertificateParams::new(vec![cn.to_string()]).expect("certificate params");
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, cn);
        params.distinguished_name = name;
        let request = params.serialize_request(&key).expect("serialize request");
        let csr_path = temp.path().join(format!("{cn}.csr"));
        fs::write(&csr_path, request.pem().expect("CSR PEM")).expect("write CSR");
        let outcome = sign::sign_csr(
            config,
            now,
            &csr_path,
            &temp.path().join(format!("{cn}.crt")),
        )
        .expect("sign the certificate signing request");
        assert!(!store::issued_key_path(config, &outcome.serial).exists());
        outcome.serial
    }

    /// An isolated copy of the baseline.  Every test that mutates files gets
    /// its own copy so tests remain independent and can run in parallel.
    struct TestCa {
        _temp: TempDir,
        config: Config,
        active_serial: String,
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

    fn fresh_ca() -> TestCa {
        let base = baseline();
        let temp = TempDir::new().expect("tempdir");
        let data_dir = temp.path().join("data");
        let runtime_dir = temp.path().join("run");
        copy_tree(&base.config.data_dir, &data_dir);
        TestCa {
            _temp: temp,
            config: Config {
                ca_name: base.config.ca_name.clone(),
                data_dir,
                runtime_dir,
            },
            active_serial: base.active_serial.clone(),
        }
    }

    fn uninitialized_config() -> (TempDir, Config) {
        let temp = TempDir::new().expect("tempdir");
        let config = Config {
            ca_name: CA_NAME.to_string(),
            data_dir: temp.path().join("data"),
            runtime_dir: temp.path().join("run"),
        };
        (temp, config)
    }

    /// Re-hash the CA files after a deliberate mutation so the test reaches
    /// the specific verification branch instead of stopping at the integrity
    /// manifest check.
    fn refresh(ca: &TestCa) {
        store::refresh_integrity(&ca.config, CA_NAME, FIXED_TIME).expect("refresh integrity");
    }

    #[test]
    fn healthy_ca_verifies() {
        let ca = fresh_ca();
        let report = verify(&ca.config, OffsetDateTime::now_utc()).expect("verify healthy CA");
        assert!(report.root_subject.contains(&format!("{CA_NAME} Root CA")));
        assert!(report
            .intermediate_subject
            .contains(&format!("{CA_NAME} Issuing CA")));
        assert_eq!(report.issued_certificates, 2);
        assert_eq!(report.revoked_certificates, 1);
        // init + two signatures + one revocation
        assert_eq!(report.audit_entries, 4);
    }

    #[test]
    fn verifies_a_csr_signed_certificate_without_a_local_private_key() {
        let ca = fresh_ca();
        fs::create_dir_all(&ca.config.runtime_dir).expect("create runtime directory");
        let key = KeyPair::generate().expect("generate requester key");
        let mut params =
            CertificateParams::new(vec!["csr.example".to_string()]).expect("certificate params");
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, "csr.example");
        params.distinguished_name = name;
        let request = params.serialize_request(&key).expect("serialize request");
        let csr_path = ca.config.runtime_dir.join("requester.csr");
        fs::write(&csr_path, request.pem().expect("CSR PEM")).expect("write CSR");

        let signed = sign::sign_csr(
            &ca.config,
            OffsetDateTime::now_utc(),
            &csr_path,
            &ca.config.runtime_dir.join("requester.crt"),
        )
        .expect("sign the CSR");
        assert!(!store::issued_key_path(&ca.config, &signed.serial).exists());

        let report = verify(&ca.config, OffsetDateTime::now_utc())
            .expect("a CSR-signed certificate verifies without a local private key");
        assert_eq!(report.issued_certificates, 3);
    }

    #[test]
    fn rejects_clock_before_build_time() {
        let (_temp, config) = uninitialized_config();
        let build = build_timestamp().expect("build timestamp");
        let now = OffsetDateTime::from_unix_timestamp(build - 86_400).expect("timestamp");
        let error = verify(&config, now).expect_err("clock predating the build is rejected");
        assert!(error
            .to_string()
            .contains("earlier than the program build time"));
    }

    #[test]
    fn rejects_implausibly_future_clock() {
        let (_temp, config) = uninitialized_config();
        let build = build_timestamp().expect("build timestamp");
        let seconds = 51 * 365 * 24 * 60 * 60;
        let now = OffsetDateTime::from_unix_timestamp(build + seconds).expect("timestamp");
        let error = verify(&config, now).expect_err("far-future clock is rejected");
        assert!(error.to_string().contains("implausibly far ahead"));
    }

    #[test]
    fn rejects_uninitialized_ca() {
        let (_temp, config) = uninitialized_config();
        let error = verify(&config, OffsetDateTime::now_utc()).expect_err("uninitialized CA");
        assert!(error.to_string().contains("not initialized"));
    }

    #[test]
    fn detects_modified_ca_file() {
        let ca = fresh_ca();
        let path = ca.config.metadata_path();
        let mut bytes = fs::read(&path).expect("read metadata");
        bytes.push(b' ');
        fs::write(&path, bytes).expect("write tampered metadata");

        let error = verify(&ca.config, OffsetDateTime::now_utc())
            .expect_err("a file outside the integrity manifest must be rejected");
        assert!(error
            .to_string()
            .contains("does not match the signed-in-time integrity manifest"));
    }

    #[test]
    fn detects_path_traversal_in_integrity_manifest() {
        let ca = fresh_ca();
        let mut manifest = store::load_integrity(&ca.config).expect("load integrity manifest");
        manifest.files.insert(
            "../outside".to_string(),
            store::FileFingerprint {
                sha256: "00".repeat(32),
                size: 0,
            },
        );
        store::save_integrity(&ca.config, &manifest).expect("save manifest");

        let error = verify(&ca.config, OffsetDateTime::now_utc())
            .expect_err("a manifest entry escaping the db directory is rejected");
        assert!(error.to_string().contains("invalid file name"));
    }

    #[test]
    fn detects_missing_required_manifest_entry() {
        let ca = fresh_ca();
        let mut manifest = store::load_integrity(&ca.config).expect("load integrity manifest");
        manifest.files.remove("root-ca.crt");
        store::save_integrity(&ca.config, &manifest).expect("save manifest");

        let error = verify(&ca.config, OffsetDateTime::now_utc())
            .expect_err("a manifest missing required entries is rejected");
        assert!(error.to_string().contains("missing required entry"));
    }

    #[test]
    fn detects_insecure_private_key_mode() {
        let ca = fresh_ca();
        let path = ca.config.intermediate_key_path();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod key");

        let error = verify(&ca.config, OffsetDateTime::now_utc())
            .expect_err("a world-readable private key is rejected");
        assert!(error.to_string().contains("insecure mode"));
    }

    #[test]
    fn detects_tampered_audit_chain() {
        let ca = fresh_ca();
        let path = ca.config.audit_file();
        let contents = fs::read_to_string(&path).expect("read audit log");
        let tampered = contents.replacen("\"action\":\"sign-csr\"", "\"action\":\"revoke\"", 1);
        assert_ne!(tampered, contents);
        fs::write(&path, tampered).expect("write tampered audit log");

        let error = verify(&ca.config, OffsetDateTime::now_utc())
            .expect_err("a modified audit record is rejected");
        assert!(error.to_string().contains("hash mismatch"));
    }

    #[test]
    fn detects_root_serial_mismatch_in_metadata() {
        let ca = fresh_ca();
        let mut metadata = store::load_metadata(&ca.config).expect("load metadata");
        metadata.root.serial = "11".repeat(16);
        store::save_metadata(&ca.config, &metadata).expect("save metadata");
        refresh(&ca);

        let error = verify(&ca.config, OffsetDateTime::now_utc())
            .expect_err("metadata serial must match the certificate");
        assert!(error
            .to_string()
            .contains("root certificate serial does not match"));
    }

    #[test]
    fn detects_mismatched_intermediate_private_key() {
        let ca = fresh_ca();
        let other_key = KeyPair::generate().expect("generate a different key");
        fs::write(ca.config.intermediate_key_path(), other_key.serialize_pem())
            .expect("replace intermediate key");
        refresh(&ca);

        let error = verify(&ca.config, OffsetDateTime::now_utc())
            .expect_err("a mismatched intermediate key is rejected");
        assert!(error
            .to_string()
            .contains("intermediate CA key and certificate do not match"));
    }

    #[test]
    fn detects_modified_issued_certificate() {
        let ca = fresh_ca();
        let path = store::issued_cert_path(&ca.config, &ca.active_serial);
        let mut bytes = fs::read(&path).expect("read issued certificate");
        bytes[40] ^= 0x01;
        fs::write(&path, bytes).expect("write tampered certificate");

        let error = verify(&ca.config, OffsetDateTime::now_utc())
            .expect_err("a modified issued certificate is rejected");
        assert!(error
            .to_string()
            .contains("does not match its recorded hash"));
    }

    #[test]
    fn detects_duplicate_issued_serial() {
        let ca = fresh_ca();
        let mut metadata = store::load_metadata(&ca.config).expect("load metadata");
        let duplicate = metadata.issued[0].clone();
        metadata.issued.push(duplicate);
        store::save_metadata(&ca.config, &metadata).expect("save metadata");
        refresh(&ca);

        let error = verify(&ca.config, OffsetDateTime::now_utc())
            .expect_err("duplicate issued serials are rejected");
        assert!(error.to_string().contains("duplicate issued serial"));
    }

    #[test]
    fn detects_revocation_of_unknown_serial() {
        let ca = fresh_ca();
        let mut revocations = store::load_revocations(&ca.config).expect("load revocations");
        revocations.revoked.push(store::RevokedCertificate {
            serial: "ab".repeat(16),
            revoked_at: FIXED_TIME.to_string(),
            reason: "test".to_string(),
        });
        store::save_revocations(&ca.config, &revocations).expect("save revocations");
        refresh(&ca);

        let error = verify(&ca.config, OffsetDateTime::now_utc())
            .expect_err("revoking an unissued serial is rejected");
        assert!(error
            .to_string()
            .contains("revocation list references unknown serial"));
    }

    #[test]
    fn detects_duplicate_revoked_serial() {
        let ca = fresh_ca();
        let mut revocations = store::load_revocations(&ca.config).expect("load revocations");
        let duplicate = revocations.revoked[0].clone();
        revocations.revoked.push(duplicate);
        store::save_revocations(&ca.config, &revocations).expect("save revocations");
        refresh(&ca);

        let error = verify(&ca.config, OffsetDateTime::now_utc())
            .expect_err("duplicate revoked serials are rejected");
        assert!(error.to_string().contains("duplicate revoked serial"));
    }

    #[test]
    fn detects_corrupt_root_key_envelope() {
        let ca = fresh_ca();
        let path = ca.config.root_key_path();
        let mut bytes = fs::read(&path).expect("read root key envelope");
        bytes[0] = b'X';
        fs::write(&path, bytes).expect("write corrupt envelope");
        refresh(&ca);

        let error = verify(&ca.config, OffsetDateTime::now_utc())
            .expect_err("a corrupt root key envelope is rejected");
        assert!(error.to_string().contains("invalid magic header"));
    }

    #[test]
    fn decode_certificate_pem_rejects_garbage() {
        assert!(decode_certificate_pem(b"not a PEM file", "test").is_err());
    }

    #[test]
    fn extract_rejects_garbage_der() {
        assert!(extract(b"not DER", "test").is_err());
    }

    #[test]
    fn check_certificate_time_rejects_expired_certificate() {
        let key = KeyPair::generate().expect("generate key");
        let now = OffsetDateTime::now_utc();
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("certificate params");
        params.not_before = now - Duration::days(10);
        params.not_after = now - Duration::days(5);
        let certificate = params.self_signed(&key).expect("self-signed certificate");
        let (_, pem) = parse_x509_pem(certificate.pem().as_bytes()).expect("parse PEM");
        let (_, der) = parse_x509_certificate(&pem.contents).expect("parse DER");

        let error = check_certificate_time(&der, "expired test certificate")
            .expect_err("an expired certificate is rejected");
        assert!(error.to_string().contains("outside its validity period"));
    }

    #[test]
    fn check_private_key_match_accepts_correct_key_and_rejects_other() {
        let correct_key = KeyPair::generate().expect("generate key");
        let other_key = KeyPair::generate().expect("generate another key");
        let params = CertificateParams::new(Vec::<String>::new()).expect("certificate params");
        let certificate = params
            .self_signed(&correct_key)
            .expect("self-signed certificate");
        let (_, pem) = parse_x509_pem(certificate.pem().as_bytes()).expect("parse PEM");
        let (_, der) = parse_x509_certificate(&pem.contents).expect("parse DER");

        assert!(check_private_key_matches_certificate(
            correct_key.serialize_pem().as_bytes(),
            &der,
            "test",
        )
        .is_ok());
        assert!(check_private_key_matches_certificate(
            other_key.serialize_pem().as_bytes(),
            &der,
            "test",
        )
        .is_err());
    }
}
