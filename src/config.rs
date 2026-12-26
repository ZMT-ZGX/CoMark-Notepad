use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use rand::RngCore;
use serde::{Deserialize, Serialize};
use url::Url;

pub const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024; // 100MB
pub const JSON_BODY_LIMIT: usize = 2 * 1024 * 1024; // 2MB
pub const HEARTBEAT_INTERVAL_MS: u64 = 30_000;
pub const UNLOCK_TOKEN_TTL_MS: i64 = 8 * 60 * 60 * 1000; // 8h
pub const FILE_TTL_CHECK_INTERVAL_MS: u64 = 60 * 60 * 1000; // 1h
pub const MAX_PASSWORD_LENGTH: usize = 1024;
pub const MAX_PAD_TEXT_UTF16_LEN: usize = 100_000;

pub const CONVERTIBLE_EXTS: &[&str] = &[
    "pdf", "docx", "xlsx", "pptx", "csv", "txt", "log", "html", "htm", "json", "xml", "yaml",
    "yml", "jpg", "jpeg", "png", "gif",
];

pub const INVALID_PUBLIC_ORIGIN_SENTINEL: &str = "__INVALID_PUBLIC_ORIGIN__";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WriteAccessMode {
    Open,
    Gated,
}

impl WriteAccessMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            WriteAccessMode::Open => "open",
            WriteAccessMode::Gated => "gated",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertFeatures {
    pub pptx: bool,
    pub image_metadata: bool,
    pub image_caption: bool,
    pub ocr: bool,
}

impl Default for ConvertFeatures {
    fn default() -> Self {
        Self {
            pptx: true,
            image_metadata: true,
            image_caption: false,
            ocr: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub port: u16,
    pub data_dir: PathBuf,
    pub files_dir: PathBuf,
    pub store_file: PathBuf,
    pub sqlite_file: PathBuf,
    pub public_dir: PathBuf,
    pub max_file_bytes: u64,
    pub json_body_limit: usize,
    pub heartbeat_interval_ms: u64,
    pub unlock_token_ttl_ms: i64,
    pub max_pads: usize,
    pub file_ttl_hours: u64,
    pub file_ttl_check_interval_ms: u64,
    pub convert_max_bytes: u64,
    pub max_storage_bytes: u64,
    pub max_storage_bytes_per_user: u64,
    pub convert_timeout_ms: u64,
    pub convert_max_concurrent: usize,
    pub convert_worker_heap_mb: usize,
    pub convert_worker_exe: Option<PathBuf>,
    pub max_password_length: usize,
    pub admin_token: Option<String>,
    pub max_ws_connections: usize,
    pub max_ws_connections_per_ip: usize,
    pub ws_allow_no_origin: bool,
    pub ws_patch_window_ms: i64,
    pub max_ws_patches_per_window: usize,
    pub fts_sync_debounce_ms: u64,
    pub trash_ttl_days: u64,
    pub revision_snapshot_interval_ms: i64,
    pub revision_max_version_gap: i64,
    pub max_revisions_per_pad: usize,
    pub trust_proxy_hops: usize,
    pub is_production: bool,
    pub session_secret: String,
    pub session_token_ttl_days: u64,
    pub raw_public_origin: Option<String>,
    pub explicit_public_origin: Option<String>,
    pub public_origin: String,
    pub cookie_flags: String,
    pub write_access_mode: WriteAccessMode,
    pub write_passphrases: Vec<String>,
    pub write_grant_ttl_days: u64,
    pub write_grant_renew_threshold_days: u64,
    pub convert_features: ConvertFeatures,
}

/// Parse a JS-style integer prefix (matching `parseInt(str, 10)`).
fn parse_js_int(raw: &str) -> Option<i64> {
    let s = raw.trim_start();
    if s.is_empty() {
        return None;
    }
    let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (false, r)
    } else {
        (false, s)
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let val = digits.parse::<i64>().ok()?;
    Some(if neg { -val } else { val })
}

pub fn parse_positive_int(value: Option<&str>, fallback: u64) -> u64 {
    match value.and_then(parse_js_int) {
        Some(n) if n > 0 => n as u64,
        _ => fallback,
    }
}

pub fn parse_non_negative_int(value: Option<&str>, fallback: usize) -> usize {
    match value.and_then(parse_js_int) {
        Some(n) if n >= 0 => n as usize,
        _ => fallback,
    }
}

fn persist_or_load_session_secret(data_dir: &Path) -> String {
    let secret_file = data_dir.join(".session_secret");
    if secret_file.exists() {
        if let Ok(existing) = fs::read_to_string(&secret_file) {
            let trimmed = existing.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    if let Err(err) = fs::create_dir_all(data_dir) {
        eprintln!("[config] failed to create DATA_DIR for SESSION_SECRET: {err}");
        return generate_hex_secret();
    }
    let generated = generate_hex_secret();
    match write_secret_file(&secret_file, &generated) {
        Ok(()) => eprintln!(
            "[config] persisted SESSION_SECRET to {}",
            secret_file.display()
        ),
        Err(err) => eprintln!("[config] failed to persist SESSION_SECRET: {err}"),
    }
    generated
}

fn generate_hex_secret() -> String {
    let mut buf = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    hex::encode(buf)
}

fn write_secret_file(path: &Path, content: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(content.as_bytes())?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, content)
    }
}

fn normalize_explicit_public_origin(raw: Option<&str>) -> Option<String> {
    let r = raw.filter(|s| !s.is_empty())?;
    match Url::parse(r) {
        Ok(u) => {
            let origin = u.origin().ascii_serialization();
            if origin == "null" {
                Some(INVALID_PUBLIC_ORIGIN_SENTINEL.to_string())
            } else {
                Some(origin)
            }
        }
        Err(_) => Some(INVALID_PUBLIC_ORIGIN_SENTINEL.to_string()),
    }
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let map: HashMap<String, String> = std::env::vars().collect();
        Self::from_map(&map)
    }

    pub fn from_map(env: &HashMap<String, String>) -> Result<Self, String> {
        let get = |k: &str| env.get(k).map(|s| s.as_str());

        let port: u16 = match get("PORT") {
            None => 8000,
            Some(s) if s.trim().is_empty() => 0,
            Some(s) => {
                let n = s
                    .trim()
                    .parse::<f64>()
                    .map_err(|_| "PORT must be a finite number".to_string())?;
                if !n.is_finite() || !(0.0..=65535.0).contains(&n) || n.fract() != 0.0 {
                    return Err("PORT must be a finite integer in 0..=65535".to_string());
                }
                n as u16
            }
        };

        let data_dir = match get("DATA_DIR").filter(|s| !s.is_empty()) {
            Some(d) => {
                let p = PathBuf::from(d);
                if p.is_absolute() {
                    p
                } else {
                    std::env::current_dir()
                        .unwrap_or_else(|_| PathBuf::from("."))
                        .join(p)
                }
            }
            None => std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join("data"),
        };
        let files_dir = data_dir.join("files");
        let store_file = data_dir.join("store.json");
        let sqlite_file = data_dir.join("store.db");

        let public_dir = match get("PUBLIC_DIR").filter(|s| !s.is_empty()) {
            Some(d) => PathBuf::from(d),
            None => {
                let cwd_pub = std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join("public");
                if cwd_pub.exists() {
                    cwd_pub
                } else {
                    std::env::current_exe()
                        .ok()
                        .and_then(|e| e.parent().map(|p| p.join("public")))
                        .filter(|p| p.exists())
                        .unwrap_or(cwd_pub)
                }
            }
        };

        let is_production = get("NODE_ENV") == Some("production");
        let session_secret = match get("SESSION_SECRET").filter(|s| !s.is_empty()) {
            Some(s) => s.to_string(),
            None if is_production => {
                return Err("SESSION_SECRET env var is required in production".to_string());
            }
            None => persist_or_load_session_secret(&data_dir),
        };

        let raw_public_origin = get("PUBLIC_ORIGIN")
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let explicit_public_origin = normalize_explicit_public_origin(raw_public_origin.as_deref());
        let public_origin = raw_public_origin
            .clone()
            .unwrap_or_else(|| format!("http://localhost:{port}"));

        let cookie_flags = if is_production {
            "HttpOnly; SameSite=Strict; Path=/; Secure".to_string()
        } else {
            "HttpOnly; SameSite=Strict; Path=/".to_string()
        };

        let write_access_mode = match get("WRITE_ACCESS_MODE") {
            Some("gated") => WriteAccessMode::Gated,
            _ => WriteAccessMode::Open,
        };

        let write_passphrases = get("WRITE_PASSPHRASES")
            .unwrap_or("")
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();

        Ok(Self {
            port,
            data_dir,
            files_dir,
            store_file,
            sqlite_file,
            public_dir,
            max_file_bytes: MAX_FILE_BYTES,
            json_body_limit: JSON_BODY_LIMIT,
            heartbeat_interval_ms: HEARTBEAT_INTERVAL_MS,
            unlock_token_ttl_ms: UNLOCK_TOKEN_TTL_MS,
            max_pads: parse_positive_int(get("MAX_PADS"), 50).min(500) as usize,
            file_ttl_hours: parse_positive_int(get("FILE_TTL_HOURS"), 72),
            file_ttl_check_interval_ms: FILE_TTL_CHECK_INTERVAL_MS,
            convert_max_bytes: parse_positive_int(get("CONVERT_MAX_BYTES"), 100 * 1024 * 1024),
            max_storage_bytes: parse_positive_int(get("MAX_STORAGE_BYTES"), 2 * 1024 * 1024 * 1024),
            max_storage_bytes_per_user: parse_positive_int(
                get("MAX_STORAGE_BYTES_PER_USER"),
                512 * 1024 * 1024,
            ),
            convert_timeout_ms: parse_positive_int(get("CONVERT_TIMEOUT_MS"), 60_000),
            convert_max_concurrent: parse_positive_int(get("CONVERT_MAX_CONCURRENT"), 3) as usize,
            convert_worker_heap_mb: parse_positive_int(get("CONVERT_WORKER_HEAP_MB"), 512) as usize,
            convert_worker_exe: None,
            max_password_length: MAX_PASSWORD_LENGTH,
            admin_token: get("ADMIN_TOKEN")
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string()),
            max_ws_connections: parse_positive_int(get("MAX_WS_CONNECTIONS"), 1000) as usize,
            max_ws_connections_per_ip: parse_positive_int(get("MAX_WS_CONNECTIONS_PER_IP"), 10)
                as usize,
            ws_allow_no_origin: get("WS_ALLOW_NO_ORIGIN") == Some("true"),
            ws_patch_window_ms: parse_positive_int(get("WS_PATCH_WINDOW_MS"), 60_000) as i64,
            max_ws_patches_per_window: parse_positive_int(get("MAX_WS_PATCHES_PER_WINDOW"), 120)
                as usize,
            fts_sync_debounce_ms: parse_positive_int(get("FTS_SYNC_DEBOUNCE_MS"), 1200),
            trash_ttl_days: parse_positive_int(get("TRASH_TTL_DAYS"), 30),
            revision_snapshot_interval_ms: parse_positive_int(
                get("REVISION_SNAPSHOT_INTERVAL_MS"),
                5 * 60 * 1000,
            ) as i64,
            revision_max_version_gap: parse_positive_int(get("REVISION_MAX_VERSION_GAP"), 50)
                as i64,
            max_revisions_per_pad: parse_positive_int(get("MAX_REVISIONS_PER_PAD"), 50) as usize,
            trust_proxy_hops: parse_non_negative_int(get("TRUST_PROXY_HOPS"), 0),
            is_production,
            session_secret,
            session_token_ttl_days: parse_positive_int(get("SESSION_TOKEN_TTL_DAYS"), 30),
            raw_public_origin,
            explicit_public_origin,
            public_origin,
            cookie_flags,
            write_access_mode,
            write_passphrases,
            write_grant_ttl_days: parse_positive_int(get("WRITE_GRANT_TTL_DAYS"), 7),
            write_grant_renew_threshold_days: parse_positive_int(
                get("WRITE_GRANT_RENEW_THRESHOLD_DAYS"),
                5,
            ),
            convert_features: ConvertFeatures::default(),
        })
    }

    pub fn production_config_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        match self.raw_public_origin.as_deref() {
            None => warnings.push(
                "PUBLIC_ORIGIN is not set. Origin-based CSRF checks will accept any localhost/LAN origin. Set it to your public URL, e.g. https://notepad.example.com".to_string(),
            ),
            Some(raw) => match Url::parse(raw) {
                Err(_) => warnings.push(format!(
                    "PUBLIC_ORIGIN ({raw}) is not a valid URL. CSRF origin checks will never match."
                )),
                Ok(origin) => {
                    let host = origin
                        .host_str()
                        .unwrap_or("")
                        .trim_start_matches('[')
                        .trim_end_matches(']');
                    let is_loopback = matches!(host, "localhost" | "127.0.0.1" | "::1");
                    if origin.scheme() == "http" && !is_loopback {
                        warnings.push(format!(
                            "PUBLIC_ORIGIN is plain http ({raw}) but production session cookies are sent with the Secure flag. Browsers will drop the cookie and login will appear to do nothing. Terminate TLS at the reverse proxy and set PUBLIC_ORIGIN to the https URL."
                        ));
                    }
                }
            },
        }

        if self.trust_proxy_hops == 0 {
            warnings.push(
                "TRUST_PROXY_HOPS is 0, so client IPs come from the socket address. Behind a reverse proxy every request looks like it comes from the proxy, which collapses the HTTP rate limiter and the per-IP WebSocket cap into a single shared bucket. Set TRUST_PROXY_HOPS=1 when running behind Caddy/Nginx.".to_string(),
            );
        }

        match self.admin_token.as_deref() {
            None => warnings.push(
                "ADMIN_TOKEN is not set. Administrative pad management is disabled; set it if you need break-glass admin access.".to_string(),
            ),
            Some(t) if t.len() < 32 => warnings.push(
                "ADMIN_TOKEN is shorter than 32 characters. Generate a stronger token with `openssl rand -hex 32`.".to_string(),
            ),
            _ => {}
        }

        if self.session_secret.len() < 32 {
            warnings.push(
                "SESSION_SECRET is shorter than 32 characters. Session cookies are HMAC-signed with it; generate one with `openssl rand -hex 32`.".to_string(),
            );
        }

        if self.write_access_mode == WriteAccessMode::Open {
            warnings.push(
                "WRITE_ACCESS_MODE is \"open\": anyone who can reach this instance can register an identity (no credentials required) and edit every public pad, including deleting files uploaded by others. Set WRITE_ACCESS_MODE=gated if this instance is reachable from the public internet.".to_string(),
            );
        } else if self.write_passphrases.is_empty() && self.admin_token.is_none() {
            warnings.push(
                "WRITE_ACCESS_MODE is \"gated\" but neither WRITE_PASSPHRASES nor ADMIN_TOKEN is set, so nobody can obtain write access. Configure at least one, or grant a trusted member via the admin API.".to_string(),
            );
        }

        warnings
    }
}
