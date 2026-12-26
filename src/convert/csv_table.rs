pub const MAX_TABLE_COLS: usize = 1000;
pub const MAX_TABLE_ROWS: usize = 100_000;
pub const MAX_TABLE_CELLS: usize = 2_000_000;

pub fn strip_utf8_bom(text: &str) -> &str {
    text.strip_prefix('\u{FEFF}').unwrap_or(text)
}

/// Parse CSV supporting CR-only, CRLF, and LF line endings uniformly,
/// enforcing row, column, and total-cell bounds during parsing to avoid OOM.
pub fn parse_csv_bounded(text: &str) -> Result<Vec<Vec<String>>, String> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut in_quotes = false;
    let mut total_cells = 0usize;
    let mut chars = text.chars().peekable();

    let push_cell =
        |row: &mut Vec<String>, cell: &mut String, total_cells: &mut usize| -> Result<(), String> {
            if row.len() >= MAX_TABLE_COLS {
                return Err(format!("Table exceeds {MAX_TABLE_COLS} columns"));
            }
            *total_cells = total_cells.saturating_add(1);
            if *total_cells > MAX_TABLE_CELLS {
                return Err(format!("Table exceeds {MAX_TABLE_CELLS} total cells"));
            }
            row.push(std::mem::take(cell));
            Ok(())
        };

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' && chars.peek() == Some(&'"') {
                cell.push('"');
                chars.next();
            } else if ch == '"' {
                in_quotes = false;
            } else {
                cell.push(ch);
            }
            continue;
        }
        match ch {
            '"' => in_quotes = true,
            ',' => {
                push_cell(&mut row, &mut cell, &mut total_cells)?;
            }
            '\r' | '\n' => {
                if ch == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                push_cell(&mut row, &mut cell, &mut total_cells)?;
                if rows.len() >= MAX_TABLE_ROWS {
                    return Err(format!("Table exceeds {MAX_TABLE_ROWS} rows"));
                }
                rows.push(std::mem::take(&mut row));
            }
            other => cell.push(other),
        }
    }
    if !row.is_empty() || !cell.is_empty() {
        push_cell(&mut row, &mut cell, &mut total_cells)?;
        if rows.len() >= MAX_TABLE_ROWS {
            return Err(format!("Table exceeds {MAX_TABLE_ROWS} rows"));
        }
        rows.push(row);
    }
    Ok(rows)
}

/// Parse CSV supporting CR-only, CRLF, and LF line endings uniformly.
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    parse_csv_bounded(text).unwrap_or_default()
}

/// Remove blank rows at the start, immediately after header, and at the end,
/// keeping interior blank rows (matching markitdown#2303).
pub fn trim_outer_blank_rows(rows: &mut Vec<Vec<String>>) {
    let is_blank = |r: &[String]| !r.iter().any(|c| !c.is_empty());
    let mut start = 0usize;
    while start < rows.len() && is_blank(&rows[start]) {
        start += 1;
    }
    if start == rows.len() {
        rows.clear();
        return;
    }
    let header_idx = start;
    let mut body_start = start + 1;
    while body_start < rows.len() && is_blank(&rows[body_start]) {
        body_start += 1;
    }
    let mut end = rows.len();
    while end > body_start && is_blank(&rows[end - 1]) {
        end -= 1;
    }
    rows.truncate(end);
    if body_start > header_idx + 1 {
        rows.drain(header_idx + 1..body_start);
    }
    if header_idx > 0 {
        rows.drain(0..header_idx);
    }
}

/// Escape Markdown table cell: replace line breaks with `<br>`, double any
/// backslash run immediately preceding `|`, and escape `|` as `\|` (markitdown#2464).
/// Implemented as an O(N) manual scanner (no regex lookbehind).
pub fn escape_table_cell(value: &str) -> String {
    let mut normalized = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            normalized.push_str("<br>");
        } else if ch == '\n' {
            normalized.push_str("<br>");
        } else {
            normalized.push(ch);
        }
    }

    let mut out = String::with_capacity(normalized.len());
    let mut bs_run = 0usize;
    for ch in normalized.chars() {
        if ch == '\\' {
            bs_run += 1;
        } else if ch == '|' {
            // Double preceding backslash run, then escape pipe
            for _ in 0..(bs_run * 2) {
                out.push('\\');
            }
            bs_run = 0;
            out.push_str("\\|");
        } else {
            for _ in 0..bs_run {
                out.push('\\');
            }
            bs_run = 0;
            out.push(ch);
        }
    }
    for _ in 0..bs_run {
        out.push('\\');
    }
    out.trim().to_string()
}

pub fn rows_to_markdown_table(
    rows: Vec<Vec<String>>,
    keep_blank_rows: bool,
) -> Result<String, String> {
    if rows.len() > MAX_TABLE_ROWS {
        return Err(format!("Table exceeds {MAX_TABLE_ROWS} rows"));
    }
    let mut cleaned: Vec<Vec<String>> = Vec::with_capacity(rows.len());
    for row in rows {
        if row.len() > MAX_TABLE_COLS {
            return Err(format!("Table exceeds {MAX_TABLE_COLS} columns"));
        }
        let escaped: Vec<String> = row.iter().map(|c| escape_table_cell(c)).collect();
        if keep_blank_rows || escaped.iter().any(|c| !c.is_empty()) {
            cleaned.push(escaped);
        }
    }
    if cleaned.is_empty() {
        return Ok(String::new());
    }
    let width = cleaned.iter().map(|r| r.len()).max().unwrap_or(0);
    if cleaned.len().saturating_mul(width) > MAX_TABLE_CELLS {
        return Err(format!("Table exceeds {MAX_TABLE_CELLS} total cells"));
    }
    for row in &mut cleaned {
        row.resize(width, String::new());
    }
    let mut lines = Vec::with_capacity(cleaned.len() + 1);
    lines.push(format!("| {} |", cleaned[0].join(" | ")));
    let sep = vec!["---"; width];
    lines.push(format!("| {} |", sep.join(" | ")));
    for row in &cleaned[1..] {
        lines.push(format!("| {} |", row.join(" | ")));
    }
    Ok(lines.join("\n"))
}

pub fn fenced(language: &str, content: &str) -> String {
    let body = content.trim();
    let mut max_run = 2usize;
    let mut run = 0usize;
    for b in body.bytes() {
        if b == b'`' {
            run += 1;
            if run > max_run {
                max_run = run;
            }
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat(max_run + 1);
    format!("{fence}{language}\n{body}\n{fence}")
}
