use std::time::Duration;

use common::{SmtpReply, TransportError};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};
use tokio::time::timeout;

/// Parses a single SMTP reply line into `(code, is_multiline_continuation, text)`.
///
/// Format per RFC 5321 Section 4.2:
/// - `XYZ-text` -> continuation line (`is_continuation = true`)
/// - `XYZ text` or `XYZ` -> final line (`is_continuation = false`)
pub fn parse_reply_line(line: &str) -> Result<(u16, bool, String), TransportError> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.len() < 3 {
        return Err(TransportError::ProtocolError(format!(
            "SMTP reply line too short: '{trimmed}'"
        )));
    }

    let code_str = &trimmed[0..3];
    let code = code_str.parse::<u16>().map_err(|_| {
        TransportError::ProtocolError(format!("Invalid 3-digit SMTP reply code: '{trimmed}'"))
    })?;

    if trimmed.len() == 3 {
        return Ok((code, false, String::new()));
    }

    let sep = trimmed.as_bytes()[3] as char;
    match sep {
        '-' => Ok((code, true, trimmed[4..].to_string())),
        ' ' => Ok((code, false, trimmed[4..].to_string())),
        _ => Err(TransportError::ProtocolError(format!(
            "Unexpected separator '{sep}' after reply code in: '{trimmed}'"
        ))),
    }
}

/// Reads a complete single-line or multi-line SMTP reply from a buffered reader,
/// enforcing a per-command timeout per RFC 5321 §4.5.3.2.
pub async fn read_smtp_reply<R>(
    reader: &mut R,
    stage: &str,
    cmd_timeout: Duration,
) -> Result<(SmtpReply, Vec<String>), TransportError>
where
    R: AsyncBufRead + Unpin,
{
    let stage_name = stage.to_string();
    timeout(cmd_timeout, async move {
        let mut lines = Vec::new();
        let mut raw_lines = Vec::new();
        let mut expected_code: Option<u16> = None;

        loop {
            let mut buf = String::new();
            let bytes_read = reader.read_line(&mut buf).await?;
            if bytes_read == 0 {
                return Err(TransportError::ConnectionDropped {
                    stage: stage_name.clone(),
                });
            }

            let trimmed = buf.trim_end_matches(['\r', '\n']).to_string();
            raw_lines.push(trimmed.clone());

            let (code, is_continuation, text) = parse_reply_line(&buf)?;
            if let Some(prev_code) = expected_code {
                if code != prev_code {
                    return Err(TransportError::ProtocolError(format!(
                        "Mismatched multi-line reply code: expected {prev_code}, got {code}"
                    )));
                }
            } else {
                expected_code = Some(code);
            }

            lines.push(text);
            if !is_continuation {
                return Ok((SmtpReply { code, lines }, raw_lines));
            }
        }
    })
    .await
    .map_err(|_| TransportError::Timeout {
        stage: stage.to_string(),
        timeout_secs: cmd_timeout.as_secs(),
    })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn parses_multiline_ehlo_reply() {
        let (mut server, client) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            let _ = server
                .write_all(
                    b"250-smtp.gmail.com at your service\r\n250-SIZE 35882577\r\n250-STARTTLS\r\n250 SMTPUTF8\r\n",
                )
                .await;
        });

        let mut reader = BufReader::new(client);
        let (reply, raw) = read_smtp_reply(&mut reader, "EHLO", Duration::from_secs(2))
            .await
            .unwrap();

        assert_eq!(reply.code, 250);
        assert_eq!(reply.lines.len(), 4);
        assert_eq!(raw.len(), 4);
        assert_eq!(reply.lines[2], "STARTTLS");
        assert_eq!(reply.lines[3], "SMTPUTF8");
    }

    #[tokio::test]
    async fn enforces_per_command_timeout() {
        let (_server, client) = tokio::io::duplex(64);
        let mut reader = BufReader::new(client);
        let err = read_smtp_reply(&mut reader, "GREETING", Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(matches!(err, TransportError::Timeout { .. }));
    }
}
