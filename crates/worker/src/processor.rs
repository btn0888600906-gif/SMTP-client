use chrono::Utc;
use common::{
    AppConfig, DeliveryAttempt, MailJob, QueueStore, SmtpClient, SmtpError,
};
use queue_store::compute_next_retry_delay;
use tracing::{error, info, warn};
use uuid::Uuid;

/// Executes a single claimed `MailJob` through `SmtpClient` and updates `QueueStore`
/// according to RFC 5321 error classification (Success / Retry with Backoff / Dead-Letter Queue).
pub async fn process_job<Q: QueueStore, C: SmtpClient>(
    store: &Q,
    client: &C,
    config: &AppConfig,
    job: &MailJob,
) {
    let started_at = Utc::now();
    let attempt_id = Uuid::new_v4().to_string();

    let mut smtp_cfg = config.smtp.clone();
    smtp_cfg.host = job.target_host.clone();
    smtp_cfg.port = job.target_port;
    smtp_cfg.tls_mode = job.tls_mode;

    let recipients: Vec<String> = job
        .recipients
        .iter()
        .map(|r| r.recipient_address.clone())
        .collect();

    info!(
        worker_id = %config.worker.worker_id,
        job_id = %job.job_id,
        attempt = job.attempt_count,
        target = %format!("{}:{}", smtp_cfg.host, smtp_cfg.port),
        tls_mode = %smtp_cfg.tls_mode.as_str(),
        "Starting SMTP delivery attempt"
    );

    match client
        .deliver(&smtp_cfg, &job.sender_address, &recipients, &job.raw_payload)
        .await
    {
        Ok(result) => {
            let attempt = DeliveryAttempt {
                attempt_id,
                job_id: job.job_id.clone(),
                attempt_number: job.attempt_count,
                worker_id: config.worker.worker_id.clone(),
                target_host: smtp_cfg.host,
                target_port: smtp_cfg.port,
                tls_mode: smtp_cfg.tls_mode.as_str().to_string(),
                outcome: "DELIVERED".to_string(),
                smtp_reply_code: Some(result.smtp_reply_code as i64),
                error_detail: None,
                started_at,
                finished_at: Utc::now(),
            };

            if let Err(e) = store
                .record_success(
                    &job.job_id,
                    &attempt,
                    &result.transcript,
                    &result.accepted_recipients,
                )
                .await
            {
                error!(job_id = %job.job_id, error = %e, "Failed to record delivery success");
            } else {
                info!(
                    job_id = %job.job_id,
                    reply_code = result.smtp_reply_code,
                    "Email delivered successfully"
                );
            }
        }
        Err((smtp_err, transcript)) => {
            let outcome = match &smtp_err {
                SmtpError::AmbiguousDelivery { .. } => "AMBIGUOUS_DELIVERY",
                e if e.is_retryable() => "TRANSIENT_ERROR",
                _ => "PERMANENT_ERROR",
            };

            let attempt = DeliveryAttempt {
                attempt_id,
                job_id: job.job_id.clone(),
                attempt_number: job.attempt_count,
                worker_id: config.worker.worker_id.clone(),
                target_host: smtp_cfg.host,
                target_port: smtp_cfg.port,
                tls_mode: smtp_cfg.tls_mode.as_str().to_string(),
                outcome: outcome.to_string(),
                smtp_reply_code: smtp_err.smtp_code().map(|c| c as i64),
                error_detail: Some(smtp_err.to_string()),
                started_at,
                finished_at: Utc::now(),
            };

            let can_retry = smtp_err.is_retryable() && job.attempt_count < job.max_attempts;

            if can_retry {
                let delay = compute_next_retry_delay(
                    job.attempt_count,
                    config.worker.backoff_base_secs,
                    config.worker.backoff_max_secs,
                    config.worker.backoff_jitter_secs,
                );
                let next_retry_at =
                    Utc::now() + chrono::Duration::from_std(delay).unwrap_or_default();

                warn!(
                    job_id = %job.job_id,
                    attempt = job.attempt_count,
                    next_retry_secs = delay.as_secs(),
                    error = %smtp_err,
                    "Transient failure -> scheduling retry with exponential backoff"
                );

                if let Err(e) = store
                    .record_retry(
                        &job.job_id,
                        &attempt,
                        &transcript,
                        next_retry_at,
                        &smtp_err.to_string(),
                    )
                    .await
                {
                    error!(job_id = %job.job_id, error = %e, "Failed to schedule retry");
                }
            } else {
                error!(
                    job_id = %job.job_id,
                    attempt = job.attempt_count,
                    max_attempts = job.max_attempts,
                    error = %smtp_err,
                    "Permanent failure or max retries exhausted -> moving job to Dead-Letter Queue"
                );

                if let Err(e) = store
                    .record_dead_letter(&job.job_id, &attempt, &transcript, &smtp_err.to_string())
                    .await
                {
                    error!(job_id = %job.job_id, error = %e, "Failed to move job to DLQ");
                }
            }
        }
    }
}
