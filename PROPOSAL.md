# Project Proposal: Distributed Socket-Based SMTP Client (RFC 5321 & Gmail Delivery)

> [!NOTE]
> Tài liệu này được thiết kế làm **Đề cương dự án (Project Proposal)** và **Tài liệu Tổng quan & Kiến trúc hệ thống** cho đồ án môn **Distributed Systems (Hệ thống phân tán)** — Đề tài #10: **SMTP Client**.

---

## 1. Thông tin chung (Project Metadata)

| Hạng mục | Nội dung |
| :--- | :--- |
| **Tên đề tài** | Hệ thống gửi thư điện tử phân tán sử dụng giao thức SMTP (RFC 5321) qua Socket |
| **Môn học** | Distributed Systems (Hệ thống phân tán) |
| **Chuẩn tham chiếu chính** | [RFC 5321 - Simple Mail Transfer Protocol](https://datatracker.ietf.org/doc/html/rfc5321) |
| **Yêu cầu cốt lõi** | 1. Tự cài đặt giao thức SMTP dựa trên **Socket** (không dùng thư viện SMTP cấp cao)<br>2. Hỗ trợ kết nối và gửi mail thực tế qua **Gmail SMTP Server** (`smtp.gmail.com`)<br>3. Áp dụng các nguyên lý của **Hệ thống phân tán** (Store-and-Forward, Fault Tolerance, Concurrency, Retry/Backoff) |

---

## 2. Tổng quan dự án (Project Overview)

### 2.1. Bối cảnh & Đặt vấn đề
Hệ thống thư điện tử (Email) là một trong những ứng dụng phân tán lâu đời và bền bỉ nhất trên Internet. Khác với các giao thức đồng bộ tức thời, việc chuyển phát email phải đối mặt với nhiều thách thức đặc trưng của **hệ thống phân tán**:
- **Mạng không đáng tin cậy (Unreliable Network):** Máy chủ đích có thể tạm thời quá tải, mất kết nối giữa chừng hoặc từ chối tạm thời (transient failures).
- **Tính bất đồng bộ & Tách rời (Asynchronous Decoupling):** Người gửi (MUA) không thể chờ hàng phút cho quá trình bắt tay mạng và retry nhiều lần; hệ thống cần cơ chế **Store-and-Forward** (lưu trữ hàng đợi và chuyển tiếp).
- **Bảo mật trên môi trường phân tán mở:** Giao thức SMTP nguyên bản truyền dữ liệu dạng văn bản thuần (cleartext, 7-bit ASCII). Khi kết nối tới hạ tầng thực tế như **Gmail (`smtp.gmail.com`)**, client bắt buộc phải nâng cấp kênh truyền sang **TLS** (qua `STARTTLS` hoặc Implicit TLS) và thực hiện xác thực **SMTP AUTH**.

### 2.2. Mục tiêu dự án (Objectives)
1. **Làm chủ tầng giao thức (Protocol Mastery):** Cài đặt từ đầu (from scratch) một **SMTP Client Engine** giao tiếp trực tiếp qua **TCP Socket** và **TLS Socket**, tuân thủ nghiêm ngặt máy trạng thái (State Machine), cú pháp lệnh/phản hồi và quy tắc xử lý lỗi của **RFC 5321**.
2. **Tích hợp thực tế với Gmail:** Gửi thành công email (văn bản thuần, HTML, đính kèm file chuẩn MIME) qua `smtp.gmail.com` trên cả cổng `587` (`STARTTLS`) và `465` (Implicit TLS) với xác thực hợp lệ.
3. **Kiến trúc phân tán & Chịu lỗi (Fault-Tolerant Architecture):** Tách biệt tầng tiếp nhận yêu cầu (Submission API/CLI) và tầng chuyển phát (Distributed Worker Pool) thông qua hàng đợi bền vững (Persistent Queue), hỗ trợ xử lý đồng thời, cơ chế thử lại thông minh (Exponential Backoff), Dead-Letter Queue (DLQ) và theo dõi trạng thái phân tán.

### 2.3. Phạm vi dự án (Scope)

| Trong phạm vi (In-Scope) | Ngoài phạm vi (Out-of-Scope) |
| :--- | :--- |
| - Bộ máy giao thức SMTP Client trên TCP/TLS Socket (RFC 5321)<br>- Hỗ trợ ESMTP (`EHLO`), `STARTTLS` (RFC 3207), Implicit TLS (RFC 8314)<br>- Xác thực `AUTH PLAIN` / `AUTH LOGIN` (App Password) & tùy chọn `AUTH XOAUTH2`<br>- Đóng gói nội dung thư chuẩn RFC 5322 & MIME (RFC 2045) hỗ trợ UTF-8 và tệp đính kèm<br>- Cơ chế hàng đợi (Queue), Worker Pool đa luồng/đa tiến trình, Retry & Logging | - Không xây dựng Mail Server nhận thư (POP3/IMAP) hoặc Mailbox Storage cho người dùng cuối<br>- Không tự vận hành DNS server riêng hay xử lý anti-spam/DKIM/SPF ở phía nhận (SMTP Server)<br>- Không sử dụng các thư viện SMTP có sẵn như `smtplib` (Python), `javax.mail` (Java), `nodemailer` (Node.js) |

---

## 3. Kết quả nghiên cứu kỹ thuật (Technical Research)

### 3.1. Chuẩn RFC 5321 (Simple Mail Transfer Protocol)
Qua phân tích đặc tả RFC 5321, một SMTP Client chuẩn mực phải đảm bảo các cơ chế cốt lõi sau:

1. **Tách biệt Envelope và Content (Section 2.3.1):**
   - **Envelope (Phong bì):** Định nghĩa qua các lệnh `MAIL FROM:<reverse-path>` và `RCPT TO:<forward-path>`. Dùng để định tuyến và báo lỗi chuyển phát.
   - **Content (Nội dung):** Gửi sau lệnh `DATA`, gồm Header Section (`From`, `To`, `Subject`, `Date`, `Message-ID` theo RFC 5322) và Body (MIME).
2. **Mô hình đối thoại Lock-step & Mở rộng ESMTP (Section 2.1, 2.2):**
   - Client gửi từng lệnh kết thúc bằng `<CRLF>` (`\r\n`), chờ Server trả về mã 3 chữ số (single-line `250 ...` hoặc multi-line `250-...` kết thúc bằng `250 ...`).
   - Ưu tiên dùng `EHLO` thay vì `HELO` để thương lượng các tính năng mở rộng (ví dụ: `SIZE`, `8BITMIME`, `STARTTLS`, `AUTH`, `PIPELINING`).
3. **Tập lệnh tối thiểu & Quy trình giao dịch (Section 3.3, 4.5.1):**
   - Các lệnh bắt buộc hiểu/xử lý: `EHLO`, `HELO`, `MAIL`, `RCPT`, `DATA`, `RSET`, `NOOP`, `QUIT`, `VRFY`.
   - Quy trình gửi chuẩn: `220 Greeting` $\rightarrow$ `EHLO` $\rightarrow$ `MAIL FROM` $\rightarrow$ `RCPT TO` (có thể lặp cho nhiều người nhận trên cùng 1 bản sao dữ liệu) $\rightarrow$ `DATA` (`354`) $\rightarrow$ Nội dung thư + `<CRLF>.<CRLF>` (`250`) $\rightarrow$ `QUIT` (`221`).
4. **Tính trong suốt dữ liệu — Dot-Stuffing (Section 4.5.2):**
   - Vì chuỗi `<CRLF>.<CRLF>` đánh dấu kết thúc phần `DATA`, trước khi gửi bất kỳ dòng nào của nội dung thư bắt đầu bằng dấu chấm `.`, Client **bắt buộc chèn thêm một dấu chấm `.` ở đầu dòng**.
5. **Giới hạn kích thước & Timeout theo từng lệnh (Section 4.5.3):**
   - *Size minimums:* Local-part $\le$ 64 octets, Domain $\le$ 255 octets, Path $\le$ 256 octets, Command/Reply line $\le$ 512 octets, Text line $\le$ 1000 octets (chưa tính dot-stuffing), Recipients buffer $\ge$ 100 địa chỉ.
   - *Per-command Timeouts:* Không đặt 1 timeout chung cho cả phiên mà phải đặt riêng cho từng bước (khuyến nghị RFC: Greeting 5 phút, `MAIL`/`RCPT` 5 phút, `DATA` initiation 2 phút, Data block 3 phút, `DATA` termination 10 phút — tránh timeout giả gây gửi trùng thư).
6. **Phân loại mã phản hồi (Section 4.2.1):**
   - `2yz` (Positive Completion): Thành công.
   - `3yz` (Positive Intermediate): Chấp nhận phần đầu, chờ dữ liệu tiếp (`354` sau `DATA`, `334` trong `AUTH`).
   - `4yz` (Transient Negative): Lỗi tạm thời (`421`, `450`, `451`, `452`) $\rightarrow$ **Đưa vào hàng đợi để retry**.
   - `5yz` (Permanent Negative): Lỗi vĩnh viễn (`500`, `501`, `503`, `535`, `550`, `554`) $\rightarrow$ **Hủy giao dịch, đưa vào DLQ/Báo lỗi**.
   - *Đặc biệt (Section 3.8):* Nếu kết nối TCP bị ngắt đột ngột giữa chừng, Client phải xem như nhận mã `451` (lỗi tạm thời) để kích hoạt cơ chế retry.

### 3.2. Yêu cầu kết nối tới Gmail SMTP Server (`smtp.gmail.com`)
Gmail đóng vai trò là một **Message Submission Agent (MSA)** hiện đại (kết hợp RFC 5321, RFC 6409 và RFC 8314), với các yêu cầu kỹ thuật bắt buộc:

| Tham số | Port 587 (Khuyến nghị - Explicit TLS) | Port 465 (Implicit TLS) |
| :--- | :--- | :--- |
| **Hostname** | `smtp.gmail.com` | `smtp.gmail.com` |
| **Chuẩn áp dụng** | RFC 6409 + RFC 3207 (`STARTTLS`) | RFC 8314 (`submissions`) |
| **Cơ chế kết nối** | Mở TCP Socket thuần $\rightarrow$ nhận `220` $\rightarrow$ `EHLO` $\rightarrow$ `STARTTLS` $\rightarrow$ nhận `220` $\rightarrow$ nâng cấp TCP Socket thành TLS Socket $\rightarrow$ gửi lại `EHLO` | Thực hiện TLS Handshake **ngay khi kết nối TCP**, mọi lệnh SMTP (kể cả `220` và `EHLO` đầu tiên) đều nằm trong kênh mã hóa TLS |
| **Xác thực (RFC 4954)** | Bắt buộc sau khi thiết lập TLS. Hỗ trợ `AUTH PLAIN`, `AUTH LOGIN`, `AUTH XOAUTH2` | Bắt buộc sau khi thiết lập TLS. Hỗ trợ `AUTH PLAIN`, `AUTH LOGIN`, `AUTH XOAUTH2` |
| **Thông tin đăng nhập** | **App Password** (16 ký tự, yêu cầu bật 2FA/2SV trên tài khoản Google) hoặc **OAuth 2.0 Access Token** (Google không cho dùng mật khẩu chính dạng plain-text) | Tương tự Port 587 |

> [!IMPORTANT]
> **Lưu ý về Socket & TLS:** Khi nâng cấp kết nối trên Port 587 bằng `STARTTLS`, sau khi nâng cấp sang TLS thành công, RFC 3207 yêu cầu Client **phải xóa mọi thông tin capability cũ** và gửi lại lệnh `EHLO` mới trên kênh đã mã hóa để nhận danh sách extension hợp lệ (khi đó `AUTH` mới xuất hiện).

### 3.3. Ánh xạ vào bài toán Hệ thống phân tán (Distributed Systems Perspective)
Để dự án đáp ứng trọn vẹn chiều sâu của môn **Distributed Systems**, các nguyên lý sau được tích hợp trực tiếp vào thiết kế:
- **Loose Coupling & Store-and-Forward (RFC 5321 §4.5.4):** Tách quá trình *nhận yêu cầu gửi mail* khỏi quá trình *kết nối socket gửi tới Gmail*. Nếu `smtp.gmail.com` chậm hoặc mạng client gián đoạn, hệ thống vẫn nhận request tức thì (`202 Accepted`) và đảm bảo không mất thư nhờ hàng đợi bền vững (Durable Queue).
- **Delivery Semantics & Idempotency:** Hệ thống hướng tới ngữ nghĩa **At-least-once delivery**. Đồng thời xử lý bài toán *nghi vấn trùng lặp* khi rớt mạng ngay sau lúc gửi `<CRLF>.<CRLF>` (trước khi nhận `250 OK` — vùng bất định theo RFC 5321 §4.5.3.2.6 & §6.1) thông qua `Message-ID` duy nhất và bảng trạng thái giao dịch (Transaction State Log).
- **Fault Tolerance & Backpressure:** Phân tách rạch ròi lỗi `4xx`/network timeout (Retry với **Exponential Backoff + Jitter**) và lỗi `5xx` (chuyển sang **Dead-Letter Queue**). Áp dụng **Rate Limiter** để tránh bị Gmail khóa tạm thời vì gửi dồn dập.
- **Horizontal Scalability:** Kiến trúc Worker Pool cho phép chạy nhiều **SMTP Worker Node** song song, cùng tiêu thụ công việc từ hàng đợi chung (Competing Consumers pattern).

---

## 4. Kiến trúc hệ thống (System Architecture)

### 4.1. Sơ đồ kiến trúc tổng thể (High-Level Architecture)

```mermaid
flowchart TD
    subgraph Clients["Client Layer"]
        CLI["CLI Tool"]
        WebUI["Web Dashboard / Form"]
    end

    subgraph CoreAPI["Submission & Control Plane"]
        API["Submission Service (REST API)"]
        Composer["RFC 5322 & MIME Composer"]
        Tracker["State Store (Message Status & Audit Log)"]
    end

    subgraph DistQueue["Distributed Messaging Layer"]
        MQ["Persistent Task Queue (Pending Jobs)"]
        RetryQ["Delayed Retry Queue (Backoff Scheduler)"]
        DLQ["Dead-Letter Queue (Permanent Failures)"]
    end

    subgraph WorkerPool["Distributed Worker Nodes (Socket Engine)"]
        W1["SMTP Worker #1"]
        W2["SMTP Worker #2"]
        WN["SMTP Worker #N"]
        subgraph Engine["Socket-based SMTP Client Engine"]
            FSM["SMTP State Machine & Coordinator"]
            Codec["Command/Reply Codec & Dot-Stuffing"]
            Net["Raw TCP Socket + TLS Wrapper (587/465)"]
        end
    end

    ExtMail["Gmail SMTP Server (smtp.gmail.com:587 / 465)"]

    CLI --> API
    WebUI --> API
    API --> Composer
    Composer --> Tracker
    Composer --> MQ

    MQ --> W1
    MQ --> W2
    MQ --> WN
    W1 -.-> Engine
    W2 -.-> Engine
    WN -.-> Engine

    Net <-->|"TCP / TLS + ESMTP"| ExtMail

    FSM -->|"250 OK (Success)"| Tracker
    FSM -->|"4xx / Timeout (Transient)"| RetryQ
    RetryQ -->|"Due for Retry"| MQ
    FSM -->|"5xx / Max Retries (Permanent)"| DLQ
    DLQ --> Tracker
```

### 4.2. Phân rã các thành phần (Component Breakdown)

1. **Submission Service & RFC 5322/MIME Composer:**
   - Tiếp nhận yêu cầu gửi thư (người gửi, danh sách người nhận `To`/`Cc`/`Bcc`, tiêu đề, nội dung Text/HTML, tệp đính kèm).
   - Chuẩn hóa tiêu đề (`From`, `To`, `Subject` mã hóa RFC 2047 nếu có tiếng Việt UTF-8, `Date` chuẩn RFC 5322, sinh `Message-ID` duy nhất).
   - Đóng gói MIME multipart (`multipart/mixed`, `multipart/alternative`) và mã hóa Base64 / Quoted-Printable, đảm bảo mỗi dòng không vượt quá giới hạn 998 ký tự + `<CRLF>` (tổng $\le$ 1000 octets theo RFC 5321 §4.5.3.1.6).
2. **Distributed Queue & Retry Scheduler:**
   - Lưu trữ bền vững (Durable Storage) các tác vụ gửi mail gồm *Envelope* + *Serialized RFC 5322 Payload* + *Metadata* (`attempt_count`, `next_retry_at`, `trace_id`).
   - Áp dụng thuật toán **Exponential Backoff with Jitter** cho lỗi `4xx`/mất kết nối: ví dụ $t_{wait} = \min(T_{max}, T_{base} \cdot 2^{attempt}) + \text{random}(0, J)$.
   - Chuyển tác vụ sang **Dead-Letter Queue (DLQ)** khi gặp lỗi `5xx` (sai địa chỉ, sai xác thực, vượt kích thước) hoặc hết số lần retry tối đa.
3. **Socket-Based SMTP Client Engine (Trọng tâm kỹ thuật):**
   - **Transport Adapter:** Quản lý vòng đời TCP Socket (`AF_INET`/`AF_INET6`), thiết lập per-command socket timeout, hỗ trợ khởi tạo TLS trực tiếp (Port 465) hoặc nâng cấp socket giữa phiên qua `STARTTLS` (Port 587).
   - **Protocol Codec & Transparency:** Đọc dòng theo buffer tới `<CRLF>`, phân tích mã 3 chữ số và multi-line reply (dấu `-` ở vị trí thứ 4 như `250-SIZE` so với khoảng trắng `250 OK`). Thực hiện **Dot-stuffing** khi stream dữ liệu `DATA`.
   - **Authentication Module:** Mã hóa Base64 thông tin xác thực cho `AUTH PLAIN` ($\text{\textbackslash 0user\textbackslash 0password}$), `AUTH LOGIN` (challenge-response `334`), hoặc `AUTH XOAUTH2`.
   - **Finite State Machine (FSM):** Đảm bảo trình tự lệnh hợp lệ, từ chối chuyển trạng thái sai, và dọn dẹp kết nối bằng `RSET`/`QUIT` khi hủy giao dịch.
4. **State Store & Observability Logger:**
   - Lưu lịch sử trạng thái từng email (`QUEUED` $\rightarrow$ `PROCESSING` $\rightarrow$ `RETRYING` $\rightarrow$ `DELIVERED` / `FAILED`).
   - Ghi lại toàn bộ **Protocol Transcript** (`C:` / `S:`) phục vụ kiểm chứng và demo đồ án, đồng thời tự động che (mask/redact) chuỗi Base64 chứa mật khẩu/token trong câu lệnh `AUTH`.

### 4.3. Luồng giao tiếp với Gmail qua Port 587 (`STARTTLS`)

```mermaid
sequenceDiagram
    autonumber
    participant W as SMTP Worker (Socket Client)
    participant G as smtp.gmail.com:587

    W->>G: TCP 3-Way Handshake
    G-->>W: 220 smtp.gmail.com ESMTP ready
    W->>G: EHLO client.localdomain\r\n
    G-->>W: 250-smtp.gmail.com at your service<br/>250-SIZE 35882577<br/>250-8BITMIME<br/>250-STARTTLS<br/>250 SMTPUTF8

    W->>G: STARTTLS\r\n
    G-->>W: 220 2.0.0 Ready to start TLS
    Note over W,G: TLS Handshake & Certificate Verification (Wrap TCP Socket)

    W->>G: EHLO client.localdomain\r\n
    G-->>W: 250-smtp.gmail.com at your service<br/>250-SIZE 35882577<br/>250-AUTH LOGIN PLAIN XOAUTH2 ...<br/>250 SMTPUTF8

    W->>G: AUTH PLAIN <base64(\0user\0app_password)>\r\n
    G-->>W: 235 2.7.0 Accepted

    W->>G: MAIL FROM:<sender@gmail.com>\r\n
    G-->>W: 250 2.1.0 OK
    W->>G: RCPT TO:<recipient@domain.com>\r\n
    G-->>W: 250 2.1.5 OK
    W->>G: DATA\r\n
    G-->>W: 354 Go ahead

    W->>G: Headers + MIME Body (with Dot-Stuffing)\r\n.\r\n
    G-->>W: 250 2.0.0 OK (Queue ID)

    W->>G: QUIT\r\n
    G-->>W: 221 2.0.0 closing connection
    W->>G: TCP Close
```

### 4.4. Máy trạng thái hữu hạn của SMTP Client (Client FSM)

```mermaid
stateDiagram-v2
    [*] --> DISCONNECTED
    DISCONNECTED --> TCP_CONNECTED: "TCP Connect + 220 Greeting"
    DISCONNECTED --> RETRY_OR_FAIL: "Connect Error / 554"

    TCP_CONNECTED --> EHLO_INIT: "Send EHLO (fallback HELO)"
    EHLO_INIT --> TLS_HANDSHAKE: "Port 587 + Send STARTTLS (220)"
    DISCONNECTED --> TLS_HANDSHAKE: "Port 465 (Implicit TLS)"

    TLS_HANDSHAKE --> EHLO_SECURE: "Re-send EHLO over TLS"
    EHLO_SECURE --> AUTHENTICATED: "AUTH PLAIN / LOGIN / XOAUTH2 (235)"
    EHLO_SECURE --> RETRY_OR_FAIL: "Auth Error (535 / 454)"

    AUTHENTICATED --> MAIL_INIT: "MAIL FROM (250)"
    MAIL_INIT --> RCPT_COLLECT: "RCPT TO (250 / 251)"
    RCPT_COLLECT --> RCPT_COLLECT: "More RCPT TO"
    RCPT_COLLECT --> DATA_WAIT: "DATA (354)"

    DATA_WAIT --> DATA_STREAM: "Send Headers + Body + CRLF.CRLF"
    DATA_STREAM --> TX_COMPLETE: "250 OK"
    DATA_STREAM --> RETRY_OR_FAIL: "4xx / 5xx / Socket Drop (treat as 451)"
    MAIL_INIT --> AUTHENTICATED: "RSET (250) on Abort"
    RCPT_COLLECT --> AUTHENTICATED: "RSET (250) on Abort"

    TX_COMPLETE --> MAIL_INIT: "Next Queued Email (Connection Reuse)"
    TX_COMPLETE --> CLOSING: "QUIT (221)"
    RETRY_OR_FAIL --> CLOSING: "QUIT (221) or Socket Close"
    CLOSING --> [*]
```

---

## 5. Đề xuất Công nghệ & Kế hoạch triển khai

### 5.1. Đề xuất Tech Stack (Tech Stack Options)

> [!WARNING]
> Để thỏa mãn yêu cầu **"Socket based communications"** của giảng viên, toàn bộ phần giao tiếp mạng và giao thức SMTP phải tự cài đặt trên tầng `Socket` + `TLS`, **tuyệt đối không gọi** `smtplib`, `nodemailer`, `javax.mail`, `net/smtp`.

| Thành phần | Phương án A: Python (Khuyến nghị nếu ưu tiên tốc độ phát triển & kiểm thử) | Phương án B: Go / Java (Khuyến nghị nếu nhấn mạnh Concurrency/Systems) |
| :--- | :--- | :--- |
| **Socket & TLS Layer** | `socket` + `ssl` (Python stdlib) | Go: `net` + `crypto/tls` / Java: `Socket` + `SSLSocketFactory` |
| **API & Dashboard** | FastAPI + Web UI nhẹ (HTMX / React) | Go: Gin/Fiber / Java: Spring Boot |
| **Queue & State Store** | Redis (Task Queue + Delayed Retry ZSET) + SQLite/PostgreSQL (Audit & Status) | Redis / RabbitMQ + PostgreSQL |
| **Containerization** | Docker Compose (API + N Workers + Redis + DB + Local Mock SMTP Server) | Tương tự |

### 5.2. Kế hoạch triển khai theo giai đoạn (Roadmap — 5 Tuần)
- **Tuần 1 — Thiết kế & Protocol Core (Socket Codec + FSM):** Xây dựng TCP Socket client, bộ đọc/ghi theo dòng `<CRLF>`, parser mã phản hồi multi-line, FSM cơ bản, kiểm thử với Local Mock SMTP Server (hoặc Netcat/Python mock server).
- **Tuần 2 — Bảo mật TLS & Kết nối Gmail:** Cài đặt `STARTTLS` (587), Implicit TLS (465), `AUTH PLAIN` / `AUTH LOGIN` (App Password), Dot-stuffing, kiểm thử gửi mail thật tới Gmail.
- **Tuần 3 — RFC 5322 & MIME Composer:** Hỗ trợ tiêu đề tiếng Việt (UTF-8 / RFC 2047), HTML body, đính kèm file (Base64), nhiều người nhận (`To`/`Cc`/`Bcc` — `Bcc` chỉ nằm ở `RCPT TO`, không đưa vào header theo RFC 5321 §7.2).
- **Tuần 4 — Tầng Hệ thống phân tán:** Triển khai Persistent Queue, Multi-Worker Pool, Per-command Timeouts, Retry với Exponential Backoff + Jitter, DLQ và Web/CLI theo dõi trạng thái + Protocol Trace.
- **Tuần 5 — Kiểm thử chịu lỗi (Fault Injection) & Hoàn thiện báo cáo:** Mô phỏng server trả lỗi `421`/`451`/`550`, ngắt mạng giữa chừng khi đang stream `DATA`, đo đạc throughput của Worker Pool, đóng gói Docker Compose và viết báo cáo.

### 5.3. Rủi ro kỹ thuật & Biện pháp xử lý (Risks & Mitigations)

| Rủi ro | Nguyên nhân | Biện pháp giảm thiểu |
| :--- | :--- | :--- |
| **Gmail từ chối đăng nhập (`535 5.7.8`)** | Google đã tắt "Less Secure Apps", không cho dùng mật khẩu chính | Dùng **App Password** (16 ký tự kèm 2FA) cho demo nhanh, hoặc cài đặt thêm luồng **OAuth 2.0 (`XOAUTH2`)** |
| **Bị kẹt hoặc treo kết nối (Deadlock/Hang)** | Đọc thiếu `\r\n` ở multi-line reply hoặc thiếu timeout trên socket | Dùng bộ đọc buffered line-by-line nghiêm ngặt và cài đặt `socket.settimeout()` riêng cho từng giai đoạn lệnh theo RFC 5321 §4.5.3.2 |
| **Mất dữ liệu hoặc gửi trùng thư** | Worker crash giữa lúc đang gửi hoặc timeout ngay sau `<CRLF>.<CRLF>` | Lưu trạng thái theo từng pha trong State Store, đánh dấu lock theo worker (visibility timeout), lưu `Message-ID` |
| **Gmail chặn vì gửi quá nhanh (Rate Limit)** | Nhiều Worker bắn request đồng thời vào 1 tài khoản Gmail | Thêm Token Bucket Rate Limiter ở tầng Worker và tái sử dụng kết nối (connection reuse) cho nhiều giao dịch trên 1 phiên SMTP |

### 5.4. Chiến lược kiểm thử & Demo (Testing & Evaluation)
1. **Unit Tests:** Kiểm thử parser multi-line reply, hàm Dot-stuffing (dòng chỉ có `.`, dòng bắt đầu bằng `..`), MIME encoder, và chuyển trạng thái FSM.
2. **Fault-Injection Tests (với Custom Mock SMTP Server):** Chủ động giả lập các kịch bản khó tái tạo trên Gmail thật như: `421 Service not available`, ngắt TCP giữa lệnh `DATA` (kiểm tra xử lý như `451` và retry thành công khi server lên lại), `550 User unknown` (kiểm tra chuyển thẳng vào DLQ không retry).
3. **End-to-End Live Test:** Gửi email chứa Unicode tiếng Việt, HTML và file đính kèm tới nhiều địa chỉ qua `smtp.gmail.com` (cả Port 587 và 465), hiển thị trực tiếp **SMTP Protocol Transcript (`C:` / `S:`)** trên giao diện quản trị để giảng viên kiểm chứng giao tiếp socket thực tế.
