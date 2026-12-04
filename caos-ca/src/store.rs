use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::error::{Error, IoResultExt, Result};
use crate::secure::SecretVec;
use crate::util::{
    ensure_private_dir, read_public_file, sha256_file, write_atomic_file, PRIVATE_FILE_MODE,
};

pub const FORMAT_VERSION: u32 = 1;
const MAX_CA_FILE_BYTES: u64 = 1024 * 1024;
const MAX_SECRET_BYTES: u64 = 64 * 1024;
pub const MAX_CERT_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaRecord {
    pub serial: String,
    pub subject: String,
    pub not_before: String,
    pub not_after: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssuedCertificate {
    pub serial: String,
    pub common_name: String,
    pub subject: String,
    pub san: Vec<String>,
    pub not_before: String,
    pub not_after: String,
    pub issued_at: String,
    pub certificate_sha256: String,
    /// Where the private key of this certificate lives.  Records written before
    /// this field existed are read as `ca`.
    #[serde(default)]
    pub key_source: KeySource,
}

/// Who holds the private key of an issued certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeySource {
    /// The CA generated the key pair; `issued/<serial>.key` holds the private key.
    #[default]
    Ca,
    /// The key pair belongs to the requester; the CA never saw the private key.
    Csr,
}

impl fmt::Display for KeySource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Ca => "ca",
            Self::Csr => "csr",
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaMetadata {
    pub format_version: u32,
    pub ca_name: String,
    pub initialized_at: String,
    pub root: CaRecord,
    pub intermediate: CaRecord,
    pub issued: Vec<IssuedCertificate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevokedCertificate {
    pub serial: String,
    pub revoked_at: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevocationList {
    pub format_version: u32,
    pub revoked: Vec<RevokedCertificate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntegrityManifest {
    pub format_version: u32,
    pub ca_name: String,
    pub created_at: String,
    pub files: BTreeMap<String, FileFingerprint>,
}

#[derive(Debug)]
pub struct RuntimeLock {
    _file: File,
}

impl RuntimeLock {
    pub fn acquire(config: &Config, exclusive: bool) -> Result<Self> {
        // The image creates this directory and gives it to the caos user.  For
        // developer runs it is convenient to create it when permissions allow.
        if !config.runtime_dir.exists() {
            fs::create_dir_all(&config.runtime_dir).at(&config.runtime_dir)?;
            fs::set_permissions(&config.runtime_dir, fs::Permissions::from_mode(0o700))
                .at(&config.runtime_dir)?;
        }
        let lock_path = config.lock_path();
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create(true)
            .mode(PRIVATE_FILE_MODE);
        let file = options.open(&lock_path).at(&lock_path)?;
        if exclusive {
            FileExt::lock_exclusive(&file).at(&lock_path)?;
        } else {
            FileExt::lock_shared(&file).at(&lock_path)?;
        }
        Ok(Self { _file: file })
    }
}

pub fn state_exists(config: &Config) -> bool {
    config.root_cert_path().exists()
        || config.root_key_path().exists()
        || config.intermediate_cert_path().exists()
        || config.intermediate_key_path().exists()
        || config.metadata_path().exists()
        || config.audit_file().exists()
}

pub fn require_initialized(config: &Config) -> Result<()> {
    if !config.metadata_path().is_file()
        || !config.root_cert_path().is_file()
        || !config.intermediate_cert_path().is_file()
    {
        return Err(Error::NotInitialized(config.data_dir.clone()));
    }
    Ok(())
}

/// Create the directory tree and reject a data directory containing unrelated
/// pre-existing entries.  This prevents an accidental re-initialization from
/// scattering CA material among old files.
pub fn prepare_data_directories(config: &Config) -> Result<()> {
    let data_metadata = fs::metadata(&config.data_dir).at(&config.data_dir)?;
    if !data_metadata.is_dir() {
        return Err(Error::InvalidInput(format!(
            "{} is not a directory; mount the CA data filesystem first",
            config.data_dir.display()
        )));
    }
    if state_exists(config) {
        return Err(Error::AlreadyInitialized(config.data_dir.clone()));
    }

    let db = config.db_dir();
    if db.exists() {
        let mut entries = fs::read_dir(&db).at(&db)?;
        if entries.next().is_some() {
            return Err(Error::AlreadyInitialized(config.data_dir.clone()));
        }
    }
    ensure_private_dir(&db)?;
    ensure_private_dir(&config.issued_dir())?;
    ensure_private_dir(&config.audit_dir())?;
    Ok(())
}

pub fn load_metadata(config: &Config) -> Result<CaMetadata> {
    let path = config.metadata_path();
    let bytes = read_public_file(&path, MAX_CA_FILE_BYTES)?;
    let metadata: CaMetadata = serde_json::from_slice(&bytes)
        .map_err(|source| Error::json(&path, "cannot parse CA metadata", source))?;
    if metadata.format_version != FORMAT_VERSION {
        return Err(Error::Integrity(format!(
            "unsupported CA metadata format version {}",
            metadata.format_version
        )));
    }
    if metadata.ca_name != config.ca_name {
        return Err(Error::Integrity(
            "CA metadata name does not match the configuration".into(),
        ));
    }
    Ok(metadata)
}

pub fn save_metadata(config: &Config, metadata: &CaMetadata) -> Result<()> {
    let path = config.metadata_path();
    let bytes = serde_json::to_vec_pretty(metadata)
        .map_err(|source| Error::json(&path, "cannot serialize CA metadata", source))?;
    write_atomic_file(&path, &bytes, PRIVATE_FILE_MODE)
}

pub fn load_revocations(config: &Config) -> Result<RevocationList> {
    let path = config.revocations_path();
    let bytes = read_public_file(&path, MAX_CA_FILE_BYTES)?;
    let revocations: RevocationList = serde_json::from_slice(&bytes)
        .map_err(|source| Error::json(&path, "cannot parse revocation list", source))?;
    if revocations.format_version != FORMAT_VERSION {
        return Err(Error::Integrity(format!(
            "unsupported revocation-list format version {}",
            revocations.format_version
        )));
    }
    Ok(revocations)
}

pub fn save_revocations(config: &Config, revocations: &RevocationList) -> Result<()> {
    let path = config.revocations_path();
    let bytes = serde_json::to_vec_pretty(revocations)
        .map_err(|source| Error::json(&path, "cannot serialize revocation list", source))?;
    write_atomic_file(&path, &bytes, PRIVATE_FILE_MODE)
}

pub fn load_integrity(config: &Config) -> Result<IntegrityManifest> {
    let path = config.integrity_path();
    let bytes = read_public_file(&path, MAX_CA_FILE_BYTES)?;
    let manifest: IntegrityManifest = serde_json::from_slice(&bytes)
        .map_err(|source| Error::json(&path, "cannot parse integrity manifest", source))?;
    if manifest.format_version != FORMAT_VERSION {
        return Err(Error::Integrity(format!(
            "unsupported integrity manifest format version {}",
            manifest.format_version
        )));
    }
    if manifest.ca_name != config.ca_name {
        return Err(Error::Integrity(
            "integrity manifest name does not match the configuration".into(),
        ));
    }
    Ok(manifest)
}

pub fn save_integrity(config: &Config, manifest: &IntegrityManifest) -> Result<()> {
    let path = config.integrity_path();
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|source| Error::json(&path, "cannot serialize integrity manifest", source))?;
    write_atomic_file(&path, &bytes, PRIVATE_FILE_MODE)
}

/// Hash the static CA files and persist the result.
pub fn refresh_integrity(
    config: &Config,
    ca_name: &str,
    created_at: &str,
) -> Result<IntegrityManifest> {
    let mut files = BTreeMap::new();
    for name in [
        "root-ca.crt",
        "root-ca.key.enc",
        "intermediate-ca.crt",
        "intermediate-ca.key",
        "metadata.json",
        "revoked.json",
    ] {
        let path = config.db_dir().join(name);
        let (sha256, size) = sha256_file(&path)?;
        files.insert(name.to_string(), FileFingerprint { sha256, size });
    }
    let manifest = IntegrityManifest {
        format_version: FORMAT_VERSION,
        ca_name: ca_name.to_string(),
        created_at: created_at.to_string(),
        files,
    };
    save_integrity(config, &manifest)?;
    Ok(manifest)
}

pub fn check_integrity(config: &Config) -> Result<IntegrityManifest> {
    let manifest = load_integrity(config)?;
    for (name, expected) in &manifest.files {
        // The manifest is generated by us; nevertheless reject path
        // components so a corrupted manifest cannot read outside db/.
        if name.contains('/') || name.contains('\\') || name == "integrity.json" {
            return Err(Error::Integrity(format!(
                "integrity manifest contains an invalid file name {name:?}"
            )));
        }
        let path = config.db_dir().join(name);
        let (actual_hash, actual_size) = sha256_file(&path)?;
        if actual_hash != expected.sha256 || actual_size != expected.size {
            return Err(Error::Integrity(format!(
                "{} does not match the signed-in-time integrity manifest",
                path.display()
            )));
        }
    }
    for required in [
        "root-ca.crt",
        "root-ca.key.enc",
        "intermediate-ca.crt",
        "intermediate-ca.key",
        "metadata.json",
        "revoked.json",
    ] {
        if !manifest.files.contains_key(required) {
            return Err(Error::Integrity(format!(
                "integrity manifest is missing required entry {required}"
            )));
        }
    }
    Ok(manifest)
}

pub fn read_public_cert(config: &Config, path: &Path) -> Result<Vec<u8>> {
    // `Path::starts_with` compares components lexically, so a path such as
    // issued/../root-ca.key.enc still "starts with" issued/.  Reject parent
    // directory components before the prefix check so the allowed set cannot
    // be escaped through `..`.
    let has_parent_dir = path
        .components()
        .any(|component| matches!(component, Component::ParentDir));
    if has_parent_dir
        || (path != config.root_cert_path().as_path()
            && path != config.intermediate_cert_path().as_path()
            && !path.starts_with(config.issued_dir()))
    {
        return Err(Error::InvalidInput(
            "certificate path escapes the CA data directory".into(),
        ));
    }
    read_public_file(path, MAX_CERT_BYTES)
}

/// Read private-key material straight into a page-locked buffer.
pub fn read_secret_file(path: &Path) -> Result<SecretVec> {
    let metadata = fs::metadata(path).at(path)?;
    if !metadata.is_file() {
        return Err(Error::InvalidInput(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    if metadata.len() == 0 || metadata.len() > MAX_SECRET_BYTES {
        return Err(Error::InvalidInput(format!(
            "{} has an unsafe size",
            path.display()
        )));
    }
    let mut secret = SecretVec::zeroed(metadata.len() as usize)?;
    let mut file = File::open(path).at(path)?;
    file.read_exact(secret.as_mut_slice()).at(path)?;
    Ok(secret)
}

pub fn issued_cert_path(config: &Config, serial: &str) -> PathBuf {
    config.issued_dir().join(format!("{serial}.crt"))
}

pub fn issued_key_path(config: &Config, serial: &str) -> PathBuf {
    config.issued_dir().join(format!("{serial}.key"))
}

pub fn all_known_serials(metadata: &CaMetadata, revocations: &RevocationList) -> HashSet<String> {
    let mut serials = HashSet::new();
    serials.insert(metadata.root.serial.clone());
    serials.insert(metadata.intermediate.serial.clone());
    for issued in &metadata.issued {
        serials.insert(issued.serial.clone());
    }
    for revoked in &revocations.revoked {
        serials.insert(revoked.serial.clone());
    }
    serials
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::{
        check_integrity, issued_cert_path, load_integrity, load_metadata, read_public_cert,
        refresh_integrity, save_integrity, save_metadata, save_revocations, CaMetadata, CaRecord,
        IntegrityManifest, RevocationList, FORMAT_VERSION,
    };
    use crate::config::Config;

    const CA_NAME: &str = "CAOS Store Test CA";
    const FIXED_TIME: &str = "2026-11-29T00:00:00Z";

    /// Directory tree with the fixed db layout.  The file contents are
    /// arbitrary: these tests exercise path and metadata validation, not
    /// cryptography.
    fn test_config() -> (TempDir, Config) {
        let temp = TempDir::new().expect("tempdir");
        let config = Config {
            ca_name: CA_NAME.to_string(),
            data_dir: temp.path().join("data"),
            runtime_dir: temp.path().join("run"),
        };
        fs::create_dir_all(config.issued_dir()).expect("create issued directory");
        (temp, config)
    }

    fn write_file(path: &Path, contents: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent directory");
        }
        fs::write(path, contents).expect("write file");
    }

    fn sample_record(serial: &str) -> CaRecord {
        CaRecord {
            serial: serial.to_string(),
            subject: format!("CN=Test {serial}"),
            not_before: FIXED_TIME.to_string(),
            not_after: FIXED_TIME.to_string(),
        }
    }

    fn sample_metadata(ca_name: &str, format_version: u32) -> CaMetadata {
        CaMetadata {
            format_version,
            ca_name: ca_name.to_string(),
            initialized_at: FIXED_TIME.to_string(),
            root: sample_record(&"11".repeat(16)),
            intermediate: sample_record(&"22".repeat(16)),
            issued: Vec::new(),
        }
    }

    fn sample_manifest(ca_name: &str, format_version: u32) -> IntegrityManifest {
        IntegrityManifest {
            format_version,
            ca_name: ca_name.to_string(),
            created_at: FIXED_TIME.to_string(),
            files: BTreeMap::new(),
        }
    }

    /// Create the static db files so `refresh_integrity` can hash them.
    fn write_static_db_files(config: &Config) {
        for name in [
            "root-ca.crt",
            "root-ca.key.enc",
            "intermediate-ca.crt",
            "intermediate-ca.key",
        ] {
            write_file(&config.db_dir().join(name), b"test material");
        }
        save_metadata(config, &sample_metadata(CA_NAME, FORMAT_VERSION)).expect("save metadata");
        save_revocations(
            config,
            &RevocationList {
                format_version: FORMAT_VERSION,
                revoked: Vec::new(),
            },
        )
        .expect("save revocations");
    }

    #[test]
    fn read_public_cert_accepts_root_intermediate_and_issued_paths() {
        let (_temp, config) = test_config();
        let allowed = [
            config.root_cert_path(),
            config.intermediate_cert_path(),
            issued_cert_path(&config, "aabbccdd"),
        ];
        for path in &allowed {
            write_file(path, b"certificate");
            assert_eq!(
                read_public_cert(&config, path).expect("allowed path"),
                b"certificate",
                "{} must be readable",
                path.display()
            );
        }
    }

    #[test]
    fn read_public_cert_rejects_paths_outside_the_allowed_set() {
        let (temp, config) = test_config();
        let rejected = [
            config.metadata_path(),
            config.revocations_path(),
            config.integrity_path(),
            config.root_key_path(),
            config.intermediate_key_path(),
            config.db_dir(),
            config.db_dir().join("issued-evil.crt"),
            temp.path().join("outside.crt"),
            Path::new("/etc/passwd").to_path_buf(),
            Path::new("relative.crt").to_path_buf(),
        ];
        for path in &rejected {
            let error = read_public_cert(&config, path)
                .expect_err("paths outside root/intermediate/issued must be rejected");
            assert!(
                error.to_string().contains("escapes the CA data directory"),
                "{} must be rejected with the escape error, got: {error}",
                path.display()
            );
        }
    }

    #[test]
    fn read_public_cert_rejects_parent_dir_traversal() {
        let (_temp, config) = test_config();
        // `Path::starts_with` matches components lexically, so these paths
        // still "start with" issued/ but resolve outside the allowed set.
        let rejected = [
            config.issued_dir().join("../metadata.json"),
            config.issued_dir().join("../root-ca.key.enc"),
            config.issued_dir().join("../../../../../etc/passwd"),
            config.issued_dir().join("sub/../../.."),
        ];
        for path in &rejected {
            let error = read_public_cert(&config, path)
                .expect_err("a path leaving the allowed set through `..` must be rejected");
            assert!(
                error.to_string().contains("escapes the CA data directory"),
                "{} must be rejected with the escape error, got: {error}",
                path.display()
            );
        }
    }

    #[test]
    fn load_metadata_rejects_unsupported_format_version() {
        let (_temp, config) = test_config();
        let metadata = sample_metadata(CA_NAME, FORMAT_VERSION + 1);
        save_metadata(&config, &metadata).expect("save metadata");

        let error = load_metadata(&config).expect_err("unknown format version is rejected");
        assert!(error
            .to_string()
            .contains("unsupported CA metadata format version"));
    }

    #[test]
    fn load_metadata_rejects_mismatched_ca_name() {
        let (_temp, config) = test_config();
        let metadata = sample_metadata("Some Other CA", FORMAT_VERSION);
        save_metadata(&config, &metadata).expect("save metadata");

        let error = load_metadata(&config).expect_err("a foreign CA name is rejected");
        assert!(error
            .to_string()
            .contains("CA metadata name does not match the configuration"));
    }

    #[test]
    fn load_metadata_accepts_matching_record() {
        let (_temp, config) = test_config();
        let metadata = sample_metadata(CA_NAME, FORMAT_VERSION);
        save_metadata(&config, &metadata).expect("save metadata");

        let loaded = load_metadata(&config).expect("matching metadata loads");
        assert_eq!(loaded.ca_name, CA_NAME);
        assert_eq!(loaded.format_version, FORMAT_VERSION);
    }

    #[test]
    fn load_integrity_rejects_unsupported_format_version() {
        let (_temp, config) = test_config();
        let manifest = sample_manifest(CA_NAME, FORMAT_VERSION + 1);
        save_integrity(&config, &manifest).expect("save manifest");

        let error = load_integrity(&config).expect_err("unknown format version is rejected");
        assert!(error
            .to_string()
            .contains("unsupported integrity manifest format version"));
    }

    #[test]
    fn load_integrity_rejects_mismatched_ca_name() {
        let (_temp, config) = test_config();
        let manifest = sample_manifest("Some Other CA", FORMAT_VERSION);
        save_integrity(&config, &manifest).expect("save manifest");

        let error = load_integrity(&config).expect_err("a foreign CA name is rejected");
        assert!(error
            .to_string()
            .contains("integrity manifest name does not match the configuration"));
    }

    #[test]
    fn check_integrity_rejects_manifest_field_mismatches() {
        // `check_integrity` delegates the field validation to `load_integrity`;
        // exercise it through the entry point used by verify and issue.
        for (ca_name, format_version, expected) in [
            (
                "Some Other CA",
                FORMAT_VERSION,
                "integrity manifest name does not match the configuration",
            ),
            (
                CA_NAME,
                FORMAT_VERSION + 1,
                "unsupported integrity manifest format version",
            ),
        ] {
            let (_temp, config) = test_config();
            let manifest = sample_manifest(ca_name, format_version);
            save_integrity(&config, &manifest).expect("save manifest");

            let error = check_integrity(&config).expect_err("mismatched manifest is rejected");
            assert!(
                error.to_string().contains(expected),
                "expected {expected:?}, got: {error}"
            );
        }
    }

    #[test]
    fn check_integrity_accepts_refreshed_manifest() {
        let (_temp, config) = test_config();
        write_static_db_files(&config);

        let manifest =
            refresh_integrity(&config, CA_NAME, FIXED_TIME).expect("refresh integrity manifest");
        assert_eq!(manifest.ca_name, CA_NAME);

        check_integrity(&config).expect("manifest with matching ca_name and format_version passes");
    }
}
