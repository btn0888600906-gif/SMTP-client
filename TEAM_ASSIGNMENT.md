# Phân công công việc nhóm 7 người (100% Rust + Web UI)

> [!NOTE]
> Dự án được tổ chức theo mô hình **Rust Cargo Workspace** gồm nhiều crate tách biệt. Mỗi thành viên sở hữu **duy nhất 1 thư mục crate riêng**, giao tiếp với nhau thông qua các `trait` và `struct` dùng chung trong `crates/common`. Nhờ đó, cả 7 người có thể code song song, chạy test độc lập và `git commit` mà **không bị xung đột (merge conflict)**.

---

## 1. Công nghệ thống nhất (100% Rust Stack)

| Thành phần | Crate Rust sử dụng | Ghi chú |
| :--- | :--- | :--- |
| **Async Runtime & Raw Socket** | `tokio` (`TcpStream`, `TcpListener`, `time::timeout`) | Tự cài đặt SMTP trên socket, **không dùng `lettre`** |
| **TLS / STARTTLS** | `tokio-rustls`, `rustls`, `webpki-roots` | Pure Rust TLS, không cần cài OpenSSL trên Windows |
| **Queue & State Store** | `sqlx` (SQLite chế độ WAL) | Chạy nhiều process Worker song song ngay trên máy local |
| **Web Server & Web UI** | `axum` + `askama` (HTML template biên dịch trong Rust) | 100% Rust, không cần cài Node.js / npm |
| **Tiện ích chung** | `serde`, `serde_json`, `uuid`, `chrono`, `base64`, `thiserror`, `tracing`, `dotenvy` | Chuẩn hóa dữ liệu, mã hóa và log |

---

## 2. Sơ đồ sở hữu & Phụ thuộc giữa 7 thành viên

```mermaid
flowchart LR
    M1["TV1: crates/common - Models, Traits, Config"]
    M2["TV2: crates/composer - RFC 5322 & MIME"]
    M3["TV3: crates/smtp-transport - TCP/TLS Socket & Codec"]
    M4["TV4: crates/smtp-client - SMTP FSM & Auth"]
    M5["TV5: crates/queue-store - SQLite Queue, Lease, Retry"]
    M6["TV6: crates/worker & mock-smtp - Worker Node & Mock"]
    M7["TV7: crates/web-server - Axum API & Web UI"]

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
> **Tại sao làm song song được ngay từ ngày đầu?**
> Chỉ cần **TV1** (hoặc khung dự án ban đầu) đẩy lên bộ khung `Cargo.toml` + `crates/common` chứa các `trait` (interface), **6 thành viên còn lại đều làm việc hoàn toàn độc lập** trong thư mục của mình và viết unit test bằng dữ liệu giả (mock) mà không phải chờ nhau code xong.

---

## 3. Chi tiết phân công từng thành viên

### Thành viên 1 — Core Contracts, Config & Security Redactor (Tech Lead / Integrator)
- **Thư mục độc quyền:** `crates/common/` (và file cấu hình gốc `Cargo.toml`, `.env.example`, `README.md`)
- **Các file phụ trách:**
  - `crates/common/src/lib.rs`
  - `crates/common/src/models.rs` — Định nghĩa `MailJob`, `Recipient`, `Attachment`, `JobStatus`, `DeliveryAttempt`, `TranscriptEntry`, `TlsMode`, `AuthMethod`
  - `crates/common/src/traits.rs` — Định nghĩa các interface chung: `SmtpTransport`, `SmtpClient`, `MessageComposer`, `QueueStore`
  - `crates/common/src/config.rs` — Đọc cấu hình từ `.env` (host, port 587/465, Gmail user/App Password, timeout per-command, backoff params)
  - `crates/common/src/redactor.rs` — Hàm ẩn mật khẩu/token trong log `AUTH PLAIN`, `AUTH LOGIN`, `AUTH XOAUTH2`
  - `crates/common/src/error.rs` — Hệ thống `enum` lỗi chuẩn (`TransientError`, `PermanentError`, `AmbiguousDeliveryError`, `ValidationError`)
- **Kiểm thử độc lập:** `cargo test -p common`

---

### Thành viên 2 — RFC 5322 & MIME Message Composer
- **Thư mục độc quyền:** `crates/composer/`
- **Các file phụ trách:**
  - `crates/composer/src/lib.rs`
  - `crates/composer/src/validator.rs` — Kiểm tra cú pháp email, độ dài giới hạn RFC 5321 §4.5.3.1 (`local-part <= 64`, `domain <= 255`, `path <= 256`), chặn ký tự `\r` / `\n` (chống CRLF Header Injection), kiểm tra giới hạn kích thước thư (~25MB cho Gmail)
  - `crates/composer/src/encoder.rs` — Mã hóa tiêu đề Unicode tiếng Việt chuẩn RFC 2047 (`=?UTF-8?B?...?=`), mã hóa Base64 có ngắt dòng mỗi 76 ký tự (đảm bảo mọi dòng < 1000 octets)
  - `crates/composer/src/mime.rs` — Đóng gói thư chuẩn RFC 5322 + MIME (`text/plain`, `text/html`, `multipart/alternative`, `multipart/mixed` kèm tệp đính kèm), sinh `Date` và `Message-ID`, **loại bỏ `Bcc` khỏi Header** (RFC 5321 §7.2)
- **Kiểm thử độc lập:** `cargo test -p composer` (test email tiếng Việt, HTML, đính kèm file, Bcc không lộ trong header, reject header injection)

---

### Thành viên 3 — Raw Socket Transport, TLS & Wire Codec
- **Thư mục độc quyền:** `crates/smtp-transport/`
- **Các file phụ trách:**
  - `crates/smtp-transport/src/lib.rs`
  - `crates/smtp-transport/src/socket.rs` — Kết nối `tokio::net::TcpStream`, bọc TLS trực tiếp cho **Port 465 (Implicit TLS)**, và hàm `upgrade_to_tls()` cho **Port 587 (`STARTTLS`)** bằng `tokio-rustls` + `webpki-roots` (bật kiểm tra chứng chỉ & hostname)
  - `crates/smtp-transport/src/codec.rs` — Bộ đọc buffered theo dòng `<CRLF>` (`\r\n`), **Multi-line Reply Parser** (`250-...` kết thúc bằng `250 ...`), và **Per-Command Timeout** dùng `tokio::time::timeout`
  - `crates/smtp-transport/src/dot_stuffing.rs` — Bộ stream nội dung `DATA` tự động chuẩn hóa `<CRLF>` và chèn thêm dấu `.` cho các dòng bắt đầu bằng `.` (RFC 5321 §4.5.2), kết thúc bằng `\r\n.\r\n`
- **Kiểm thử độc lập:** `cargo test -p smtp-transport` (dùng `tokio::io::duplex` giả lập luồng TCP trong RAM để test multi-line reply, timeout và dot-stuffing)

---

### Thành viên 4 — SMTP Protocol Engine, Auth & Finite State Machine (RFC 5321 Core)
- **Thư mục độc quyền:** `crates/smtp-client/`
- **Các file phụ trách:**
  - `crates/smtp-client/src/lib.rs`
  - `crates/smtp-client/src/state_machine.rs` — Cài đặt trạng thái phiên (`Disconnected`, `Connected`, `TlsActive`, `Authenticated`, `MailFrom`, `RcptTo`, `DataStreaming`, `Closed`) và ràng buộc thứ tự lệnh RFC 5321
  - `crates/smtp-client/src/ehlo.rs` — Gửi `EHLO` (fallback `HELO`), parse danh sách capabilities (`STARTTLS`, `SIZE`, `8BITMIME`, `AUTH`, `PIPELINING`), xóa sạch capability cũ và gửi lại `EHLO` sau `STARTTLS` (RFC 3207)
  - `crates/smtp-client/src/auth.rs` — Xác thực RFC 4954: `AUTH PLAIN`, `AUTH LOGIN` (challenge-response `334`), và `AUTH XOAUTH2`
  - `crates/smtp-client/src/session.rs` — Điều phối trọn vẹn giao dịch gửi thư (`MAIL FROM` -> nhiều `RCPT TO` + chia chunk nếu gặp `452`/`552` -> `DATA` -> `QUIT` / `RSET`), phân loại mã `2yz`/`4yz`/`5yz`, coi TCP reset là `451` (RFC 5321 §3.8), ghi lại transcript `C:` / `S:` đã che mật khẩu
- **Kiểm thử độc lập:** `cargo test -p smtp-client` (test FSM với mock transport cho kịch bản thành công, lỗi `421`, `535`, `550`, đứt kết nối giữa `DATA`)

---

### Thành viên 5 — Distributed Queue, State Store & Retry/DLQ Engine
- **Thư mục độc quyền:** `crates/queue-store/`
- **Các file phụ trách:**
  - `crates/queue-store/migrations/001_init.sql` — Tạo 4 bảng SQLite (`mail_jobs`, `job_recipients`, `delivery_attempts`, `smtp_transcripts`) bật chế độ WAL
  - `crates/queue-store/src/lib.rs`
  - `crates/queue-store/src/store.rs` — Cài đặt trait `QueueStore`: thêm job (`enqueue`), **Atomic Claim with Lease** (chống 2 worker lấy trùng 1 job), cập nhật `DELIVERED` / `RETRY_SCHEDULED` / `DEAD_LETTER`, lưu `delivery_attempts` và `smtp_transcripts`
  - `crates/queue-store/src/backoff.rs` — Tính toán **Exponential Backoff + Jitter** ($T_{\text{delay}} = \min(T_{\max}, T_{\text{base}} \cdot 2^{k-1}) + \text{jitter}$) và hàm **Lease Reaper** thu hồi các job có `lease_expires_at < NOW()` khi Worker bị crash
  - `crates/queue-store/src/queries.rs` — Các hàm truy vấn danh sách job, chi tiết transcript, thống kê metrics cho Web UI
- **Kiểm thử độc lập:** `cargo test -p queue-store` (dùng SQLite in-memory test 2 worker cùng claim 1 job, test hết hạn lease, test backoff & DLQ)

---

### Thành viên 6 — Distributed Worker Node, Rate Limiter & Mock SMTP Server
- **Thư mục độc quyền:** `crates/worker/` và `crates/mock-smtp/`
- **Các file phụ trách:**
  - `crates/worker/src/main.rs` — Binary chạy độc lập (`cargo run -p worker`), nhận `WORKER_ID` từ biến môi trường để có thể mở nhiều terminal chạy nhiều Worker song song; chạy vòng lặp poll job + lease reaper + graceful shutdown (`Ctrl+C`)
  - `crates/worker/src/rate_limiter.rs` — **Token-Bucket Rate Limiter** giới hạn tốc độ gửi tới `smtp.gmail.com` tránh bị Google chặn spam
  - `crates/worker/src/processor.rs` — Nhận job, gọi `smtp-client` gửi thư, xử lý phân loại kết quả (`Success` / `Transient` / `Permanent` / `Ambiguous`) và ghi lại vào `queue-store`
  - `crates/mock-smtp/src/main.rs` — Binary **Fault-Injection Mock SMTP Server** viết bằng `tokio::net::TcpListener`, hỗ trợ các chế độ giả lập qua flag/env: `OK`, `FAIL_421`, `FAIL_451`, `FAIL_550`, `DROP_MID_DATA` để cả nhóm test chịu lỗi mà không cần bắn request thật vào Gmail
- **Kiểm thử độc lập:** `cargo test -p worker` và `cargo test -p mock-smtp`

---

### Thành viên 7 — REST API Server & Rust Web UI Dashboard
- **Thư mục độc quyền:** `crates/web-server/`
- **Các file phụ trách:**
  - `crates/web-server/src/main.rs` — Binary chạy Web Server (`cargo run -p web-server`, mặc định `http://localhost:8080`) dùng `axum`
  - `crates/web-server/src/routes/api.rs` — Các REST endpoint:
    - `POST /api/emails` (Validate qua `composer` -> lưu vào `queue-store` -> trả `202 Accepted`)
    - `GET /api/jobs`, `GET /api/jobs/:id`, `GET /api/jobs/:id/transcript`
    - `POST /api/jobs/:id/retry` (thử gửi lại job từ DLQ)
    - `GET /api/metrics` (tổng số thư theo trạng thái)
  - `crates/web-server/src/routes/pages.rs` — Render các trang giao diện bằng `askama`
  - `crates/web-server/templates/` — Giao diện Web UI (Form soạn email hỗ trợ To/Cc/Bcc, Text/HTML, upload file đính kèm, chọn cổng 587/465; Bảng trạng thái hàng đợi tự cập nhật; Màn hình **SMTP Protocol Inspector** xem trực tiếp hội thoại `C:` / `S:` qua Socket)
  - `crates/web-server/static/style.css` — Giao diện CSS hiện đại, gọn nhẹ
- **Kiểm thử độc lập:** `cargo test -p web-server` (test các API route với mock/in-memory store)

---

## 4. Quy trình Git để 7 người không bao giờ bị Conflict

1. **Bước 0 (Khởi tạo chung — chỉ làm 1 lần):** Khung `Cargo.toml` workspace và toàn bộ trait trong `crates/common` được commit sẵn lên nhánh `main`.
2. **Bước 1 (Tạo nhánh riêng):** Mỗi thành viên tạo 1 nhánh theo đúng tên crate mình phụ trách:
   - `git checkout -b feat/tv2-composer`
   - `git checkout -b feat/tv3-smtp-transport`
   - `git checkout -b feat/tv4-smtp-client`
   - `git checkout -b feat/tv5-queue-store`
   - `git checkout -b feat/tv6-worker-mock`
   - `git checkout -b feat/tv7-web-ui`
3. **Bước 2 (Chỉ sửa đúng thư mục của mình):** Mỗi người **chỉ tạo/sửa file bên trong `crates/<tên-crate-của-mình>/`** và chạy `cargo test -p <tên-crate>` để xác nhận biên dịch xanh.
4. **Bước 3 (Commit & Push):**
   ```bash
   git add crates/<tên-crate-của-mình>
   git commit -m "feat(<tên-crate>): implement ..."
   git push -u origin feat/<nhánh-của-mình>
   ```
5. **Bước 4 (Merge vào `main`):** Mở Pull Request gộp vào `main`. Vì không ai sửa trùng file của nhau, mọi PR đều **auto-merge sạch sẽ (0 conflict)**.
