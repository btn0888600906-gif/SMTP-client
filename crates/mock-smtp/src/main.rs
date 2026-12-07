use std::env;

use mock_smtp::{serve_mock_smtp, MockMode};
use tokio::net::TcpListener;
use tracing::info;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,mock_smtp=debug".into()),
        )
        .init();

    let bind_addr = env::var("MOCK_SMTP_BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:2525".into());
    let mode_str = env::var("MOCK_SMTP_MODE").unwrap_or_else(|_| "OK".into());
    let mode = MockMode::from_str_loose(&mode_str);

    let listener = TcpListener::bind(&bind_addr).await?;
    info!(%bind_addr, ?mode, "Mock Fault-Injection SMTP Server listening");
    serve_mock_smtp(listener, mode).await
}
