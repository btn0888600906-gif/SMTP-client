mod processor;
mod rate_limiter;

use std::time::Duration;

use common::{AppConfig, QueueStore};
use queue_store::SqliteQueueStore;
use smtp_client::SocketSmtpClient;
use tracing::{error, info};

use crate::processor::process_job;
use crate::rate_limiter::TokenBucketRateLimiter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,worker=debug,smtp_client=debug".into()),
        )
        .init();

    let config = AppConfig::from_env();
    info!(
        worker_id = %config.worker.worker_id,
        db = %config.database_url,
        rate_limit_rpm = config.worker.rate_limit_per_min,
        "Starting Distributed SMTP Worker Node"
    );

    let store = SqliteQueueStore::connect(&config.database_url).await?;
    let client = SocketSmtpClient::new();
    let rate_limiter = TokenBucketRateLimiter::new(config.worker.rate_limit_per_min);

    let mut reaper_tick = tokio::time::interval(Duration::from_secs(15));
    let poll_interval = config.worker.poll_interval;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!(worker_id = %config.worker.worker_id, "Received Ctrl+C, shutting down worker gracefully");
                break;
            }
            _ = reaper_tick.tick() => {
                match store.reap_expired_leases().await {
                    Ok(n) if n > 0 => info!(reclaimed = n, "Reaped expired worker leases"),
                    Ok(_) => {}
                    Err(e) => error!(error = %e, "Lease reaper failed"),
                }
            }
            _ = tokio::time::sleep(poll_interval) => {
                match store.claim_next_job(&config.worker.worker_id, config.worker.lease_duration).await {
                    Ok(Some(job)) => {
                        rate_limiter.acquire().await;
                        process_job(&store, &client, &config, &job).await;
                    }
                    Ok(None) => {}
                    Err(e) => error!(error = %e, "Failed to poll/claim job from queue"),
                }
            }
        }
    }

    Ok(())
}
