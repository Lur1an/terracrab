//! go-plugin's housekeeping services, served next to the provider on the same gRPC server.
//!
//! `GRPCBroker` is deliberately left out: it multiplexes extra connections between plugins, which Terraform providers
//! don't use.

use std::pin::Pin;
use std::task::{Context, Poll};

use tokio_stream::Stream;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};
use tonic::{Request, Response, Status, async_trait};

use crate::proto::plugin::grpc_controller_server::GrpcController;
use crate::proto::plugin::grpc_stdio_server::GrpcStdio;
use crate::proto::plugin::{Empty, StdioData};

/// Lets Terraform tell the plugin process to exit once it is done with it.
pub struct Controller {
    shutdown: CancellationToken,
}

impl Controller {
    pub fn new(shutdown: CancellationToken) -> Self {
        Self { shutdown }
    }
}

#[async_trait]
impl GrpcController for Controller {
    /// Terraform closes its connection right after this returns, which lets the graceful shutdown in `serve` finish.
    async fn shutdown(&self, _request: Request<Empty>) -> Result<Response<Empty>, Status> {
        tracing::debug!("shutdown requested by Terraform");
        self.shutdown.cancel();
        Ok(Response::new(Empty {}))
    }
}

/// Streams the plugin's stdout/stderr to Terraform, which prints it in its own logs.
///
/// We log to stderr directly (Terraform captures that anyway), so the stream never yields. It stays open until
/// shutdown though: an early end of stream would make Terraform stop listening, and an open stream would hold up the
/// graceful shutdown.
pub struct Stdio {
    shutdown: CancellationToken,
}

impl Stdio {
    pub fn new(shutdown: CancellationToken) -> Self {
        Self { shutdown }
    }
}

#[async_trait]
impl GrpcStdio for Stdio {
    type StreamStdioStream = UntilShutdown;

    async fn stream_stdio(
        &self,
        _request: Request<pbjson_types::Empty>,
    ) -> Result<Response<Self::StreamStdioStream>, Status> {
        Ok(Response::new(UntilShutdown(Box::pin(
            self.shutdown.clone().cancelled_owned(),
        ))))
    }
}

/// An empty stream that ends once its token is cancelled.
pub struct UntilShutdown(Pin<Box<WaitForCancellationFutureOwned>>);

impl Stream for UntilShutdown {
    type Item = Result<StdioData, Status>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.as_mut().poll(cx).map(|()| None)
    }
}
