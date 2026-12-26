use scraper::{ElementRef, Html, Node};

use crate::convert::csv_table::{fenced, rows_to_markdown_table};
use crate::convert::ConvertError;

fn decode_html_entities_once(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let rest = &s[i + 1..];
            // Numeric hex entity: &#x[0-9a-fA-F]+;? (optional semicolon, unbounded zero padding)
            if let Some(after_x) = rest.strip_prefix("#x").or_else(|| rest.strip_prefix("#X")) {
                let hex_len = after_x
                    .bytes()
                    .take_while(|b| b.is_ascii_hexdigit())
                    .count();
                if hex_len > 0 {
                    let digits = &after_x[..hex_len];
                    let stripped = digits.trim_start_matches('0');
                    let has_semi = after_x.as_bytes().get(hex_len) == Some(&b';');
                    let consumed = 1 + 2 + hex_len + usize::from(has_semi);
                    if !stripped.is_empty() {
                        if let Ok(cp) = u32::from_str_radix(stripped, 16) {
                            if cp > 0 && cp <= 0x10_FFFF {
                                if let Some(ch) = char::from_u32(cp) {
                                    out.push(ch);
                                    i += consumed;
                                    continue;
                                }
                            }
                        }
                    }
                    i += consumed;
                    continue;
                }
            }
            // Numeric decimal entity: &#\d+;? (optional semicolon, unbounded zero padding)
            if let Some(after_hash) = rest.strip_prefix('#') {
                let dec_len = after_hash
                    .bytes()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                if dec_len > 0 {
                    let digits = &after_hash[..dec_len];
                    let stripped = digits.trim_start_matches('0');
                    let has_semi = after_hash.as_bytes().get(dec_len) == Some(&b';');
                    let consumed = 1 + 1 + dec_len + usize::from(has_semi);
                    if !stripped.is_empty() {
                        if let Ok(cp) = stripped.parse::<u32>() {
                            if cp > 0 && cp <= 0x10_FFFF {
                                if let Some(ch) = char::from_u32(cp) {
                                    out.push(ch);
                                    i += consumed;
                                    continue;
                                }
                            }
                        }
                    }
                    i += consumed;
                    continue;
                }
            }
            // Named entity with semicolon
            if let Some(semi_rel) = rest.find(';') {
                if semi_rel > 0 && semi_rel <= 12 {
                    let entity = &rest[..semi_rel];
                    let repl = match entity.to_ascii_lowercase().as_str() {
                        "colon" => Some(":"),
                        "tab" => Some("\t"),
                        "newline" => Some("\n"),
                        "amp" => Some("&"),
                        "lt" => Some("<"),
                        "gt" => Some(">"),
                        "quot" => Some("\""),
                        "apos" => Some("'"),
                        "nbsp" => Some(" "),
                        _ => None,
                    };
                    if let Some(r) = repl {
                        out.push_str(r);
                        i += semi_rel + 2;
                        continue;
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

pub fn sanitize_markdown_url(raw_url: &str) -> String {
    let mut trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with('<') && trimmed.ends_with('>') && trimmed.len() >= 2 {
        trimmed = trimmed[1..trimmed.len() - 1].trim();
    }
    let mut normalized = decode_html_entities_once(&decode_html_entities_once(trimmed));
    if normalized.starts_with('<') && normalized.ends_with('>') && normalized.len() >= 2 {
        normalized = normalized[1..normalized.len() - 1].to_string();
    }
    normalized.retain(|c| {
        let code = c as u32;
        code > 0x20 && code != 0x7F
    });
    if normalized.is_empty() {
        return String::new();
    }
    if let Some(colon_idx) = normalized.find(':') {
        let slash_idx = normalized.find(['/', '?', '#']);
        if slash_idx.is_none() || colon_idx < slash_idx.unwrap() {
            let scheme = normalized[..colon_idx].to_ascii_lowercase();
            if !matches!(scheme.as_str(), "http" | "https" | "mailto") {
                return String::new();
            }
        }
    }
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        let code = ch as u32;
        if code <= 0x20 || code == 0x7F || matches!(ch, '(' | ')' | '<' | '>') {
            out.push_str(&format!("%{code:02X}"));
        } else {
            out.push(ch);
        }
    }
    out
}

fn contains_word_line_through(val: &str) -> bool {
    let low = val.to_ascii_lowercase();
    let needle = "line-through";
    let mut start = 0usize;
    while let Some(rel) = low[start..].find(needle) {
        let idx = start + rel;
        let end = idx + needle.len();
        let before_ok = idx == 0
            || !low.as_bytes()[idx - 1].is_ascii_alphanumeric()
                && low.as_bytes()[idx - 1] != b'_'
                && low.as_bytes()[idx - 1] != b'-';
        let after_ok = end == low.len()
            || !low.as_bytes()[end].is_ascii_alphanumeric()
                && low.as_bytes()[end] != b'_'
                && low.as_bytes()[end] != b'-';
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn has_inline_line_through(style: &str) -> bool {
    for decl in style.split(';') {
        let Some((prop, val)) = decl.split_once(':') else {
            continue;
        };
        let p = prop.trim().to_ascii_lowercase();
        if (p == "text-decoration" || p == "text-decoration-line")
            && contains_word_line_through(val)
        {
            return true;
        }
    }
    false
}

fn is_stripped_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "iframe" | "noscript" | "object" | "embed" | "applet" | "form"
    )
}

fn trim_trailing_lines_linear(md: &str) -> String {
    md.split('\n')
        .map(|l| l.trim_end_matches([' ', '\t']))
        .collect::<Vec<_>>()
        .join("\n")
}

fn collapse_blank_lines(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut nl_run = 0usize;
    for ch in md.chars() {
        if ch == '\n' {
            nl_run += 1;
            if nl_run <= 2 {
                out.push('\n');
            }
        } else {
            nl_run = 0;
            out.push(ch);
        }
    }
    out.trim().to_string()
}

fn wrap_inline_preserving_space(inner: &str, open: &str, close: &str) -> String {
    let core = inner.trim();
    if core.is_empty() {
        return inner.to_string();
    }
    let lead_len = inner.len() - inner.trim_start().len();
    let trail_start = inner.trim_end().len();
    format!(
        "{}{}{}{}{}",
        &inner[..lead_len],
        open,
        core,
        close,
        &inner[trail_start..]
    )
}

fn format_inline_code(inner: &str) -> String {
    let mut max_run = 0usize;
    let mut run = 0usize;
    for b in inner.bytes() {
        if b == b'`' {
            run += 1;
            if run > max_run {
                max_run = run;
            }
        } else {
            run = 0;
        }
    }
    let delim = "`".repeat(max_run + 1);
    let needs_pad = inner.starts_with('`')
        || inner.ends_with('`')
        || inner.starts_with(' ') && inner.ends_with(' ') && !inner.trim().is_empty();
    if needs_pad {
        format!("{delim} {inner} {delim}")
    } else {
        format!("{delim}{inner}{delim}")
    }
}

fn escape_md_text_char(ch: char, out: &mut String) {
    match ch {
        '\\' | '*' | '_' | '`' | '[' | ']' => {
            out.push('\\');
            out.push(ch);
        }
        _ => out.push(ch),
    }
}

const MAX_HTML_DEPTH: usize = 128;

pub fn html_to_markdown(html: &str) -> Result<String, ConvertError> {
    let doc = Html::parse_fragment(html);
    let mut out = String::new();
    let root = doc.root_element();
    render_children(root, &mut out, false, 0, 0)?;
    let trimmed = trim_trailing_lines_linear(&out);
    Ok(collapse_blank_lines(&trimmed))
}

fn render_children(
    el: ElementRef<'_>,
    out: &mut String,
    in_pre: bool,
    depth: usize,
    list_depth: usize,
) -> Result<(), ConvertError> {
    if depth >= MAX_HTML_DEPTH {
        return Ok(());
    }
    for child in el.children() {
        match child.value() {
            Node::Text(t) => {
                if in_pre {
                    out.push_str(t);
                } else {
                    let s: &str = t.as_ref();
                    let mut last_ws = out.ends_with([' ', '\n', '\t']);
                    for ch in s.chars() {
                        if ch.is_whitespace() {
                            if !last_ws {
                                out.push(' ');
                                last_ws = true;
                            }
                        } else {
                            escape_md_text_char(ch, out);
                            last_ws = false;
                        }
                    }
                }
            }
            Node::Element(_) => {
                if let Some(child_el) = ElementRef::wrap(child) {
                    render_element(child_el, out, in_pre, depth + 1, list_depth)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn render_element_string(
    el: ElementRef<'_>,
    in_pre: bool,
    depth: usize,
    list_depth: usize,
) -> Result<String, ConvertError> {
    let mut s = String::new();
    render_children(el, &mut s, in_pre, depth, list_depth)?;
    Ok(s)
}

fn render_element(
    el: ElementRef<'_>,
    out: &mut String,
    in_pre: bool,
    depth: usize,
    list_depth: usize,
) -> Result<(), ConvertError> {
    if depth >= MAX_HTML_DEPTH {
        return Ok(());
    }
    let tag = el.value().name().to_ascii_lowercase();
    if is_stripped_tag(&tag) {
        return Ok(());
    }

    let style_strike = el
        .value()
        .attr("style")
        .is_some_and(has_inline_line_through);

    let maybe_strike = |s: String| -> String {
        if style_strike && !s.trim().is_empty() {
            wrap_inline_preserving_space(&s, "~~", "~~")
        } else {
            s
        }
    };

    match tag.as_str() {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = tag[1..].parse::<usize>().unwrap_or(1);
            let inner = render_element_string(el, false, depth, list_depth)?;
            let inner = maybe_strike(inner.trim().to_string());
            if !inner.is_empty() {
                if !out.is_empty() && !out.ends_with("\n\n") {
                    out.push_str("\n\n");
                }
                out.push_str(&"#".repeat(level));
                out.push(' ');
                out.push_str(&inner);
                out.push_str("\n\n");
            }
        }
        "p" | "div" | "section" | "article" | "main" | "header" | "footer" | "nav" | "aside"
        | "figure" | "figcaption" | "dl" | "dt" | "dd" => {
            let inner = render_element_string(el, false, depth, list_depth)?;
            let inner = maybe_strike(inner.trim().to_string());
            if !inner.is_empty() {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push_str("\n\n");
                } else if out.ends_with('\n') && !out.ends_with("\n\n") {
                    out.push('\n');
                }
                out.push_str(&inner);
                out.push_str("\n\n");
            }
        }
        "br" => out.push('\n'),
        "hr" => out.push_str("\n\n---\n\n"),
        "strong" | "b" => {
            let inner = render_element_string(el, false, depth, list_depth)?;
            let wrapped = wrap_inline_preserving_space(&inner, "**", "**");
            out.push_str(&maybe_strike(wrapped));
        }
        "em" | "i" => {
            let inner = render_element_string(el, false, depth, list_depth)?;
            let wrapped = wrap_inline_preserving_space(&inner, "*", "*");
            out.push_str(&maybe_strike(wrapped));
        }
        "del" | "s" | "strike" => {
            let inner = render_element_string(el, false, depth, list_depth)?;
            out.push_str(&wrap_inline_preserving_space(&inner, "~~", "~~"));
        }
        "code" if !in_pre => {
            let inner = render_element_string(el, true, depth, list_depth)?;
            out.push_str(&maybe_strike(format_inline_code(&inner)));
        }
        "pre" => {
            let mut lang = String::new();
            let mut body = String::new();
            for c in el.children() {
                match c.value() {
                    Node::Text(t) => body.push_str(t),
                    Node::Element(_) => {
                        if let Some(ce) = ElementRef::wrap(c) {
                            if ce.value().name().eq_ignore_ascii_case("code") && lang.is_empty() {
                                if let Some(cls) = ce.value().attr("class") {
                                    for part in cls.split_whitespace() {
                                        if let Some(l) = part.strip_prefix("language-") {
                                            lang = l.to_string();
                                            break;
                                        }
                                    }
                                }
                            }
                            body.push_str(&render_element_string(ce, true, depth + 1, list_depth)?);
                        }
                    }
                    _ => {}
                }
            }
            if !out.is_empty() && !out.ends_with("\n\n") {
                out.push_str("\n\n");
            }
            out.push_str(&fenced(&lang, &body));
            out.push_str("\n\n");
        }
        "blockquote" => {
            let inner = render_element_string(el, false, depth, list_depth)?;
            let inner = inner.trim();
            if !inner.is_empty() {
                if !out.is_empty() && !out.ends_with("\n\n") {
                    out.push_str("\n\n");
                }
                for line in inner.split('\n') {
                    out.push_str("> ");
                    out.push_str(line);
                    out.push('\n');
                }
                out.push('\n');
            }
        }
        "ul" | "ol" => {
            if !out.is_empty() && !out.ends_with('\n') {
                if list_depth > 0 {
                    out.push('\n');
                } else {
                    out.push_str("\n\n");
                }
            }
            let ordered = tag == "ol";
            let mut idx = if ordered {
                el.value()
                    .attr("start")
                    .and_then(|s| s.trim().parse::<usize>().ok())
                    .filter(|&n| n >= 1)
                    .unwrap_or(1)
            } else {
                1
            };
            let indent = "  ".repeat(list_depth);
            for c in el.children() {
                if let Some(li) = ElementRef::wrap(c) {
                    if li.value().name().eq_ignore_ascii_case("li") {
                        let li_strike = li
                            .value()
                            .attr("style")
                            .is_some_and(has_inline_line_through);
                        let mut item_text = String::new();
                        render_children(li, &mut item_text, false, depth + 1, list_depth + 1)?;
                        let trimmed = item_text.trim_matches([' ', '\t', '\r', '\n']);
                        let formatted = if li_strike && !trimmed.is_empty() {
                            if let Some((head, tail)) = trimmed.split_once('\n') {
                                format!("~~{head}~~\n{tail}")
                            } else {
                                format!("~~{trimmed}~~")
                            }
                        } else {
                            trimmed.to_string()
                        };
                        if ordered {
                            out.push_str(&format!("{indent}{idx}. {formatted}\n"));
                            idx += 1;
                        } else {
                            out.push_str(&format!("{indent}- {formatted}\n"));
                        }
                    }
                }
            }
            if list_depth == 0 {
                out.push('\n');
            }
        }
        "input" => {
            let t = el.value().attr("type").unwrap_or("").to_ascii_lowercase();
            if t == "checkbox" {
                if el.value().attr("checked").is_some() {
                    out.push_str("[x]");
                } else {
                    out.push_str("[ ]");
                }
            }
        }
        "a" => {
            let inner = render_element_string(el, false, depth, list_depth)?;
            let href = sanitize_markdown_url(el.value().attr("href").unwrap_or(""));
            let rendered = if href.is_empty() {
                inner
            } else if !inner.is_empty() {
                format!("[{inner}]({href})")
            } else {
                String::new()
            };
            out.push_str(&maybe_strike(rendered));
        }
        "img" => {
            let raw_src = el.value().attr("src").unwrap_or("").trim();
            let raw_data_src = el.value().attr("data-src").unwrap_or("").trim();
            let chosen = if !raw_data_src.is_empty()
                && (raw_src.is_empty() || raw_src.to_ascii_lowercase().starts_with("data:"))
            {
                raw_data_src
            } else {
                raw_src
            };
            let safe_src = sanitize_markdown_url(chosen);
            if !safe_src.is_empty() {
                let alt: String = el
                    .value()
                    .attr("alt")
                    .unwrap_or("")
                    .chars()
                    .map(|c| {
                        if matches!(c, '[' | ']' | '\r' | '\n') {
                            ' '
                        } else {
                            c
                        }
                    })
                    .collect();
                out.push_str("![");
                out.push_str(&alt);
                out.push_str("](");
                out.push_str(&safe_src);
                out.push(')');
            }
        }
        "table" => {
            let mut rows: Vec<Vec<String>> = Vec::new();
            collect_table_rows(el, &mut rows, depth + 1, list_depth)?;
            let md_tbl = rows_to_markdown_table(rows, false).map_err(|e| {
                ConvertError::InputError(format!("HTML table conversion failed: {e}"))
            })?;
            if !md_tbl.is_empty() {
                if !out.is_empty() && !out.ends_with("\n\n") {
                    out.push_str("\n\n");
                }
                out.push_str(&md_tbl);
                out.push_str("\n\n");
            }
        }
        _ => {
            let inner = render_element_string(el, in_pre, depth, list_depth)?;
            out.push_str(&maybe_strike(inner));
        }
    }
    Ok(())
}

fn collect_table_rows(
    el: ElementRef<'_>,
    rows: &mut Vec<Vec<String>>,
    depth: usize,
    list_depth: usize,
) -> Result<(), ConvertError> {
    if depth >= MAX_HTML_DEPTH {
        return Ok(());
    }
    for c in el.children() {
        if let Some(ce) = ElementRef::wrap(c) {
            let name = ce.value().name().to_ascii_lowercase();
            if name == "tr" {
                let mut cells = Vec::new();
                for cell_node in ce.children() {
                    if let Some(cell_el) = ElementRef::wrap(cell_node) {
                        let cn = cell_el.value().name().to_ascii_lowercase();
                        if cn == "td" || cn == "th" {
                            let cell_strike = cell_el
                                .value()
                                .attr("style")
                                .is_some_and(has_inline_line_through);
                            let txt = render_element_string(cell_el, false, depth + 1, list_depth)?
                                .trim()
                                .to_string();
                            let txt = if cell_strike && !txt.is_empty() {
                                wrap_inline_preserving_space(&txt, "~~", "~~")
                            } else {
                                txt
                            };
                            cells.push(txt);
                        }
                    }
                }
                if !cells.is_empty() {
                    rows.push(cells);
                }
            } else if matches!(name.as_str(), "thead" | "tbody" | "tfoot") {
                collect_table_rows(ce, rows, depth + 1, list_depth)?;
            }
        }
    }
    Ok(())
}
