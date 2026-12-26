pub mod archive;
pub mod csv_table;
pub mod docx;
pub mod html;
pub mod image;
pub mod pdf;
pub mod pptx;
pub mod worker;
pub mod xlsx;

use csv_table::{
    fenced, parse_csv_bounded, rows_to_markdown_table, strip_utf8_bom, trim_outer_blank_rows,
};

pub const MAX_OUTPUT_BYTES: usize = 50 * 1024 * 1024; // 50 MB

#[derive(Debug, Clone)]
pub enum ConvertError {
    UnsupportedFileType,
    InputError(String),
    Failed(String),
}

impl std::fmt::Display for ConvertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConvertError::UnsupportedFileType => write!(f, "UNSUPPORTED_FILE_TYPE"),
            ConvertError::InputError(m) => write!(f, "{m}"),
            ConvertError::Failed(m) => write!(f, "{m}"),
        }
    }
}

pub fn sanitize_inline_meta(value: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(value.len().min(max_len));
    let mut in_ctrl = false;
    for c in value.chars() {
        let code = c as u32;
        if code <= 0x1F || code == 0x7F {
            if !in_ctrl {
                out.push(' ');
                in_ctrl = true;
            }
        } else {
            in_ctrl = false;
            out.push(c);
        }
    }
    out.trim().chars().take(max_len).collect()
}

fn detect_zip_type(buf: &[u8], fallback_ext: &str) -> String {
    if let Ok(names) = archive::peek_entry_names(buf, archive::MAX_ARCHIVE_ENTRIES) {
        if names.iter().any(|n| n == "word/document.xml") {
            return ".docx".to_string();
        }
        if names.iter().any(|n| n == "xl/workbook.xml") {
            return ".xlsx".to_string();
        }
        if names.iter().any(|n| n == "ppt/presentation.xml") {
            return ".pptx".to_string();
        }
    }
    if matches!(fallback_ext, "docx" | "xlsx" | "pptx") {
        return format!(".{fallback_ext}");
    }
    ".zip".to_string()
}

pub fn detect_file_type(buf: &[u8], original_name: &str) -> String {
    let ext_l = original_name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();

    if buf.len() >= 5 && &buf[..5] == b"%PDF-" {
        return ".pdf".to_string();
    }
    if buf.len() >= 4 && buf[0] == 0x50 && buf[1] == 0x4B && matches!(buf[2], 0x03 | 0x05 | 0x07) {
        return detect_zip_type(buf, &ext_l);
    }
    if buf.len() >= 3 && buf[0] == 0xFF && buf[1] == 0xD8 && buf[2] == 0xFF {
        return ".jpg".to_string();
    }
    if buf.len() >= 8 && &buf[..8] == b"\x89PNG\r\n\x1a\n" {
        return ".png".to_string();
    }
    if buf.len() >= 6 && (&buf[..6] == b"GIF87a" || &buf[..6] == b"GIF89a") {
        return ".gif".to_string();
    }

    match ext_l.as_str() {
        "txt" | "text" => ".txt".to_string(),
        "log" => ".log".to_string(),
        "csv" => ".csv".to_string(),
        "html" | "htm" => ".html".to_string(),
        "json" => ".json".to_string(),
        "xml" => ".xml".to_string(),
        "yaml" | "yml" => ".yaml".to_string(),
        "pdf" => ".pdf".to_string(),
        "docx" => ".docx".to_string(),
        "xlsx" => ".xlsx".to_string(),
        "pptx" => ".pptx".to_string(),
        "jpg" | "jpeg" => ".jpg".to_string(),
        "png" => ".png".to_string(),
        "gif" => ".gif".to_string(),
        other => format!(".{other}"),
    }
}

fn ensure_output_size(markdown: String) -> Result<String, ConvertError> {
    if markdown.trim().is_empty() {
        return Err(ConvertError::Failed(
            "Conversion returned empty result".to_string(),
        ));
    }
    if markdown.len() > MAX_OUTPUT_BYTES {
        return Err(ConvertError::Failed(
            "Converted output exceeds maximum size".to_string(),
        ));
    }
    Ok(markdown)
}

pub fn convert_buffer(
    buffer: &[u8],
    _mime_type: &str,
    original_name: &str,
    max_bytes: u64,
) -> Result<String, ConvertError> {
    let ext = detect_file_type(buffer, original_name);
    let max_bytes = if max_bytes > 0 {
        max_bytes
    } else {
        104_857_600
    };

    let text = || String::from_utf8_lossy(buffer).into_owned();

    let md = match ext.as_str() {
        ".txt" | ".log" => text(),
        ".csv" => {
            let t = text();
            let mut rows = parse_csv_bounded(strip_utf8_bom(&t))
                .map_err(|e| ConvertError::InputError(format!("CSV conversion failed: {e}")))?;
            trim_outer_blank_rows(&mut rows);
            rows_to_markdown_table(rows, true)
                .map_err(|e| ConvertError::InputError(format!("CSV conversion failed: {e}")))?
        }
        ".html" => html::html_to_markdown(&text())?,
        ".json" => {
            let raw = text();
            let body = match serde_json::from_str::<serde_json::Value>(&raw) {
                Ok(v) => serde_json::to_string_pretty(&v).unwrap_or(raw),
                Err(_) => raw,
            };
            fenced("json", &body)
        }
        ".xml" => fenced("xml", &text()),
        ".yaml" | ".yml" => fenced("yaml", &text()),
        ".pdf" => pdf::convert_pdf(buffer)?,
        ".docx" => docx::convert_docx(buffer, max_bytes)?,
        ".xlsx" => xlsx::convert_xlsx(buffer, max_bytes)?,
        ".pptx" => pptx::convert_pptx(buffer, max_bytes)?,
        ".jpg" | ".png" | ".gif" => image::convert_image(buffer, original_name)
            .map_err(|e| ConvertError::InputError(format!("Image conversion failed: {e}")))?,
        _ => return Err(ConvertError::UnsupportedFileType),
    };

    ensure_output_size(md)
}
