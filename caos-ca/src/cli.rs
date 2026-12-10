use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::config::DEFAULT_CONFIG_PATH;

#[derive(Debug, Parser)]
#[command(
    name = "caos-ca",
    version = crate::commands::version(),
    about = "CAOS air-gapped certificate authority management tool"
)]
pub struct Cli {
    /// Read-only CAOS configuration file.
    #[arg(
        long,
        global = true,
        value_name = "FILE",
        default_value = DEFAULT_CONFIG_PATH
    )]
    pub config: PathBuf,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create the root CA and intermediate CA.
    Init,

    /// Sign a certificate signing request with the intermediate CA.
    Sign {
        /// PEM certificate signing request to sign.
        #[arg(long, value_name = "FILE")]
        csr: PathBuf,

        /// Destination file for the signed PEM certificate; must not already exist.
        #[arg(long, value_name = "PATH")]
        out: PathBuf,
    },

    /// List issued certificates.
    List,

    /// Revoke a certificate by serial number.
    Revoke {
        /// Certificate serial number in hexadecimal.
        #[arg(long, value_name = "HEX")]
        serial: String,
    },

    /// Export an issued certificate.
    Export {
        /// Certificate serial number in hexadecimal.
        #[arg(value_name = "SERIAL")]
        serial: String,

        /// Destination file for the PEM certificate; must not already exist.
        #[arg(value_name = "PATH")]
        destination: PathBuf,
    },

    /// Verify the audit chain, CA files and system clock.
    Verify,
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::Parser;

    use super::{Cli, Command};

    #[test]
    fn parses_export_serial_and_path_positionals() {
        let cli = Cli::try_parse_from(["caos-ca", "export", "0xAB:CD", "/media/public/leaf.crt"])
            .expect("export arguments parse");

        match cli.command {
            Command::Export {
                serial,
                destination,
            } => {
                assert_eq!(serial, "0xAB:CD");
                assert_eq!(destination, PathBuf::from("/media/public/leaf.crt"));
            }
            other => panic!("expected export command, got {other:?}"),
        }
    }

    #[test]
    fn rejects_the_removed_issue_command() {
        assert!(Cli::try_parse_from(["caos-ca", "issue", "--cn", "leaf.example"]).is_err());
        assert!(Cli::try_parse_from([
            "caos-ca", "export", "abcd", "leaf.crt", "--key", "leaf.key"
        ])
        .is_err());
    }

    #[test]
    fn export_requires_both_positionals() {
        assert!(Cli::try_parse_from(["caos-ca", "export"]).is_err());
        assert!(Cli::try_parse_from(["caos-ca", "export", "abcd"]).is_err());
    }

    #[test]
    fn parses_sign_paths() {
        let cli = Cli::try_parse_from([
            "caos-ca",
            "sign",
            "--csr",
            "/media/public/requester.csr",
            "--out",
            "/media/public/requester.crt",
        ])
        .expect("sign arguments parse");

        match cli.command {
            Command::Sign { csr, out } => {
                assert_eq!(csr, PathBuf::from("/media/public/requester.csr"));
                assert_eq!(out, PathBuf::from("/media/public/requester.crt"));
            }
            other => panic!("expected sign command, got {other:?}"),
        }
    }

    #[test]
    fn sign_requires_both_paths() {
        assert!(Cli::try_parse_from(["caos-ca", "sign"]).is_err());
        assert!(Cli::try_parse_from(["caos-ca", "sign", "--csr", "requester.csr"]).is_err());
    }
}
