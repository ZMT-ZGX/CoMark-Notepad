pub const MAX_CLOSE_REASON_BYTES: usize = 123;

/// Truncate a WebSocket close reason strictly on a UTF-8 char boundary
/// so it never exceeds RFC 6455's 123-byte limit.
pub fn truncate_close_reason(reason: &str) -> String {
    if reason.len() <= MAX_CLOSE_REASON_BYTES {
        return reason.to_string();
    }
    let mut end = MAX_CLOSE_REASON_BYTES;
    while end > 0 && !reason.is_char_boundary(end) {
        end -= 1;
    }
    reason[..end].to_string()
}
