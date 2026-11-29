//! go-plugin's startup handshake.
//!
//! See `ServeConfig`/`Serve` in go-plugin's `server.go` and the handshake parsing in `client.go` for the reference
//! implementation.

use std::fmt;
use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use tempfile::TempPath;
use tokio::net::UnixListener;

/// Environment variable Terraform sets so plugins refuse to run when launched by hand.
pub const MAGIC_COOKIE_KEY: &str = "TF_PLUGIN_MAGIC_COOKIE";
/// Expected value of [`MAGIC_COOKIE_KEY`]; shared by every Terraform provider.
pub const MAGIC_COOKIE_VALUE: &str =
    "d602bf8f470bc67ca7faa0386276bbdd4330efaf76d1a219cb4d6991ca9872b2";

/// Comma separated list of app protocol versions the client (Terraform) supports.
pub const PROTOCOL_VERSIONS_KEY: &str = "PLUGIN_PROTOCOL_VERSIONS";

/// Directory to create the Unix socket in, set by the client. Defaults to the system temp dir.
pub const UNIX_SOCKET_DIR_KEY: &str = "PLUGIN_UNIX_SOCKET_DIR";

/// go-plugin's own wire protocol version, always `1`.
pub const CORE_PROTOCOL_VERSION: u32 = 1;
/// The Terraform plugin protocol major version we implement (`tfplugin6`).
pub const PROTOCOL_VERSION: u32 = 6;

/// Fails unless [`MAGIC_COOKIE_KEY`] is set to [`MAGIC_COOKIE_VALUE`], i.e. unless Terraform started us.
///
/// This is not a security measure, just a friendlier message than a handshake line for people running the binary.
pub fn check_magic_cookie() -> eyre::Result<()> {
    if std::env::var(MAGIC_COOKIE_KEY).as_deref() == Ok(MAGIC_COOKIE_VALUE) {
        return Ok(());
    }
    eyre::bail!(
        "This binary is a plugin. These are not meant to be executed directly.\n\
         Please execute the program that consumes these plugins, which will\n\
         load any plugins automatically"
    )
}

/// Checks that Terraform offers [`PROTOCOL_VERSION`] in [`PROTOCOL_VERSIONS_KEY`].
///
/// Every Terraform version that speaks protocol 6 sets the variable, so a missing one means a client too old for us.
pub fn negotiate_protocol_version() -> eyre::Result<()> {
    let offered = std::env::var(PROTOCOL_VERSIONS_KEY).unwrap_or_default();
    let supported = offered
        .split(',')
        .any(|v| v.trim().parse() == Ok(PROTOCOL_VERSION));
    eyre::ensure!(
        supported,
        "Terraform offered plugin protocol versions [{offered}], this provider requires {PROTOCOL_VERSION}"
    );
    Ok(())
}

/// Binds the Unix socket Terraform will connect to.
///
/// Like go-plugin, the socket is a randomly named `plugin*` file in [`UNIX_SOCKET_DIR_KEY`] or the temp dir. The
/// returned [`TempPath`] removes the socket file when dropped, so keep it alive for as long as we serve.
pub fn bind() -> eyre::Result<(UnixListener, TempPath)> {
    let dir = std::env::var_os(UNIX_SOCKET_DIR_KEY)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);

    let socket = tempfile::Builder::new()
        .prefix("plugin")
        .make_in(&dir, |path| {
            let listener = std::os::unix::net::UnixListener::bind(path)?;
            listener.set_nonblocking(true)?;
            Ok(listener)
        })?;
    let (listener, path) = socket.into_parts();

    Ok((UnixListener::from_std(listener)?, path))
}

/// The single line printed to stdout that tells Terraform how to reach us:
///
/// ```text
/// CORE-PROTOCOL-VERSION | APP-PROTOCOL-VERSION | NETWORK-TYPE | NETWORK-ADDR | PROTOCOL | SERVER-CERT
/// 1|6|unix|/tmp/plugin123|grpc|MIIB...
/// ```
pub struct Handshake<'a> {
    pub address: &'a std::path::Path,
    /// DER encoded server certificate, sent as unpadded standard base64. `None` when Terraform disabled AutoMTLS.
    pub server_cert: Option<&'a [u8]>,
}

impl fmt::Display for Handshake<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{CORE_PROTOCOL_VERSION}|{PROTOCOL_VERSION}|unix|{}|grpc|",
            self.address.display()
        )?;
        if let Some(cert) = self.server_cert {
            f.write_str(&STANDARD_NO_PAD.encode(cert))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_line() {
        let address = std::path::Path::new("/tmp/plugin123");
        let without_tls = Handshake {
            address,
            server_cert: None,
        };
        assert_eq!(without_tls.to_string(), "1|6|unix|/tmp/plugin123|grpc|");

        let with_tls = Handshake {
            address,
            server_cert: Some(&[0xde, 0xad, 0xbe, 0xef]),
        };
        assert_eq!(with_tls.to_string(), "1|6|unix|/tmp/plugin123|grpc|3q2+7w");
    }
}
