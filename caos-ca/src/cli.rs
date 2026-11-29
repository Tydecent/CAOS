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

    /// Issue an end-entity certificate with the intermediate CA.
    Issue {
        /// Certificate common name.
        #[arg(long, value_name = "NAME")]
        cn: String,

        /// Subject alternative name; may be a DNS name or IP address. Repeatable.
        #[arg(long = "san", value_name = "DNS/IP")]
        sans: Vec<String>,
    },

    /// List issued certificates.
    List,

    /// Revoke a certificate by serial number.
    Revoke {
        /// Certificate serial number in hexadecimal.
        #[arg(long, value_name = "HEX")]
        serial: String,
    },

    /// Export the public PEM certificate for an issued serial number.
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
        let cli = Cli::try_parse_from(["caos-ca", "export", "0xAB:CD", "/media/certs/leaf.crt"])
            .expect("export arguments parse");

        match cli.command {
            Command::Export {
                serial,
                destination,
            } => {
                assert_eq!(serial, "0xAB:CD");
                assert_eq!(destination, PathBuf::from("/media/certs/leaf.crt"));
            }
            other => panic!("expected export command, got {other:?}"),
        }
    }

    #[test]
    fn export_requires_both_positionals() {
        assert!(Cli::try_parse_from(["caos-ca", "export"]).is_err());
        assert!(Cli::try_parse_from(["caos-ca", "export", "abcd"]).is_err());
    }
}
