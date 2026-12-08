use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use common::{
    redact_smtp_line, RedactionState, SmtpReply, SmtpTransport, TlsMode, TranscriptDirection,
    TranscriptEntry, TransportError,
};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

use crate::codec::read_smtp_reply;
use crate::dot_stuffing::dot_stuff_payload;

enum StreamState {
    Plain(BufReader<TcpStream>),
    Tls(BufReader<TlsStream<TcpStream>>),
    /// Temporary state during in-place STARTTLS upgrade.
    Upgrading,
}

/// Raw TCP + TLS Socket SMTP Transport (TV3).
/// Implements `STARTTLS` (Port 587, RFC 3207) and Implicit TLS (Port 465, RFC 8314)
/// directly on `tokio::net::TcpStream` + `tokio_rustls` without any high-level SMTP library.
pub struct TcpSmtpTransport {
    stream: StreamState,
    transcript: Vec<TranscriptEntry>,
    seq: i64,
    redaction_state: RedactionState,
}

impl TcpSmtpTransport {
    /// Opens a raw TCP connection to `host:port`, immediately performing a TLS handshake
    /// when `tls_mode == TlsMode::ImplicitTls` (Port 465).
    pub async fn connect(
        host: &str,
        port: u16,
        tls_mode: TlsMode,
        connect_timeout: Duration,
    ) -> Result<Self, TransportError> {
        let addr = format!("{host}:{port}");
        let tcp = timeout(connect_timeout, TcpStream::connect(&addr))
            .await
            .map_err(|_| TransportError::Timeout {
                stage: format!("TCP connect {addr}"),
                timeout_secs: connect_timeout.as_secs(),
            })?
            .map_err(|e| TransportError::ConnectFailed(format!("{addr}: {e}")))?;

        let mut transport = Self {
            stream: StreamState::Plain(BufReader::new(tcp)),
            transcript: Vec::new(),
            seq: 0,
            redaction_state: RedactionState::default(),
        };

        transport.record(
            TranscriptDirection::System,
            format!("TCP connected to {addr} (mode={})", tls_mode.as_str()),
        );

        if tls_mode == TlsMode::ImplicitTls {
            transport.upgrade_to_tls(host, connect_timeout).await?;
        }

        Ok(transport)
    }

    fn build_tls_connector() -> Result<TlsConnector, TransportError> {
        let mut root_store = RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| TransportError::TlsFailed(e.to_string()))?
            .with_root_certificates(root_store)
            .with_no_client_auth();

        Ok(TlsConnector::from(Arc::new(config)))
    }

    fn record(&mut self, direction: TranscriptDirection, content: String) {
        self.seq += 1;
        self.transcript.push(TranscriptEntry {
            sequence_no: self.seq,
            direction,
            content,
            timestamp: Utc::now(),
        });
    }
}

#[async_trait]
impl SmtpTransport for TcpSmtpTransport {
    async fn read_reply(
        &mut self,
        stage: &str,
        cmd_timeout: Duration,
    ) -> Result<SmtpReply, TransportError> {
        let (reply, raw_lines) = match &mut self.stream {
            StreamState::Plain(reader) => read_smtp_reply(reader, stage, cmd_timeout).await?,
            StreamState::Tls(reader) => read_smtp_reply(reader, stage, cmd_timeout).await?,
            StreamState::Upgrading => {
                return Err(TransportError::TlsFailed(
                    "Transport in invalid upgrading state".into(),
                ))
            }
        };

        for line in raw_lines {
            self.record(TranscriptDirection::Server, line);
        }

        Ok(reply)
    }

    async fn send_command(
        &mut self,
        command: &str,
        stage: &str,
        cmd_timeout: Duration,
    ) -> Result<(), TransportError> {
        let redacted = redact_smtp_line(command, &mut self.redaction_state);
        self.record(TranscriptDirection::Client, redacted);

        let wire = format!("{}\r\n", command.trim_end_matches(['\r', '\n']));
        let stage_name = stage.to_string();

        timeout(cmd_timeout, async {
            match &mut self.stream {
                StreamState::Plain(reader) => {
                    let inner = reader.get_mut();
                    inner.write_all(wire.as_bytes()).await?;
                    inner.flush().await
                }
                StreamState::Tls(reader) => {
                    let inner = reader.get_mut();
                    inner.write_all(wire.as_bytes()).await?;
                    inner.flush().await
                }
                StreamState::Upgrading => Err(std::io::Error::other("socket upgrading")),
            }
        })
        .await
        .map_err(|_| TransportError::Timeout {
            stage: stage_name,
            timeout_secs: cmd_timeout.as_secs(),
        })?
        .map_err(TransportError::Io)?;

        Ok(())
    }

    async fn send_data_payload(
        &mut self,
        raw_payload: &str,
        block_timeout: Duration,
    ) -> Result<(), TransportError> {
        let stuffed = dot_stuff_payload(raw_payload);
        self.record(
            TranscriptDirection::Client,
            format!(
                "[DATA payload: {} bytes after dot-stuffing, terminated with <CRLF>.<CRLF>]",
                stuffed.len()
            ),
        );

        // Stream in 16 KiB chunks with per-block timeout per RFC 5321 §4.5.3.2.5.
        for chunk in stuffed.chunks(16 * 1024) {
            timeout(block_timeout, async {
                match &mut self.stream {
                    StreamState::Plain(reader) => reader.get_mut().write_all(chunk).await,
                    StreamState::Tls(reader) => reader.get_mut().write_all(chunk).await,
                    StreamState::Upgrading => Err(std::io::Error::other("socket upgrading")),
                }
            })
            .await
            .map_err(|_| TransportError::Timeout {
                stage: "DATA block write".into(),
                timeout_secs: block_timeout.as_secs(),
            })?
            .map_err(TransportError::Io)?;
        }

        timeout(block_timeout, async {
            match &mut self.stream {
                StreamState::Plain(reader) => reader.get_mut().flush().await,
                StreamState::Tls(reader) => reader.get_mut().flush().await,
                StreamState::Upgrading => Err(std::io::Error::other("socket upgrading")),
            }
        })
        .await
        .map_err(|_| TransportError::Timeout {
            stage: "DATA flush".into(),
            timeout_secs: block_timeout.as_secs(),
        })?
        .map_err(TransportError::Io)?;

        Ok(())
    }

    async fn upgrade_to_tls(
        &mut self,
        server_name: &str,
        handshake_timeout: Duration,
    ) -> Result<(), TransportError> {
        let prev = std::mem::replace(&mut self.stream, StreamState::Upgrading);
        let tcp = match prev {
            StreamState::Plain(reader) => reader.into_inner(),
            StreamState::Tls(reader) => {
                self.stream = StreamState::Tls(reader);
                return Ok(());
            }
            StreamState::Upgrading => {
                return Err(TransportError::TlsFailed(
                    "Already upgrading socket to TLS".into(),
                ))
            }
        };

        let connector = Self::build_tls_connector()?;
        let dns_name = ServerName::try_from(server_name.to_string()).map_err(|e| {
            TransportError::TlsFailed(format!("Invalid TLS server name '{server_name}': {e}"))
        })?;

        let tls_stream = timeout(handshake_timeout, connector.connect(dns_name, tcp))
            .await
            .map_err(|_| TransportError::Timeout {
                stage: "TLS handshake".into(),
                timeout_secs: handshake_timeout.as_secs(),
            })?
            .map_err(|e| TransportError::TlsFailed(e.to_string()))?;

        self.stream = StreamState::Tls(BufReader::new(tls_stream));
        self.record(
            TranscriptDirection::System,
            format!("TLS handshake established with {server_name} (verified)"),
        );
        Ok(())
    }

    fn is_tls(&self) -> bool {
        matches!(self.stream, StreamState::Tls(_))
    }

    fn take_transcript(&mut self) -> Vec<TranscriptEntry> {
        std::mem::take(&mut self.transcript)
    }
}
