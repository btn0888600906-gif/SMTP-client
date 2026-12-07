# System Architecture: Distributed Socket-Based SMTP Client

> [!NOTE]
> This document details the **System Architecture** for the **Distributed Socket-Based SMTP Client** (see [PROPOSAL.md](./PROPOSAL.md) and [RFC 5321](https://datatracker.ietf.org/doc/html/rfc5321)). The entire SMTP protocol stack is implemented **100% in Rust** directly over raw **TCP/TLS sockets**, integrated with a **Store-and-Forward distributed queue** and a **Rust Web UI**.

---

## 1. Architecture Drivers & Constraints

### 1.1. Hard Constraints
1. **Socket-Level Protocol Implementation:** No high-level SMTP libraries (`lettre`, `smtplib`, `javax.mail`, `nodemailer`). All command framing, multi-line reply parsing, `STARTTLS` upgrades, and `AUTH` exchanges run directly on `tokio::net::TcpStream` and `tokio-rustls`.
2. **RFC 5321 Compliance:** Strict adherence to Envelope vs. Content separation, Dot-Stuffing transparency (RFC 5321 §4.5.2), size minimums (§4.5.3.1), Per-Command Timeouts (§4.5.3.2), and reply severity semantics `2yz`/`3yz`/`4yz`/`5yz` (§4.2.1).
3. **Real-World Gmail Compatibility (`smtp.gmail.com`):** Full support for Port `587` (`STARTTLS`, RFC 3207) and Port `465` (Implicit TLS, RFC 8314), plus `AUTH PLAIN`, `AUTH LOGIN`, and `AUTH XOAUTH2` (RFC 4954).

### 1.2. Distributed Systems Quality Attributes
- **Reliability & Durability:** Accepted emails (`202 Accepted`) are persisted in SQLite WAL before returning to the caller.
- **Fault Tolerance:** Transient failures (`4xx`, TCP resets, timeouts) trigger **Exponential Backoff + Jitter** retries; permanent failures (`5xx`) route directly to the **Dead-Letter Queue (DLQ)**.
- **Horizontal Scalability:** Multiple stateless **Worker Node** processes (`cargo run -p worker`) consume concurrently from the shared queue using the *Competing Consumers* pattern.
- **Observability & Security:** Every attempt records a redacted `C:` / `S:` socket wire transcript linked to its `job_id`.

---

## 2. System & Deployment Topology

The system follows an **Event-Driven Store-and-Forward** architecture organized into 4 decoupled planes:

```mermaid
flowchart TD
    subgraph ClientLayer["1. Client Interfaces"]
        WebUI["100% Rust Web Dashboard (Askama)"]
        RestClient["REST API Clients (JSON)"]
    end

    subgraph ControlPlane["2. Control & Submission Plane"]
        Gateway["Axum Submission API (crates/web-server)"]
        Validator["RFC 5321/5322 Validator (crates/composer)"]
        MimeBuilder["MIME & Base64 Composer (crates/composer)"]
    end

    subgraph DataLayer["3. Persistent Queue & State Layer (crates/queue-store)"]
        Queue[("SQLite WAL Job Queue")]
        DelayScheduler["Delayed Retry Scheduler"]
        DLQ[("Dead-Letter Queue")]
        StateDB[("Attempts & Redacted Transcript Store")]
    end

    subgraph WorkerPlane["4. Distributed Worker Pool (crates/worker)"]
        W1["SMTP Worker Node #1"]
        W2["SMTP Worker Node #2"]
        WN["SMTP Worker Node #N"]
        RateLimiter["Token-Bucket Rate Limiter"]
    end

    subgraph ExternalTargets["5. Target Mail Servers"]
        Gmail["Gmail MSA (smtp.gmail.com:587 / 465)"]
        MockSMTP["Local Fault-Injection Mock SMTP (crates/mock-smtp)"]
    end

    WebUI -->|"HTTP Multipart / Form"| Gateway
    RestClient -->|"HTTP JSON"| Gateway
    Gateway --> Validator
    Validator --> MimeBuilder
    MimeBuilder -->|"1. Persist Job (QUEUED)"| StateDB
    MimeBuilder -->|"2. Enqueue job_id"| Queue

    Queue -->|"3. Atomic Claim with Lease"| W1
    Queue -->|"3. Atomic Claim with Lease"| W2
    Queue -->|"3. Atomic Claim with Lease"| WN

    W1 --> RateLimiter
    W2 --> RateLimiter
    WN --> RateLimiter

    RateLimiter -->|"Raw TCP / TLS Socket"| Gmail
    RateLimiter -.->|"Fault-Injection Mode"| MockSMTP

    W1 -->|"Update Status & Transcript"| StateDB
    W1 -->|"4xx / Network Drop"| DelayScheduler
    DelayScheduler -->|"Backoff Elapsed"| Queue
    W1 -->|"5xx / Max Retries"| DLQ
```

---

## 3. Component Architecture

### 3.1. Submission Gateway & Validator (`crates/web-server`, `crates/composer`)
- Accepts JSON (`POST /api/emails`) and multipart uploads up to 25 MiB (`POST /api/emails/form`).
- **Validation Rules (RFC 5321 §4.5.3.1 & Security):**
  - Enforces `local-part <= 64` octets, `domain <= 255` octets, total `<path> <= 256` octets.
  - Rejects bare `\r` or `\n` in addresses, subjects, and attachment metadata to prevent **CRLF Header Injection**.
  - Enforces attachment size limits to stay within Gmail's ~25 MB message cap.

### 3.2. RFC 5322 & MIME Message Composer (`crates/composer`)
- **Envelope vs. Header Privacy (`Bcc` — RFC 5321 §7.2):** Includes `To`, `Cc`, and `Bcc` in `ComposedEmail.recipients` (for SMTP `RCPT TO`) while omitting `Bcc` from RFC 5322 headers.
- **Internationalization & Line Limits:** Encodes non-ASCII UTF-8 headers using **RFC 2047** (`=?UTF-8?B?...?=`) and wraps Base64 MIME bodies at **76 characters** per `<CRLF>` line (well below RFC 5321's 1000-octet text line limit).
- **Idempotency Metadata:** Generates RFC 2822 `Date` and globally unique `Message-ID: <uuid@domain>`.

### 3.3. Socket-Based SMTP Client Engine (`crates/smtp-transport`, `crates/smtp-client`)
Organized into **4 clean sub-layers** completely decoupled from queue/storage logic:

```mermaid
flowchart TB
    subgraph SmtpClientEngine["Socket-Based SMTP Client Engine"]
        direction TB
        L4["4. SmtpSessionCoordinator (RFC 5321 FSM & Error Classifier)"]
        L3["3. Auth & Capability Negotiator (EHLO parser, PLAIN / LOGIN / XOAUTH2)"]
        L2["2. Wire Codec & Streamer (CRLF Framing, Multi-line Reply Parser, Dot-Stuffing)"]
        L1["1. Transport Socket Adapter (tokio TcpStream, Per-Command Timeout, tokio-rustls)"]
    end

    L4 --> L3
    L3 --> L2
    L2 --> L1
```

#### Sub-layer Responsibilities
1. **`TcpSmtpTransport` (`crates/smtp-transport/src/socket.rs`):**
   - Connects via `tokio::net::TcpStream` with `connect_timeout`.
   - **Port 465 (`ImplicitTls`):** Wraps the TCP socket immediately with `tokio-rustls` (`ring` + `webpki-roots`, strict CA & hostname verification) before reading `220`.
   - **Port 587 (`StartTls`):** Connects in plaintext and performs an in-place `upgrade_to_tls()` after receiving `220 Ready to start TLS`.
2. **`WireCodec` & `DotStuffing` (`codec.rs`, `dot_stuffing.rs`):**
   - Buffered `<CRLF>` reader that parses single-line (`250 OK`) and multi-line (`250-...` until `250 ...`) replies with `tokio::time::timeout`.
   - Normalizes line endings to `\r\n`, prepends an extra `.` to any line starting with `.` (RFC 5321 §4.5.2), and appends `<CRLF>.<CRLF>`.
3. **`Ehlo` & `Auth` (`crates/smtp-client/src/ehlo.rs`, `auth.rs`):**
   - Negotiates ESMTP capabilities via `EHLO` (with `HELO` fallback on `500`/`502`), discards pre-TLS capabilities after `STARTTLS` (RFC 3207 §4.2), and re-issues `EHLO`.
   - Supports `AUTH PLAIN`, two-step challenge-response `AUTH LOGIN` (`334`), and `AUTH XOAUTH2` (RFC 4954).
4. **`SmtpSessionCoordinator` (`state_machine.rs`, `session.rs`):**
   - Enforces valid state transitions (`Disconnected` -> `Connected` -> `EhloDone` -> `TlsActive` -> `Authenticated` -> `MailFrom` -> `RcptTo` -> `DataStreaming` -> `TxComplete` -> `Closed`).

#### Per-Command Timeout Matrix (RFC 5321 §4.5.3.2)

| SMTP Stage | RFC 5321 Minimum | Default Configurable Profile | Purpose |
| :--- | :--- | :--- | :--- |
| **Initial `220` Greeting** | 5 min | 30s (prod: 300s) | Separate TCP connect failure from slow server greeting |
| **`EHLO` / `STARTTLS` / `AUTH`** | 5 min | 30s | Prevent indefinite hangs during TLS/auth handshakes |
| **`MAIL FROM` & `RCPT TO`** | 5 min | 60s (prod: 300s) | Allow per-recipient server policy/alias checks |
| **`DATA` Initiation (`354`)** | 2 min | 30s (prod: 120s) | Wait for server ready-for-data signal |
| **Data Block (per 16 KiB chunk)** | 3 min | 60s (prod: 180s) | Scale total transfer timeout proportionally to message size |
| **`DATA` Termination (`250 OK`)** | 10 min | 120s (prod: 600s) | Avoid spurious timeouts after `<CRLF>.<CRLF>` causing duplicates |

#### Reply & Error Classification Matrix

| Server Reply / Socket Event | Classification | Worker Action |
| :--- | :--- | :--- |
| `250 OK` after `<CRLF>.<CRLF>` | `DELIVERED` | Mark job `DELIVERED`, persist transcript & recipient statuses |
| `251 User not local; will forward` | Accepted | Continue transaction normally |
| `421`, `450`, `451`, `452` | `TRANSIENT_ERROR` | Send `RSET`/`QUIT` if open; schedule retry with Exponential Backoff + Jitter |
| Unexpected TCP drop / reset | Implicit `451` (RFC 5321 §3.8) | Treat as `TRANSIENT_ERROR`; schedule retry |
| Timeout/drop **after** `<CRLF>.<CRLF>` | `AMBIGUOUS_DELIVERY` (RFC 5321 §6.1) | Record warning outcome; retry according to policy |
| `500`, `501`, `503`, `535`, `550`, `552` (size), `553`, `554` | `PERMANENT_ERROR` | Do not retry; route directly to **Dead-Letter Queue (DLQ)** |

---

### 3.4. Distributed Queue, Lease & Backoff Engine (`crates/queue-store`, `crates/worker`)

#### Atomic Claim with Lease (Visibility Timeout)
1. A worker selects the oldest eligible job (`status IN ('QUEUED', 'RETRY_SCHEDULED') AND (next_retry_at IS NULL OR next_retry_at <= NOW())`) inside a SQLite WAL transaction.
2. It atomically transitions the job to `CLAIMED`, sets `locked_by = worker_id`, `lease_expires_at = NOW() + LEASE_SECS`, and increments `attempt_count`.
3. If a worker crashes mid-delivery, the periodic **Lease Reaper** detects `lease_expires_at < NOW()` and returns the job to `RETRY_SCHEDULED` (or `DEAD_LETTER` if `attempt_count >= max_attempts`).

#### Exponential Backoff with Uniform Jitter
To avoid synchronized retry storms (*Thundering Herd* against `smtp.gmail.com`), the wait delay for attempt $k \ge 1$ is:

$$T_{\text{delay}}(k) = \min\left(T_{\max},\; T_{\text{base}} \cdot 2^{k-1}\right) + \text{Uniform}(0, J_{\max})$$

---

## 4. Data Model & Distributed Sequence

### 4.1. Entity-Relationship Schema (SQLite WAL)

```mermaid
erDiagram
    MAIL_JOBS ||--o{ JOB_RECIPIENTS : "has"
    MAIL_JOBS ||--o{ DELIVERY_ATTEMPTS : "executes"
    DELIVERY_ATTEMPTS ||--o{ SMTP_TRANSCRIPTS : "records"

    MAIL_JOBS {
        string job_id PK
        string message_id UK
        string sender_address
        string subject
        string raw_payload
        string target_host
        int target_port
        string tls_mode
        string status
        int attempt_count
        int max_attempts
        string locked_by
        datetime lease_expires_at
        datetime next_retry_at
        string last_error
        datetime created_at
        datetime updated_at
    }

    JOB_RECIPIENTS {
        int id PK
        string job_id FK
        string recipient_address
        string recipient_type
        string delivery_status
        int last_smtp_code
        string last_smtp_message
    }

    DELIVERY_ATTEMPTS {
        string attempt_id PK
        string job_id FK
        int attempt_number
        string worker_id
        string target_host
        int target_port
        string tls_mode
        string outcome
        int smtp_reply_code
        string error_detail
        datetime started_at
        datetime finished_at
    }

    SMTP_TRANSCRIPTS {
        int id PK
        string attempt_id FK
        int sequence_no
        string direction
        string content_redacted
        datetime timestamp
    }
```

### 4.2. End-to-End Distributed Recovery Sequence

```mermaid
sequenceDiagram
    autonumber
    participant C as Web UI / API Client
    participant API as Submission API (web-server)
    participant Q as SQLite WAL Queue
    participant W1 as Worker #1
    participant W2 as Worker #2
    participant S as Gmail / Mock SMTP

    C->>API: POST /api/emails (To, Subject, Body, Attachments)
    API->>API: Validate RFC 5321/5322 & Build MIME
    API->>Q: Persist Job (QUEUED)
    API-->>C: 202 Accepted (job_id)

    W1->>Q: Atomic Claim Job (Acquire Lease)
    Q-->>W1: Job (attempt=1, lease=120s)
    W1->>S: TCP + STARTTLS + AUTH + MAIL/RCPT/DATA
    S-->>W1: 421 Service temporarily unavailable (or TCP drop)
    W1->>Q: Record Attempt (TRANSIENT_ERROR), Schedule Retry (Backoff)

    Note over Q,W2: Backoff timer expires -> Job becomes eligible again

    W2->>Q: Atomic Claim Job (Acquire Lease)
    Q-->>W2: Job (attempt=2)
    W2->>S: TCP + STARTTLS + AUTH + MAIL/RCPT/DATA
    S-->>W2: 250 2.0.0 OK
    W2->>Q: Mark DELIVERED + Save Redacted C:/S: Transcript
```

---

## 5. Security & Observability

- **Strict TLS Verification:** Uses `rustls` with Mozilla's `webpki-roots` CA store and strict server hostname verification (TLS 1.2/1.3) to prevent MITM attacks.
- **Credential Isolation:** Secrets (`SMTP_PASSWORD`, `SMTP_OAUTH2_TOKEN`) are loaded exclusively from `.env` (gitignored) and never stored in `mail_jobs`.
- **Automatic Wire Log Redaction (`crates/common/src/redactor.rs`):** Masks Base64 payloads in `AUTH PLAIN`, `AUTH XOAUTH2`, and both challenge-response lines of `AUTH LOGIN` with `[REDACTED]` before persisting to `smtp_transcripts`.
- **SMTP Protocol Inspector:** Renders color-coded `C:` (Client), `S:` (Server), and `SYS:` (TCP/TLS lifecycle) wire frames directly in the Web UI.

---

## 6. Repository Layout (Rust Cargo Workspace)

```text
smtp-client/
├── Cargo.toml                      # Rust Workspace manifest
├── .cargo/config.toml              # Windows GNU self-contained linker config
├── .env.example                    # Environment template (Gmail / Worker / Mock)
├── README.md                       # Project overview & quick start
├── PROPOSAL.md                     # Project proposal & RFC research
├── ARCHITECTURE.md                 # System architecture (this document)
├── TEAM_ASSIGNMENT.md              # 7-member Cargo Workspace task division
└── crates/
    ├── common/                     # Models, traits, .env config, errors, AUTH redactor
    ├── composer/                   # RFC 5321/5322 validator, RFC 2047 UTF-8, MIME builder
    ├── smtp-transport/             # Raw TcpStream, STARTTLS/Implicit TLS, codec, dot-stuffing
    ├── smtp-client/                # RFC 5321 FSM, EHLO/HELO, AUTH PLAIN/LOGIN/XOAUTH2
    ├── queue-store/                # SQLite WAL migrations, atomic claim/lease, backoff, DLQ
    ├── worker/                     # Distributed Worker binary, rate limiter, processor
    ├── mock-smtp/                  # Fault-injection Mock SMTP server & E2E socket test
    └── web-server/                 # Axum REST API & Askama 100% Rust Web UI Dashboard
```
