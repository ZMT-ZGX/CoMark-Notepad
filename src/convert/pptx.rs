use std::sync::LazyLock;

use regex::Regex;

use crate::convert::archive::sanitize_archive;
use crate::convert::csv_table::rows_to_markdown_table;
use crate::convert::ConvertError;

static SLIDE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^ppt/slides/slide(\d+)\.xml$").unwrap());
static PH_TYPE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\btype\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap());

struct XmlElement<'a> {
    attrs: &'a str,
    inner: &'a str,
}

fn decode_xml_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(rel) = s[i + 1..].find(';') {
                if rel > 0 {
                    let ent = &s[i + 1..i + 1 + rel];
                    if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                        if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                            let stripped = hex.trim_start_matches('0');
                            if stripped.is_empty() {
                                i += rel + 2;
                                continue;
                            }
                            if let Ok(cp) = u32::from_str_radix(stripped, 16) {
                                if let Some(ch) = char::from_u32(cp) {
                                    if cp > 0 {
                                        out.push(ch);
                                    }
                                }
                            }
                            i += rel + 2;
                            continue;
                        }
                    } else if let Some(dec) = ent.strip_prefix('#') {
                        if !dec.is_empty() && dec.bytes().all(|b| b.is_ascii_digit()) {
                            let stripped = dec.trim_start_matches('0');
                            if stripped.is_empty() {
                                i += rel + 2;
                                continue;
                            }
                            if let Ok(cp) = stripped.parse::<u32>() {
                                if let Some(ch) = char::from_u32(cp) {
                                    if cp > 0 {
                                        out.push(ch);
                                    }
                                }
                            }
                            i += rel + 2;
                            continue;
                        }
                    } else {
                        let repl = match ent {
                            "lt" => Some('<'),
                            "gt" => Some('>'),
                            "quot" => Some('"'),
                            "apos" => Some('\''),
                            "amp" => Some('&'),
                            _ => None,
                        };
                        if let Some(ch) = repl {
                            out.push(ch);
                            i += rel + 2;
                            continue;
                        }
                    }
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_tag_boundary(b: Option<u8>) -> bool {
    matches!(b, Some(b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r'))
}

/// Find non-overlapping top-level occurrences of `<tag_name ...>...</tag_name>`
/// (or self-closing `<tag_name .../>`) in O(N) time with zero regex backtracking.
fn find_xml_elements<'a>(xml: &'a str, tag_name: &str) -> Vec<XmlElement<'a>> {
    let mut results = Vec::new();
    let open_token = format!("<{tag_name}");
    let close_token = format!("</{tag_name}>");
    let bytes = xml.as_bytes();
    let mut pos = 0usize;

    while pos < xml.len() {
        let Some(rel) = xml[pos..].find(&open_token) else {
            break;
        };
        let start = pos + rel;
        let after = start + open_token.len();
        if !is_tag_boundary(bytes.get(after).copied()) {
            pos = after;
            continue;
        }
        let Some(gt_rel) = xml[after..].find('>') else {
            break;
        };
        let gt = after + gt_rel;
        let self_closing = gt > 0 && bytes[gt - 1] == b'/';
        let attrs = &xml[after..if self_closing { gt - 1 } else { gt }];
        if self_closing {
            results.push(XmlElement { attrs, inner: "" });
            pos = gt + 1;
            continue;
        }

        let mut depth = 1usize;
        let mut cursor = gt + 1;
        while depth > 0 && cursor < xml.len() {
            let next_open = xml[cursor..].find(&open_token).map(|p| cursor + p);
            let next_close = xml[cursor..].find(&close_token).map(|p| cursor + p);
            let Some(close_pos) = next_close else {
                break;
            };
            if let Some(open_pos) = next_open {
                if open_pos < close_pos {
                    let oa = open_pos + open_token.len();
                    if matches!(
                        bytes.get(oa).copied(),
                        Some(b'>' | b' ' | b'\t' | b'\n' | b'\r')
                    ) {
                        if let Some(ogt_rel) = xml[oa..].find('>') {
                            let ogt = oa + ogt_rel;
                            if bytes[ogt - 1] != b'/' {
                                depth += 1;
                            }
                            cursor = ogt + 1;
                        } else {
                            cursor = oa;
                        }
                    } else {
                        cursor = oa;
                    }
                    continue;
                }
            }
            depth -= 1;
            if depth == 0 {
                results.push(XmlElement {
                    attrs,
                    inner: &xml[gt + 1..close_pos],
                });
                pos = close_pos + close_token.len();
                break;
            }
            cursor = close_pos + close_token.len();
        }
        if depth > 0 {
            break;
        }
    }
    results
}

fn has_ph_type(xml: &str, types: &[&str]) -> bool {
    for el in find_xml_elements(xml, "p:ph") {
        if let Some(caps) = PH_TYPE_RE.captures(el.attrs) {
            let val = caps
                .get(1)
                .or_else(|| caps.get(2))
                .map(|m| m.as_str())
                .unwrap_or("");
            if types.contains(&val) {
                return true;
            }
        }
    }
    false
}

fn extract_texts(xml: &str) -> Vec<String> {
    let mut texts = Vec::new();
    for el in find_xml_elements(xml, "a:t") {
        let decoded = decode_xml_entities(el.inner);
        let t = decoded.trim();
        if !t.is_empty() {
            texts.push(t.to_string());
        }
    }
    texts
}

fn extract_table(table_xml: &str) -> Result<String, ConvertError> {
    let mut rows = Vec::new();
    for tr in find_xml_elements(table_xml, "a:tr") {
        let mut cells = Vec::new();
        for tc in find_xml_elements(tr.inner, "a:tc") {
            cells.push(extract_texts(tc.inner).join(" "));
        }
        rows.push(cells);
    }
    rows_to_markdown_table(rows, false)
        .map_err(|e| ConvertError::InputError(format!("PPTX conversion failed: {e}")))
}

struct Slide {
    num: usize,
    title: String,
    tables: Vec<String>,
    texts: Vec<String>,
    notes: Vec<String>,
}

pub fn convert_pptx(buffer: &[u8], max_bytes: u64) -> Result<String, ConvertError> {
    let entries = sanitize_archive(buffer, "PPTX", max_bytes, |_, _| Ok(()))?;

    let mut slide_entries: Vec<(usize, &Vec<u8>)> = entries
        .iter()
        .filter_map(|(name, data)| {
            let caps = SLIDE_RE.captures(name)?;
            let num = caps.get(1)?.as_str().parse::<usize>().ok()?;
            Some((num, data))
        })
        .collect();
    slide_entries.sort_by_key(|(num, _)| *num);

    if slide_entries.is_empty() {
        return Err(ConvertError::InputError(
            "PPTX conversion failed: No slide content found in PPTX".to_string(),
        ));
    }

    let mut slides = Vec::with_capacity(slide_entries.len());
    for (num, data) in slide_entries {
        let xml = String::from_utf8_lossy(data);
        let mut tables = Vec::new();
        for tbl in find_xml_elements(&xml, "a:tbl") {
            let md_tbl = extract_table(tbl.inner)?;
            if !md_tbl.is_empty() {
                tables.push(md_tbl);
            }
        }

        let mut all_texts = Vec::new();
        let mut title = String::new();
        let mut title_found = false;
        for sp in find_xml_elements(&xml, "p:sp") {
            if has_ph_type(sp.inner, &["ctrTitle", "title"]) {
                if !title_found {
                    title = extract_texts(sp.inner).join(" ");
                    title_found = true;
                }
                continue;
            }
            all_texts.extend(extract_texts(sp.inner));
        }

        let texts: Vec<String> = if !title.is_empty() {
            all_texts.into_iter().filter(|t| t != &title).collect()
        } else {
            all_texts
        };

        let mut notes = Vec::new();
        let notes_key = format!("ppt/notesSlides/notesSlide{num}.xml");
        if let Some(ndata) = entries.get(&notes_key) {
            let nxml = String::from_utf8_lossy(ndata);
            for sp in find_xml_elements(&nxml, "p:sp") {
                if has_ph_type(sp.inner, &["sldImg"]) {
                    continue;
                }
                for txt in extract_texts(sp.inner) {
                    let trimmed = txt.trim();
                    if !trimmed.is_empty() && !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                        notes.push(txt);
                    }
                }
            }
        }

        slides.push(Slide {
            num,
            title,
            tables,
            texts,
            notes,
        });
    }

    let sections: Vec<String> = slides
        .into_iter()
        .map(|s| {
            let mut parts = Vec::new();
            if !s.title.is_empty() {
                parts.push(format!("## {}\n", s.title));
            } else {
                parts.push(format!("<!-- Slide {} -->\n", s.num));
            }
            parts.extend(s.tables);
            if !s.texts.is_empty() {
                parts.push(s.texts.join("\n\n"));
            }
            if !s.notes.is_empty() {
                parts.push(format!("> **Notes:**\n> {}", s.notes.join("\n> ")));
            }
            parts.join("\n\n")
        })
        .collect();

    Ok(sections.join("\n\n---\n\n"))
}
