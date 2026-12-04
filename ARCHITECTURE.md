# System Architecture: Distributed Socket-Based SMTP Client

> [!NOTE]
> Tài liệu này mô tả chi tiết **Kiến trúc hệ thống (System Architecture)** cho đồ án **Distributed Socket-Based SMTP Client** (tham chiếu [PROPOSAL.md](./PROPOSAL.md) và [RFC 5321](https://datatracker.ietf.org/doc/html/rfc5321)). Toàn bộ tầng giao thức SMTP được thiết kế để cài đặt trực tiếp trên **TCP/TLS Socket**, kết hợp với kiến trúc **Store-and-Forward phân tán** để đáp ứng các thuộc tính chất lượng của môn Distributed Systems.

---

## 1. Mục tiêu & Ràng buộc kiến trúc (Architecture Drivers & Constraints)

### 1.1. Ràng buộc cốt lõi (Hard Constraints)
1. **Socket-Level Protocol Implementation:** Không sử dụng thư viện SMTP cấp cao (`smtplib`, `javax.mail`, `nodemailer`, `net/smtp`). Mọi quá trình đọc/ghi gói tin, phân tích mã phản hồi, bắt tay `STARTTLS` và xác thực `AUTH` phải đi qua **TCP Socket** và **TLS Socket Wrapper**.
2. **Tuân thủ RFC 5321 & RFC liên quan:** Đảm bảo đúng ngữ nghĩa Envelope/Content, Dot-Stuffing (RFC 5321 §4.5.2), giới hạn kích thước đối tượng (§4.5.3.1), Per-command Timeouts (§4.5.3.2), và xử lý mã phản hồi `2yz`/`3yz`/`4yz`/`5yz` (§4.2.1).
3. **Tương thích thực tế với Gmail (`smtp.gmail.com`):** Hỗ trợ bắt buộc kênh mã hóa TLS qua Port `587` (`STARTTLS`, RFC 3207) và Port `465` (Implicit TLS, RFC 8314), cùng xác thực `AUTH PLAIN`, `AUTH LOGIN` (App Password) và mở rộng `AUTH XOAUTH2` (RFC 4954).

### 1.2. Thuộc tính chất lượng hệ thống phân tán (Quality Attributes)
- **Reliability & Durability:** Không mất thư sau khi hệ thống đã xác nhận tiếp nhận (`202 Accepted`); dữ liệu hàng đợi được lưu bền vững trên đĩa/DB.
- **Fault Tolerance:** Phân tách rõ lỗi tạm thời (`4xx`, TCP reset, timeout) để thử lại với **Exponential Backoff + Jitter**, và lỗi vĩnh viễn (`5xx`) để cô lập vào **Dead-Letter Queue (DLQ)**.
- **Horizontal Scalability:** Có thể tăng giảm số lượng **SMTP Worker Node** độc lập theo tải hàng đợi theo mô hình *Competing Consumers*.
- **Observability & Auditability:** Ghi lại toàn bộ dấu vết đối thoại SMTP (`C:` / `S:`) gắn với `job_id`, tự động ẩn thông tin nhạy cảm (credentials/tokens).

---

## 2. Kiến trúc tổng thể & Triển khai (System & Deployment Topology)

Hệ thống áp dụng kiến trúc **Event-Driven Store-and-Forward** gồm 4 lớp tách biệt: **Client Layer**, **Control Plane**, **Distributed Messaging & Storage**, và **Worker Execution Plane**.

```mermaid
flowchart TD
    subgraph ClientLayer["1. Client Interfaces"]
        CLI["CLI Client"]
        WebUI["Web Admin & Compose UI"]
    end

    subgraph ControlPlane["2. Control & Submission Plane"]
        Gateway["Submission REST API Gateway"]
        Validator["RFC 5321/5322 Validator"]
        MimeBuilder["MIME & RFC 5322 Composer"]
    end

    subgraph DataLayer["3. Distributed Messaging & State Layer"]
        Queue[("Persistent Job Queue / Broker")]
        DelayScheduler["Delayed Retry Scheduler"]
        DLQ[("Dead-Letter Queue")]
        StateDB[("State & Transcript Store")]
    end

    subgraph WorkerPlane["4. Distributed Worker Pool"]
        W1["SMTP Worker Node #1"]
        W2["SMTP Worker Node #2"]
        WN["SMTP Worker Node #N"]
        RateLimiter["Token-Bucket Rate Limiter"]
    end

    subgraph ExternalTargets["5. Mail Servers"]
        Gmail["Gmail MSA (smtp.gmail.com:587 / 465)"]
        MockSMTP["Local Fault-Injection Mock SMTP Server"]
    end

    CLI -->|"HTTP / JSON"| Gateway
    WebUI -->|"HTTP / JSON"| Gateway
    Gateway --> Validator
    Validator --> MimeBuilder
    MimeBuilder -->|"1. Persist Job (QUEUED)"| StateDB
    MimeBuilder -->|"2. Enqueue job_id"| Queue

    Queue -->|"3. Claim with Lease"| W1
    Queue -->|"3. Claim with Lease"| W2
    Queue -->|"3. Claim with Lease"| WN

    W1 --> RateLimiter
    W2 --> RateLimiter
    WN --> RateLimiter

    RateLimiter -->|"TCP/TLS Socket"| Gmail
    RateLimiter -.->|"Test Mode"| MockSMTP

    W1 -->|"Update Attempt & Transcript"| StateDB
    W1 -->|"4xx / Network Drop"| DelayScheduler
    DelayScheduler -->|"Backoff Elapsed"| Queue
    W1 -->|"5xx / Max Retries"| DLQ
```

### Đặc điểm phân tán trong Topology
- **Stateless Workers:** Các Worker Node không giữ trạng thái công việc trong RAM dài hạn; mọi trạng thái sống trong `StateDB` và `Queue`. Nếu một Worker bị sập (crash) giữa chừng, cơ chế **Lease / Visibility Timeout** sẽ tự động trả `job_id` về hàng đợi để Worker khác xử lý tiếp.
- **Fault Isolation:** Lỗi kết nối tới Gmail hoặc quá tải ở một Worker không làm treo API tiếp nhận thư của người dùng.
- **Testability:** Cho phép chuyển đích kết nối từ `smtp.gmail.com` sang `MockSMTP` qua cấu hình để kiểm thử giả lập lỗi (`421`, `451`, `550`, ngắt TCP đột ngột).

---

## 3. Kiến trúc chi tiết các phân hệ (Component Architecture)

### 3.1. Phân hệ 1: Submission Gateway & Validator
- **Nhiệm vụ:** Tiếp nhận yêu cầu gửi email từ CLI/Web UI dưới dạng JSON hoặc multipart form, kiểm tra hợp lệ trước khi đẩy vào hàng đợi.
- **Quy tắc kiểm tra (RFC 5321 §4.5.3.1 & Security):**
  - Độ dài `local-part` $\le 64$ octets, `domain` $\le 255$ octets, toàn bộ path `<local-part@domain>` $\le 256$ octets.
  - Từ chối ngay ký tự `\r` hoặc `\n` trong địa chỉ email và các trường single-line header (`From`, `Subject`, `To`) để chống **CRLF Header Injection**.
  - Kiểm tra tổng kích thước thư (bao gồm file đính kèm sau khi mã hóa Base64 phình ~33%) không vượt ngưỡng cho phép (ví dụ giới hạn cấu hình ~25 MB đối với Gmail).

### 3.2. Phân hệ 2: RFC 5322 & MIME Message Composer
- **Nhiệm vụ:** Biến đổi dữ liệu đầu vào thành luồng byte chuẩn **RFC 5322** và **MIME (RFC 2045)** sẵn sàng truyền qua lệnh `DATA`.
- **Thiết kế xử lý:**
  - **Tách Envelope và Header (`Bcc` Handling — RFC 5321 §7.2):** Tất cả người nhận (`To`, `Cc`, `Bcc`) được đưa vào danh sách `RCPT TO` trong SMTP Envelope, nhưng trường `Bcc` **tuyệt đối không được ghi vào Message Header** để đảm bảo tính bí mật.
  - **Mã hóa đa ngôn ngữ:** Tiêu đề chứa Unicode (tiếng Việt) được mã hóa theo **RFC 2047** (`=?UTF-8?B?...?=`); phần thân văn bản dùng `Content-Transfer-Encoding: base64` hoặc `quoted-printable` với ngắt dòng mỗi **76 ký tự** để mọi dòng gửi lên socket luôn nhỏ hơn giới hạn **1000 octets** (RFC 5321 §4.5.3.1.6).
  - **Sinh định danh duy nhất:** Tự động sinh `Date` chuẩn RFC 5322 và `Message-ID: <uuid@sender-domain>` giúp truy vết và hỗ trợ chống trùng lặp logic.

### 3.3. Phân hệ 3: Socket-Based SMTP Client Engine (Lõi giao thức)
Đây là thành phần trung tâm của dự án, được tổ chức thành **4 lớp con (Sub-layers)** tách biệt hoàn toàn với nghiệp vụ hàng đợi:

```mermaid
flowchart TB
    subgraph SmtpClientEngine["Socket-Based SMTP Client Engine"]
        direction TB
        L4["4. SmtpSessionCoordinator (Finite State Machine & Retry Classifier)"]
        L3["3. Auth & Capability Negotiator (EHLO parser, PLAIN / LOGIN / XOAUTH2)"]
        L2["2. Wire Codec & Streamer (CRLF Framing, Multi-line Reply Parser, Dot-Stuffing)"]
        L1["1. Transport Socket Adapter (TCP Socket, Per-Command Timeout, TLS Upgrade / Implicit TLS)"]
    end

    L4 --> L3
    L3 --> L2
    L2 --> L1
```

#### Chi tiết 4 lớp con trong Engine
1. **`TransportSocketAdapter` (Tầng giao vận Socket):**
   - Khởi tạo TCP Socket (`AF_INET`/`AF_INET6`), phân giải DNS tới host đích (`smtp.gmail.com`), kết nối theo `connect_timeout`.
   - **Chế độ Port 465 (Implicit TLS):** Bọc TCP socket ngay lập tức bằng TLS context (kiểm tra CA bundle hệ thống và xác thực SNI/Hostname `smtp.gmail.com`) trước khi đọc banner `220`.
   - **Chế độ Port 587 (`STARTTLS`):** Mở TCP socket thuần trước, sau khi nhận `220 Ready to start TLS` thì thực hiện `wrap_socket()` nâng cấp chính socket đó thành TLS channel.
   - Cung cấp hàm `set_timeout(seconds)` để cập nhật deadline riêng cho từng lệnh SMTP.
2. **`WireCodec` (Tầng mã hóa khung dữ liệu):**
   - **Buffered Line Reader:** Đọc dữ liệu từ socket theo từng khối byte vào buffer nội bộ, tách dòng chính xác theo dấu phân cách `<CRLF>` (`\r\n`). Không đọc theo kiểu `recv(1024)` giả định 1 gói tin = 1 dòng.
   - **Multi-line Reply Parser (RFC 5321 §4.2):** Phân tích phản hồi 3 chữ số `XYZ`. Nếu ký tự thứ 4 là dấu gạch ngang (`-`, ví dụ `250-SIZE 35882577`), tiếp tục đọc các dòng kế tiếp cho đến khi gặp dòng có ký tự thứ 4 là khoảng trắng (` `, ví dụ `250 SMTPUTF8`).
   - **Dot-Stuffing Streamer (RFC 5321 §4.5.2):** Khi stream nội dung `DATA`, chuẩn hóa mọi dấu ngắt dòng thành `\r\n`, kiểm tra từng dòng: nếu ký tự đầu tiên là `.`, tự động chèn thêm một dấu `.` thành `..`. Kết thúc phần thân bằng chuỗi `\r\n.\r\n`.
3. **`AuthAndCapabilityNegotiator`:**
   - Phân tích phản hồi `EHLO` thành tập capabilities (`STARTTLS`, `SIZE`, `8BITMIME`, `PIPELINING`, `AUTH` mechanisms).
   - **Quy tắc bắt buộc sau `STARTTLS` (RFC 3207 §4.2):** Xóa sạch danh sách capabilities đã lưu trước khi mã hóa và gửi lại `EHLO` trên kênh TLS mới.
   - Cài đặt các cơ chế xác thực (RFC 4954):
     - `AUTH PLAIN`: gửi `AUTH PLAIN <base64(\0username\0password)>` (hoặc thách thức `334` rỗng rồi gửi chuỗi Base64).
     - `AUTH LOGIN`: gửi `AUTH LOGIN`, chờ `334 VXNlcm5hbWU6` (`Username:`), gửi `<base64(username)>`, chờ `334 UGFzc3dvcmQ6` (`Password:`), gửi `<base64(password)>`.
     - `AUTH XOAUTH2` (tùy chọn): gửi `AUTH XOAUTH2 <base64("user=" + user + "\x01auth=Bearer " + access_token + "\x01\x01")>`.
4. **`SmtpSessionCoordinator` (FSM & Timeout Controller):**
   - Quản lý trạng thái phiên (`DISCONNECTED` $\rightarrow$ `GREETED` $\rightarrow$ `TLS_ACTIVE` $\rightarrow$ `AUTHENTICATED` $\rightarrow$ `IN_TRANSACTION` $\rightarrow$ `CLOSED`).
   - Hỗ trợ gửi nhiều người nhận trên 1 lần `DATA` (`MAIL FROM` $\rightarrow$ nhiều `RCPT TO` $\rightarrow$ `DATA`), và nếu vượt giới hạn số người nhận (server trả `452` / `552` theo RFC 5321 §4.5.3.1.10) thì tự động chia nhỏ (chunking) cho phần còn lại.

#### Bảng Timeout theo từng lệnh (RFC 5321 §4.5.3.2)

| Giai đoạn lệnh SMTP | Timeout tối thiểu theo RFC 5321 | Cấu hình đề xuất cho hệ thống (Configurable) | Lý do thiết kế |
| :--- | :--- | :--- | :--- |
| **Initial `220` Greeting** | 5 phút | 30 giây (prod: 300s) | Phân biệt lỗi kết nối TCP và server chậm trả banner |
| **`EHLO` / `STARTTLS` / `AUTH`** | 5 phút | 30 giây | Đảm bảo TLS handshake & xác thực không treo vô hạn |
| **`MAIL FROM` & `RCPT TO`** | 5 phút | 60 giây (prod: 300s) | Server có thể tra cứu alias/policy theo từng địa chỉ |
| **`DATA` Initiation (`354`)** | 2 phút | 30 giây (prod: 120s) | Chờ server chuẩn bị nhận luồng nội dung |
| **Data Block (mỗi chunk TCP)** | 3 phút | 60 giây (prod: 180s) | Tổng thời gian truyền tỷ lệ thuận với kích thước file |
| **`DATA` Termination (`250 OK`)** | 10 phút | 120 giây (prod: 600s) | Tránh timeout giả sau `<CRLF>.<CRLF>` dẫn đến gửi trùng thư |

#### Ma trận phân loại kết quả & Quyết định xử lý

| Phản hồi / Sự kiện từ Socket | Nhóm lỗi | Hành động của Worker |
| :--- | :--- | :--- |
| `250 OK` sau `<CRLF>.<CRLF>` | Thành công (`Success`) | Đánh dấu `DELIVERED`, lưu SMTP Queue ID vào `StateDB` |
| `251 User not local; will forward` | Thành công có cảnh báo | Tiếp tục giao dịch bình thường, ghi nhận thông báo |
| `421`, `450`, `451`, `452` (`RCPT` / `DATA`) | Lỗi tạm thời (`Transient`) | Gửi `RSET` (nếu kết nối còn sống), đưa job vào **Retry Scheduler** |
| Mất kết nối TCP / Socket Reset giữa chừng | Lỗi tạm thời ngầm định | Coi như mã `451` (RFC 5321 §3.8), đưa job vào **Retry Scheduler** |
| Timeout **sau** khi đã gửi `<CRLF>.<CRLF>` | Trạng thái bất định (`Ambiguous`) | Đánh dấu cờ `AMBIGUOUS_DELIVERY`, ghi log cảnh báo trước khi retry (hoặc đối soát policy) |
| `500`, `501`, `503`, `535`, `550`, `552` (size), `553`, `554` | Lỗi vĩnh viễn (`Permanent`) | Không retry; gửi `RSET`/`QUIT`, đẩy job sang **Dead-Letter Queue (DLQ)** |

---

### 3.4. Phân hệ 4: Distributed Queue, Lease & Fault-Tolerance Engine

#### Cơ chế Worker Claim & Lease (Chống gửi trùng giữa nhiều Worker)
Khi chạy $N$ Worker đồng thời, hệ thống sử dụng cơ chế **Atomic Claim with Lease (Visibility Timeout)**:
1. Worker yêu cầu lấy 1 job có `status IN ('QUEUED', 'RETRY_SCHEDULED')` và `next_retry_at <= NOW()`.
2. Hệ thống cập nhật nguyên tử (atomic update/pop) chuyển job sang `CLAIMED`, gán `locked_by = worker_id` và `lease_expires_at = NOW() + LEASE_DURATION`.
3. Nếu Worker hoàn thành hoặc thất bại trước khi hết hạn lease, Worker cập nhật trạng thái cuối (`DELIVERED` / `RETRY_SCHEDULED` / `DEAD_LETTER`) và giải phóng lock.
4. Nếu Worker bị tắt đột ngột (crash/kill), một tác vụ quét (Reaper / Broker Visibility Timeout) sẽ phát hiện `lease_expires_at < NOW()`, thu hồi lock và đưa job về `RETRY_SCHEDULED` để Worker khác tiếp nhận.

#### Thuật toán Exponential Backoff + Jitter
Để tránh hiện tượng **Thundering Herd** (hàng loạt Worker cùng retry vào `smtp.gmail.com` tại cùng một thời điểm sau sự cố mạng), thời gian chờ lần thử lại thứ $k$ ($k \ge 1$) được tính bằng:

$$T_{\text{delay}}(k) = \min\left(T_{\max},\; T_{\text{base}} \cdot 2^{k-1}\right) + \text{Uniform}(0, J_{\max})$$

- Cấu hình mẫu cho demo môn học: $T_{\text{base}} = 10\text{s}$, $T_{\max} = 300\text{s}$, $J_{\max} = 5\text{s}$, `max_attempts = 5`.
- Cấu hình mẫu chuẩn thực tế (RFC 5321 §4.5.4.1 khuyến nghị): thử lại sau tối thiểu 30 phút và kéo dài thời gian tối đa 4–5 ngày trước khi bounce/hủy.

---

## 4. Mô hình dữ liệu & Vòng đời Job (Data Model & Lifecycle)

### 4.1. Sơ đồ thực thể quan hệ (State & Audit Schema)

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
        string raw_payload_path
        string status
        int attempt_count
        int max_attempts
        string locked_by
        datetime lease_expires_at
        datetime next_retry_at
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

### 4.2. Sơ đồ tuần tự: Xử lý phân tán & Phục hồi khi lỗi (Distributed Flow & Recovery)

```mermaid
sequenceDiagram
    autonumber
    participant C as Client (CLI / Web)
    participant API as Submission API
    participant Q as Queue & StateDB
    participant W1 as Worker #1
    participant W2 as Worker #2
    participant S as Gmail / Mock SMTP

    C->>API: POST /emails (To, Subject, Body, Attachments)
    API->>API: Validate RFC 5321/5322 & Build MIME
    API->>Q: Save Job (QUEUED) & Enqueue job_id
    API-->>C: 202 Accepted (job_id)

    W1->>Q: Claim Job (Acquire Lease)
    Q-->>W1: Job + Lease (TTL=120s)
    W1->>S: Connect Socket + STARTTLS + AUTH + MAIL/RCPT/DATA
    S-->>W1: 421 Service temporarily unavailable (or TCP Drop)
    W1->>Q: Record Attempt (TRANSIENT_ERROR), Schedule Retry (Backoff)

    Note over Q,W2: Backoff timer expires -> Job becomes eligible again

    W2->>Q: Claim Job (Acquire Lease)
    Q-->>W2: Job (attempt=2)
    W2->>S: Connect Socket + STARTTLS + AUTH + MAIL/RCPT/DATA
    S-->>W2: 250 2.0.0 OK
    W2->>Q: Mark DELIVERED + Save Redacted C:/S: Transcript
```

---

## 5. Kiến trúc bảo mật & Giám sát (Security & Observability)

### 5.1. Bảo mật tầng vận chuyển & Thông tin xác thực
- **Strict TLS Verification:** Bắt buộc bật `CERT_REQUIRED` và `check_hostname = True` khi tạo `SSLContext` kết nối tới `smtp.gmail.com`, tối thiểu TLS 1.2 trở lên để chống tấn công trung gian (MITM).
- **Credential Isolation:** App Password hoặc OAuth2 Client Secret chỉ nạp qua biến môi trường (`.env` không commit lên Git) hoặc Secret Store; không lưu mật khẩu vào `MAIL_JOBS`.
- **Automatic Log Redaction:** Lớp `SMTP_TRANSCRIPTS` chặn và thay thế payload Base64 ngay sau các tiền tố `AUTH PLAIN `, `AUTH XOAUTH2 `, hoặc dòng phản hồi bước `334` của `AUTH LOGIN` bằng chuỗi `[REDACTED]` trước khi ghi xuống đĩa hoặc hiển thị lên UI.

### 5.2. Giám sát & Truy vết (Observability)
- **Protocol Inspector:** Cho phép xem lại từng dòng trao đổi `C:` (Client gửi) và `S:` (Server trả) theo `attempt_id` — đây là bằng chứng trực quan nhất cho việc hệ thống giao tiếp qua Socket đúng chuẩn RFC 5321.
- **Metrics cơ bản:** Số job theo trạng thái (`QUEUED`, `DELIVERED`, `RETRY_SCHEDULED`, `DEAD_LETTER`), thời gian hoàn tất trung bình (End-to-End Latency), tỷ lệ lỗi `4xx`/`5xx`, và trạng thái hoạt động (heartbeat) của từng Worker Node.

---

## 6. Cấu trúc thư mục mã nguồn đề xuất (Target Repository Layout)

```text
smtp-client/
├── PROPOSAL.md                     # Đề cương dự án & nghiên cứu RFC
├── ARCHITECTURE.md                 # Tài liệu kiến trúc hệ thống (file này)
├── docker-compose.yml              # Khởi chạy API, N Workers, Redis/DB, Mock SMTP
├── .env.example                    # Mẫu biến môi trường (Gmail host, port, auth)
├── src/
│   ├── common/                     # Config, Structured Logger, Redactor, Models
│   ├── composer/                   # RFC 5322 Validator, MIME & Base64 Builder
│   ├── smtp_engine/                # CORE: Tự cài đặt hoàn toàn trên Socket
│   │   ├── transport.py            # TCP Socket, Implicit TLS (465), STARTTLS (587)
│   │   ├── codec.py                # <CRLF> buffering, multi-line reply parser, dot-stuffing
│   │   ├── auth.py                 # AUTH PLAIN, AUTH LOGIN, AUTH XOAUTH2
│   │   ├── state_machine.py        # RFC 5321 FSM & per-command timeout matrix
│   │   └── client.py               # Giao diện điều phối phiên gửi mail
│   ├── queue/                      # Persistent Queue, Lease Manager, Backoff Scheduler, DLQ
│   ├── worker/                     # Worker loop, Rate Limiter, Connection Reuse
│   ├── api/                        # Submission REST API & Status/Transcript endpoints
│   └── cli/                        # CLI gửi mail & xem transcript
├── tests/
│   ├── unit/                       # Test parser, dot-stuffing, MIME, FSM transitions
│   ├── integration/                # Test với Custom Fault-Injecting Mock SMTP Server
│   └── mock_smtp/                  # Mock Server giả lập 421, 451, 550, TCP drop, STARTTLS
└── docs/                           # Báo cáo môn học & Slide thuyết trình
```
