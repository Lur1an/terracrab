//! Entry point for the AppHost Terraform provider.

mod provider;
use provider::AppHost;

#[tokio::main]
async fn main() -> eyre::Result<()> {
    // stdout is reserved for the plugin handshake.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    terracrab::serve::<AppHost>().await
}
