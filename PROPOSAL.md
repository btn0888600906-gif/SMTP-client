# Project Proposal: Distributed Socket-Based SMTP Client (RFC 5321 & Gmail Delivery)

> [!NOTE]
> This document serves as the **Project Proposal** and **System Overview** for the **Distributed Systems** course project — Topic #10: **SMTP Client**.

---

## 1. Project Metadata

| Field | Details |
| :--- | :--- |
| **Project Title** | Distributed Socket-Based SMTP Client (100% Rust + Web UI) |
| **Course** | Distributed Systems |
| **Primary Specification** | [RFC 5321 - Simple Mail Transfer Protocol](https://datatracker.ietf.org/doc/html/rfc5321) |
| **Core Requirements** | 1. Implement the SMTP protocol directly over raw **TCP/TLS Sockets** (no high-level SMTP libraries such as `lettre`)<br>2. Support live email delivery through **Gmail's SMTP Server** (`smtp.gmail.com`)<br>3. Apply **Distributed Systems** principles (Store-and-Forward, Fault Tolerance, Concurrency, Exponential Backoff, Dead-Letter Queue) |

---

## 2. Project Overview

### 2.1. Background & Problem Statement
Electronic mail (Email) is one of the oldest and most resilient distributed applications on the Internet. Unlike synchronous request/response services, reliable email transport must address classic **distributed systems challenges**:
- **Unreliable Networks:** Destination mail servers may temporarily throttle connections, drop TCP streams mid-transaction, or return transient errors (`4xx`).
- **Asynchronous Decoupling:** End-user agents (MUAs) cannot block for minutes waiting on network handshakes and retries; systems require a **Store-and-Forward** architecture backed by a durable queue.
- **Transport Security in Open Networks:** Original SMTP operates in 7-bit ASCII cleartext. Connecting to real-world providers like **Gmail (`smtp.gmail.com`)** mandates upgrading the socket to **TLS** (`STARTTLS` or Implicit TLS) and authenticating via **SMTP AUTH**.

### 2.2. Objectives
1. **Protocol-Level Mastery:** Build an **SMTP Client Engine** from scratch directly on top of raw **TCP/TLS sockets** (`tokio::net::TcpStream` + `tokio-rustls`), strictly adhering to RFC 5321's state machine, command/reply framing, and error semantics.
2. **Real-World Gmail Integration:** Successfully deliver plain-text, HTML, UTF-8, and MIME attachment emails via `smtp.gmail.com` on both **Port 587 (`STARTTLS`)** and **Port 465 (Implicit TLS)** with valid authentication.
3. **Fault-Tolerant Distributed Architecture:** Decouple email submission (Web UI / REST API) from SMTP delivery (Distributed Worker Pool) via a persistent SQLite WAL queue, supporting atomic job leasing, exponential backoff with jitter, Dead-Letter Queue (DLQ), and redacted `C:` / `S:` protocol tracing.

### 2.3. Project Scope

| In-Scope | Out-of-Scope |
| :--- | :--- |
| - Socket-based SMTP Client Engine (RFC 5321) in 100% Rust<br>- ESMTP (`EHLO`), `STARTTLS` (RFC 3207), Implicit TLS (RFC 8314)<br>- `AUTH PLAIN` / `AUTH LOGIN` (App Password) & `AUTH XOAUTH2` (RFC 4954)<br>- RFC 5322 & MIME (RFC 2045) composer with UTF-8 headers (RFC 2047) and Base64 attachments<br>- Persistent SQLite WAL queue, multi-worker pool, retry/DLQ, Fault-Injection Mock SMTP server, and 100% Rust Web UI (`axum` + `askama`) | - Building an inbound Mail Server (POP3/IMAP) or end-user mailbox storage<br>- Operating a custom DNS server or server-side anti-spam/DKIM/SPF filtering<br>- Using pre-built SMTP client libraries (`lettre`, `smtplib`, `javax.mail`, `nodemailer`) |

---

## 3. Technical Research Summary

### 3.1. RFC 5321 (Simple Mail Transfer Protocol)
A conforming SMTP client must implement the following core mechanisms defined in RFC 5321:

1. **Separation of Envelope and Content (Section 2.3.1):**
   - **Envelope:** Defined by `MAIL FROM:<reverse-path>` and `RCPT TO:<forward-path>`. Used for routing and delivery failure notifications.
   - **Content:** Transmitted after `DATA`, consisting of RFC 5322 headers (`From`, `To`, `Subject`, `Date`, `Message-ID`) and a MIME-structured body.
2. **Lock-Step Dialog & ESMTP Extensions (Sections 2.1, 2.2):**
   - Commands are sent line-by-line terminated by `<CRLF>` (`\r\n`), awaiting 3-digit replies (single-line `250 ...` or multi-line `250-...` terminated by `250 ...`).
   - Clients MUST prefer `EHLO` over `HELO` (falling back to `HELO` if unsupported) to negotiate extensions (`STARTTLS`, `SIZE`, `8BITMIME`, `AUTH`, `PIPELINING`, `SMTPUTF8`).
3. **Minimum Command Set & Transaction Flow (Sections 3.3, 4.5.1):**
   - Core commands: `EHLO`, `HELO`, `MAIL`, `RCPT`, `DATA`, `RSET`, `NOOP`, `QUIT`, `VRFY`.
   - Standard sequence: `220 Greeting` -> `EHLO` -> `MAIL FROM` -> `RCPT TO` (repeated for multiple recipients over one `DATA` copy) -> `DATA` (`354`) -> Payload + `<CRLF>.<CRLF>` (`250`) -> `QUIT` (`221`).
4. **Data Transparency — Dot-Stuffing (Section 4.5.2):**
   - Because `<CRLF>.<CRLF>` terminates `DATA`, any payload line beginning with `.` MUST have an additional `.` prepended before transmission.
5. **Size Minimums & Per-Command Timeouts (Section 4.5.3):**
   - *Size limits:* `local-part <= 64` octets, `domain <= 255` octets, `path <= 256` octets, command/reply line `<= 512` octets, text line `<= 1000` octets (excluding dot-stuffing), minimum recipients buffer `>= 100`.
   - *Per-Command Timeouts:* Individual timers per stage (RFC minimums: Greeting 5m, `MAIL`/`RCPT` 5m, `DATA` init 2m, Data block 3m, `DATA` termination 10m to prevent spurious timeouts causing duplicate delivery).
6. **Reply Code Taxonomy (Section 4.2.1 & 3.8):**
   - `2yz` (Positive Completion): Success.
   - `3yz` (Positive Intermediate): Ready for next step (`354` for `DATA`, `334` for `AUTH`).
   - `4yz` (Transient Negative): Temporary failure (`421`, `450`, `451`, `452`) -> **Queue for retry**.
   - `5yz` (Permanent Negative): Permanent failure (`500`, `501`, `503`, `535`, `550`, `554`) -> **Abort & route to DLQ**.
   - *Connection Drop Rule (Section 3.8):* Unexpected TCP close/reset during a transaction MUST be treated as a `451` transient failure.

### 3.2. Gmail SMTP Server Requirements (`smtp.gmail.com`)
Gmail operates as a modern **Message Submission Agent (MSA)** governed by RFC 5321, RFC 6409, and RFC 8314:

| Parameter | Port 587 (Recommended — Explicit TLS) | Port 465 (Implicit TLS) |
| :--- | :--- | :--- |
| **Hostname** | `smtp.gmail.com` | `smtp.gmail.com` |
| **Standards** | RFC 6409 + RFC 3207 (`STARTTLS`) | RFC 8314 (`submissions`) |
| **Handshake Flow** | Plain TCP -> `220` -> `EHLO` -> `STARTTLS` -> `220` -> upgrade TCP socket to TLS -> re-send `EHLO` | Immediate TLS handshake upon TCP connect; all SMTP traffic (`220`, `EHLO`, etc.) is encrypted from byte 0 |
| **Authentication (RFC 4954)** | Mandatory after TLS: `AUTH PLAIN`, `AUTH LOGIN`, `AUTH XOAUTH2` | Mandatory after TLS: `AUTH PLAIN`, `AUTH LOGIN`, `AUTH XOAUTH2` |
| **Credentials** | **16-character Google App Password** (with 2-Step Verification enabled) or **OAuth 2.0 Bearer Token** | Same as Port 587 |

> [!IMPORTANT]
> Per **RFC 3207 §4.2**, after upgrading a Port 587 socket via `STARTTLS`, the client MUST discard all previously cached `EHLO` capabilities and issue a fresh `EHLO` over the encrypted TLS channel (only then will `AUTH` be advertised).

### 3.3. Distributed Systems Perspective
- **Loose Coupling & Store-and-Forward (RFC 5321 §4.5.4):** Submission (`POST /api/emails`) persists the job and returns `202 Accepted` immediately; independent Worker nodes handle network I/O and retries asynchronously.
- **Delivery Semantics & Ambiguous Failure Handling:** Targets **at-least-once delivery** with unique `Message-ID` tracking and explicit `AMBIGUOUS_DELIVERY` classification when a connection drops *after* `<CRLF>.<CRLF>` before `250 OK` (RFC 5321 §4.5.3.2.6 & §6.1).
- **Fault Tolerance & Backpressure:** Distinguishes `4xx`/network drops (**Exponential Backoff + Jitter**) from `5xx` (**Dead-Letter Queue**), paired with a **Token-Bucket Rate Limiter** to respect Gmail sending limits.
- **Horizontal Scalability:** Competing-consumers Worker Pool with atomic job claiming and lease expiration recovery (Lease Reaper).

---

## 4. High-Level System Architecture

```mermaid
flowchart TD
    subgraph Clients["Client Layer"]
        WebUI["100% Rust Web Dashboard (Askama)"]
        API["REST API Clients (JSON / curl)"]
    end

    subgraph ControlPlane["Submission & Control Plane (crates/web-server, crates/composer)"]
        Gateway["Axum Submission API"]
        Composer["RFC 5322 & MIME Composer"]
        Tracker["SQLite WAL State & Transcript Store"]
    end

    subgraph DistQueue["Distributed Queue Layer (crates/queue-store)"]
        MQ["Pending Job Queue"]
        RetryQ["Delayed Retry Scheduler (Backoff + Jitter)"]
        DLQ["Dead-Letter Queue"]
    end

    subgraph WorkerPool["Distributed Worker Nodes (crates/worker)"]
        W1["SMTP Worker #1"]
        W2["SMTP Worker #2"]
        WN["SMTP Worker #N"]
        subgraph Engine["Socket SMTP Engine (crates/smtp-client, crates/smtp-transport)"]
            FSM["RFC 5321 FSM & Auth"]
            Codec["CRLF Multi-line Codec & Dot-Stuffing"]
            Net["Raw tokio TcpStream + tokio-rustls (587 / 465)"]
        end
    end

    ExtMail["Gmail MSA (smtp.gmail.com:587 / 465) or Mock SMTP"]

    WebUI --> Gateway
    API --> Gateway
    Gateway --> Composer
    Composer --> Tracker
    Composer --> MQ

    MQ --> W1
    MQ --> W2
    MQ --> WN
    W1 -.-> Engine
    W2 -.-> Engine
    WN -.-> Engine

    Net <-->|"TCP / TLS + ESMTP"| ExtMail

    FSM -->|"250 OK"| Tracker
    FSM -->|"4xx / Timeout"| RetryQ
    RetryQ -->|"Due"| MQ
    FSM -->|"5xx / Max Retries"| DLQ
    DLQ --> Tracker
```

---

## 5. Implementation Stack, Roadmap & Evaluation

### 5.1. Technology Stack (100% Rust)
- **Raw Sockets & TLS:** `tokio` (`TcpStream`, `TcpListener`, `time::timeout`) + `tokio-rustls` + `rustls` (`ring`) + `webpki-roots`
- **Persistent Queue & State:** `sqlx` (SQLite in WAL mode for concurrent multi-process workers)
- **Web API & Web UI:** `axum` + `askama` (compile-time checked HTML templates, zero Node.js required)
- **Utilities:** `serde`, `serde_json`, `uuid`, `chrono`, `base64`, `thiserror`, `tracing`, `dotenvy`, `rand`

### 5.2. Implementation Roadmap (5 Weeks)
- **Week 1 — Core Contracts & Socket Codec:** Workspace setup (`common`), TCP socket adapter, `<CRLF>` buffered reader, multi-line reply parser, dot-stuffing.
- **Week 2 — TLS & Gmail Integration:** `STARTTLS` (587), Implicit TLS (465), RFC 5321 FSM, `AUTH PLAIN`/`LOGIN`/`XOAUTH2`, live verification with `smtp.gmail.com`.
- **Week 3 — RFC 5322 & MIME Composer:** UTF-8 header encoding (RFC 2047), HTML + plain-text multipart, Base64 file attachments, hidden `Bcc`, CRLF injection validation.
- **Week 4 — Distributed Queue & Multi-Worker Pool:** SQLite WAL schema, Atomic Claim & Lease, Lease Reaper, Exponential Backoff + Jitter, DLQ, Token-Bucket Rate Limiter, Fault-Injection Mock SMTP server.
- **Week 5 — Rust Web UI & Fault-Injection Testing:** Axum/Askama dashboard, Protocol Inspector (`C:` / `S:`), unit & E2E tests, and final report.

### 5.3. Risks & Mitigations

| Risk | Root Cause | Mitigation |
| :--- | :--- | :--- |
| **Gmail rejects login (`535 5.7.8`)** | Google disabled "Less Secure Apps" | Use a 16-character **Google App Password** (with 2FA) or **OAuth 2.0 (`XOAUTH2`)** |
| **Socket deadlock or hang** | Incomplete `<CRLF>` reads or missing socket timeouts | Strict buffered line-by-line reader with per-command `tokio::time::timeout` per RFC 5321 §4.5.3.2 |
| **Duplicate delivery on worker crash** | Worker dies mid-flight or times out after `<CRLF>.<CRLF>` | Atomic lease claiming with visibility timeout, Lease Reaper, unique `Message-ID`, and `AMBIGUOUS_DELIVERY` state |
| **Gmail throttling / rate limits** | Concurrent workers bursting requests to one Gmail account | Token-Bucket Rate Limiter inside each worker node |

### 5.4. Testing & Verification Strategy
1. **Unit Tests:** Multi-line reply parsing, dot-stuffing edge cases, RFC 2047 UTF-8 encoding, CRLF injection rejection, FSM state transitions, exponential backoff & lease reaper.
2. **Fault-Injection Tests (`crates/mock-smtp`):** Deterministic simulation of `421`, `451`, `550`, and abrupt TCP socket drop mid-`DATA`.
3. **Live Gmail E2E Demo:** Delivering UTF-8 HTML emails with attachments through `smtp.gmail.com:587` and `465`, inspected live via the Web UI's redacted **SMTP Protocol Inspector (`C:` / `S:`)**.
