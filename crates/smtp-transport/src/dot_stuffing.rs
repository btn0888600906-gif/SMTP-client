/// Applies RFC 5321 Section 4.5.2 Transparency (Dot-Stuffing) to message content:
/// 1. Normalizes line endings (`\r\n`, `\n`, `\r`) to strict `<CRLF>` (`\r\n`).
/// 2. Any line beginning with `.` has an extra `.` prepended (`..`).
/// 3. Terminates the entire stream with `<CRLF>.<CRLF>`.
pub fn dot_stuff_payload(raw_payload: &str) -> Vec<u8> {
    let mut out = String::with_capacity(raw_payload.len() + 64);

    // Normalize `\r\n` and bare `\r` into `\n` first, then emit strict `\r\n`.
    let normalized = raw_payload.replace("\r\n", "\n").replace('\r', "\n");

    for line in normalized.split('\n') {
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
        out.push_str("\r\n");
    }

    // Ensure termination sequence `<CRLF>.<CRLF>`.
    out.push_str(".\r\n");
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dot_stuffs_leading_periods_and_terminates() {
        let input = "Hello\n.single dot\n..double dot\r\n.\r\nEnd";
        let stuffed = String::from_utf8(dot_stuff_payload(input)).unwrap();
        assert!(stuffed.contains("..single dot\r\n"));
        assert!(stuffed.contains("...double dot\r\n"));
        assert!(stuffed.contains("\r\n..\r\n"));
        assert!(stuffed.ends_with("End\r\n.\r\n"));
    }
}
