use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use axum::http::HeaderMap;

/// Resolve client IP address honoring `trust_proxy_hops` from `X-Forwarded-For`.
/// Counts hops from the right; if fewer addresses than `trust_proxy_hops` are
/// present, distrusts the header and falls back to `socket_addr`.
pub fn resolve_client_ip(
    headers: &HeaderMap,
    socket_addr: Option<SocketAddr>,
    trust_proxy_hops: usize,
) -> String {
    let socket_ip = socket_addr.map(|a| a.ip().to_string()).unwrap_or_default();
    if trust_proxy_hops == 0 {
        return socket_ip;
    }

    let values: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    if values.is_empty() {
        return socket_ip;
    }

    // Match Node's folding of repeated X-Forwarded-For headers (comma-joined in order)
    // and clientIp.ts taking last element if array. Taking all entries joined by comma
    // matches standard HTTP header semantics.
    let combined = values.join(",");
    let hops: Vec<&str> = combined
        .split(',')
        .map(|e| e.trim())
        .filter(|e| !e.is_empty())
        .collect();
    if hops.len() < trust_proxy_hops {
        return socket_ip;
    }
    let idx = hops.len() - trust_proxy_hops;
    if hops[idx].is_empty() {
        socket_ip
    } else {
        hops[idx].to_string()
    }
}

/// Normalize a client IP into a rate-limit bucket key:
/// - IPv4 unchanged
/// - IPv4-mapped IPv6 (`::ffff:x.x.x.x`) unwrapped to plain IPv4
/// - IPv6 collapsed to `/56` network (matches express-rate-limit default `ipKeyGenerator`)
pub fn client_ip_key(ip: &str) -> String {
    let trimmed = ip.trim().trim_start_matches('[').trim_end_matches(']');
    if trimmed.is_empty() {
        return String::new();
    }
    // Strip zone id if present (e.g. fe80::1%eth0)
    let clean = trimmed.split('%').next().unwrap_or(trimmed);
    match clean.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.to_string(),
        Ok(IpAddr::V6(v6)) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4.to_string();
            }
            let mut octets = v6.octets();
            // /56 mask: keep first 7 bytes (56 bits), zero remaining 9 bytes
            for b in &mut octets[7..16] {
                *b = 0;
            }
            let net = Ipv6Addr::from(octets);
            format!("{net}/56")
        }
        Err(_) => trimmed.to_string(),
    }
}
