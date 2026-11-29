//! A framework for Terraform providers in Rust, speaking Terraform's plugin protocol (v6) directly instead of going through
//! HashiCorp's Go SDK.
//!
//! # How a provider plugin works
//!
//! A provider is just an executable (`terraform-provider-<name>`) that Terraform starts as a child process:
//!
//! 1. **Launch.** Terraform execs the binary with a few environment variables:
//!    - `TF_PLUGIN_MAGIC_COOKIE`: proves we were started by Terraform, not by a human ([`server::handshake`]).
//!    - `PLUGIN_PROTOCOL_VERSIONS`: the protocol versions Terraform speaks; we must pick `6`.
//!    - `PLUGIN_CLIENT_CERT`: Terraform's throwaway client certificate for mutual TLS ([`server::tls`]).
//! 2. **Listen.** We bind a Unix socket and serve gRPC on it with mTLS. Only Unix-like systems are supported.
//! 3. **Handshake.** We print exactly one line to stdout, `1|6|unix|/tmp/plugin123|grpc|<base64 cert>`, and Terraform
//!    connects to the advertised address. From here on stdout belongs to Terraform; logs go to stderr.
//! 4. **Serve.** Terraform drives the provider through the `tfplugin6.Provider` gRPC service ([`server::service`]). Next to it we
//!    serve go-plugin's housekeeping services: health, `GRPCController` and `GRPCStdio` ([`plugin`]).
//! 5. **Shutdown.** Terraform calls `GRPCController.Shutdown` (or `StopProvider` to abort in-flight work).
//!    After the server drains, we await [`provider::Provider::on_shutdown`] if configuration succeeded.
//!
//! All Terraform values (config, state, plans) cross the wire as cty values encoded in msgpack, see [`value`].
//!
//! Setting `TF_DISABLE_PLUGIN_TLS=1` turns off mTLS on Terraform's side, which is handy while developing.

#[cfg(not(unix))]
compile_error!(
    "terracrab serves Terraform over a Unix socket, so it only supports Unix-like systems"
);

pub mod diagnostics;
pub mod plugin;
pub mod proto;
pub mod provider;
pub mod schema;
pub mod server;
pub mod value;

pub use server::serve;
pub use terracrab_derive::{TfResource, TfSchema};

// Lets `#[derive(TfSchema)]`, which refers to `::terracrab`, work inside this crate too.
extern crate self as terracrab;
