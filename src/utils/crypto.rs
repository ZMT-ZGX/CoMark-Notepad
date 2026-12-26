use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{Hmac, Mac};
use rand::RngCore;
use scrypt::{scrypt, Params};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::config::MAX_PASSWORD_LENGTH;
use crate::utils::now_sec_f64;

type HmacSha256 = Hmac<Sha256>;

/// Truncate a string at `max_units` UTF-16 code units without splitting a surrogate pair.
pub fn truncate_utf16(s: &str, max_units: usize) -> &str {
    let mut units = 0;
    for (idx, ch) in s.char_indices() {
        let len = ch.len_utf16();
        if units + len > max_units {
            return &s[..idx];
        }
        units += len;
    }
    s
}

pub fn generate_id() -> String {
    let mut bytes = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes) // 16 chars
}

pub fn generate_user_code() -> String {
    let mut bytes = [0u8; 6];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes) // 8 chars
}

pub fn generate_invite_token() -> String {
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes) // 22 chars
}

fn to_base36(mut n: u64) -> String {
    if n == 0 {
        return "0".to_string();
    }
    const CHARS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut buf = Vec::with_capacity(16);
    while n > 0 {
        buf.push(CHARS[(n % 36) as usize]);
        n /= 36;
    }
    buf.reverse();
    String::from_utf8(buf).expect("base36 is valid utf8")
}

pub fn hmac_sha256_hex(secret: &str, data: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC can take key of any size");
    mac.update(data.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub fn sign_session_token(secret: &str, user_id: &str, expires_in_days: u64) -> String {
    let expires_at = (now_sec_f64() + (expires_in_days as f64) * 86400.0).floor() as u64;
    let ts = to_base36(expires_at);
    let sig = hmac_sha256_hex(secret, &format!("{user_id}.{ts}"));
    format!("{user_id}.{ts}.{sig}")
}

pub fn verify_session_token_with_expiry(secret: &str, token: &str) -> Option<(String, i64)> {
    if token.is_empty() {
        return None;
    }
    let mut parts = token.split('.');
    let user_id = parts.next()?;
    let ts_str = parts.next()?;
    let sig = parts.next()?;
    if parts.next().is_some() || user_id.is_empty() || ts_str.is_empty() || sig.is_empty() {
        return None;
    }
    let expires_at = i64::from_str_radix(ts_str, 36).ok()?;
    if expires_at < 0 || now_sec_f64() > expires_at as f64 {
        return None;
    }
    if sig.len() != 64 || !sig.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let expected = hmac_sha256_hex(secret, &format!("{user_id}.{ts_str}"));
    if sig.len() != expected.len() {
        return None;
    }
    if bool::from(sig.as_bytes().ct_eq(expected.as_bytes())) {
        Some((user_id.to_string(), expires_at))
    } else {
        None
    }
}

pub fn constant_time_sha256_eq(a: &str, b: &str) -> bool {
    let da = Sha256::digest(a.as_bytes());
    let db = Sha256::digest(b.as_bytes());
    bool::from(da.ct_eq(&db))
}

/// Hash password using exact Node.js `crypto.scrypt` defaults (N=16384, r=8, p=1, dkLen=64).
pub fn hash_password_sync(password: &str) -> Result<Option<String>, String> {
    if password.is_empty() {
        return Ok(None);
    }
    let pw = truncate_utf16(password, MAX_PASSWORD_LENGTH);
    let mut salt = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let params = Params::new(14, 8, 1, 64).map_err(|e| e.to_string())?;
    let mut derived = [0u8; 64];
    scrypt(pw.as_bytes(), &salt, &params, &mut derived).map_err(|e| e.to_string())?;
    Ok(Some(format!(
        "scrypt:{}:{}",
        hex::encode(salt),
        hex::encode(derived)
    )))
}

pub async fn hash_password(password: String) -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(move || hash_password_sync(&password))
        .await
        .map_err(|e| e.to_string())?
}

pub fn verify_password_sync(password: &str, stored: &str) -> bool {
    if stored.is_empty() {
        return false;
    }
    let mut parts = stored.split(':');
    let algo = match parts.next() {
        Some(v) => v,
        None => return false,
    };
    let salt_hex = match parts.next() {
        Some(v) => v,
        None => return false,
    };
    let hash_hex = match parts.next() {
        Some(v) => v,
        None => return false,
    };
    if parts.next().is_some() || algo != "scrypt" {
        return false;
    }
    let salt = match hex::decode(salt_hex) {
        Ok(s) if s.len() <= 128 => s,
        _ => return false,
    };
    let expected = match hex::decode(hash_hex) {
        Ok(h) if !h.is_empty() && h.len() <= 256 => h,
        _ => return false,
    };
    let pw = truncate_utf16(password, MAX_PASSWORD_LENGTH);
    let params = match Params::new(14, 8, 1, expected.len()) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let mut derived = vec![0u8; expected.len()];
    if scrypt(pw.as_bytes(), &salt, &params, &mut derived).is_err() {
        return false;
    }
    bool::from(derived.ct_eq(&expected))
}

pub async fn verify_password(password: String, stored: String) -> bool {
    tokio::task::spawn_blocking(move || verify_password_sync(&password, &stored))
        .await
        .unwrap_or(false)
}
