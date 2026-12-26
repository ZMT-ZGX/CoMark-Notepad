use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};

use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use unicode_normalization::UnicodeNormalization;

use crate::error::AppError;

/// RFC 5987 attr-char encoding matching JS `encodeURIComponent` + escaping `'()*`.
const RFC5987_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~');

pub fn get_lan_ip() -> String {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return "localhost".to_string();
    };
    for iface in ifaces {
        if iface.is_loopback() {
            continue;
        }
        if let IpAddr::V4(ipv4) = iface.ip() {
            let octets = ipv4.octets();
            if !(octets[0] == 169 && octets[1] == 254) {
                return ipv4.to_string();
            }
        }
    }
    "localhost".to_string()
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    const UNITS: [&str; 3] = ["KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut idx = 0usize;
    value /= 1024.0;
    while value >= 1024.0 && idx < UNITS.len() - 1 {
        value /= 1024.0;
        idx += 1;
    }
    if (value - value.trunc()).abs() < f64::EPSILON {
        format!("{} {}", value as u64, UNITS[idx])
    } else {
        format!("{value:.1} {}", UNITS[idx])
    }
}

pub fn download_basename(name: Option<&str>, fallback: &str) -> String {
    let raw = name.unwrap_or(fallback);
    let normalized = raw.replace('\\', "/");
    let base = normalized.rsplit('/').next().unwrap_or(fallback);
    let base = if base.is_empty() { fallback } else { base };
    let cleaned: String = base
        .chars()
        .map(|c| {
            if matches!(c, '\0' | '\r' | '\n') {
                '_'
            } else {
                c
            }
        })
        .collect();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

pub fn encode_rfc5987(value: &str) -> String {
    utf8_percent_encode(value, RFC5987_ENCODE_SET).to_string()
}

pub fn content_disposition(disposition: &str, filename: Option<&str>) -> String {
    let name = download_basename(filename, "file");
    let ascii: String = name
        .nfkd()
        .filter(|c| !('\u{0300}'..='\u{036F}').contains(c))
        .map(|c| {
            let code = c as u32;
            if !(0x20..=0x7E).contains(&code) || matches!(c, '"' | '\\' | ';') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let ascii = ascii.trim();
    let ascii = if ascii.is_empty() { "file" } else { ascii };
    format!(
        "{disposition}; filename=\"{ascii}\"; filename*=UTF-8''{}",
        encode_rfc5987(&name)
    )
}

pub async fn safe_unlink(path: impl AsRef<Path>) {
    let _ = tokio::fs::remove_file(path).await;
}

/// Resolve a stored filename strictly within `files_dir` (prevents path traversal).
pub fn resolve_safe_file_path(files_dir: &Path, filename: &str) -> Result<PathBuf, AppError> {
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains('\0')
    {
        return Err(AppError::bad_request("Invalid filename"));
    }
    let mut comps = Path::new(filename).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => {}
        _ => return Err(AppError::bad_request("Invalid filename")),
    }
    let base = if files_dir.is_absolute() {
        files_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(files_dir)
    };
    let resolved = base.join(filename);
    if !resolved.starts_with(&base) || resolved == base {
        return Err(AppError::bad_request("Invalid file path"));
    }
    Ok(resolved)
}

fn split_ext(name: &str) -> (&str, &str) {
    // Match Node's path.extname: dot at index 0 is not an extension
    match name.rfind('.') {
        Some(idx) if idx > 0 && idx > name.rfind(['/', '\\']).map(|p| p + 1).unwrap_or(0) => {
            (&name[..idx], &name[idx..])
        }
        _ => (name, ""),
    }
}

/// Build a length-bounded on-disk filename (`<= 180` ASCII chars + id prefix) so
/// long original names or `.part` suffixes never trigger ENAMETOOLONG.
pub fn safe_disk_name(id: &str, original_name: &str, ext_override: Option<&str>) -> String {
    let base_name = original_name.rsplit(['/', '\\']).next().unwrap_or("");
    let (raw_stem, raw_ext) = split_ext(base_name);
    let ext: String = match ext_override {
        Some(e) => e.to_string(),
        None => raw_ext
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            .take(20)
            .collect(),
    };
    let clean_base: String = raw_stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean_base = if clean_base.is_empty() {
        "file"
    } else {
        &clean_base
    };
    let used = id.len() + 1 + ext.len();
    let max_base_len = if used < 180 { (180 - used).max(16) } else { 16 };
    let bounded_base: String = clean_base.chars().take(max_base_len).collect();
    let bounded_base = if bounded_base.is_empty() {
        "file"
    } else {
        &bounded_base
    };
    format!("{id}_{bounded_base}{ext}")
}

/// Replace a filename's extension while preserving UTF-8 characters (e.g. CJK)
/// for user-visible `originalName`.
pub fn replace_ext_preserve_utf8(original_name: &str, new_ext: &str) -> String {
    let base = download_basename(Some(original_name), "file");
    let (raw_stem, _) = split_ext(&base);
    let stem: String = raw_stem.trim().chars().take(200).collect();
    let stem = if stem.is_empty() {
        "file"
    } else {
        stem.as_str()
    };
    format!("{stem}{new_ext}")
}
