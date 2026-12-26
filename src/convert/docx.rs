use std::collections::HashMap;

use quick_xml::events::Event;
use quick_xml::Reader;

use crate::convert::archive::sanitize_archive;
use crate::convert::csv_table::rows_to_markdown_table;
use crate::convert::html::sanitize_markdown_url;
use crate::convert::ConvertError;

fn local_name(name: &[u8]) -> &[u8] {
    match name.iter().rposition(|&b| b == b':') {
        Some(idx) => &name[idx + 1..],
        None => name,
    }
}

fn parse_rels(data: &[u8]) -> HashMap<String, String> {
    let mut reader = Reader::from_reader(data);
    let mut rels = HashMap::new();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(e)) | Ok(Event::Start(e)) => {
                if local_name(e.name().as_ref()) == b"Relationship" {
                    let mut id = None;
                    let mut target = None;
                    let mut mode = None;
                    for a in e.attributes().flatten() {
                        match a.key.as_ref() {
                            b"Id" => id = a.unescape_value().ok().map(|s| s.into_owned()),
                            b"Target" => target = a.unescape_value().ok().map(|s| s.into_owned()),
                            b"TargetMode" => mode = a.unescape_value().ok().map(|s| s.into_owned()),
                            _ => {}
                        }
                    }
                    if mode.as_deref() == Some("External") {
                        if let (Some(i), Some(t)) = (id, target) {
                            rels.insert(i, t);
                        }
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

#[derive(Default)]
struct StyleEntry {
    name: Option<String>,
    based_on: Option<String>,
    outline_lvl: Option<usize>,
}

fn parse_styles(data: &[u8]) -> HashMap<String, usize> {
    let mut reader = Reader::from_reader(data);
    let mut raw: HashMap<String, StyleEntry> = HashMap::new();
    let mut buf = Vec::new();
    let mut cur_id: Option<String> = None;
    let mut cur_entry = StyleEntry::default();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let ln = local_name(e.name().as_ref()).to_vec();
                if ln == b"style" {
                    let mut id = None;
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == b"styleId" {
                            id = a.unescape_value().ok().map(|s| s.into_owned());
                        }
                    }
                    cur_id = id;
                    cur_entry = StyleEntry::default();
                } else if cur_id.is_some() {
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == b"val" {
                            if let Ok(v) = a.unescape_value() {
                                match ln.as_slice() {
                                    b"name" => cur_entry.name = Some(v.into_owned()),
                                    b"basedOn" => cur_entry.based_on = Some(v.into_owned()),
                                    b"outlineLvl" => {
                                        if let Ok(n) = v.trim().parse::<usize>() {
                                            if n < 6 {
                                                cur_entry.outline_lvl = Some(n + 1);
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
            Ok(Event::Empty(e)) if cur_id.is_some() => {
                let ln = local_name(e.name().as_ref()).to_vec();
                for a in e.attributes().flatten() {
                    if local_name(a.key.as_ref()) == b"val" {
                        if let Ok(v) = a.unescape_value() {
                            match ln.as_slice() {
                                b"name" => cur_entry.name = Some(v.into_owned()),
                                b"basedOn" => cur_entry.based_on = Some(v.into_owned()),
                                b"outlineLvl" => {
                                    if let Ok(n) = v.trim().parse::<usize>() {
                                        if n < 6 {
                                            cur_entry.outline_lvl = Some(n + 1);
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            Ok(Event::End(e)) => {
                if local_name(e.name().as_ref()) == b"style" {
                    if let Some(id) = cur_id.take() {
                        raw.insert(id, std::mem::take(&mut cur_entry));
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    fn heading_from_label(label: &str) -> Option<usize> {
        let low = label
            .trim()
            .to_ascii_lowercase()
            .replace([' ', '-', '_'], "");
        if low == "title" {
            return Some(1);
        }
        if low == "subtitle" {
            return Some(2);
        }
        if let Some(rest) = low.strip_prefix("heading") {
            if let Ok(lvl) = rest.parse::<usize>() {
                return Some(lvl.clamp(1, 6));
            }
        }
        None
    }

    let mut headings = HashMap::new();
    for id in raw.keys() {
        let mut cursor = Some(id.as_str());
        let mut depth = 0usize;
        let mut resolved = heading_from_label(id);
        while resolved.is_none() && depth < 16 {
            let Some(cid) = cursor else { break };
            let Some(entry) = raw.get(cid) else { break };
            if let Some(ref name) = entry.name {
                resolved = heading_from_label(name);
            }
            if resolved.is_none() {
                resolved = entry.outline_lvl;
            }
            cursor = entry.based_on.as_deref();
            depth += 1;
        }
        if let Some(lvl) = resolved {
            headings.insert(id.clone(), lvl);
        }
    }
    headings
}

/// Parse `word/numbering.xml` -> map `(numId, ilvl)` -> `is_ordered`.
fn parse_numbering(data: &[u8]) -> HashMap<(String, usize), bool> {
    let mut reader = Reader::from_reader(data);
    let mut buf = Vec::new();
    let mut abstract_levels: HashMap<(String, usize), bool> = HashMap::new();
    let mut num_to_abstract: HashMap<String, String> = HashMap::new();

    let mut cur_abs: Option<String> = None;
    let mut cur_ilvl: Option<usize> = None;
    let mut cur_num: Option<String> = None;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let ln = local_name(e.name().as_ref()).to_vec();
                match ln.as_slice() {
                    b"abstractNum" => {
                        for a in e.attributes().flatten() {
                            if local_name(a.key.as_ref()) == b"abstractNumId" {
                                cur_abs = a.unescape_value().ok().map(|s| s.into_owned());
                            }
                        }
                    }
                    b"lvl" if cur_abs.is_some() => {
                        for a in e.attributes().flatten() {
                            if local_name(a.key.as_ref()) == b"ilvl" {
                                cur_ilvl =
                                    a.unescape_value().ok().and_then(|s| s.trim().parse().ok());
                            }
                        }
                    }
                    b"num" => {
                        for a in e.attributes().flatten() {
                            if local_name(a.key.as_ref()) == b"numId" {
                                cur_num = a.unescape_value().ok().map(|s| s.into_owned());
                            }
                        }
                    }
                    b"numFmt" if cur_abs.is_some() && cur_ilvl.is_some() => {
                        for a in e.attributes().flatten() {
                            if local_name(a.key.as_ref()) == b"val" {
                                if let Ok(v) = a.unescape_value() {
                                    let ordered = matches!(
                                        v.trim().to_ascii_lowercase().as_str(),
                                        "decimal"
                                            | "lowerletter"
                                            | "upperletter"
                                            | "lowerroman"
                                            | "upperroman"
                                    );
                                    if let (Some(abs), Some(ilvl)) = (&cur_abs, cur_ilvl) {
                                        abstract_levels.insert((abs.clone(), ilvl), ordered);
                                    }
                                }
                            }
                        }
                    }
                    b"abstractNumId" if cur_num.is_some() => {
                        for a in e.attributes().flatten() {
                            if local_name(a.key.as_ref()) == b"val" {
                                if let (Some(num), Ok(v)) = (&cur_num, a.unescape_value()) {
                                    num_to_abstract.insert(num.clone(), v.into_owned());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let ln = local_name(e.name().as_ref()).to_vec();
                match ln.as_slice() {
                    b"numFmt" if cur_abs.is_some() && cur_ilvl.is_some() => {
                        for a in e.attributes().flatten() {
                            if local_name(a.key.as_ref()) == b"val" {
                                if let Ok(v) = a.unescape_value() {
                                    let ordered = matches!(
                                        v.trim().to_ascii_lowercase().as_str(),
                                        "decimal"
                                            | "lowerletter"
                                            | "upperletter"
                                            | "lowerroman"
                                            | "upperroman"
                                    );
                                    if let (Some(abs), Some(ilvl)) = (&cur_abs, cur_ilvl) {
                                        abstract_levels.insert((abs.clone(), ilvl), ordered);
                                    }
                                }
                            }
                        }
                    }
                    b"abstractNumId" if cur_num.is_some() => {
                        for a in e.attributes().flatten() {
                            if local_name(a.key.as_ref()) == b"val" {
                                if let (Some(num), Ok(v)) = (&cur_num, a.unescape_value()) {
                                    num_to_abstract.insert(num.clone(), v.into_owned());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                let ln = local_name(e.name().as_ref()).to_vec();
                match ln.as_slice() {
                    b"abstractNum" => cur_abs = None,
                    b"lvl" => cur_ilvl = None,
                    b"num" => cur_num = None,
                    _ => {}
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    let mut out = HashMap::new();
    for (num_id, abs_id) in num_to_abstract {
        for ((a_id, ilvl), ordered) in &abstract_levels {
            if a_id == &abs_id {
                out.insert((num_id.clone(), *ilvl), *ordered);
            }
        }
    }
    out
}

fn is_ooxml_toggle_on(e: &quick_xml::events::BytesStart<'_>) -> bool {
    for a in e.attributes().flatten() {
        if local_name(a.key.as_ref()) == b"val" {
            if let Ok(v) = a.unescape_value() {
                let low = v.trim().to_ascii_lowercase();
                if matches!(low.as_str(), "0" | "false" | "off") {
                    return false;
                }
            }
        }
    }
    true
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct RunStyle {
    bold: bool,
    italic: bool,
    strike: bool,
}

enum PSeg {
    Styled(RunStyle, String),
    Raw(String),
}

struct ParagraphState {
    heading: Option<usize>,
    in_list: bool,
    ilvl: usize,
    num_id: Option<String>,
    in_ppr: bool,
    in_num_pr: bool,
    in_rpr: bool,
    in_t: bool,
    cur_style: RunStyle,
    link_url: Option<String>,
    link_segs: Vec<PSeg>,
    segs: Vec<PSeg>,
}

impl ParagraphState {
    fn new() -> Self {
        Self {
            heading: None,
            in_list: false,
            ilvl: 0,
            num_id: None,
            in_ppr: false,
            in_num_pr: false,
            in_rpr: false,
            in_t: false,
            cur_style: RunStyle::default(),
            link_url: None,
            link_segs: Vec::new(),
            segs: Vec::new(),
        }
    }

    fn push_styled(&mut self, style: RunStyle, text: &str) {
        if text.is_empty() {
            return;
        }
        let target = if self.link_url.is_some() {
            &mut self.link_segs
        } else {
            &mut self.segs
        };
        if let Some(PSeg::Styled(prev_style, prev_text)) = target.last_mut() {
            if *prev_style == style {
                prev_text.push_str(text);
                return;
            }
        }
        target.push(PSeg::Styled(style, text.to_string()));
    }

    fn push_raw(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        self.segs.push(PSeg::Raw(text));
    }

    fn render_segs(segs: &[PSeg]) -> String {
        let mut out = String::new();
        for seg in segs {
            match seg {
                PSeg::Raw(s) => out.push_str(s),
                PSeg::Styled(style, text) => {
                    if !style.bold && !style.italic && !style.strike {
                        out.push_str(text);
                        continue;
                    }
                    let core = text.trim();
                    if core.is_empty() {
                        out.push_str(text);
                        continue;
                    }
                    let lead_len = text.len() - text.trim_start().len();
                    let trail_start = text.trim_end().len();
                    let lead = &text[..lead_len];
                    let trail = &text[trail_start..];
                    out.push_str(lead);
                    let mut wrapped = core.to_string();
                    if style.strike {
                        wrapped = format!("~~{wrapped}~~");
                    }
                    if style.bold && style.italic {
                        wrapped = format!("***{wrapped}***");
                    } else if style.bold {
                        wrapped = format!("**{wrapped}**");
                    } else if style.italic {
                        wrapped = format!("*{wrapped}*");
                    }
                    out.push_str(&wrapped);
                    out.push_str(trail);
                }
            }
        }
        out
    }

    fn render(&self) -> String {
        Self::render_segs(&self.segs)
    }
}

fn resolve_heading(val: &str, style_headings: &HashMap<String, usize>) -> Option<usize> {
    if let Some(&lvl) = style_headings.get(val) {
        return Some(lvl);
    }
    let low = val.trim().to_ascii_lowercase().replace([' ', '-', '_'], "");
    if low == "title" {
        return Some(1);
    }
    if low == "subtitle" {
        return Some(2);
    }
    if let Some(n) = low.strip_prefix("heading") {
        if let Ok(lvl) = n.parse::<usize>() {
            return Some(lvl.clamp(1, 6));
        }
    }
    None
}

enum Block {
    Text(String),
    ListItem {
        ilvl: usize,
        ordered: bool,
        num_key: String,
        text: String,
    },
}

fn parse_word_xml(
    xml: &[u8],
    rels: &HashMap<String, String>,
    style_headings: &HashMap<String, usize>,
    numbering: &HashMap<(String, usize), bool>,
    label: &str,
) -> Result<Vec<String>, ConvertError> {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut blocks: Vec<Block> = Vec::new();

    let mut p_stack: Vec<ParagraphState> = Vec::new();
    let mut skip_depth = 0usize;
    let mut tbl_depth = 0usize;
    let mut tc_depth = 0usize;
    let mut cur_table: Vec<Vec<String>> = Vec::new();
    let mut cur_row: Vec<String> = Vec::new();
    let mut cur_cell = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let ln = local_name(e.name().as_ref()).to_vec();
                if skip_depth > 0 {
                    if ln == b"Fallback" || ln == b"del" {
                        skip_depth += 1;
                    }
                    buf.clear();
                    continue;
                }
                if ln == b"Fallback" || ln == b"del" {
                    skip_depth = 1;
                    buf.clear();
                    continue;
                }
                match ln.as_slice() {
                    b"tbl" => {
                        tbl_depth += 1;
                        if tbl_depth == 1 {
                            cur_table.clear();
                        }
                    }
                    b"tr" if tbl_depth == 1 => cur_row.clear(),
                    b"tc" if tbl_depth > 0 => {
                        tc_depth += 1;
                        if tbl_depth == 1 && tc_depth == 1 {
                            cur_cell.clear();
                        }
                    }
                    b"p" => p_stack.push(ParagraphState::new()),
                    b"pPr" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.in_ppr = true;
                        }
                    }
                    b"numPr" => {
                        if let Some(p) = p_stack.last_mut() {
                            if p.in_ppr {
                                p.in_num_pr = true;
                                p.in_list = true;
                            }
                        }
                    }
                    b"ilvl" => {
                        if let Some(p) = p_stack.last_mut() {
                            if p.in_num_pr {
                                for a in e.attributes().flatten() {
                                    if local_name(a.key.as_ref()) == b"val" {
                                        if let Ok(v) = a.unescape_value() {
                                            if let Ok(n) = v.trim().parse::<usize>() {
                                                p.ilvl = n.min(8);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    b"numId" => {
                        if let Some(p) = p_stack.last_mut() {
                            if p.in_num_pr {
                                for a in e.attributes().flatten() {
                                    if local_name(a.key.as_ref()) == b"val" {
                                        p.num_id = a.unescape_value().ok().map(|s| s.into_owned());
                                    }
                                }
                            }
                        }
                    }
                    b"pStyle" => {
                        if let Some(p) = p_stack.last_mut() {
                            if p.in_ppr {
                                for a in e.attributes().flatten() {
                                    if local_name(a.key.as_ref()) == b"val" {
                                        if let Ok(v) = a.unescape_value() {
                                            if let Some(lvl) = resolve_heading(&v, style_headings) {
                                                p.heading = Some(lvl);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    b"r" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.cur_style = RunStyle::default();
                        }
                    }
                    b"rPr" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.in_rpr = true;
                            p.cur_style = RunStyle::default();
                        }
                    }
                    b"b" => {
                        if let Some(p) = p_stack.last_mut() {
                            if p.in_rpr {
                                p.cur_style.bold = is_ooxml_toggle_on(&e);
                            }
                        }
                    }
                    b"i" => {
                        if let Some(p) = p_stack.last_mut() {
                            if p.in_rpr {
                                p.cur_style.italic = is_ooxml_toggle_on(&e);
                            }
                        }
                    }
                    b"strike" | b"dstrike" => {
                        if let Some(p) = p_stack.last_mut() {
                            if p.in_rpr {
                                p.cur_style.strike = is_ooxml_toggle_on(&e);
                            }
                        }
                    }
                    b"hyperlink" => {
                        if let Some(p) = p_stack.last_mut() {
                            let mut rid = None;
                            for a in e.attributes().flatten() {
                                if local_name(a.key.as_ref()) == b"id" {
                                    rid = a.unescape_value().ok().map(|s| s.into_owned());
                                }
                            }
                            p.link_url = rid.and_then(|r| rels.get(&r).cloned());
                            p.link_segs.clear();
                        }
                    }
                    b"t" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.in_t = true;
                        }
                    }
                    b"br" | b"cr" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.push_styled(RunStyle::default(), "\n");
                        }
                    }
                    b"tab" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.push_styled(RunStyle::default(), " ");
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                if skip_depth > 0 {
                    buf.clear();
                    continue;
                }
                let ln = local_name(e.name().as_ref()).to_vec();
                let Some(p) = p_stack.last_mut() else {
                    buf.clear();
                    continue;
                };
                if p.in_ppr && ln == b"pStyle" {
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == b"val" {
                            if let Ok(v) = a.unescape_value() {
                                if let Some(lvl) = resolve_heading(&v, style_headings) {
                                    p.heading = Some(lvl);
                                }
                            }
                        }
                    }
                } else if p.in_num_pr && ln == b"ilvl" {
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == b"val" {
                            if let Ok(v) = a.unescape_value() {
                                if let Ok(n) = v.trim().parse::<usize>() {
                                    p.ilvl = n.min(8);
                                }
                            }
                        }
                    }
                } else if p.in_num_pr && ln == b"numId" {
                    for a in e.attributes().flatten() {
                        if local_name(a.key.as_ref()) == b"val" {
                            p.num_id = a.unescape_value().ok().map(|s| s.into_owned());
                        }
                    }
                } else if p.in_rpr {
                    match ln.as_slice() {
                        b"b" => p.cur_style.bold = is_ooxml_toggle_on(&e),
                        b"i" => p.cur_style.italic = is_ooxml_toggle_on(&e),
                        b"strike" | b"dstrike" => p.cur_style.strike = is_ooxml_toggle_on(&e),
                        _ => {}
                    }
                } else if matches!(ln.as_slice(), b"br" | b"cr") {
                    p.push_styled(RunStyle::default(), "\n");
                } else if ln == b"tab" {
                    p.push_styled(RunStyle::default(), " ");
                }
            }
            Ok(Event::Text(e)) if skip_depth == 0 => {
                if let Some(p) = p_stack.last_mut() {
                    if p.in_t {
                        if let Ok(t) = e.unescape() {
                            let st = p.cur_style;
                            p.push_styled(st, &t);
                        }
                    }
                }
            }
            Ok(Event::CData(e)) if skip_depth == 0 => {
                if let Some(p) = p_stack.last_mut() {
                    if p.in_t {
                        let st = p.cur_style;
                        let s = String::from_utf8_lossy(e.as_ref());
                        p.push_styled(st, &s);
                    }
                }
            }
            Ok(Event::End(e)) => {
                let ln = local_name(e.name().as_ref()).to_vec();
                if skip_depth > 0 {
                    if ln == b"Fallback" || ln == b"del" {
                        skip_depth -= 1;
                    }
                    buf.clear();
                    continue;
                }
                match ln.as_slice() {
                    b"t" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.in_t = false;
                        }
                    }
                    b"rPr" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.in_rpr = false;
                        }
                    }
                    b"numPr" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.in_num_pr = false;
                        }
                    }
                    b"pPr" => {
                        if let Some(p) = p_stack.last_mut() {
                            p.in_ppr = false;
                        }
                    }
                    b"hyperlink" => {
                        if let Some(p) = p_stack.last_mut() {
                            let link_text = ParagraphState::render_segs(&p.link_segs);
                            if let Some(url) = p.link_url.take() {
                                let safe = sanitize_markdown_url(&url);
                                if !safe.is_empty() && !link_text.is_empty() {
                                    p.push_raw(format!("[{link_text}]({safe})"));
                                } else {
                                    p.push_raw(link_text);
                                }
                            } else {
                                p.push_raw(link_text);
                            }
                            p.link_segs.clear();
                        }
                    }
                    b"p" => {
                        if let Some(p) = p_stack.pop() {
                            let rendered = p.render();
                            let text = rendered.trim();
                            if !text.is_empty() {
                                if !p_stack.is_empty() {
                                    // Nested paragraph (e.g. textbox inside drawing): emit cleanly as block.
                                    blocks.push(Block::Text(text.to_string()));
                                } else if tc_depth > 0 {
                                    if !cur_cell.is_empty() {
                                        cur_cell.push(' ');
                                    }
                                    cur_cell.push_str(text);
                                } else if let Some(lvl) = p.heading {
                                    blocks.push(Block::Text(format!("{} {text}", "#".repeat(lvl))));
                                } else if p.in_list {
                                    let num_id = p.num_id.clone().unwrap_or_default();
                                    let ordered = numbering
                                        .get(&(num_id.clone(), p.ilvl))
                                        .copied()
                                        .unwrap_or(false);
                                    blocks.push(Block::ListItem {
                                        ilvl: p.ilvl,
                                        ordered,
                                        num_key: num_id,
                                        text: text.to_string(),
                                    });
                                } else {
                                    blocks.push(Block::Text(text.to_string()));
                                }
                            }
                        }
                    }
                    b"tc" if tc_depth > 0 => {
                        if tbl_depth == 1 && tc_depth == 1 {
                            cur_row.push(std::mem::take(&mut cur_cell));
                        }
                        tc_depth -= 1;
                    }
                    b"tr" if tbl_depth == 1 => {
                        if !cur_row.is_empty() {
                            cur_table.push(std::mem::take(&mut cur_row));
                        }
                    }
                    b"tbl" if tbl_depth > 0 => {
                        if tbl_depth == 1 {
                            let md_tbl =
                                rows_to_markdown_table(std::mem::take(&mut cur_table), false)
                                    .map_err(|e| {
                                        ConvertError::InputError(format!(
                                            "{label} conversion failed: {e}"
                                        ))
                                    })?;
                            if !md_tbl.is_empty() {
                                blocks.push(Block::Text(md_tbl));
                            }
                        }
                        tbl_depth -= 1;
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(ConvertError::InputError(format!(
                    "{label} conversion failed: invalid XML: {e}"
                )));
            }
            _ => {}
        }
        buf.clear();
    }

    // Join consecutive list items tightly with '\n', other blocks with '\n\n'.
    let mut out = Vec::new();
    let mut list_buf: Vec<String> = Vec::new();
    let mut counters: HashMap<(String, usize), usize> = HashMap::new();
    let flush_list = |list_buf: &mut Vec<String>, out: &mut Vec<String>| {
        if !list_buf.is_empty() {
            out.push(list_buf.join("\n"));
            list_buf.clear();
        }
    };
    for block in blocks {
        match block {
            Block::ListItem {
                ilvl,
                ordered,
                num_key,
                text,
            } => {
                let indent = "  ".repeat(ilvl);
                if ordered {
                    let count = counters.entry((num_key, ilvl)).or_insert(0);
                    *count += 1;
                    list_buf.push(format!("{indent}{}. {text}", *count));
                } else {
                    list_buf.push(format!("{indent}- {text}"));
                }
            }
            Block::Text(t) => {
                flush_list(&mut list_buf, &mut out);
                out.push(t);
            }
        }
    }
    flush_list(&mut list_buf, &mut out);
    Ok(out)
}

pub fn convert_docx(buffer: &[u8], max_bytes: u64) -> Result<String, ConvertError> {
    let entries = sanitize_archive(buffer, "DOCX", max_bytes, |_, _| Ok(()))?;
    let doc_xml = entries.get("word/document.xml").ok_or_else(|| {
        ConvertError::InputError("DOCX conversion failed: missing word/document.xml".to_string())
    })?;
    let rels = entries
        .get("word/_rels/document.xml.rels")
        .map(|d| parse_rels(d))
        .unwrap_or_default();
    let style_headings = entries
        .get("word/styles.xml")
        .map(|d| parse_styles(d))
        .unwrap_or_default();
    let numbering = entries
        .get("word/numbering.xml")
        .map(|d| parse_numbering(d))
        .unwrap_or_default();

    let mut sections = parse_word_xml(doc_xml, &rels, &style_headings, &numbering, "DOCX")?;

    for (note_path, heading) in [
        ("word/footnotes.xml", "Footnotes"),
        ("word/endnotes.xml", "Endnotes"),
    ] {
        if let Some(note_xml) = entries.get(note_path) {
            if let Ok(note_blocks) =
                parse_word_xml(note_xml, &rels, &style_headings, &numbering, "DOCX")
            {
                if !note_blocks.is_empty() {
                    sections.push(format!(
                        "---\n\n### {heading}\n\n{}",
                        note_blocks.join("\n\n")
                    ));
                }
            }
        }
    }

    Ok(sections.join("\n\n"))
}
