use std::collections::{BTreeMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};

use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId};

use crate::convert::ConvertError;

const MAX_FORM_DEPTH: usize = 8;

#[derive(Default)]
struct FontDecoder {
    differences: BTreeMap<u8, String>,
    is_utf16: bool,
    has_to_unicode: bool,
}

fn glyph_name_to_str(name: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(name).ok()?;
    if s.len() == 1 {
        return Some(s.to_string());
    }
    if let Some(hex) = s.strip_prefix("uni") {
        if hex.len() >= 4 && hex.len() % 4 == 0 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let mut out = String::new();
            for chunk in hex.as_bytes().chunks(4) {
                let cs = std::str::from_utf8(chunk).ok()?;
                let cp = u32::from_str_radix(cs, 16).ok()?;
                if let Some(ch) = char::from_u32(cp) {
                    out.push(ch);
                }
            }
            if !out.is_empty() {
                return Some(out);
            }
        }
    }
    let mapped = match s {
        "space" | "nbspace" => " ",
        "exclam" => "!",
        "quotedbl" => "\"",
        "numbersign" => "#",
        "dollar" => "$",
        "percent" => "%",
        "ampersand" => "&",
        "quotesingle" | "quoteright" => "'",
        "quoteleft" => "`",
        "parenleft" => "(",
        "parenright" => ")",
        "asterisk" => "*",
        "plus" => "+",
        "comma" => ",",
        "hyphen" | "minus" | "endash" | "emdash" => "-",
        "period" => ".",
        "slash" => "/",
        "zero" => "0",
        "one" => "1",
        "two" => "2",
        "three" => "3",
        "four" => "4",
        "five" => "5",
        "six" => "6",
        "seven" => "7",
        "eight" => "8",
        "nine" => "9",
        "colon" => ":",
        "semicolon" => ";",
        "less" => "<",
        "equal" => "=",
        "greater" => ">",
        "question" => "?",
        "at" => "@",
        "bracketleft" => "[",
        "backslash" => "\\",
        "bracketright" => "]",
        "asciicircum" => "^",
        "underscore" => "_",
        "braceleft" => "{",
        "bar" => "|",
        "braceright" => "}",
        "asciitilde" => "~",
        "fi" => "fi",
        "fl" => "fl",
        "ff" => "ff",
        "ffi" => "ffi",
        "ffl" => "ffl",
        "bullet" => "•",
        "ellipsis" => "…",
        "quotedblleft" => "“",
        "quotedblright" => "”",
        _ => return None,
    };
    Some(mapped.to_string())
}

fn parse_differences(doc: &Document, font_dict: &Dictionary) -> BTreeMap<u8, String> {
    let mut map = BTreeMap::new();
    let Ok(enc_obj) = font_dict.get(b"Encoding") else {
        return map;
    };
    let enc_dict = match enc_obj {
        Object::Dictionary(d) => Some(d),
        Object::Reference(id) => doc.get_dictionary(*id).ok(),
        _ => None,
    };
    let Some(enc_dict) = enc_dict else {
        return map;
    };
    let Ok(Object::Array(diffs)) = enc_dict.get(b"Differences") else {
        return map;
    };
    let mut code: u32 = 0;
    for item in diffs {
        match item {
            Object::Integer(n) if *n >= 0 && *n <= 255 => {
                code = *n as u32;
            }
            Object::Name(name) if code <= 255 => {
                if let Some(s) = glyph_name_to_str(name) {
                    map.insert(code as u8, s);
                }
                code += 1;
            }
            _ => {}
        }
    }
    map
}

fn build_font_decoder(doc: &Document, font_dict: &Dictionary) -> FontDecoder {
    let has_to_unicode = font_dict.has(b"ToUnicode");
    let is_utf16 = font_dict
        .get(b"Encoding")
        .ok()
        .and_then(|o| o.as_name().ok())
        .is_some_and(|n| {
            n == b"Identity-H"
                || n == b"Identity-V"
                || n == b"UniGB-UTF16-H"
                || n == b"UniGB-UCS2-H"
        });
    FontDecoder {
        differences: parse_differences(doc, font_dict),
        is_utf16,
        has_to_unicode,
    }
}

fn decode_bytes_fallback(bytes: &[u8], dec: &FontDecoder) -> String {
    if !dec.differences.is_empty() && !dec.has_to_unicode {
        let mut out = String::with_capacity(bytes.len());
        for &b in bytes {
            if let Some(s) = dec.differences.get(&b) {
                out.push_str(s);
            } else if (0x20..=0x7E).contains(&b) || b >= 0xA0 {
                out.push(b as char);
            }
        }
        return out;
    }
    if dec.is_utf16 && bytes.len() >= 2 && bytes.len().is_multiple_of(2) {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) && bytes.len().is_multiple_of(2) {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    bytes
        .iter()
        .map(|&b| {
            if b >= 0x20 || b == b'\t' || b == b'\n' {
                b as char
            } else {
                ' '
            }
        })
        .collect()
}

fn decode_with_font(
    doc: &Document,
    font_dict: Option<&Dictionary>,
    dec: &FontDecoder,
    bytes: &[u8],
) -> String {
    if let Some(fd) = font_dict {
        if let Ok(enc) = fd.get_font_encoding(doc) {
            if let Ok(text) = Document::decode_text(&enc, bytes) {
                if !text.is_empty() {
                    return text;
                }
            }
        }
    }
    decode_bytes_fallback(bytes, dec)
}

fn obj_to_f64(obj: &Object) -> Option<f64> {
    match obj {
        Object::Real(f) => Some(*f as f64),
        Object::Integer(i) => Some(*i as f64),
        _ => None,
    }
}

struct TextState {
    in_text: bool,
    cur_x: f64,
    cur_y: f64,
    line_start_x: f64,
    line_start_y: f64,
    leading: f64,
    font_size: f64,
    last_y: Option<f64>,
    current_font: Option<Vec<u8>>,
    out: String,
    has_emitted_any: bool,
}

impl TextState {
    fn new() -> Self {
        Self {
            in_text: false,
            cur_x: 0.0,
            cur_y: 0.0,
            line_start_x: 0.0,
            line_start_y: 0.0,
            leading: 0.0,
            font_size: 12.0,
            last_y: None,
            current_font: None,
            out: String::new(),
            has_emitted_any: false,
        }
    }

    fn maybe_break_line_for_pos(&mut self) {
        if !self.has_emitted_any {
            self.last_y = Some(self.cur_y);
            return;
        }
        let threshold = (self.font_size.abs() * 0.35).max(1.5);
        if let Some(ly) = self.last_y {
            if (self.cur_y - ly).abs() > threshold {
                if !self.out.ends_with('\n') && !self.out.is_empty() {
                    self.out.push('\n');
                }
                self.last_y = Some(self.cur_y);
            }
        } else {
            self.last_y = Some(self.cur_y);
        }
    }

    fn force_newline(&mut self) {
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
    }

    fn emit_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        self.maybe_break_line_for_pos();
        self.out.push_str(s);
        self.has_emitted_any = true;
    }

    fn emit_space_if_needed(&mut self) {
        if !self.out.is_empty() && !self.out.ends_with([' ', '\n', '\t']) {
            self.out.push(' ');
        }
    }
}

fn collect_fonts_from_resources<'a>(
    doc: &'a Document,
    resources: Option<&'a Dictionary>,
) -> BTreeMap<Vec<u8>, &'a Dictionary> {
    let mut out = BTreeMap::new();
    let Some(res) = resources else {
        return out;
    };
    let font_obj = match res.get(b"Font") {
        Ok(o) => o,
        Err(_) => return out,
    };
    let font_dict = match font_obj {
        Object::Dictionary(d) => Some(d),
        Object::Reference(id) => doc.get_dictionary(*id).ok(),
        _ => None,
    };
    let Some(font_dict) = font_dict else {
        return out;
    };
    for (name, val) in font_dict.iter() {
        let resolved = match val {
            Object::Dictionary(d) => Some(d),
            Object::Reference(id) => doc.get_dictionary(*id).ok(),
            _ => None,
        };
        if let Some(d) = resolved {
            out.insert(name.clone(), d);
        }
    }
    out
}

fn get_xobject_ref(
    doc: &Document,
    resources: Option<&Dictionary>,
    name: &[u8],
) -> Option<ObjectId> {
    let res = resources?;
    let xo_obj = res.get(b"XObject").ok()?;
    let xo_dict = match xo_obj {
        Object::Dictionary(d) => Some(d),
        Object::Reference(id) => doc.get_dictionary(*id).ok(),
        _ => None,
    }?;
    match xo_dict.get(name).ok()? {
        Object::Reference(id) => Some(*id),
        _ => None,
    }
}

fn walk_stream(
    doc: &Document,
    content_bytes: &[u8],
    resources: Option<&Dictionary>,
    state: &mut TextState,
    visited_forms: &mut HashSet<ObjectId>,
    depth: usize,
) {
    let Ok(content) = Content::decode(content_bytes) else {
        return;
    };
    let fonts = collect_fonts_from_resources(doc, resources);
    let decoders: BTreeMap<Vec<u8>, FontDecoder> = fonts
        .iter()
        .map(|(k, d)| (k.clone(), build_font_decoder(doc, d)))
        .collect();

    for op in &content.operations {
        match op.operator.as_ref() {
            "BT" => {
                state.in_text = true;
                state.cur_x = 0.0;
                state.cur_y = 0.0;
                state.line_start_x = 0.0;
                state.line_start_y = 0.0;
            }
            "ET" => {
                state.in_text = false;
            }
            "Tf" => {
                if let Some(Ok(name)) = op.operands.first().map(|o| o.as_name()) {
                    state.current_font = Some(name.to_vec());
                }
                if let Some(sz) = op.operands.get(1).and_then(obj_to_f64) {
                    if sz.is_finite() && sz.abs() > 0.0 {
                        state.font_size = sz.abs();
                    }
                }
            }
            "TL" => {
                if let Some(tl) = op.operands.first().and_then(obj_to_f64) {
                    state.leading = tl;
                }
            }
            "Tm" => {
                if let (Some(e), Some(f)) = (
                    op.operands.get(4).and_then(obj_to_f64),
                    op.operands.get(5).and_then(obj_to_f64),
                ) {
                    state.cur_x = e;
                    state.cur_y = f;
                    state.line_start_x = e;
                    state.line_start_y = f;
                }
            }
            "Td" => {
                if let (Some(tx), Some(ty)) = (
                    op.operands.first().and_then(obj_to_f64),
                    op.operands.get(1).and_then(obj_to_f64),
                ) {
                    state.line_start_x += tx;
                    state.line_start_y += ty;
                    state.cur_x = state.line_start_x;
                    state.cur_y = state.line_start_y;
                }
            }
            "TD" => {
                if let (Some(tx), Some(ty)) = (
                    op.operands.first().and_then(obj_to_f64),
                    op.operands.get(1).and_then(obj_to_f64),
                ) {
                    state.leading = -ty;
                    state.line_start_x += tx;
                    state.line_start_y += ty;
                    state.cur_x = state.line_start_x;
                    state.cur_y = state.line_start_y;
                }
            }
            "T*" => {
                state.line_start_y -= state.leading;
                state.cur_x = state.line_start_x;
                state.cur_y = state.line_start_y;
                state.force_newline();
                state.last_y = Some(state.cur_y);
            }
            "Tj" => {
                if let Some(Object::String(bytes, _)) = op.operands.first() {
                    let fname = state.current_font.as_deref().unwrap_or(b"");
                    let fd = fonts.get(fname).copied();
                    let dec = decoders.get(fname);
                    let default_dec = FontDecoder::default();
                    let text = decode_with_font(doc, fd, dec.unwrap_or(&default_dec), bytes);
                    state.emit_str(&text);
                }
            }
            "'" => {
                state.line_start_y -= state.leading;
                state.cur_y = state.line_start_y;
                state.force_newline();
                state.last_y = Some(state.cur_y);
                if let Some(Object::String(bytes, _)) = op.operands.first() {
                    let fname = state.current_font.as_deref().unwrap_or(b"");
                    let fd = fonts.get(fname).copied();
                    let dec = decoders.get(fname);
                    let default_dec = FontDecoder::default();
                    let text = decode_with_font(doc, fd, dec.unwrap_or(&default_dec), bytes);
                    state.emit_str(&text);
                }
            }
            "\"" => {
                state.line_start_y -= state.leading;
                state.cur_y = state.line_start_y;
                state.force_newline();
                state.last_y = Some(state.cur_y);
                if let Some(Object::String(bytes, _)) = op.operands.get(2) {
                    let fname = state.current_font.as_deref().unwrap_or(b"");
                    let fd = fonts.get(fname).copied();
                    let dec = decoders.get(fname);
                    let default_dec = FontDecoder::default();
                    let text = decode_with_font(doc, fd, dec.unwrap_or(&default_dec), bytes);
                    state.emit_str(&text);
                }
            }
            "TJ" => {
                let fname = state.current_font.as_deref().unwrap_or(b"");
                let fd = fonts.get(fname).copied();
                let dec = decoders.get(fname);
                let default_dec = FontDecoder::default();
                let mut combined = String::new();
                if let Some(Object::Array(arr)) = op.operands.first() {
                    for elem in arr {
                        match elem {
                            Object::String(bytes, _) => {
                                combined.push_str(&decode_with_font(
                                    doc,
                                    fd,
                                    dec.unwrap_or(&default_dec),
                                    bytes,
                                ));
                            }
                            Object::Integer(i) if *i < -120 => {
                                if !combined.ends_with(' ') {
                                    combined.push(' ');
                                }
                            }
                            Object::Real(r) if *r < -120.0 && !combined.ends_with(' ') => {
                                combined.push(' ');
                            }
                            _ => {}
                        }
                    }
                }
                state.emit_str(&combined);
            }
            "Do" if depth < MAX_FORM_DEPTH => {
                let Some(Ok(name)) = op.operands.first().map(|o| o.as_name()) else {
                    continue;
                };
                let Some(xobj_id) = get_xobject_ref(doc, resources, name) else {
                    continue;
                };
                if !visited_forms.insert(xobj_id) {
                    continue;
                }
                if let Ok(Object::Stream(stream)) = doc.get_object(xobj_id) {
                    let is_form = stream
                        .dict
                        .get(b"Subtype")
                        .ok()
                        .and_then(|o| o.as_name().ok())
                        == Some(b"Form");
                    if is_form {
                        let sub_res = stream
                            .dict
                            .get(b"Resources")
                            .ok()
                            .and_then(|o| match o {
                                Object::Dictionary(d) => Some(d),
                                Object::Reference(id) => doc.get_dictionary(*id).ok(),
                                _ => None,
                            })
                            .or(resources);
                        if let Ok(decompressed) = stream.decompressed_content() {
                            walk_stream(
                                doc,
                                &decompressed,
                                sub_res,
                                state,
                                visited_forms,
                                depth + 1,
                            );
                            state.emit_space_if_needed();
                        } else {
                            walk_stream(
                                doc,
                                &stream.content,
                                sub_res,
                                state,
                                visited_forms,
                                depth + 1,
                            );
                        }
                    }
                }
                visited_forms.remove(&xobj_id);
            }
            _ => {}
        }
    }
}

pub fn convert_pdf(buffer: &[u8]) -> Result<String, ConvertError> {
    let scan_end = buffer.len().min(1024);
    let Some(header_pos) = buffer[..scan_end].windows(5).position(|w| w == b"%PDF-") else {
        return Err(ConvertError::InputError(
            "PDF conversion failed: invalid PDF header".to_string(),
        ));
    };
    let pdf_slice = &buffer[header_pos..];

    let result = catch_unwind(AssertUnwindSafe(|| -> Result<String, String> {
        let mut doc = Document::load_mem(pdf_slice).map_err(|e| e.to_string())?;
        if doc.is_encrypted() {
            let _ = doc.decrypt("");
        }
        let page_map = doc.get_pages();
        let mut page_nums: Vec<u32> = page_map.keys().copied().collect();
        page_nums.sort_unstable();
        if page_nums.is_empty() {
            return Err("PDF contains no pages".to_string());
        }

        let mut page_outputs: Vec<String> = Vec::new();
        for page_num in page_nums {
            let Some(&page_id) = page_map.get(&page_num) else {
                continue;
            };
            let Ok(content_bytes) = doc.get_page_content(page_id) else {
                continue;
            };
            let resources = doc.get_page_resources(page_id).ok().and_then(|(r, _)| r);
            let mut state = TextState::new();
            let mut visited = HashSet::new();
            walk_stream(&doc, &content_bytes, resources, &mut state, &mut visited, 0);
            let trimmed = state.out.trim();
            if !trimmed.is_empty() {
                page_outputs.push(trimmed.to_string());
            }
        }
        if page_outputs.is_empty() {
            return Err("No readable text found in PDF".to_string());
        }
        Ok(page_outputs.join("\n\n"))
    }));

    match result {
        Ok(Ok(text)) => Ok(text),
        Ok(Err(msg)) => Err(ConvertError::InputError(format!(
            "PDF conversion failed: {msg}"
        ))),
        Err(_) => Err(ConvertError::InputError(
            "PDF conversion failed: parser error".to_string(),
        )),
    }
}
