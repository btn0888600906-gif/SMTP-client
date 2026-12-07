# Team Task Assignment (7 Members — 100% Rust + Web UI)

> [!NOTE]
> This project is structured as a **Rust Cargo Workspace** split into isolated crates. Each team member exclusively owns **one dedicated crate directory**, communicating across boundaries via shared `trait` interfaces and data models in `crates/common`. This allows all 7 members to develop, test (`cargo test -p <crate>`), and commit in parallel with **zero merge conflicts**.

---

## 1. Unified Technology Stack (100% Rust)

| Layer | Rust Crates | Notes |
| :--- | :--- | :--- |
| **Async Runtime & Raw Sockets** | `tokio` (`TcpStream`, `TcpListener`, `time::timeout`) | Custom SMTP over raw sockets — **no `lettre`** |
| **TLS / STARTTLS** | `tokio-rustls`, `rustls` (`ring`), `webpki-roots` | Pure Rust TLS; no OpenSSL installation required on Windows |
| **Persistent Queue & State** | `sqlx` (SQLite in WAL mode) | Supports concurrent multi-process workers locally |
| **Web Server & Web UI** | `axum` + `askama` (compile-time Rust HTML templates) | 100% Rust binary; no Node.js / npm required |
| **Shared Utilities** | `serde`, `serde_json`, `uuid`, `chrono`, `base64`, `thiserror`, `tracing`, `dotenvy`, `rand` | Serialization, encoding, structured logging |

---

## 2. Crate Ownership & Dependency Graph

```mermaid
flowchart LR
    M1["M1: crates/common - Models, Traits, Config"]
    M2["M2: crates/composer - RFC 5322 & MIME"]
    M3["M3: crates/smtp-transport - TCP/TLS Socket & Codec"]
    M4["M4: crates/smtp-client - SMTP FSM & Auth"]
    M5["M5: crates/queue-store - SQLite Queue, Lease, Retry"]
    M6["M6: crates/worker & mock-smtp - Worker Node & Mock"]
    M7["M7: crates/web-server - Axum API & Web UI"]

    M1 --> M2
    M1 --> M3
    M1 --> M4
    M1 --> M5
    M1 --> M6
    M1 --> M7

    M3 -.->|"via trait"| M4
    M4 -.->|"uses"| M6
    M5 -.->|"uses"| M6
    M2 -.->|"uses"| M7
    M5 -.->|"uses"| M7
```

> [!TIP]
> **Parallel Development from Day 1:** Once **Member 1** pushes the root `Cargo.toml` and `crates/common` interfaces, **all 6 remaining members** can implement and unit-test their crates completely independently using traits and mocks without blocking each other.

---

## 3. Detailed 7-Member Assignment

### Member 1 — Core Contracts, Config & Security Redactor (Tech Lead / Integrator)
- **Owned Path:** `crates/common/` (plus root `Cargo.toml`, `.cargo/config.toml`, `.env.example`, `README.md`)
- **Files:**
  - `crates/common/src/lib.rs`
  - `crates/common/src/models.rs` — `MailJob`, `Recipient`, `Attachment`, `JobStatus`, `DeliveryAttempt`, `TranscriptEntry`, `TlsMode`, `AuthMethod`
  - `crates/common/src/traits.rs` — Shared interfaces: `SmtpTransport`, `SmtpClient`, `MessageComposer`, `QueueStore`
  - `crates/common/src/config.rs` — `.env` loader (Gmail host, port 587/465, auth, per-command timeouts, worker backoff params)
  - `crates/common/src/redactor.rs` — Automatic credential masking for `AUTH PLAIN`, `AUTH LOGIN`, and `AUTH XOAUTH2` wire transcripts
  - `crates/common/src/error.rs` — Standardized error hierarchy (`ComposerError`, `TransportError`, `SmtpError`, `QueueError`)
- **Independent Test Command:** `cargo test -p common`

---

### Member 2 — RFC 5322 & MIME Message Composer
- **Owned Path:** `crates/composer/`
- **Files:**
  - `crates/composer/src/lib.rs`
  - `crates/composer/src/validator.rs` — Email syntax validation, RFC 5321 §4.5.3.1 octet limits (`local-part <= 64`, `domain <= 255`, `path <= 256`), CRLF Header Injection prevention, attachment size checks
  - `crates/composer/src/encoder.rs` — RFC 2047 UTF-8 header encoding (`=?UTF-8?B?...?=`) and 76-character Base64 line wrapping (ensuring every SMTP text line stays `< 1000` octets)
  - `crates/composer/src/mime.rs` — RFC 5322 + MIME builder (`text/plain`, `text/html`, `multipart/alternative`, `multipart/mixed` with attachments), `Date` & `Message-ID` generation, and **omitting `Bcc` from headers** (RFC 5321 §7.2)
- **Independent Test Command:** `cargo test -p composer`

---

### Member 3 — Raw Socket Transport, TLS & Wire Codec
- **Owned Path:** `crates/smtp-transport/`
- **Files:**
  - `crates/smtp-transport/src/lib.rs`
  - `crates/smtp-transport/src/socket.rs` — Raw `tokio::net::TcpStream`, immediate TLS for **Port 465 (Implicit TLS)**, and in-place `upgrade_to_tls()` for **Port 587 (`STARTTLS`)** using `tokio-rustls` + `webpki-roots`
  - `crates/smtp-transport/src/codec.rs` — Buffered `<CRLF>` line reader, **Multi-line Reply Parser** (`250-...` terminated by `250 ...`), and **Per-Command Timeout** via `tokio::time::timeout`
  - `crates/smtp-transport/src/dot_stuffing.rs` — RFC 5321 §4.5.2 dot-stuffing streamer (normalizes `<CRLF>`, prepends `.` to lines starting with `.`, terminates with `\r\n.\r\n`)
- **Independent Test Command:** `cargo test -p smtp-transport`

---

### Member 4 — SMTP Protocol Engine, Auth & Finite State Machine (RFC 5321 Core)
- **Owned Path:** `crates/smtp-client/`
- **Files:**
  - `crates/smtp-client/src/lib.rs`
  - `crates/smtp-client/src/state_machine.rs` — RFC 5321 session FSM (`Disconnected`, `Connected`, `EhloDone`, `TlsActive`, `Authenticated`, `MailFrom`, `RcptTo`, `DataStreaming`, `TxComplete`, `Closed`)
  - `crates/smtp-client/src/ehlo.rs` — `EHLO` (with `HELO` fallback), capability parsing (`STARTTLS`, `SIZE`, `8BITMIME`, `AUTH`, `PIPELINING`), discarding pre-TLS capabilities and re-issuing `EHLO` post-`STARTTLS` (RFC 3207 §4.2)
  - `crates/smtp-client/src/auth.rs` — RFC 4954 authentication: `AUTH PLAIN`, `AUTH LOGIN` (`334` challenge-response), and `AUTH XOAUTH2`
  - `crates/smtp-client/src/session.rs` — Full transaction driver (`MAIL FROM` -> multiple `RCPT TO` -> `DATA` -> `QUIT`/`RSET`), `2yz`/`4yz`/`5yz` classification, treating TCP drops as `451` (RFC 5321 §3.8), and `AMBIGUOUS_DELIVERY` detection post-`<CRLF>.<CRLF>`
- **Independent Test Command:** `cargo test -p smtp-client`

---

### Member 5 — Persistent Queue, State Store & Retry/DLQ Engine
- **Owned Path:** `crates/queue-store/`
- **Files:**
  - `crates/queue-store/migrations/001_init.sql` — 4-table SQLite WAL schema (`mail_jobs`, `job_recipients`, `delivery_attempts`, `smtp_transcripts`)
  - `crates/queue-store/src/lib.rs`
  - `crates/queue-store/src/store.rs` — `QueueStore` implementation: `enqueue`, **Atomic Claim with Lease**, `record_success`, `record_retry`, `record_dead_letter`, `manual_retry`
  - `crates/queue-store/src/backoff.rs` — **Exponential Backoff + Jitter** calculation and **Lease Reaper** for crashed workers
  - `crates/queue-store/src/queries.rs` — Queries for job listing, attempt history, redacted transcripts, and dashboard metrics
- **Independent Test Command:** `cargo test -p queue-store`

---

### Member 6 — Distributed Worker Node, Rate Limiter & Mock SMTP Server
- **Owned Path:** `crates/worker/` and `crates/mock-smtp/`
- **Files:**
  - `crates/worker/src/main.rs` — Standalone Worker binary (`cargo run -p worker`), supports running N concurrent instances via `WORKER_ID`, periodic lease reaper, and graceful `Ctrl+C` shutdown
  - `crates/worker/src/rate_limiter.rs` — **Token-Bucket Rate Limiter** to respect Gmail sending limits
  - `crates/worker/src/processor.rs` — Executes claimed jobs via `SmtpClient`, classifies outcomes (`DELIVERED` / `RETRY_SCHEDULED` / `DEAD_LETTER`), and saves transcripts
  - `crates/mock-smtp/src/lib.rs` & `main.rs` — **Fault-Injecting Mock SMTP Server** over raw `TcpListener` supporting `OK`, `FAIL_421`, `FAIL_451`, `FAIL_550`, and `DROP_MID_DATA` plus an E2E raw-socket delivery test
- **Independent Test Command:** `cargo test -p worker` and `cargo test -p mock-smtp`

---

### Member 7 — REST API Server & 100% Rust Web UI Dashboard
- **Owned Path:** `crates/web-server/`
- **Files:**
  - `crates/web-server/src/main.rs` & `lib.rs` — Axum HTTP server (`http://127.0.0.1:8080`) with 25 MiB multipart body limit
  - `crates/web-server/src/routes/api.rs` — REST endpoints (`POST /api/emails`, `POST /api/emails/form`, `GET /api/jobs`, `GET /api/jobs/:id`, `GET /api/jobs/:id/transcript`, `POST /api/jobs/:id/retry`, `GET /api/metrics`)
  - `crates/web-server/src/routes/pages.rs` — Askama HTML page handlers
  - `crates/web-server/templates/` & `static/style.css` — Dashboard UI (Compose form with file attachments & Gmail/Mock presets, live Queue Metrics, DLQ Retry button, and **SMTP Protocol Inspector** for `C:` / `S:` socket frames)
- **Independent Test Command:** `cargo test -p web-server`

---

## 4. Conflict-Free Git Workflow

1. **Create a feature branch from `origin/main`:**
   ```bash
   git fetch origin
   git checkout -b feat/mX-<crate-name> origin/main
   ```
2. **Edit only your owned crate directory (`crates/<your-crate>/`)** and verify tests pass:
   ```bash
   cargo test -p <your-crate>
   ```
3. **Stage, commit, and push only your crate:**
   ```bash
   git add crates/<your-crate>
   git commit -m "feat(<your-crate>): implement ..."
   git push -u origin feat/mX-<crate-name>
   ```
4. **Open a Pull Request into `main`:** Because no two members modify overlapping files, every PR merges cleanly with **zero conflicts**.
