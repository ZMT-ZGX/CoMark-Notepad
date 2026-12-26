use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::error::AppError;

pub const DERIVED_TITLE_MAX: usize = 30;
pub const DERIVED_TITLE_HEAD: usize = 400;
pub const TITLE_MAX: usize = 80;
pub const FOLDER_MAX: usize = 40;
pub const TAG_MAX: usize = 20;
pub const TAGS_MAX_COUNT: usize = 8;

static IMAGE_ONLY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*!\[[^\]]*\]\([^)]*\)\s*$").unwrap());
static DECORATION_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\*\*|__|`").unwrap());
static LEADING_HASH_QUOTE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s>#]+").unwrap());
static LIST_MARKER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[-*+]|\d+[.)])\s+").unwrap());
static WHITESPACE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
static EDGE_PUNCT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\s*~_]+|[\s*~_]+$").unwrap());

/// Replace `[text](url)` with `text`, while leaving `![alt](url)` untouched.
/// Manual O(N) scanner because Rust `regex` intentionally omits lookbehind.
fn unwrap_markdown_links(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' && (i == 0 || bytes[i - 1] != b'!') {
            if let Some(close_bracket_rel) = input[i + 1..].find(']') {
                let close_bracket = i + 1 + close_bracket_rel;
                if close_bracket_rel > 0 && bytes.get(close_bracket + 1) == Some(&b'(') {
                    if let Some(close_paren_rel) = input[close_bracket + 2..].find(')') {
                        let text = &input[i + 1..close_bracket];
                        out.push_str(text);
                        i = close_bracket + 2 + close_paren_rel + 1;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn derive_pad_title(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    // Slice at most DERIVED_TITLE_HEAD UTF-16 code units to match JS
    let mut units = 0;
    let mut end_idx = text.len();
    for (idx, ch) in text.char_indices() {
        let len = ch.len_utf16();
        if units + len > DERIVED_TITLE_HEAD {
            end_idx = idx;
            break;
        }
        units += len;
    }
    let head = &text[..end_idx];

    for raw_line in head.split('\n') {
        if IMAGE_ONLY_RE.is_match(raw_line) {
            continue;
        }
        let line = DECORATION_RE.replace_all(raw_line, "");
        let line = LEADING_HASH_QUOTE_RE.replace(&line, "");
        let line = LIST_MARKER_RE.replace(&line, "");
        let line = unwrap_markdown_links(&line);
        let line = WHITESPACE_RE.replace_all(&line, " ");
        let line = EDGE_PUNCT_RE.replace_all(&line, "");
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        if chars.len() > DERIVED_TITLE_MAX {
            let truncated: String = chars[..DERIVED_TITLE_MAX].iter().collect();
            return Some(format!("{truncated}…"));
        }
        return Some(line.to_string());
    }
    None
}

pub fn title_length(title: &str) -> usize {
    title.chars().count()
}

fn clean_single_line_text(
    raw: &str,
    max_input_len: usize,
    label: &str,
) -> Result<String, AppError> {
    if raw.encode_utf16().count() > max_input_len {
        return Err(AppError::bad_request(format!("{label} too long")));
    }
    let replaced: String = raw
        .chars()
        .map(|c| {
            let code = c as u32;
            if code <= 0x1F || code == 0x7F {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = WHITESPACE_RE.replace_all(&replaced, " ");
    Ok(collapsed.trim().to_string())
}

pub fn normalize_pad_title(raw: &str) -> Result<Option<String>, AppError> {
    let clean = clean_single_line_text(raw, 512, "Title")?;
    if clean.is_empty() {
        Ok(None)
    } else {
        Ok(Some(clean))
    }
}

pub fn normalize_folder(raw: Option<&str>) -> Result<Option<String>, AppError> {
    let Some(r) = raw else {
        return Ok(None);
    };
    let clean = clean_single_line_text(r, 256, "Folder")?;
    if clean.is_empty() {
        return Ok(None);
    }
    if title_length(&clean) > FOLDER_MAX {
        return Err(AppError::bad_request(format!(
            "Folder is too long (max {FOLDER_MAX} characters)"
        )));
    }
    Ok(Some(clean))
}

pub fn normalize_tags(raw: &[String]) -> Result<Vec<String>, AppError> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for entry in raw {
        let cleaned = clean_single_line_text(entry, 128, "Tag")?;
        let trimmed = cleaned.trim_start_matches('#').trim();
        if trimmed.is_empty() {
            continue;
        }
        if title_length(trimmed) > TAG_MAX {
            return Err(AppError::bad_request(format!(
                "Tag is too long (max {TAG_MAX} characters)"
            )));
        }
        let key = trimmed.to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        out.push(trimmed.to_string());
        if out.len() > TAGS_MAX_COUNT {
            return Err(AppError::bad_request(format!(
                "Too many tags (max {TAGS_MAX_COUNT})"
            )));
        }
    }
    Ok(out)
}
