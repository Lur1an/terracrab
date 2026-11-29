//! Everything that runs the plugin process: go-plugin's startup handshake, AutoMTLS, and the gRPC service that
//! adapts Terraform's RPCs to the [`crate::provider`] traits. [`serve`] wires them together.

use std::sync::Arc;

use tokio_stream::wrappers::UnixListenerStream;
use tokio_util::sync::CancellationToken;
use tonic::transport::Server;
use tonic_health::ServingStatus;

use self::handshake::Handshake;
use self::service::ProviderService;
use self::tls::AutoMtls;
use crate::plugin::{Controller, Stdio};
use crate::proto::plugin::grpc_controller_server::GrpcControllerServer;
use crate::proto::plugin::grpc_stdio_server::GrpcStdioServer;
use crate::proto::tfplugin6::provider_server::ProviderServer;
use crate::provider::Provider;

pub mod handshake;
pub mod service;
pub mod tls;

/// Serves a Terraform plugin for `P`. Terraform's configuration constructs the provider.
pub async fn serve<P: Provider>() -> eyre::Result<()> {
    handshake::check_magic_cookie()?;
    handshake::negotiate_protocol_version()?;

    // A terminal interrupt reaches the entire foreground process group. Let Terraform
    // coordinate cancellation through StopProvider rather than terminating mid-RPC.
    let _interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;

    let tls = AutoMtls::from_env()?;
    // Removes the socket file once we're done serving.
    let (listener, socket_path) = handshake::bind()?;

    // go-plugin's `Client.Ping` checks the health service under the name "plugin".
    let (health_reporter, health) = tonic_health::server::health_reporter();
    health_reporter
        .set_service_status("plugin", ServingStatus::Serving)
        .await;

    let shutdown = CancellationToken::new();

    let mut server = Server::builder();
    if let Some(tls) = &tls {
        server = server.tls_config(tls.server_config())?;
    }
    // StopProvider cancels resource operations; controller shutdown also stops the server.
    let service = Arc::new(ProviderService::<P>::new(shutdown.child_token())?);
    let router = server
        .add_service(health)
        .add_service(ProviderServer::from_arc(service.clone()))
        .add_service(GrpcControllerServer::new(Controller::new(shutdown.clone())))
        .add_service(GrpcStdioServer::new(Stdio::new(shutdown.clone())));

    // Only print the handshake once everything is wired up: Terraform connects as soon as it reads this line.
    println!(
        "{}",
        Handshake {
            address: &socket_path,
            server_cert: tls.as_ref().map(AutoMtls::server_cert_der),
        }
    );

    let result = router
        .serve_with_incoming_shutdown(UnixListenerStream::new(listener), shutdown.cancelled())
        .await;
    service.on_shutdown().await;
    result?;

    socket_path.close()?;
    Ok(())
}
