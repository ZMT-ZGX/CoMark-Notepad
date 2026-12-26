use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use quick_xml::events::Event;
use quick_xml::Reader;
use regex::Regex;

use crate::convert::archive::sanitize_archive;
use crate::convert::csv_table::rows_to_markdown_table;
use crate::convert::{sanitize_inline_meta, ConvertError, MAX_OUTPUT_BYTES};

const MAX_XLSX_ROW: usize = 100_000;
const MAX_XLSX_COL: usize = 1000;
const MAX_XLSX_CELLS: usize = 2_000_000;
const MAX_XLSX_SHEETS: usize = 200;

static SHEET_XML_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^xl/worksheets/.+\.xml$").unwrap());

fn col_letters_to_index(letters: &str) -> Result<usize, ConvertError> {
    let mut n = 0usize;
    for b in letters.bytes() {
        if !b.is_ascii_alphabetic() {
            return Ok(n);
        }
        let upper = b.to_ascii_uppercase();
        n = n
            .saturating_mul(26)
            .saturating_add((upper - b'A' + 1) as usize);
        if n > MAX_XLSX_COL {
            return Err(ConvertError::InputError(format!(
                "XLSX worksheet column {letters} exceeds {MAX_XLSX_COL} limit"
            )));
        }
    }
    Ok(n)
}

fn split_cell_ref(cell_ref: &str) -> Result<Option<(usize, usize)>, ConvertError> {
    let trimmed = cell_ref.trim();
    let Some(letters_end) = trimmed.bytes().position(|b| !b.is_ascii_alphabetic()) else {
        return Ok(None);
    };
    if letters_end == 0 {
        return Ok(None);
    }
    let col_part = &trimmed[..letters_end];
    let row_part = &trimmed[letters_end..];
    if row_part.is_empty() || !row_part.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(None);
    }
    let col = col_letters_to_index(col_part)?;
    let row = row_part.parse::<usize>().map_err(|_| {
        ConvertError::InputError(format!(
            "XLSX worksheet row {row_part} exceeds {MAX_XLSX_ROW} limit"
        ))
    })?;
    if row > MAX_XLSX_ROW {
        return Err(ConvertError::InputError(format!(
            "XLSX worksheet row {row} exceeds {MAX_XLSX_ROW} limit"
        )));
    }
    Ok(Some((row, col)))
}

fn check_grid_bounds(max_row: usize, max_col: usize) -> Result<(), ConvertError> {
    if max_col > MAX_XLSX_COL {
        return Err(ConvertError::InputError(format!(
            "XLSX worksheet column exceeds {MAX_XLSX_COL} limit"
        )));
    }
    if max_row > MAX_XLSX_ROW {
        return Err(ConvertError::InputError(format!(
            "XLSX worksheet row exceeds {MAX_XLSX_ROW} limit"
        )));
    }
    if max_row.saturating_mul(max_col) > MAX_XLSX_CELLS {
        return Err(ConvertError::InputError(format!(
            "XLSX worksheet sparse grid exceeds {MAX_XLSX_CELLS} cells"
        )));
    }
    Ok(())
}

/// Guard against sparse coordinate bombs using actual `<row>` and `<c>` elements.
/// Intentionally does NOT reject on `<dimension ref="...">` alone because valid Excel
/// files may carry whole-column/row style metadata in `<dimension>`.
fn assert_safe_xlsx_worksheet_xml(data: &[u8]) -> Result<(), ConvertError> {
    let mut reader = Reader::from_reader(data);
    let mut buf = Vec::new();
    let mut max_row = 0usize;
    let mut max_col = 0usize;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let name = e.name();
                let ln = local_name(name.as_ref());
                match ln {
                    b"row" => {
                        for a in e.attributes().flatten() {
                            if local_name(a.key.as_ref()) == b"r" {
                                if let Ok(r_str) = a.unescape_value() {
                                    let trimmed = r_str.trim();
                                    if !trimmed.is_empty() {
                                        let r = trimmed.parse::<usize>().map_err(|_| {
                                            ConvertError::InputError(format!(
                                                "XLSX worksheet row {trimmed} exceeds {MAX_XLSX_ROW} limit"
                                            ))
                                        })?;
                                        max_row = max_row.max(r);
                                        check_grid_bounds(max_row, max_col)?;
                                    }
                                }
                            }
                        }
                    }
                    b"c" => {
                        for a in e.attributes().flatten() {
                            if local_name(a.key.as_ref()) == b"r" {
                                if let Ok(r_str) = a.unescape_value() {
                                    if let Some((r, c)) = split_cell_ref(&r_str)? {
                                        max_row = max_row.max(r);
                                        max_col = max_col.max(c);
                                        check_grid_bounds(max_row, max_col)?;
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(ConvertError::InputError(format!(
                    "XLSX conversion failed: invalid XML: {e}"
                )));
            }
            _ => {}
        }
        buf.clear();
    }
    check_grid_bounds(max_row, max_col)
}

fn local_name(name: &[u8]) -> &[u8] {
    match name.iter().rposition(|&b| b == b':') {
        Some(idx) => &name[idx + 1..],
        None => name,
    }
}

fn parse_shared_strings(data: &[u8]) -> Vec<String> {
    let mut reader = Reader::from_reader(data);
    reader.config_mut().trim_text(false);
    let mut out = Vec::new();
    let mut buf = Vec::new();
    let mut in_si = false;
    let mut in_t = false;
    let mut rph_depth = 0usize;
    let mut cur = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = e.name();
                let ln = local_name(name.as_ref());
                if ln == b"si" {
                    in_si = true;
                    rph_depth = 0;
                    cur.clear();
                } else if in_si && ln == b"rPh" {
                    rph_depth += 1;
                } else if in_si && rph_depth == 0 && ln == b"t" {
                    in_t = true;
                }
            }
            Ok(Event::Empty(e)) => {
                let name = e.name();
                if local_name(name.as_ref()) == b"si" {
                    out.push(String::new());
                }
            }
            Ok(Event::End(e)) => {
                let name = e.name();
                let ln = local_name(name.as_ref());
                if ln == b"rPh" && rph_depth > 0 {
                    rph_depth -= 1;
                } else if ln == b"t" {
                    in_t = false;
                } else if ln == b"si" {
                    in_si = false;
                    rph_depth = 0;
                    out.push(std::mem::take(&mut cur));
                }
            }
            Ok(Event::Text(e)) if in_t && rph_depth == 0 => {
                if let Ok(t) = e.unescape() {
                    cur.push_str(&t);
                }
            }
            Ok(Event::CData(e)) if in_t && rph_depth == 0 => {
                cur.push_str(&String::from_utf8_lossy(e.as_ref()));
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    out
}

fn is_date_format_code(code: &str) -> bool {
    let mut cleaned = String::with_capacity(code.len());
    let mut chars = code.chars().peekable();
    let mut in_quotes = false;
    let mut in_bracket = false;
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                in_quotes = false;
            }
            continue;
        }
        if in_bracket {
            if c == ']' {
                in_bracket = false;
            }
            continue;
        }
        match c {
            '"' => in_quotes = true,
            '[' => in_bracket = true,
            '\\' => {
                let _ = chars.next();
            }
            '_' | '*' => {
                let _ = chars.next();
            }
            other => cleaned.push(other.to_ascii_lowercase()),
        }
    }
    // Check first format section (positive numbers) only if multiple ';' sections exist.
    let first_section = cleaned.split(';').next().unwrap_or(&cleaned);
    let has_y = first_section.contains('y');
    let has_d = first_section.contains('d');
    let has_h = first_section.contains('h');
    let has_s = first_section.contains('s');
    let has_mm = first_section.contains("mm");
    let has_m = first_section.contains('m');
    has_y || has_d || has_h || has_s || has_mm || (has_m && first_section.contains(':'))
}

fn is_date_num_fmt_id(num_fmt_id: u32, custom_fmts: &HashMap<u32, String>) -> bool {
    if matches!(num_fmt_id, 14..=22 | 45..=47) {
        return true;
    }
    custom_fmts
        .get(&num_fmt_id)
        .is_some_and(|code| is_date_format_code(code))
}

/// Parse `xl/styles.xml` and return a vector indexed by cell `s` attribute indicating date styles.
fn parse_styles_date_flags(data: &[u8]) -> Vec<bool> {
    let mut reader = Reader::from_reader(data);
    let mut buf = Vec::new();
    let mut custom_fmts: HashMap<u32, String> = HashMap::new();
    let mut cell_xf_fmt_ids: Vec<u32> = Vec::new();
    let mut in_cell_xfs = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = e.name();
                let ln = local_name(name.as_ref());
                if ln == b"cellXfs" {
                    in_cell_xfs = true;
                } else if ln == b"numFmt" {
                    let mut id = None;
                    let mut code = None;
                    for a in e.attributes().flatten() {
                        match local_name(a.key.as_ref()) {
                            b"numFmtId" => {
                                id = a.unescape_value().ok().and_then(|v| v.trim().parse().ok())
                            }
                            b"formatCode" => code = a.unescape_value().ok().map(|v| v.into_owned()),
                            _ => {}
                        }
                    }
                    if let (Some(i), Some(c)) = (id, code) {
                        custom_fmts.insert(i, c);
                    }
                } else if in_cell_xfs && ln == b"xf" {
                    let mut fmt_id = 0u32;
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == b"numFmtId" {
                            fmt_id = a
                                .unescape_value()
                                .ok()
                                .and_then(|v| v.trim().parse().ok())
                                .unwrap_or(0);
                        }
                    }
                    cell_xf_fmt_ids.push(fmt_id);
                }
            }
            Ok(Event::Empty(e)) => {
                let name = e.name();
                let ln = local_name(name.as_ref());
                if ln == b"numFmt" {
                    let mut id = None;
                    let mut code = None;
                    for a in e.attributes().flatten() {
                        match local_name(a.key.as_ref()) {
                            b"numFmtId" => {
                                id = a.unescape_value().ok().and_then(|v| v.trim().parse().ok())
                            }
                            b"formatCode" => code = a.unescape_value().ok().map(|v| v.into_owned()),
                            _ => {}
                        }
                    }
                    if let (Some(i), Some(c)) = (id, code) {
                        custom_fmts.insert(i, c);
                    }
                } else if in_cell_xfs && ln == b"xf" {
                    let mut fmt_id = 0u32;
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == b"numFmtId" {
                            fmt_id = a
                                .unescape_value()
                                .ok()
                                .and_then(|v| v.trim().parse().ok())
                                .unwrap_or(0);
                        }
                    }
                    cell_xf_fmt_ids.push(fmt_id);
                }
            }
            Ok(Event::End(e)) => {
                if local_name(e.name().as_ref()) == b"cellXfs" {
                    in_cell_xfs = false;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    cell_xf_fmt_ids
        .into_iter()
        .map(|fid| is_date_num_fmt_id(fid, &custom_fmts))
        .collect()
}

fn format_excel_serial_date(raw: &str, date1904: bool) -> Option<String> {
    let serial = raw.trim().parse::<f64>().ok()?;
    if !serial.is_finite() || serial < 0.0 || serial > 2_958_465.0 {
        return None;
    }
    let epoch_offset = if date1904 { 24_107.0 } else { 25_569.0 };
    // Match Lotus 1-2-3 leap-year bug: 1900 epoch serials >= 60 align with unix_days = serial - 25569;
    // serials < 60 are shifted by +1 day (though Excel dates start at 1 = 1900-01-01).
    let adjusted = if !date1904 && serial < 60.0 {
        serial + 1.0
    } else {
        serial
    };
    let unix_secs_f = (adjusted - epoch_offset) * 86_400.0;
    let total_ms = (unix_secs_f * 1000.0).round() as i64;
    let total_secs = total_ms.div_euclid(1000);
    let ms = total_ms.rem_euclid(1000);
    let days = total_secs.div_euclid(86_400);
    let sod = total_secs.rem_euclid(86_400);

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }

    if sod == 0 && ms == 0 {
        Some(format!("{y:04}-{m:02}-{d:02}"))
    } else {
        let hour = sod / 3600;
        let minute = (sod % 3600) / 60;
        let second = sod % 60;
        Some(format!(
            "{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{ms:03}Z"
        ))
    }
}

fn normalize_zip_rel_path(base_dir: &str, target: &str) -> String {
    let slash = target.replace('\\', "/");
    let combined = if let Some(abs) = slash.strip_prefix('/') {
        abs.to_string()
    } else if base_dir.is_empty() {
        slash
    } else {
        format!("{base_dir}/{slash}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in combined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn parse_workbook_rels(data: &[u8]) -> HashMap<String, String> {
    let mut reader = Reader::from_reader(data);
    let mut rels = HashMap::new();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(e)) | Ok(Event::Start(e)) => {
                if local_name(e.name().as_ref()) == b"Relationship" {
                    let mut id = None;
                    let mut target = None;
                    for a in e.attributes().flatten() {
                        match a.key.as_ref() {
                            b"Id" => id = a.unescape_value().ok().map(|s| s.into_owned()),
                            b"Target" => target = a.unescape_value().ok().map(|s| s.into_owned()),
                            _ => {}
                        }
                    }
                    if let (Some(i), Some(t)) = (id, target) {
                        rels.insert(i, normalize_zip_rel_path("xl", &t));
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    rels
}

fn parse_workbook_info(
    data: &[u8],
    rels: &HashMap<String, String>,
) -> (Vec<(String, String)>, bool) {
    let mut reader = Reader::from_reader(data);
    let mut sheets = Vec::new();
    let mut date1904 = false;
    let mut buf = Vec::new();
    let mut idx = 1usize;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(e)) | Ok(Event::Start(e)) => {
                let ln_owned = local_name(e.name().as_ref()).to_vec();
                if ln_owned == b"workbookPr" {
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == b"date1904" {
                            if let Ok(v) = a.unescape_value() {
                                let low = v.trim().to_ascii_lowercase();
                                date1904 = low == "1" || low == "true";
                            }
                        }
                    }
                } else if ln_owned == b"sheet" {
                    let mut name = None;
                    let mut rid = None;
                    for a in e.attributes().flatten() {
                        let key = a.key.as_ref();
                        if key == b"name" {
                            name = a.unescape_value().ok().map(|s| s.into_owned());
                        } else if local_name(key) == b"id" {
                            rid = a.unescape_value().ok().map(|s| s.into_owned());
                        }
                    }
                    let sheet_name = name.unwrap_or_else(|| format!("Sheet{idx}"));
                    let path = rid
                        .and_then(|r| rels.get(&r).cloned())
                        .unwrap_or_else(|| format!("xl/worksheets/sheet{idx}.xml"));
                    sheets.push((sheet_name, path));
                    idx += 1;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    (sheets, date1904)
}

fn parse_worksheet(
    data: &[u8],
    shared_strings: &[String],
    date_styles: &[bool],
    date1904: bool,
) -> Result<Vec<Vec<String>>, ConvertError> {
    let mut reader = Reader::from_reader(data);
    let mut buf = Vec::new();
    let mut row_map: BTreeMap<usize, BTreeMap<usize, String>> = BTreeMap::new();
    let mut cur_row = 0usize;
    let mut cur_col = 0usize;
    let mut cell_type = String::new();
    let mut cell_style: Option<usize> = None;
    let mut in_cell = false;
    let mut in_val = false;
    let mut in_inline_t = false;
    let mut cell_text = String::new();
    let mut max_row = 0usize;
    let mut max_col = 0usize;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(e)) => {
                let name = e.name();
                let ln = local_name(name.as_ref());
                if ln == b"row" {
                    let mut explicit_r = None;
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == b"r" {
                            if let Ok(r_str) = a.unescape_value() {
                                let trimmed = r_str.trim();
                                if !trimmed.is_empty() {
                                    let r = trimmed.parse::<usize>().map_err(|_| {
                                        ConvertError::InputError(format!(
                                            "XLSX worksheet row {trimmed} exceeds {MAX_XLSX_ROW} limit"
                                        ))
                                    })?;
                                    explicit_r = Some(r);
                                }
                            }
                        }
                    }
                    cur_row = explicit_r.unwrap_or_else(|| cur_row.saturating_add(1));
                    cur_col = 0;
                    max_row = max_row.max(cur_row);
                    check_grid_bounds(max_row, max_col)?;
                } else if ln == b"c" {
                    let mut explicit_ref = None;
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == b"r" {
                            explicit_ref = a.unescape_value().ok().map(|s| s.into_owned());
                        }
                    }
                    if let Some(r_str) = explicit_ref {
                        if let Some((r, c)) = split_cell_ref(&r_str)? {
                            cur_row = r;
                            cur_col = c;
                        } else {
                            cur_col = cur_col.saturating_add(1);
                        }
                    } else {
                        cur_col = cur_col.saturating_add(1);
                    }
                    max_row = max_row.max(cur_row);
                    max_col = max_col.max(cur_col);
                    check_grid_bounds(max_row, max_col)?;
                }
            }
            Ok(Event::Start(e)) => {
                let name = e.name();
                let ln = local_name(name.as_ref());
                if ln == b"row" {
                    let mut explicit_r = None;
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == b"r" {
                            if let Ok(r_str) = a.unescape_value() {
                                let trimmed = r_str.trim();
                                if !trimmed.is_empty() {
                                    let r = trimmed.parse::<usize>().map_err(|_| {
                                        ConvertError::InputError(format!(
                                            "XLSX worksheet row {trimmed} exceeds {MAX_XLSX_ROW} limit"
                                        ))
                                    })?;
                                    explicit_r = Some(r);
                                }
                            }
                        }
                    }
                    cur_row = explicit_r.unwrap_or_else(|| cur_row.saturating_add(1));
                    cur_col = 0;
                    max_row = max_row.max(cur_row);
                    check_grid_bounds(max_row, max_col)?;
                } else if ln == b"c" {
                    in_cell = true;
                    cell_type.clear();
                    cell_style = None;
                    cell_text.clear();
                    let mut explicit_ref = None;
                    for a in e.attributes().flatten() {
                        match local_name(a.key.as_ref()) {
                            b"r" => explicit_ref = a.unescape_value().ok().map(|s| s.into_owned()),
                            b"t" => {
                                cell_type = a
                                    .unescape_value()
                                    .ok()
                                    .map(|s| s.into_owned())
                                    .unwrap_or_default()
                            }
                            b"s" => {
                                cell_style = a
                                    .unescape_value()
                                    .ok()
                                    .and_then(|s| s.trim().parse::<usize>().ok());
                            }
                            _ => {}
                        }
                    }
                    if let Some(r_str) = explicit_ref {
                        if let Some((r, c)) = split_cell_ref(&r_str)? {
                            cur_row = r;
                            cur_col = c;
                        } else {
                            cur_col = cur_col.saturating_add(1);
                        }
                    } else {
                        cur_col = cur_col.saturating_add(1);
                    }
                    max_row = max_row.max(cur_row);
                    max_col = max_col.max(cur_col);
                    check_grid_bounds(max_row, max_col)?;
                    if row_map.len().saturating_mul(max_col) > MAX_XLSX_CELLS {
                        return Err(ConvertError::InputError(format!(
                            "XLSX worksheet sparse grid exceeds {MAX_XLSX_CELLS} cells"
                        )));
                    }
                } else if in_cell && ln == b"v" {
                    in_val = true;
                } else if in_cell && ln == b"t" {
                    in_inline_t = true;
                }
            }
            Ok(Event::End(e)) => {
                let name = e.name();
                let ln = local_name(name.as_ref());
                if ln == b"v" {
                    in_val = false;
                } else if ln == b"t" {
                    in_inline_t = false;
                } else if ln == b"c" && in_cell {
                    in_cell = false;
                    let is_date = (cell_type.is_empty() || cell_type == "n")
                        && cell_style
                            .and_then(|idx| date_styles.get(idx).copied())
                            .unwrap_or(false);
                    let resolved = match cell_type.as_str() {
                        "s" => cell_text
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|idx| shared_strings.get(idx))
                            .cloned()
                            .unwrap_or_default(),
                        "b" => {
                            if cell_text.trim() == "1" {
                                "true".to_string()
                            } else {
                                "false".to_string()
                            }
                        }
                        _ if is_date => format_excel_serial_date(&cell_text, date1904)
                            .unwrap_or_else(|| cell_text.clone()),
                        _ => cell_text.clone(),
                    };
                    if !resolved.is_empty() {
                        row_map
                            .entry(cur_row)
                            .or_default()
                            .insert(cur_col, resolved);
                        if row_map.len().saturating_mul(max_col) > MAX_XLSX_CELLS {
                            return Err(ConvertError::InputError(format!(
                                "XLSX worksheet sparse grid exceeds {MAX_XLSX_CELLS} cells"
                            )));
                        }
                    }
                }
            }
            Ok(Event::Text(e)) if in_val || in_inline_t => {
                if let Ok(t) = e.unescape() {
                    cell_text.push_str(&t);
                }
            }
            Ok(Event::CData(e)) if in_val || in_inline_t => {
                cell_text.push_str(&String::from_utf8_lossy(e.as_ref()));
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(ConvertError::InputError(format!(
                    "XLSX conversion failed: invalid XML: {e}"
                )));
            }
            _ => {}
        }
        buf.clear();
    }

    if row_map.is_empty() {
        return Ok(Vec::new());
    }
    if row_map.len().saturating_mul(max_col) > MAX_XLSX_CELLS {
        return Err(ConvertError::InputError(format!(
            "XLSX worksheet sparse grid exceeds {MAX_XLSX_CELLS} cells"
        )));
    }
    let mut rows = Vec::with_capacity(row_map.len());
    for (_, cols) in row_map {
        let mut r = vec![String::new(); max_col];
        for (c, v) in cols {
            if c >= 1 && c <= max_col {
                r[c - 1] = v;
            }
        }
        rows.push(r);
    }
    Ok(rows)
}

pub fn convert_xlsx(buffer: &[u8], max_bytes: u64) -> Result<String, ConvertError> {
    let entries = sanitize_archive(buffer, "XLSX", max_bytes, |name, data| {
        if SHEET_XML_RE.is_match(name) {
            assert_safe_xlsx_worksheet_xml(data)?;
        }
        Ok(())
    })?;

    let shared_strings = entries
        .get("xl/sharedStrings.xml")
        .map(|d| parse_shared_strings(d))
        .unwrap_or_default();
    let date_styles = entries
        .get("xl/styles.xml")
        .map(|d| parse_styles_date_flags(d))
        .unwrap_or_default();
    let rels = entries
        .get("xl/_rels/workbook.xml.rels")
        .map(|d| parse_workbook_rels(d))
        .unwrap_or_default();

    let (sheets, date1904) = if let Some(wb) = entries.get("xl/workbook.xml") {
        parse_workbook_info(wb, &rels)
    } else {
        let list = entries
            .keys()
            .filter(|k| SHEET_XML_RE.is_match(k))
            .enumerate()
            .map(|(i, k)| (format!("Sheet{}", i + 1), k.clone()))
            .collect();
        (list, false)
    };

    if sheets.len() > MAX_XLSX_SHEETS {
        return Err(ConvertError::InputError(format!(
            "XLSX workbook exceeds {MAX_XLSX_SHEETS} sheets limit"
        )));
    }

    let mut sections = Vec::new();
    let mut total_out_bytes = 0usize;
    for (sheet_name, path) in sheets {
        let Some(sheet_data) = entries.get(&path) else {
            continue;
        };
        if !SHEET_XML_RE.is_match(&path) {
            assert_safe_xlsx_worksheet_xml(sheet_data)?;
        }
        let rows = parse_worksheet(sheet_data, &shared_strings, &date_styles, date1904)?;
        let table = rows_to_markdown_table(rows, false)
            .map_err(|e| ConvertError::InputError(format!("XLSX conversion failed: {e}")))?;
        if !table.is_empty() {
            let safe_title = sanitize_inline_meta(&sheet_name, 128);
            let title = if safe_title.is_empty() {
                "Sheet".to_string()
            } else {
                safe_title
            };
            let section = format!("## {title}\n\n{table}");
            total_out_bytes = total_out_bytes.saturating_add(section.len().saturating_add(2));
            if total_out_bytes > MAX_OUTPUT_BYTES {
                return Err(ConvertError::Failed(
                    "Converted output exceeds maximum size".to_string(),
                ));
            }
            sections.push(section);
        }
    }
    Ok(sections.join("\n\n"))
}
