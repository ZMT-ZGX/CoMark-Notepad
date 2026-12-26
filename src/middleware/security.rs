use std::collections::{HashMap, VecDeque};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use parking_lot::Mutex;
use percent_encoding::percent_decode_str;
use serde_json::json;
use url::Url;

use crate::config::INVALID_PUBLIC_ORIGIN_SENTINEL;
use crate::utils::crypto::constant_time_sha256_eq;

/// Request extension holding resolved authenticated user code (never blocks).
#[derive(Debug, Clone)]
pub struct AuthContext {
    pub user_id: Option<String>,
}

/// RFC 6265 §5.4 cookie parser: first occurrence of a cookie name wins.
pub fn parse_cookies(cookie_header: Option<&str>) -> HashMap<String, String> {
    let mut result = HashMap::new();
    let Some(header) = cookie_header else {
        return result;
    };
    for pair in header.split(';') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() || result.contains_key(key) {
            continue;
        }
        let raw_val = v.trim();
        let decoded = percent_decode_str(raw_val)
            .decode_utf8()
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| raw_val.to_string());
        result.insert(key.to_string(), decoded);
    }
    result
}

/// Parse repeated Cookie header fields in order (RFC 6265 §5.4 first-wins, HTTP/2 RFC 9113).
pub fn parse_cookies_from_headers(headers: &HeaderMap) -> HashMap<String, String> {
    let mut result = HashMap::new();
    for val in headers.get_all(axum::http::header::COOKIE) {
        let Ok(header) = val.to_str() else {
            continue;
        };
        for pair in header.split(';') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            let key = k.trim();
            if key.is_empty() || result.contains_key(key) {
                continue;
            }
            let raw_val = v.trim();
            let decoded = percent_decode_str(raw_val)
                .decode_utf8()
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| raw_val.to_string());
            result.insert(key.to_string(), decoded);
        }
    }
    result
}

pub fn is_admin(headers: &HeaderMap, expected_admin_token: Option<&str>) -> bool {
    let Some(expected) = expected_admin_token.filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(provided) = headers
        .get("x-admin-token")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    constant_time_sha256_eq(provided, expected)
}

pub fn extract_pad_tokens(headers: &HeaderMap) -> Vec<String> {
    let mut tokens = Vec::new();
    for val in headers.get_all("x-pad-token") {
        if let Ok(raw) = val.to_str() {
            for part in raw.split(',') {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    tokens.push(trimmed.to_string());
                }
            }
        }
    }
    tokens
}

pub fn is_private_ip(hostname: &str) -> bool {
    let mut h = hostname
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if h.get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("::ffff:"))
    {
        h = &h[7..];
    }

    // Handle WHATWG-normalized hex IPv6-mapped IPv4 (e.g. "c0a8:101" -> "192.168.1.1")
    let decoded_v4: Option<Ipv4Addr> = if let Some((hi_s, lo_s)) = h.split_once(':') {
        if !lo_s.contains(':') && hi_s.len() <= 4 && lo_s.len() <= 4 {
            if let (Ok(hi), Ok(lo)) = (u16::from_str_radix(hi_s, 16), u16::from_str_radix(lo_s, 16))
            {
                Some(Ipv4Addr::new(
                    (hi >> 8) as u8,
                    (hi & 0xFF) as u8,
                    (lo >> 8) as u8,
                    (lo & 0xFF) as u8,
                ))
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    if h.eq_ignore_ascii_case("localhost") || h == "::1" {
        return true;
    }

    if let Some(v4) = decoded_v4.or_else(|| h.parse::<Ipv4Addr>().ok()) {
        let [a, b, _, _] = v4.octets();
        return a == 127
            || a == 10
            || (a == 172 && (16..=31).contains(&b))
            || (a == 192 && b == 168);
    }

    if let Ok(v6) = h.parse::<Ipv6Addr>() {
        if v6.is_loopback() {
            return true;
        }
        if let Some(v4) = v6.to_ipv4_mapped() {
            let [a, b, _, _] = v4.octets();
            return a == 127
                || a == 10
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168);
        }
        let seg0 = v6.segments()[0];
        // fc00::/7 (unique local: fc00..=fdff) or fe80::/10 (link-local: fe80..=febf)
        return (seg0 & 0xFE00) == 0xFC00 || (seg0 & 0xFFC0) == 0xFE80;
    }

    false
}

pub fn is_allowed_origin(origin: &str, explicit_public_origin: Option<&str>) -> bool {
    if origin.is_empty() || origin == "null" {
        return false;
    }
    if let Some(explicit) = explicit_public_origin {
        if explicit == INVALID_PUBLIC_ORIGIN_SENTINEL {
            return false;
        }
        return origin == explicit;
    }
    let Ok(parsed) = Url::parse(origin) else {
        return false;
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return false;
    }
    if let Some(host) = parsed.host_str() {
        return is_private_ip(host);
    }
    false
}

pub fn extract_origin_from_referer(referer: &str) -> Option<String> {
    let parsed = Url::parse(referer).ok()?;
    let origin = parsed.origin().ascii_serialization();
    if origin == "null" {
        None
    } else {
        Some(origin)
    }
}

pub fn check_origin_headers(
    method: &Method,
    path: &str,
    headers: &HeaderMap,
    explicit_public_origin: Option<&str>,
) -> Result<(), Response> {
    if method == Method::GET || method == Method::HEAD || method == Method::OPTIONS {
        return Ok(());
    }
    if let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) {
        if is_allowed_origin(origin, explicit_public_origin) {
            return Ok(());
        }
    } else {
        if path == "/api/auth/register" || path == "/auth/register" {
            return Ok(());
        }
        if let Some(referer) = headers.get("referer").and_then(|v| v.to_str().ok()) {
            if let Some(ref_origin) = extract_origin_from_referer(referer) {
                if is_allowed_origin(&ref_origin, explicit_public_origin) {
                    return Ok(());
                }
            }
        }
    }
    Err((
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "Invalid origin" })),
    )
        .into_response())
}

// ── Rate limiter (matching express-rate-limit standardHeaders) ──────────────

const MAX_RATE_LIMIT_BUCKETS: usize = 20_000;
const SWEEP_MIN_INTERVAL: Duration = Duration::from_secs(5);

struct Bucket {
    count: usize,
    reset_at: Instant,
}

struct RateLimiterInner {
    buckets: HashMap<String, Bucket>,
    order: VecDeque<(String, Instant)>,
    last_sweep: Instant,
}

#[derive(Clone)]
pub struct RateLimiter {
    window: Duration,
    max: usize,
    error_message: &'static str,
    inner: Arc<Mutex<RateLimiterInner>>,
}

impl RateLimiter {
    pub fn new(window_ms: u64, max: usize, error_message: &'static str) -> Self {
        Self {
            window: Duration::from_millis(window_ms),
            max,
            error_message,
            inner: Arc::new(Mutex::new(RateLimiterInner {
                buckets: HashMap::new(),
                order: VecDeque::new(),
                last_sweep: Instant::now(),
            })),
        }
    }

    /// Returns Ok((limit, remaining, reset_secs)) or Err(429 Response).
    pub fn check(&self, key: &str) -> Result<(usize, usize, u64), Response> {
        let now = Instant::now();
        let mut inner = self.inner.lock();
        if inner.buckets.len() >= MAX_RATE_LIMIT_BUCKETS
            && now.saturating_duration_since(inner.last_sweep) >= SWEEP_MIN_INTERVAL
        {
            inner.last_sweep = now;
            inner.buckets.retain(|_, b| b.reset_at > now);
            let live: HashMap<String, Instant> = inner
                .buckets
                .iter()
                .map(|(k, b)| (k.clone(), b.reset_at))
                .collect();
            inner.order.retain(|(k, r)| live.get(k) == Some(r));
        }

        let needs_reset = inner
            .buckets
            .get(key)
            .is_none_or(|entry| now >= entry.reset_at);
        let (count, reset_at) = if needs_reset {
            inner.buckets.remove(key);
            while inner.buckets.len() >= MAX_RATE_LIMIT_BUCKETS {
                if let Some((oldest, queued_reset)) = inner.order.pop_front() {
                    if inner
                        .buckets
                        .get(&oldest)
                        .is_some_and(|b| b.reset_at == queued_reset)
                    {
                        inner.buckets.remove(&oldest);
                    }
                } else {
                    break;
                }
            }
            let new_reset = now + self.window;
            let k = key.to_string();
            inner.order.push_back((k.clone(), new_reset));
            inner.buckets.insert(
                k,
                Bucket {
                    count: 1,
                    reset_at: new_reset,
                },
            );
            if inner.order.len() > MAX_RATE_LIMIT_BUCKETS * 2 {
                let live: HashMap<String, Instant> = inner
                    .buckets
                    .iter()
                    .map(|(k, b)| (k.clone(), b.reset_at))
                    .collect();
                inner.order.retain(|(k, r)| live.get(k) == Some(r));
            }
            (1usize, new_reset)
        } else {
            let entry = inner.buckets.get_mut(key).unwrap();
            entry.count += 1;
            (entry.count, entry.reset_at)
        };

        let reset_secs = reset_at.saturating_duration_since(now).as_secs().max(1);
        let window_secs = self.window.as_secs().max(1);
        if count > self.max {
            let mut resp = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": self.error_message })),
            )
                .into_response();
            attach_rate_headers_full(resp.headers_mut(), self.max, 0, reset_secs, window_secs);
            if let Ok(v) = HeaderValue::from_str(&reset_secs.to_string()) {
                resp.headers_mut()
                    .insert(axum::http::header::RETRY_AFTER, v);
            }
            return Err(resp);
        }
        Ok((self.max, self.max - count, reset_secs))
    }

    pub fn window_secs(&self) -> u64 {
        self.window.as_secs().max(1)
    }
}

pub fn attach_rate_headers(
    headers: &mut HeaderMap,
    limit: usize,
    remaining: usize,
    reset_secs: u64,
) {
    if let Ok(v) = HeaderValue::from_str(&limit.to_string()) {
        headers.insert("ratelimit-limit", v);
    }
    if let Ok(v) = HeaderValue::from_str(&remaining.to_string()) {
        headers.insert("ratelimit-remaining", v);
    }
    if let Ok(v) = HeaderValue::from_str(&reset_secs.to_string()) {
        headers.insert("ratelimit-reset", v);
    }
}

pub fn attach_rate_headers_full(
    headers: &mut HeaderMap,
    limit: usize,
    remaining: usize,
    reset_secs: u64,
    window_secs: u64,
) {
    attach_rate_headers(headers, limit, remaining, reset_secs);
    if let Ok(v) = HeaderValue::from_str(&format!("{limit};w={window_secs}")) {
        headers.insert("ratelimit-policy", v);
    }
}

#[derive(Clone)]
pub struct RateLimiters {
    pub general: RateLimiter,
    pub delete: RateLimiter,
    pub upload: RateLimiter,
    pub register: RateLimiter,
    pub write: RateLimiter,
    pub unlock: RateLimiter,
    pub public_pad_create: RateLimiter,
    pub clear_files: RateLimiter,
    pub redeem_invite: RateLimiter,
    pub create_invite: RateLimiter,
    pub convert: RateLimiter,
    pub redeem_passphrase: RateLimiter,
    pub members_admin: RateLimiter,
}

impl RateLimiters {
    pub fn new() -> Self {
        Self {
            general: RateLimiter::new(
                15 * 60 * 1000,
                300,
                "Too many requests, please try again later.",
            ),
            delete: RateLimiter::new(15 * 60 * 1000, 10, "Too many delete requests."),
            upload: RateLimiter::new(15 * 60 * 1000, 20, "Too many uploads."),
            register: RateLimiter::new(15 * 60 * 1000, 10, "Too many registration attempts."),
            write: RateLimiter::new(60 * 1000, 60, "Too many write requests."),
            unlock: RateLimiter::new(
                15 * 60 * 1000,
                20,
                "Too many unlock attempts. Please try again later.",
            ),
            public_pad_create: RateLimiter::new(
                15 * 60 * 1000,
                5,
                "Too many public pad creations.",
            ),
            clear_files: RateLimiter::new(15 * 60 * 1000, 5, "Too many clear-all attempts."),
            redeem_invite: RateLimiter::new(15 * 60 * 1000, 20, "Too many redeem attempts."),
            create_invite: RateLimiter::new(15 * 60 * 1000, 20, "Too many invitations created."),
            convert: RateLimiter::new(15 * 60 * 1000, 20, "Too many convert attempts."),
            redeem_passphrase: RateLimiter::new(
                15 * 60 * 1000,
                10,
                "Too many passphrase attempts.",
            ),
            members_admin: RateLimiter::new(15 * 60 * 1000, 20, "Too many admin requests."),
        }
    }
}

impl Default for RateLimiters {
    fn default() -> Self {
        Self::new()
    }
}
