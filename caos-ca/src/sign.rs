//! Signing certificate signing requests with the intermediate CA.
//!
//! The requester generates the key pair and keeps the private key.  This
//! module only validates the request, signs it and records the resulting
//! end-entity certificate.  Issuance primitives (serial generation,
//! intermediate issuer, validity policy) live in [`crate::ca`].

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use rcgen::SubjectPublicKeyInfo;
use time::OffsetDateTime;
use x509_parser::certification_request::X509CertificationRequest;
use x509_parser::extensions::{GeneralName, ParsedExtension};
use x509_parser::pem::parse_x509_pem;
use x509_parser::prelude::FromDer;

use crate::audit;
use crate::ca;
use crate::clock::{format_timestamp, parse_timestamp};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::store::{self, KeySource};
use crate::util::{
    read_public_file, require_absent_path, validate_destination_path, write_new_file,
    PUBLIC_FILE_MODE,
};

const MAX_CSR_BYTES: u64 = 64 * 1024;

#[derive(Debug)]
pub struct SignOutcome {
    pub serial: String,
    pub common_name: String,
    pub san: Vec<String>,
    pub not_after: String,
    /// The copy written to the operator-supplied destination.
    pub certificate: PathBuf,
    /// The copy recorded in the CA database.
    pub stored_certificate: PathBuf,
}

/// A certificate signing request reduced to what this CA is willing to sign.
struct CsrRequest {
    common_name: String,
    sans: Vec<String>,
    /// Raw DER SubjectPublicKeyInfo of the requested key pair.
    spki_der: Vec<u8>,
}

fn requested_san(name: &GeneralName<'_>) -> Result<String> {
    match name {
        GeneralName::DNSName(name) => Ok((*name).to_string()),
        GeneralName::IPAddress(bytes) => {
            let address: IpAddr = match bytes.len() {
                4 => Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]).into(),
                16 => {
                    let mut octets = [0_u8; 16];
                    octets.copy_from_slice(bytes);
                    Ipv6Addr::from(octets).into()
                }
                _ => {
                    return Err(Error::InvalidInput(
                        "the certificate signing request contains a malformed IP subject alternative name".into(),
                    ))
                }
            };
            Ok(address.to_string())
        }
        _ => Err(Error::InvalidInput(
            "subject alternative names must be DNS names or IP addresses".into(),
        )),
    }
}

/// Parse a PEM CSR, verify that it is correctly self-signed and reduce it to
/// the common name, the DNS/IP subject alternative names and the public key.
///
/// Only three requested extensions are tolerated: subjectAltName, a keyUsage
/// that does not ask for signing authority, and basicConstraints with `CA`
/// false.  Anything else — including a request to be a CA — is refused, and
/// the issued certificate always carries this CA's own end-entity policy.
fn parse_csr(path: &Path) -> Result<CsrRequest> {
    let bytes = read_public_file(path, MAX_CSR_BYTES)?;
    let (_, pem) = parse_x509_pem(&bytes).map_err(|error| {
        Error::InvalidInput(format!(
            "{} is not a PEM certificate signing request: {error}",
            path.display()
        ))
    })?;
    if pem.label != "CERTIFICATE REQUEST" {
        return Err(Error::InvalidInput(format!(
            "{} contains a {} PEM block, expected CERTIFICATE REQUEST",
            path.display(),
            pem.label
        )));
    }
    let (remainder, csr) = X509CertificationRequest::from_der(&pem.contents).map_err(|error| {
        Error::InvalidInput(format!(
            "cannot parse the certificate signing request in {}: {error}",
            path.display()
        ))
    })?;
    if !remainder.is_empty() {
        return Err(Error::InvalidInput(format!(
            "{} contains trailing data after the certificate signing request",
            path.display()
        )));
    }
    csr.verify_signature().map_err(|error| {
        Error::Verification(format!(
            "the certificate signing request in {} is not correctly self-signed: {error}",
            path.display()
        ))
    })?;

    let info = &csr.certification_request_info;
    let mut common_names = info.subject.iter_common_name();
    let common_name = common_names
        .next()
        .ok_or_else(|| {
            Error::InvalidInput("the certificate signing request has no common name".into())
        })?
        .as_str()
        .map_err(|_| {
            Error::InvalidInput(
                "the common name in the certificate signing request is not a text string".into(),
            )
        })?;
    if common_names.next().is_some() {
        return Err(Error::InvalidInput(
            "the certificate signing request has more than one common name".into(),
        ));
    }
    let common_name = ca::validate_common_name(common_name)?;

    let mut sans = Vec::new();
    if let Some(extensions) = csr.requested_extensions() {
        for extension in extensions {
            match extension {
                ParsedExtension::SubjectAlternativeName(san) => {
                    for name in &san.general_names {
                        sans.push(requested_san(name)?);
                    }
                }
                ParsedExtension::BasicConstraints(constraints) => {
                    if constraints.ca {
                        return Err(Error::InvalidInput(
                            "the certificate signing request asks for a CA certificate; only end-entity certificates are signed".into(),
                        ));
                    }
                }
                ParsedExtension::KeyUsage(usage) => {
                    if usage.key_cert_sign() || usage.crl_sign() {
                        return Err(Error::InvalidInput(
                            "the certificate signing request asks for certificate or CRL signing authority".into(),
                        ));
                    }
                }
                ParsedExtension::UnsupportedExtension { oid } => {
                    return Err(Error::InvalidInput(format!(
                        "the certificate signing request carries unsupported extension {oid}"
                    )));
                }
                _ => {
                    return Err(Error::InvalidInput(
                        "the certificate signing request carries an extension this CA does not issue".into(),
                    ));
                }
            }
        }
    }

    Ok(CsrRequest {
        common_name,
        sans,
        spki_der: info.subject_pki.raw.to_vec(),
    })
}

/// Sign a certificate signing request with the intermediate CA.
///
/// The requester's key pair is used as-is: the private key never reaches this
/// machine, so the issued record is stored with `key_source = csr` and no
/// `issued/<serial>.key` file is created.  The certificate is written both to
/// the CA database and to `destination`, which must not exist yet.
pub fn sign_csr(
    config: &Config,
    now: OffsetDateTime,
    csr_path: &Path,
    destination: &Path,
) -> Result<SignOutcome> {
    store::require_initialized(config)?;
    store::check_integrity(config)?;
    validate_destination_path(destination)?;
    require_absent_path(destination)?;

    let request = parse_csr(csr_path)?;

    let metadata = store::load_metadata(config)?;
    let revocations = store::load_revocations(config)?;
    let known_serials = store::all_known_serials(&metadata, &revocations);
    let (serial, serial_hex) = ca::random_serial(&known_serials)?;

    let intermediate_key = ca::load_intermediate_key(config)?;
    let issuer = ca::intermediate_issuer(config, &intermediate_key)?;

    let ca_not_after = parse_timestamp(&metadata.intermediate.not_after)?;
    let (params, not_before, not_after) = ca::leaf_params(
        &request.common_name,
        &request.sans,
        serial,
        now,
        ca_not_after,
    )?;

    let public_key = SubjectPublicKeyInfo::from_der(&request.spki_der).map_err(|error| {
        Error::InvalidInput(format!(
            "the public key in the certificate signing request is not supported: {error}"
        ))
    })?;
    let certificate = params.signed_by(&public_key, &issuer)?;
    let cert_pem = ca::certificate_pem_bytes(&certificate);

    // The operator's copy is written first so that a failure while recording
    // the certificate in the CA database never leaves an untracked
    // certificate outside the database.
    write_new_file(destination, &cert_pem, PUBLIC_FILE_MODE)?;
    let certificate_path = store::issued_cert_path(config, &serial_hex);
    if let Err(error) = write_new_file(&certificate_path, &cert_pem, PUBLIC_FILE_MODE) {
        let _ = std::fs::remove_file(destination);
        return Err(error);
    }

    let record = ca::issued_record(ca::Issuance {
        serial: &serial_hex,
        common_name: &request.common_name,
        sans: &request.sans,
        not_before,
        not_after,
        issued_at: format_timestamp(now)?,
        certificate_pem: &cert_pem,
        key_source: KeySource::Csr,
    })?;
    let subject = record.subject.clone();
    let not_after_text = record.not_after.clone();

    let mut metadata = metadata;
    metadata.issued.push(record);
    if let Err(error) = store::save_metadata(config, &metadata) {
        let _ = std::fs::remove_file(&certificate_path);
        let _ = std::fs::remove_file(destination);
        return Err(error);
    }
    store::refresh_integrity(config, &config.ca_name, &format_timestamp(now)?)?;
    audit::append(&config.audit_file(), "sign-csr", &serial_hex, &subject, now)?;

    Ok(SignOutcome {
        serial: serial_hex,
        common_name: request.common_name,
        san: request.sans,
        not_after: not_after_text,
        certificate: destination.to_path_buf(),
        stored_certificate: certificate_path,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use rcgen::{
        BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
        IsCa, KeyPair,
    };
    use tempfile::TempDir;
    use time::OffsetDateTime;

    use super::sign_csr;
    use crate::ca;
    use crate::config::Config;
    use crate::store::{self, KeySource};

    struct TestCa {
        temp: TempDir,
        config: Config,
    }

    fn test_ca() -> TestCa {
        let temp = TempDir::new().expect("tempdir");
        let data_dir = temp.path().join("data");
        fs::create_dir(&data_dir).expect("create data directory");
        let config = Config {
            ca_name: "CAOS Sign Test CA".to_string(),
            data_dir,
            runtime_dir: temp.path().join("run"),
        };
        ca::initialize(&config, OffsetDateTime::now_utc(), "test-passphrase-1234")
            .expect("initialize CA");
        TestCa { temp, config }
    }

    /// Write a PEM CSR.  The flags select the dangerous cases the CA must
    /// refuse: a request to be a CA, and an extension outside the allowlist.
    fn write_csr(
        path: &Path,
        common_name: &str,
        sans: &[&str],
        is_ca: bool,
        extended_key_usage: bool,
    ) {
        let key = KeyPair::generate().expect("generate requester key");
        let mut params =
            CertificateParams::new(sans.iter().map(|san| san.to_string()).collect::<Vec<_>>())
                .expect("certificate params");
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, common_name);
        params.distinguished_name = name;
        if is_ca {
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        }
        if extended_key_usage {
            params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        }
        let request = params.serialize_request(&key).expect("serialize request");
        fs::write(path, request.pem().expect("CSR PEM")).expect("write CSR");
    }

    #[test]
    fn signs_a_csr_and_records_it_without_a_local_key() {
        let ca = test_ca();
        let csr_path = ca.temp.path().join("requester.csr");
        let destination = ca.temp.path().join("requester.crt");
        write_csr(
            &csr_path,
            "requester.example",
            &["requester.example", "192.0.2.20"],
            false,
            false,
        );

        let outcome = sign_csr(
            &ca.config,
            OffsetDateTime::now_utc(),
            &csr_path,
            &destination,
        )
        .expect("sign the CSR");

        assert_eq!(outcome.serial.len(), 32);
        assert_eq!(outcome.common_name, "requester.example");
        assert_eq!(
            outcome.san,
            vec!["requester.example".to_string(), "192.0.2.20".to_string()]
        );
        assert_eq!(outcome.certificate, destination);
        assert!(destination.is_file());
        assert!(outcome.stored_certificate.is_file());
        assert!(!store::issued_cert_path(&ca.config, &outcome.serial)
            .with_extension("key")
            .exists());

        let metadata = store::load_metadata(&ca.config).expect("load metadata");
        let record = metadata
            .issued
            .iter()
            .find(|record| record.serial == outcome.serial)
            .expect("issued record");
        assert_eq!(record.key_source, KeySource::Csr);
        let audit = fs::read_to_string(ca.config.audit_file()).expect("read audit log");
        assert!(audit.contains("\"action\":\"sign-csr\""));
    }

    #[test]
    fn rejects_a_csr_that_asks_for_a_ca_certificate() {
        let ca = test_ca();
        let csr_path = ca.temp.path().join("ca-requester.csr");
        write_csr(&csr_path, "rogue.example", &["rogue.example"], true, false);

        let error = sign_csr(
            &ca.config,
            OffsetDateTime::now_utc(),
            &csr_path,
            &ca.temp.path().join("rogue.crt"),
        )
        .expect_err("a CA request is refused");
        assert!(error.to_string().contains("CA certificate"));
    }

    #[test]
    fn rejects_a_csr_with_an_unsupported_extension() {
        let ca = test_ca();
        let csr_path = ca.temp.path().join("eku-requester.csr");
        write_csr(
            &csr_path,
            "requester.example",
            &["requester.example"],
            false,
            true,
        );

        let error = sign_csr(
            &ca.config,
            OffsetDateTime::now_utc(),
            &csr_path,
            &ca.temp.path().join("requester.crt"),
        )
        .expect_err("an extension outside the allowlist is refused");
        assert!(error.to_string().contains("extension"));
    }
}
