use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;

use time::OffsetDateTime;
use zeroize::Zeroizing;

use crate::ca;
use crate::cli::{Cli, Command};
use crate::clock::{ensure_reasonable_clock, format_timestamp, now_utc, parse_timestamp};
use crate::config::Config;
use crate::crypto::prompt_new_root_passphrase;
use crate::error::{Error, Result};
use crate::export::{export_certificate, CertificateStatus};
use crate::sign;
use crate::store::{self, KeySource, RuntimeLock};
use crate::util::normalize_serial;
use crate::verify;

pub fn run(cli: Cli) -> Result<()> {
    let config = Config::load(&cli.config)?;
    match cli.command {
        Command::Init => initialize(&config),
        Command::Issue { cn, sans } => issue(&config, &cn, &sans),
        Command::Sign { csr, out } => sign(&config, &csr, &out),
        Command::List => list(&config),
        Command::Revoke { serial } => revoke(&config, &serial),
        Command::Export {
            serial,
            destination,
            key,
        } => export(&config, &serial, &destination, key.as_deref()),
        Command::Verify => run_verify(&config),
    }
}

// Version identity reported by `caos-ca --version`.
//
// Format: `<Git Tag> Commit <7-hex commit> (<Build Time>)`, where the tag is
// omitted when `HEAD` is not tagged and the commit is omitted when the binary
// was built without Git metadata (for example from an exported source tree).
// The build time is always present and formatted as RFC 3339 in UTC.

/// The build identity, computed once and reused for every call.
pub fn version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION
        .get_or_init(|| render(git_tag(), git_commit(), &build_time()))
        .as_str()
}

/// Assemble the human-readable identity, skipping empty components.
fn render(tag: Option<&str>, commit: Option<&str>, build_time: &str) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(3);
    if let Some(tag) = tag.filter(|tag| !tag.is_empty()) {
        parts.push(tag.to_string());
    }
    if let Some(commit) = commit.filter(|commit| !commit.is_empty()) {
        parts.push(format!("Commit {commit}"));
    }
    parts.push(format!("({build_time})"));
    parts.join(" ")
}

/// The tag on `HEAD` recorded by `build.rs`, when there was one.
fn git_tag() -> Option<&'static str> {
    option_env!("CAOS_BUILD_GIT_TAG")
}

/// The short commit hash recorded by `build.rs`, when Git was available.
fn git_commit() -> Option<&'static str> {
    option_env!("CAOS_BUILD_GIT_COMMIT")
}

/// The compile-time timestamp as RFC 3339 UTC, falling back to the raw Unix
/// seconds if it cannot be parsed or formatted.
fn build_time() -> String {
    let raw = env!("CAOS_BUILD_UNIX_TIME");
    raw.parse::<i64>()
        .ok()
        .and_then(|seconds| OffsetDateTime::from_unix_timestamp(seconds).ok())
        .and_then(|moment| format_timestamp(moment).ok())
        .unwrap_or_else(|| raw.to_string())
}

fn initialize(config: &Config) -> Result<()> {
    let _lock = RuntimeLock::acquire(config, true)?;
    let now = now_utc()?;
    ensure_reasonable_clock(now)?;

    if store::state_exists(config) {
        return Err(Error::AlreadyInitialized(config.data_dir.clone()));
    }
    if !config.data_dir.is_dir() {
        return Err(Error::InvalidInput(format!(
            "CA data directory {} is not mounted or does not exist",
            config.data_dir.display()
        )));
    }

    let passphrase: Zeroizing<String> = prompt_new_root_passphrase()?;
    let outcome = ca::initialize(config, now, passphrase.as_str())?;

    println!("CA initialized.");
    println!("  root serial:          {}", outcome.root_serial);
    println!("  intermediate serial:  {}", outcome.intermediate_serial);
    println!("  root certificate:     {}", outcome.root_cert.display());
    println!(
        "  root private key:     {} (encrypted with the root passphrase)",
        outcome.root_key.display()
    );
    println!(
        "  intermediate cert:    {}",
        outcome.intermediate_cert.display()
    );
    println!(
        "  intermediate key:     {}",
        outcome.intermediate_key.display()
    );
    println!();
    println!("Keep the root passphrase and an offline copy of the encrypted root key separate.");
    Ok(())
}

fn issue(config: &Config, common_name: &str, sans: &[String]) -> Result<()> {
    let _lock = RuntimeLock::acquire(config, true)?;
    let now = now_utc()?;
    ensure_reasonable_clock(now)?;

    if !config.intermediate_key_path().is_file() {
        return Err(Error::NotInitialized(config.data_dir.clone()));
    }

    let outcome = ca::issue(config, now, common_name, sans)?;
    println!("Certificate issued.");
    println!("  serial:       {}", outcome.serial);
    println!("  expires:      {}", outcome.not_after);
    println!("  certificate:  {}", outcome.certificate.display());
    println!("  private key:  {}", outcome.private_key.display());
    Ok(())
}

fn sign(config: &Config, csr: &Path, destination: &Path) -> Result<()> {
    let _lock = RuntimeLock::acquire(config, true)?;
    let now = now_utc()?;
    ensure_reasonable_clock(now)?;

    if !config.intermediate_key_path().is_file() {
        return Err(Error::NotInitialized(config.data_dir.clone()));
    }

    let outcome = sign::sign_csr(config, now, csr, destination)?;
    println!("Certificate signed from a certificate signing request.");
    println!("  serial:       {}", outcome.serial);
    println!("  common name:  {}", outcome.common_name);
    if !outcome.san.is_empty() {
        println!("  san:          {}", outcome.san.join(", "));
    }
    println!("  expires:      {}", outcome.not_after);
    println!("  certificate:  {}", outcome.certificate.display());
    println!("  stored copy:  {}", outcome.stored_certificate.display());
    println!();
    println!("The private key stays with the requester; this CA holds no copy of it.");
    Ok(())
}

fn list(config: &Config) -> Result<()> {
    let _lock = RuntimeLock::acquire(config, false)?;
    store::require_initialized(config)?;
    let metadata = store::load_metadata(config)?;
    let revocations = store::load_revocations(config)?;
    let revoked: HashSet<&str> = revocations
        .revoked
        .iter()
        .map(|record| record.serial.as_str())
        .collect();
    let now = now_utc()?;

    println!(
        "{:<32} {:<40} {:<26} STATUS",
        "SERIAL", "COMMON NAME", "EXPIRES (UTC)"
    );
    for certificate in &metadata.issued {
        let expiry = parse_timestamp(&certificate.not_after)?;
        let status = if revoked.contains(certificate.serial.as_str()) {
            "revoked"
        } else if expiry <= now {
            "expired"
        } else {
            "active"
        };
        println!(
            "{:<32} {:<40} {:<26} {}",
            certificate.serial,
            truncate_display(&certificate.common_name, 40),
            certificate.not_after,
            status
        );
    }
    if metadata.issued.is_empty() {
        println!("(no certificates issued)");
    }
    Ok(())
}

fn revoke(config: &Config, serial: &str) -> Result<()> {
    let _lock = RuntimeLock::acquire(config, true)?;
    let now = now_utc()?;
    ensure_reasonable_clock(now)?;
    let serial = normalize_serial(serial)?;
    ca::revoke(config, now, &serial, "unspecified")?;
    println!("Certificate revoked.");
    println!("  serial:      {serial}");
    println!("  revoked at:  {}", format_timestamp(now)?);
    Ok(())
}

fn export(
    config: &Config,
    serial: &str,
    destination: &Path,
    key_destination: Option<&Path>,
) -> Result<()> {
    // Exporting a private key appends to the audit chain, so the exclusive lock
    // is required even though the CA database itself is not modified.
    let _lock = RuntimeLock::acquire(config, true)?;
    let now = now_utc()?;
    let outcome = export_certificate(config, serial, destination, key_destination, now)?;

    println!("Certificate exported.");
    println!("  serial:       {}", outcome.serial);
    println!("  status:       {}", outcome.status);
    println!("  expires:      {}", outcome.not_after);
    println!("  key source:   {}", outcome.key_source);
    println!("  certificate:  {}", outcome.certificate.display());
    match &outcome.private_key {
        Some(path) => println!("  private key:  {}", path.display()),
        None if outcome.key_source == KeySource::Csr => {
            println!("  private key:  none; the key belongs to the requester")
        }
        None => println!("  private key:  not exported"),
    }
    match outcome.status {
        CertificateStatus::Revoked => {
            let revoked_at = outcome.revoked_at.as_deref().unwrap_or("an unknown time");
            println!(
                "  warning:      revoked at {revoked_at}; the exported file is not proof of validity."
            );
        }
        CertificateStatus::Expired => {
            println!(
                "  warning:      expired at {}; do not treat the exported file as a currently valid credential.",
                outcome.not_after
            );
        }
        CertificateStatus::Active => {}
    }
    println!();
    if outcome.private_key.is_some() {
        println!("The exported private key is no longer protected by the CA database;");
        println!("treat the destination as secret material and remove it once deployed.");
    }
    println!("Use `caos-ca verify` and the revocation list to assess current validity.");
    Ok(())
}

fn run_verify(config: &Config) -> Result<()> {
    let _lock = RuntimeLock::acquire(config, false)?;
    let now: OffsetDateTime = now_utc()?;
    let report = verify::verify(config, now)?;
    println!("Verification successful.");
    println!("  system time:          {}", format_timestamp(now)?);
    println!("  root CA:              {}", report.root_subject);
    println!("  intermediate CA:      {}", report.intermediate_subject);
    println!("  issued certificates:  {}", report.issued_certificates);
    println!("  revoked certificates: {}", report.revoked_certificates);
    println!("  audit entries:        {}", report.audit_entries);
    println!(
        "  audit chain:          intact (audit file {})",
        config.audit_file().display()
    );
    Ok(())
}

fn truncate_display(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut result: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    result.push('…');
    result
}

#[cfg(test)]
mod tests {
    use super::render;

    #[test]
    fn renders_tag_commit_and_build_time() {
        assert_eq!(
            render(Some("v1.2.3"), Some("0a1b2c3"), "2026-11-03T08:37:00Z"),
            "v1.2.3 Commit 0a1b2c3 (2026-11-03T08:37:00Z)"
        );
    }

    #[test]
    fn omits_missing_tag() {
        assert_eq!(
            render(None, Some("0a1b2c3"), "2026-11-03T08:37:00Z"),
            "Commit 0a1b2c3 (2026-11-03T08:37:00Z)"
        );
    }

    #[test]
    fn omits_missing_git_metadata() {
        assert_eq!(
            render(None, None, "2026-11-03T08:37:00Z"),
            "(2026-11-03T08:37:00Z)"
        );
    }

    #[test]
    fn omits_empty_components() {
        assert_eq!(
            render(Some(""), Some(""), "2026-11-03T08:37:00Z"),
            "(2026-11-03T08:37:00Z)"
        );
    }
}
