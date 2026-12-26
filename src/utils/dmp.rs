//! UTF-16 wire-compatible port of Google's `diff-match-patch` library.
//!
//! Coordinates, patch headers, percent-encoding, Bitap matching, and patch
//! splitting all operate on UTF-16 code units (`&[u16]`) to match the browser's
//! vendored `public/vendor/diff_match_patch.js` identically for ASCII, CJK,
//! and surrogate-pair emojis.

use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffOp {
    Delete = -1,
    Equal = 0,
    Insert = 1,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diff {
    pub op: DiffOp,
    pub text: Vec<u16>,
}

impl Diff {
    pub fn new(op: DiffOp, text: Vec<u16>) -> Self {
        Self { op, text }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    pub diffs: Vec<Diff>,
    pub start1: usize,
    pub start2: usize,
    pub length1: usize,
    pub length2: usize,
}

impl Patch {
    pub fn new() -> Self {
        Self {
            diffs: Vec::new(),
            start1: 0,
            start2: 0,
            length1: 0,
            length2: 0,
        }
    }

    /// Emulate GNU diff's format (matching `patch_obj.prototype.toString`).
    pub fn format_into(&self, out: &mut String) {
        let coords1 = if self.length1 == 0 {
            format!("{},0", self.start1)
        } else if self.length1 == 1 {
            format!("{}", self.start1 + 1)
        } else {
            format!("{},{}", self.start1 + 1, self.length1)
        };
        let coords2 = if self.length2 == 0 {
            format!("{},0", self.start2)
        } else if self.length2 == 1 {
            format!("{}", self.start2 + 1)
        } else {
            format!("{},{}", self.start2 + 1, self.length2)
        };
        out.push_str("@@ -");
        out.push_str(&coords1);
        out.push_str(" +");
        out.push_str(&coords2);
        out.push_str(" @@\n");
        for d in &self.diffs {
            let sign = match d.op {
                DiffOp::Insert => '+',
                DiffOp::Delete => '-',
                DiffOp::Equal => ' ',
            };
            out.push(sign);
            encode_uri_like_js(&d.text, out);
            out.push('\n');
        }
    }
}

impl Default for Patch {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone)]
pub struct DiffMatchPatch {
    pub diff_timeout: Duration,
    pub diff_edit_cost: usize,
    pub match_threshold: f64,
    pub match_distance: usize,
    pub patch_delete_threshold: f64,
    pub patch_margin: usize,
    pub match_max_bits: usize,
}

impl Default for DiffMatchPatch {
    fn default() -> Self {
        Self {
            diff_timeout: Duration::from_secs(1),
            diff_edit_cost: 4,
            match_threshold: 0.5,
            match_distance: 1000,
            patch_delete_threshold: 0.5,
            patch_margin: 4,
            match_max_bits: 32,
        }
    }
}

/// Encode UTF-16 slice identically to JS `encodeURI(s).replace(/%20/g, ' ')`.
fn encode_uri_like_js(units: &[u16], out: &mut String) {
    let s = String::from_utf16_lossy(units);
    for b in s.bytes() {
        if is_js_encode_uri_safe(b) {
            out.push(b as char);
        } else if b == b' ' {
            out.push(' ');
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
}

fn is_js_encode_uri_safe(b: u8) -> bool {
    matches!(
        b,
        b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b';'
            | b','
            | b'/'
            | b'?'
            | b':'
            | b'@'
            | b'&'
            | b'='
            | b'+'
            | b'$'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')'
            | b'#'
    )
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decode a URI-encoded string strictly like JS `decodeURI`, rejecting malformed `%` or UTF-8.
fn decode_uri_strict(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(format!("Illegal escape in patch_fromText: {input}"));
            }
            let hi = hex_val(bytes[i + 1])
                .ok_or_else(|| format!("Illegal escape in patch_fromText: {input}"))?;
            let lo = hex_val(bytes[i + 2])
                .ok_or_else(|| format!("Illegal escape in patch_fromText: {input}"))?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| format!("Illegal UTF-8 escape in patch_fromText: {input}"))
}

#[inline]
fn is_high_surrogate(u: u16) -> bool {
    (0xD800..=0xDBFF).contains(&u)
}

#[inline]
fn is_low_surrogate(u: u16) -> bool {
    (0xDC00..=0xDFFF).contains(&u)
}

const MAX_PATCH_COORD: usize = 10_000_000;
const MAX_PATCH_HUNKS: usize = 4_096;

fn parse_header(line: &str) -> Result<(usize, usize, usize, usize), String> {
    let rest = line
        .strip_prefix("@@ -")
        .and_then(|s| s.strip_suffix(" @@"))
        .ok_or_else(|| format!("Invalid patch string: {line}"))?;
    let (p1, p2) = rest
        .split_once(" +")
        .ok_or_else(|| format!("Invalid patch string: {line}"))?;

    let parse_coord = |c: &str| -> Result<(usize, usize), String> {
        if let Some((start_s, len_s)) = c.split_once(',') {
            if start_s.is_empty()
                || !start_s.bytes().all(|b| b.is_ascii_digit())
                || !len_s.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(format!("Invalid patch header: {line}"));
            }
            let start = start_s
                .parse::<usize>()
                .map_err(|_| format!("Invalid patch header: {line}"))?;
            if len_s.is_empty() {
                let adj = start
                    .checked_sub(1)
                    .ok_or_else(|| format!("Invalid patch header: {line}"))?;
                Ok((adj, 1))
            } else if len_s == "0" {
                Ok((start, 0))
            } else {
                let len = len_s
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid patch header: {line}"))?;
                let adj = start
                    .checked_sub(1)
                    .ok_or_else(|| format!("Invalid patch header: {line}"))?;
                Ok((adj, len))
            }
        } else {
            if c.is_empty() || !c.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("Invalid patch header: {line}"));
            }
            let start = c
                .parse::<usize>()
                .map_err(|_| format!("Invalid patch header: {line}"))?;
            let adj = start
                .checked_sub(1)
                .ok_or_else(|| format!("Invalid patch header: {line}"))?;
            Ok((adj, 1))
        }
    };

    let (start1, length1) = parse_coord(p1)?;
    let (start2, length2) = parse_coord(p2)?;
    if start1 > MAX_PATCH_COORD
        || length1 > MAX_PATCH_COORD
        || start2 > MAX_PATCH_COORD
        || length2 > MAX_PATCH_COORD
    {
        return Err(format!("Patch header out of range: {line}"));
    }
    Ok((start1, length1, start2, length2))
}

fn is_single_word_char(u: u16) -> bool {
    if let Some(ch) = char::from_u32(u as u32) {
        ch.is_ascii_alphanumeric()
    } else {
        false
    }
}

fn is_whitespace_u16(u: u16) -> bool {
    char::from_u32(u as u32).is_some_and(|c| c.is_whitespace())
}

fn is_line_break_end(units: &[u16]) -> bool {
    let n = units.len();
    (n >= 2 && units[n - 2] == b'\n' as u16 && units[n - 1] == b'\n' as u16)
        || (n >= 3
            && units[n - 3] == b'\n' as u16
            && units[n - 2] == b'\r' as u16
            && units[n - 1] == b'\n' as u16)
}

fn is_line_break_start(units: &[u16]) -> bool {
    (units.len() >= 2 && units[0] == b'\n' as u16 && units[1] == b'\n' as u16)
        || (units.len() >= 3
            && units[0] == b'\r' as u16
            && units[1] == b'\n' as u16
            && units[2] == b'\n' as u16)
        || (units.len() >= 4
            && units[0] == b'\r' as u16
            && units[1] == b'\n' as u16
            && units[2] == b'\r' as u16
            && units[3] == b'\n' as u16)
}

fn cleanup_semantic_score(one: &[u16], two: &[u16]) -> i32 {
    if one.is_empty() || two.is_empty() {
        return 6;
    }
    let char1 = one[one.len() - 1];
    let char2 = two[0];
    let non_alpha1 = !is_single_word_char(char1);
    let non_alpha2 = !is_single_word_char(char2);
    let ws1 = non_alpha1 && is_whitespace_u16(char1);
    let ws2 = non_alpha2 && is_whitespace_u16(char2);
    let line_break1 = ws1 && (char1 == b'\r' as u16 || char1 == b'\n' as u16);
    let line_break2 = ws2 && (char2 == b'\r' as u16 || char2 == b'\n' as u16);
    let blank1 = line_break1 && is_line_break_end(one);
    let blank2 = line_break2 && is_line_break_start(two);

    if blank1 || blank2 {
        5
    } else if line_break1 || line_break2 {
        4
    } else if non_alpha1 && !ws1 && ws2 {
        3
    } else if ws1 || ws2 {
        2
    } else if non_alpha1 || non_alpha2 {
        1
    } else {
        0
    }
}

impl DiffMatchPatch {
    pub fn diff_main_str(&self, text1: &str, text2: &str) -> Vec<Diff> {
        let a: Vec<u16> = text1.encode_utf16().collect();
        let b: Vec<u16> = text2.encode_utf16().collect();
        self.diff_main(&a, &b, true)
    }

    pub fn diff_main(&self, text1: &[u16], text2: &[u16], checklines: bool) -> Vec<Diff> {
        let deadline = if self.diff_timeout.is_zero() {
            None
        } else {
            Some(Instant::now() + self.diff_timeout)
        };
        self.diff_main_inner(text1, text2, checklines, deadline)
    }

    fn diff_main_inner(
        &self,
        text1: &[u16],
        text2: &[u16],
        checklines: bool,
        deadline: Option<Instant>,
    ) -> Vec<Diff> {
        if text1 == text2 {
            if text1.is_empty() {
                return Vec::new();
            }
            return vec![Diff::new(DiffOp::Equal, text1.to_vec())];
        }
        let common_len = self.diff_common_prefix(text1, text2);
        let common_prefix = &text1[..common_len];
        let mut t1 = &text1[common_len..];
        let mut t2 = &text2[common_len..];

        let suffix_len = self.diff_common_suffix(t1, t2);
        let common_suffix = &t1[t1.len() - suffix_len..];
        t1 = &t1[..t1.len() - suffix_len];
        t2 = &t2[..t2.len() - suffix_len];

        let mut diffs = self.diff_compute(t1, t2, checklines, deadline);
        if !common_prefix.is_empty() {
            diffs.insert(0, Diff::new(DiffOp::Equal, common_prefix.to_vec()));
        }
        if !common_suffix.is_empty() {
            diffs.push(Diff::new(DiffOp::Equal, common_suffix.to_vec()));
        }
        self.diff_cleanup_merge(&mut diffs);
        diffs
    }

    fn diff_compute(
        &self,
        text1: &[u16],
        text2: &[u16],
        checklines: bool,
        deadline: Option<Instant>,
    ) -> Vec<Diff> {
        if text1.is_empty() {
            return vec![Diff::new(DiffOp::Insert, text2.to_vec())];
        }
        if text2.is_empty() {
            return vec![Diff::new(DiffOp::Delete, text1.to_vec())];
        }
        let (longtext, shorttext, is_delete) = if text1.len() > text2.len() {
            (text1, text2, true)
        } else {
            (text2, text1, false)
        };
        if let Some(pos) = find_subslice(longtext, shorttext) {
            let op = if is_delete {
                DiffOp::Delete
            } else {
                DiffOp::Insert
            };
            let mut diffs = Vec::new();
            if pos > 0 {
                diffs.push(Diff::new(op, longtext[..pos].to_vec()));
            }
            diffs.push(Diff::new(DiffOp::Equal, shorttext.to_vec()));
            if pos + shorttext.len() < longtext.len() {
                diffs.push(Diff::new(op, longtext[pos + shorttext.len()..].to_vec()));
            }
            return diffs;
        }
        if shorttext.len() == 1 {
            return vec![
                Diff::new(DiffOp::Delete, text1.to_vec()),
                Diff::new(DiffOp::Insert, text2.to_vec()),
            ];
        }
        if let Some(hm) = self.diff_half_match(text1, text2) {
            let mut diffs_a = self.diff_main_inner(&hm.text1_a, &hm.text2_a, checklines, deadline);
            let diffs_b = self.diff_main_inner(&hm.text1_b, &hm.text2_b, checklines, deadline);
            diffs_a.push(Diff::new(DiffOp::Equal, hm.mid_common));
            diffs_a.extend(diffs_b);
            return diffs_a;
        }
        if checklines && text1.len() > 100 && text2.len() > 100 {
            return self.diff_line_mode(text1, text2, deadline);
        }
        self.diff_bisect(text1, text2, deadline)
    }

    fn diff_line_mode(&self, text1: &[u16], text2: &[u16], deadline: Option<Instant>) -> Vec<Diff> {
        let (c1, c2, line_array) = diff_lines_to_u32(text1, text2);
        let diffs = self.diff_bisect_u32(&c1, &c2, deadline);
        let mut expanded = Vec::with_capacity(diffs.len());
        for (op, seq) in diffs {
            let mut text = Vec::new();
            for id in seq {
                if let Some(line) = line_array.get(id as usize) {
                    text.extend_from_slice(line);
                }
            }
            expanded.push(Diff::new(op, text));
        }
        self.diff_cleanup_semantic(&mut expanded);

        let mut out = Vec::with_capacity(expanded.len());
        let mut text_delete = Vec::new();
        let mut text_insert = Vec::new();
        let mut count_delete = 0;
        let mut count_insert = 0;
        for d in expanded {
            match d.op {
                DiffOp::Insert => {
                    count_insert += 1;
                    text_insert.extend_from_slice(&d.text);
                }
                DiffOp::Delete => {
                    count_delete += 1;
                    text_delete.extend_from_slice(&d.text);
                }
                DiffOp::Equal => {
                    if count_delete >= 1 && count_insert >= 1 {
                        out.extend(self.diff_main_inner(
                            &text_delete,
                            &text_insert,
                            false,
                            deadline,
                        ));
                    } else {
                        if !text_delete.is_empty() {
                            out.push(Diff::new(DiffOp::Delete, std::mem::take(&mut text_delete)));
                        }
                        if !text_insert.is_empty() {
                            out.push(Diff::new(DiffOp::Insert, std::mem::take(&mut text_insert)));
                        }
                    }
                    text_delete.clear();
                    text_insert.clear();
                    count_delete = 0;
                    count_insert = 0;
                    out.push(d);
                }
            }
        }
        if count_delete >= 1 && count_insert >= 1 {
            out.extend(self.diff_main_inner(&text_delete, &text_insert, false, deadline));
        } else {
            if !text_delete.is_empty() {
                out.push(Diff::new(DiffOp::Delete, text_delete));
            }
            if !text_insert.is_empty() {
                out.push(Diff::new(DiffOp::Insert, text_insert));
            }
        }
        self.diff_cleanup_merge(&mut out);
        out
    }

    fn diff_bisect(&self, text1: &[u16], text2: &[u16], deadline: Option<Instant>) -> Vec<Diff> {
        let len1 = text1.len() as isize;
        let len2 = text2.len() as isize;
        let max_d = ((len1 + len2 + 1) / 2) as usize;
        let v_offset = max_d as isize;
        let v_len = 2 * max_d + 2;
        let mut v1 = vec![-1isize; v_len];
        let mut v2 = vec![-1isize; v_len];
        v1[(v_offset + 1) as usize] = 0;
        v2[(v_offset + 1) as usize] = 0;
        let delta = len1 - len2;
        let front = (delta % 2) != 0;
        let mut k1start = 0isize;
        let mut k1end = 0isize;
        let mut k2start = 0isize;
        let mut k2end = 0isize;

        for d in 0..max_d as isize {
            if let Some(dl) = deadline {
                if Instant::now() > dl {
                    break;
                }
            }
            let mut k1 = -d + k1start;
            while k1 <= d - k1end {
                let k1_offset = (v_offset + k1) as usize;
                let mut x1 = if k1 == -d || (k1 != d && v1[k1_offset - 1] < v1[k1_offset + 1]) {
                    v1[k1_offset + 1]
                } else {
                    v1[k1_offset - 1] + 1
                };
                let mut y1 = x1 - k1;
                while x1 < len1 && y1 < len2 && text1[x1 as usize] == text2[y1 as usize] {
                    x1 += 1;
                    y1 += 1;
                }
                v1[k1_offset] = x1;
                if x1 > len1 {
                    k1end += 2;
                } else if y1 > len2 {
                    k1start += 2;
                } else if front {
                    let k2_offset = v_offset + delta - k1;
                    if k2_offset >= 0
                        && (k2_offset as usize) < v_len
                        && v2[k2_offset as usize] != -1
                    {
                        let x2 = len1 - v2[k2_offset as usize];
                        if x1 >= x2 {
                            return self.diff_bisect_split(
                                text1,
                                text2,
                                x1 as usize,
                                y1 as usize,
                                deadline,
                            );
                        }
                    }
                }
                k1 += 2;
            }

            let mut k2 = -d + k2start;
            while k2 <= d - k2end {
                let k2_offset = (v_offset + k2) as usize;
                let mut x2 = if k2 == -d || (k2 != d && v2[k2_offset - 1] < v2[k2_offset + 1]) {
                    v2[k2_offset + 1]
                } else {
                    v2[k2_offset - 1] + 1
                };
                let mut y2 = x2 - k2;
                while x2 < len1
                    && y2 < len2
                    && text1[(len1 - x2 - 1) as usize] == text2[(len2 - y2 - 1) as usize]
                {
                    x2 += 1;
                    y2 += 1;
                }
                v2[k2_offset] = x2;
                if x2 > len1 {
                    k2end += 2;
                } else if y2 > len2 {
                    k2start += 2;
                } else if !front {
                    let k1_offset = v_offset + delta - k2;
                    if k1_offset >= 0
                        && (k1_offset as usize) < v_len
                        && v1[k1_offset as usize] != -1
                    {
                        let x1 = v1[k1_offset as usize];
                        let y1 = v_offset + x1 - k1_offset;
                        let rev_x2 = len1 - x2;
                        if x1 >= rev_x2 {
                            return self.diff_bisect_split(
                                text1,
                                text2,
                                x1 as usize,
                                y1 as usize,
                                deadline,
                            );
                        }
                    }
                }
                k2 += 2;
            }
        }
        vec![
            Diff::new(DiffOp::Delete, text1.to_vec()),
            Diff::new(DiffOp::Insert, text2.to_vec()),
        ]
    }

    fn diff_bisect_split(
        &self,
        text1: &[u16],
        text2: &[u16],
        x: usize,
        y: usize,
        deadline: Option<Instant>,
    ) -> Vec<Diff> {
        let mut diffs = self.diff_main_inner(&text1[..x], &text2[..y], false, deadline);
        let diffsb = self.diff_main_inner(&text1[x..], &text2[y..], false, deadline);
        diffs.extend(diffsb);
        diffs
    }

    fn diff_bisect_u32(
        &self,
        text1: &[u32],
        text2: &[u32],
        deadline: Option<Instant>,
    ) -> Vec<(DiffOp, Vec<u32>)> {
        let p = common_prefix_u32(text1, text2);
        let t1 = &text1[p..];
        let t2 = &text2[p..];
        let s = common_suffix_u32(t1, t2);
        let m1 = &t1[..t1.len() - s];
        let m2 = &t2[..t2.len() - s];

        let mut out = Vec::new();
        if p > 0 {
            out.push((DiffOp::Equal, text1[..p].to_vec()));
        }
        if m1.is_empty() && !m2.is_empty() {
            out.push((DiffOp::Insert, m2.to_vec()));
        } else if m2.is_empty() && !m1.is_empty() {
            out.push((DiffOp::Delete, m1.to_vec()));
        } else if !m1.is_empty() && !m2.is_empty() {
            out.extend(self.diff_bisect_u32_core(m1, m2, deadline));
        }
        if s > 0 {
            out.push((DiffOp::Equal, t1[t1.len() - s..].to_vec()));
        }
        out
    }

    fn diff_bisect_u32_core(
        &self,
        text1: &[u32],
        text2: &[u32],
        deadline: Option<Instant>,
    ) -> Vec<(DiffOp, Vec<u32>)> {
        let len1 = text1.len() as isize;
        let len2 = text2.len() as isize;
        let max_d = ((len1 + len2 + 1) / 2) as usize;
        let v_offset = max_d as isize;
        let v_len = 2 * max_d + 2;
        let mut v1 = vec![-1isize; v_len];
        let mut v2 = vec![-1isize; v_len];
        v1[(v_offset + 1) as usize] = 0;
        v2[(v_offset + 1) as usize] = 0;
        let delta = len1 - len2;
        let front = (delta % 2) != 0;
        let mut k1start = 0isize;
        let mut k1end = 0isize;
        let mut k2start = 0isize;
        let mut k2end = 0isize;

        for d in 0..max_d as isize {
            if let Some(dl) = deadline {
                if Instant::now() > dl {
                    break;
                }
            }
            let mut k1 = -d + k1start;
            while k1 <= d - k1end {
                let k1_offset = (v_offset + k1) as usize;
                let mut x1 = if k1 == -d || (k1 != d && v1[k1_offset - 1] < v1[k1_offset + 1]) {
                    v1[k1_offset + 1]
                } else {
                    v1[k1_offset - 1] + 1
                };
                let mut y1 = x1 - k1;
                while x1 < len1 && y1 < len2 && text1[x1 as usize] == text2[y1 as usize] {
                    x1 += 1;
                    y1 += 1;
                }
                v1[k1_offset] = x1;
                if x1 > len1 {
                    k1end += 2;
                } else if y1 > len2 {
                    k1start += 2;
                } else if front {
                    let k2_offset = v_offset + delta - k1;
                    if k2_offset >= 0
                        && (k2_offset as usize) < v_len
                        && v2[k2_offset as usize] != -1
                    {
                        let x2 = len1 - v2[k2_offset as usize];
                        if x1 >= x2 {
                            let mut a = self.diff_bisect_u32(
                                &text1[..x1 as usize],
                                &text2[..y1 as usize],
                                deadline,
                            );
                            let b = self.diff_bisect_u32(
                                &text1[x1 as usize..],
                                &text2[y1 as usize..],
                                deadline,
                            );
                            a.extend(b);
                            return a;
                        }
                    }
                }
                k1 += 2;
            }
            let mut k2 = -d + k2start;
            while k2 <= d - k2end {
                let k2_offset = (v_offset + k2) as usize;
                let mut x2 = if k2 == -d || (k2 != d && v2[k2_offset - 1] < v2[k2_offset + 1]) {
                    v2[k2_offset + 1]
                } else {
                    v2[k2_offset - 1] + 1
                };
                let mut y2 = x2 - k2;
                while x2 < len1
                    && y2 < len2
                    && text1[(len1 - x2 - 1) as usize] == text2[(len2 - y2 - 1) as usize]
                {
                    x2 += 1;
                    y2 += 1;
                }
                v2[k2_offset] = x2;
                if x2 > len1 {
                    k2end += 2;
                } else if y2 > len2 {
                    k2start += 2;
                } else if !front {
                    let k1_offset = v_offset + delta - k2;
                    if k1_offset >= 0
                        && (k1_offset as usize) < v_len
                        && v1[k1_offset as usize] != -1
                    {
                        let x1 = v1[k1_offset as usize];
                        let y1 = v_offset + x1 - k1_offset;
                        if x1 >= len1 - x2 {
                            let mut a = self.diff_bisect_u32(
                                &text1[..x1 as usize],
                                &text2[..y1 as usize],
                                deadline,
                            );
                            let b = self.diff_bisect_u32(
                                &text1[x1 as usize..],
                                &text2[y1 as usize..],
                                deadline,
                            );
                            a.extend(b);
                            return a;
                        }
                    }
                }
                k2 += 2;
            }
        }
        vec![
            (DiffOp::Delete, text1.to_vec()),
            (DiffOp::Insert, text2.to_vec()),
        ]
    }

    pub fn diff_common_prefix(&self, text1: &[u16], text2: &[u16]) -> usize {
        let n = text1.len().min(text2.len());
        for i in 0..n {
            if text1[i] != text2[i] {
                return i;
            }
        }
        n
    }

    pub fn diff_common_suffix(&self, text1: &[u16], text2: &[u16]) -> usize {
        let l1 = text1.len();
        let l2 = text2.len();
        let n = l1.min(l2);
        for i in 1..=n {
            if text1[l1 - i] != text2[l2 - i] {
                return i - 1;
            }
        }
        n
    }

    fn diff_common_overlap(&self, text1: &[u16], text2: &[u16]) -> usize {
        let l1 = text1.len();
        let l2 = text2.len();
        if l1 == 0 || l2 == 0 {
            return 0;
        }
        let (t1, t2) = if l1 > l2 {
            (&text1[l1 - l2..], text2)
        } else {
            (text1, &text2[..l1])
        };
        let text_len = t1.len();
        if t1 == t2 {
            return text_len;
        }
        let mut best = 0;
        let mut length = 1;
        loop {
            let pattern = &t1[text_len - length..];
            let Some(found) = find_subslice(&t2[best..], pattern) else {
                return best;
            };
            let found = found + best;
            length += found;
            if found == 0 || t1[text_len - length..] == t2[..length] {
                best = length;
                length += 1;
            }
            if length > text_len {
                return best;
            }
        }
    }

    fn diff_half_match(&self, text1: &[u16], text2: &[u16]) -> Option<HalfMatch> {
        if self.diff_timeout.is_zero() {
            return None;
        }
        let (longtext, shorttext, swapped) = if text1.len() > text2.len() {
            (text1, text2, false)
        } else {
            (text2, text1, true)
        };
        if longtext.len() < 4 || shorttext.len() * 2 < longtext.len() {
            return None;
        }
        let hm1 = self.diff_half_match_i(longtext, shorttext, longtext.len().div_ceil(4));
        let hm2 = self.diff_half_match_i(longtext, shorttext, longtext.len().div_ceil(2));
        let hm = match (hm1, hm2) {
            (None, None) => return None,
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (Some(a), Some(b)) => {
                if a.mid_common.len() > b.mid_common.len() {
                    a
                } else {
                    b
                }
            }
        };
        if swapped {
            Some(HalfMatch {
                text1_a: hm.text2_a,
                text1_b: hm.text2_b,
                text2_a: hm.text1_a,
                text2_b: hm.text1_b,
                mid_common: hm.mid_common,
            })
        } else {
            Some(hm)
        }
    }

    fn diff_half_match_i(
        &self,
        longtext: &[u16],
        shorttext: &[u16],
        i: usize,
    ) -> Option<HalfMatch> {
        let seed_len = longtext.len() / 4;
        if i + seed_len > longtext.len() {
            return None;
        }
        let seed = &longtext[i..i + seed_len];
        let mut best_common: Vec<u16> = Vec::new();
        let mut best_long_a = &[][..];
        let mut best_long_b = &[][..];
        let mut best_short_a = &[][..];
        let mut best_short_b = &[][..];
        let mut j = 0;
        while let Some(rel) = find_subslice(&shorttext[j..], seed) {
            let pos = j + rel;
            let prefix_len = self.diff_common_prefix(&longtext[i..], &shorttext[pos..]);
            let suffix_len = self.diff_common_suffix(&longtext[..i], &shorttext[..pos]);
            if best_common.len() < suffix_len + prefix_len {
                best_common = Vec::with_capacity(suffix_len + prefix_len);
                best_common.extend_from_slice(&shorttext[pos - suffix_len..pos + prefix_len]);
                best_long_a = &longtext[..i - suffix_len];
                best_long_b = &longtext[i + prefix_len..];
                best_short_a = &shorttext[..pos - suffix_len];
                best_short_b = &shorttext[pos + prefix_len..];
            }
            j = pos + 1;
            if j >= shorttext.len() {
                break;
            }
        }
        if best_common.len() * 2 >= longtext.len() {
            Some(HalfMatch {
                text1_a: best_long_a.to_vec(),
                text1_b: best_long_b.to_vec(),
                text2_a: best_short_a.to_vec(),
                text2_b: best_short_b.to_vec(),
                mid_common: best_common,
            })
        } else {
            None
        }
    }

    pub fn diff_cleanup_semantic(&self, diffs: &mut Vec<Diff>) {
        let mut changes = false;
        let mut equalities: Vec<usize> = Vec::new();
        let mut last_equality: Option<Vec<u16>> = None;
        let mut pointer = 0usize;
        let mut len_ins1 = 0usize;
        let mut len_del1 = 0usize;
        let mut len_ins2 = 0usize;
        let mut len_del2 = 0usize;

        while pointer < diffs.len() {
            if diffs[pointer].op == DiffOp::Equal {
                equalities.push(pointer);
                len_ins1 = len_ins2;
                len_del1 = len_del2;
                len_ins2 = 0;
                len_del2 = 0;
                last_equality = Some(diffs[pointer].text.clone());
            } else {
                if diffs[pointer].op == DiffOp::Insert {
                    len_ins2 += diffs[pointer].text.len();
                } else {
                    len_del2 += diffs[pointer].text.len();
                }
                if let Some(ref last_eq) = last_equality {
                    if last_eq.len() <= len_ins1.max(len_del1)
                        && last_eq.len() <= len_ins2.max(len_del2)
                    {
                        let eq_idx = equalities.pop().unwrap();
                        diffs.insert(eq_idx, Diff::new(DiffOp::Delete, last_eq.clone()));
                        diffs[eq_idx + 1].op = DiffOp::Insert;
                        if !equalities.is_empty() {
                            equalities.pop();
                        }
                        pointer = equalities.last().copied().unwrap_or(usize::MAX);
                        len_ins1 = 0;
                        len_del1 = 0;
                        len_ins2 = 0;
                        len_del2 = 0;
                        last_equality = None;
                        changes = true;
                        pointer = pointer.wrapping_add(1);
                        continue;
                    }
                }
            }
            pointer += 1;
        }
        if changes {
            self.diff_cleanup_merge(diffs);
        }
        self.diff_cleanup_semantic_lossless(diffs);

        let mut pointer = 1usize;
        while pointer < diffs.len() {
            if diffs[pointer - 1].op == DiffOp::Delete && diffs[pointer].op == DiffOp::Insert {
                let deletion = diffs[pointer - 1].text.clone();
                let insertion = diffs[pointer].text.clone();
                let overlap1 = self.diff_common_overlap(&deletion, &insertion);
                let overlap2 = self.diff_common_overlap(&insertion, &deletion);
                if overlap1 >= overlap2 {
                    if (overlap1 as f64) >= (deletion.len() as f64) / 2.0
                        || (overlap1 as f64) >= (insertion.len() as f64) / 2.0
                    {
                        diffs.insert(
                            pointer,
                            Diff::new(DiffOp::Equal, insertion[..overlap1].to_vec()),
                        );
                        diffs[pointer - 1].text = deletion[..deletion.len() - overlap1].to_vec();
                        diffs[pointer + 1].text = insertion[overlap1..].to_vec();
                        pointer += 1;
                    }
                } else if (overlap2 as f64) >= (deletion.len() as f64) / 2.0
                    || (overlap2 as f64) >= (insertion.len() as f64) / 2.0
                {
                    diffs.insert(
                        pointer,
                        Diff::new(DiffOp::Equal, deletion[..overlap2].to_vec()),
                    );
                    diffs[pointer - 1] = Diff::new(
                        DiffOp::Insert,
                        insertion[..insertion.len() - overlap2].to_vec(),
                    );
                    diffs[pointer + 1] = Diff::new(DiffOp::Delete, deletion[overlap2..].to_vec());
                    pointer += 1;
                }
                pointer += 1;
            }
            pointer += 1;
        }
    }

    pub fn diff_cleanup_semantic_lossless(&self, diffs: &mut Vec<Diff>) {
        let mut pointer = 1usize;
        while pointer + 1 < diffs.len() {
            if diffs[pointer - 1].op == DiffOp::Equal && diffs[pointer + 1].op == DiffOp::Equal {
                let mut equality1 = diffs[pointer - 1].text.clone();
                let mut edit = diffs[pointer].text.clone();
                let mut equality2 = diffs[pointer + 1].text.clone();

                let common_offset = self.diff_common_suffix(&equality1, &edit);
                if common_offset > 0 {
                    let common_str = edit[edit.len() - common_offset..].to_vec();
                    equality1.truncate(equality1.len() - common_offset);
                    let mut new_edit = common_str.clone();
                    new_edit.extend_from_slice(&edit[..edit.len() - common_offset]);
                    edit = new_edit;
                    let mut new_eq2 = common_str;
                    new_eq2.extend_from_slice(&equality2);
                    equality2 = new_eq2;
                }

                let mut best_eq1 = equality1.clone();
                let mut best_edit = edit.clone();
                let mut best_eq2 = equality2.clone();
                let mut best_score = cleanup_semantic_score(&equality1, &edit)
                    + cleanup_semantic_score(&edit, &equality2);

                while !edit.is_empty() && !equality2.is_empty() && edit[0] == equality2[0] {
                    equality1.push(edit[0]);
                    edit.remove(0);
                    edit.push(equality2.remove(0));
                    let score = cleanup_semantic_score(&equality1, &edit)
                        + cleanup_semantic_score(&edit, &equality2);
                    if score >= best_score {
                        best_score = score;
                        best_eq1 = equality1.clone();
                        best_edit = edit.clone();
                        best_eq2 = equality2.clone();
                    }
                }

                if diffs[pointer - 1].text != best_eq1 {
                    if !best_eq1.is_empty() {
                        diffs[pointer - 1].text = best_eq1;
                    } else {
                        diffs.remove(pointer - 1);
                        pointer -= 1;
                    }
                    diffs[pointer].text = best_edit;
                    if !best_eq2.is_empty() {
                        diffs[pointer + 1].text = best_eq2;
                    } else {
                        diffs.remove(pointer + 1);
                        pointer = pointer.saturating_sub(1);
                    }
                }
            }
            pointer += 1;
        }
    }

    pub fn diff_cleanup_efficiency(&self, diffs: &mut Vec<Diff>) {
        let mut changes = false;
        let mut equalities: Vec<usize> = Vec::new();
        let mut last_equality: Option<Vec<u16>> = None;
        let mut pointer = 0usize;
        let mut pre_ins = false;
        let mut pre_del = false;
        let mut post_ins = false;
        let mut post_del = false;

        while pointer < diffs.len() {
            if diffs[pointer].op == DiffOp::Equal {
                if diffs[pointer].text.len() < self.diff_edit_cost && (post_ins || post_del) {
                    equalities.push(pointer);
                    pre_ins = post_ins;
                    pre_del = post_del;
                    last_equality = Some(diffs[pointer].text.clone());
                } else {
                    equalities.clear();
                    last_equality = None;
                }
                post_ins = false;
                post_del = false;
            } else {
                if diffs[pointer].op == DiffOp::Delete {
                    post_del = true;
                } else {
                    post_ins = true;
                }
                let flag_sum = (pre_ins as usize)
                    + (pre_del as usize)
                    + (post_ins as usize)
                    + (post_del as usize);
                if let Some(ref last_eq) = last_equality {
                    if (pre_ins && pre_del && post_ins && post_del)
                        || (last_eq.len() < self.diff_edit_cost / 2 && flag_sum == 3)
                    {
                        let eq_idx = equalities.pop().unwrap();
                        diffs.insert(eq_idx, Diff::new(DiffOp::Delete, last_eq.clone()));
                        diffs[eq_idx + 1].op = DiffOp::Insert;
                        last_equality = None;
                        if pre_ins && pre_del {
                            post_ins = true;
                            post_del = true;
                            equalities.clear();
                            pointer = eq_idx + 1;
                        } else {
                            if !equalities.is_empty() {
                                equalities.pop();
                            }
                            pointer = equalities.last().copied().unwrap_or(usize::MAX);
                            post_ins = false;
                            post_del = false;
                        }
                        changes = true;
                        pointer = pointer.wrapping_add(1);
                        continue;
                    }
                }
            }
            pointer += 1;
        }
        if changes {
            self.diff_cleanup_merge(diffs);
        }
    }

    pub fn diff_cleanup_merge(&self, diffs: &mut Vec<Diff>) {
        diffs.push(Diff::new(DiffOp::Equal, Vec::new()));
        let mut pointer = 0usize;
        let mut count_delete = 0usize;
        let mut count_insert = 0usize;
        let mut text_delete = Vec::new();
        let mut text_insert = Vec::new();

        while pointer < diffs.len() {
            match diffs[pointer].op {
                DiffOp::Insert => {
                    count_insert += 1;
                    text_insert.extend_from_slice(&diffs[pointer].text);
                    pointer += 1;
                }
                DiffOp::Delete => {
                    count_delete += 1;
                    text_delete.extend_from_slice(&diffs[pointer].text);
                    pointer += 1;
                }
                DiffOp::Equal => {
                    if count_delete + count_insert > 1 {
                        if count_delete != 0 && count_insert != 0 {
                            let prefix = self.diff_common_prefix(&text_insert, &text_delete);
                            if prefix != 0 {
                                let start = pointer - count_delete - count_insert;
                                if start > 0 && diffs[start - 1].op == DiffOp::Equal {
                                    diffs[start - 1]
                                        .text
                                        .extend_from_slice(&text_insert[..prefix]);
                                } else {
                                    diffs.insert(
                                        0,
                                        Diff::new(DiffOp::Equal, text_insert[..prefix].to_vec()),
                                    );
                                    pointer += 1;
                                }
                                text_insert.drain(..prefix);
                                text_delete.drain(..prefix);
                            }
                            let suffix = self.diff_common_suffix(&text_insert, &text_delete);
                            if suffix != 0 {
                                let mut new_eq = text_insert[text_insert.len() - suffix..].to_vec();
                                new_eq.extend_from_slice(&diffs[pointer].text);
                                diffs[pointer].text = new_eq;
                                text_insert.truncate(text_insert.len() - suffix);
                                text_delete.truncate(text_delete.len() - suffix);
                            }
                        }
                        let start = pointer - count_delete - count_insert;
                        let mut repl = Vec::new();
                        if !text_delete.is_empty() {
                            repl.push(Diff::new(DiffOp::Delete, std::mem::take(&mut text_delete)));
                        }
                        if !text_insert.is_empty() {
                            repl.push(Diff::new(DiffOp::Insert, std::mem::take(&mut text_insert)));
                        }
                        let repl_len = repl.len();
                        diffs.splice(start..pointer, repl);
                        pointer = if repl_len == 0 {
                            start
                        } else {
                            start + repl_len + 1
                        };
                    } else if pointer != 0 && diffs[pointer - 1].op == DiffOp::Equal {
                        let tail = std::mem::take(&mut diffs[pointer].text);
                        diffs[pointer - 1].text.extend_from_slice(&tail);
                        diffs.remove(pointer);
                    } else {
                        pointer += 1;
                    }
                    count_insert = 0;
                    count_delete = 0;
                    text_delete.clear();
                    text_insert.clear();
                }
            }
        }
        if diffs.last().is_some_and(|d| d.text.is_empty()) {
            diffs.pop();
        }

        let mut changes = false;
        let mut pointer = 1usize;
        while pointer + 1 < diffs.len() {
            if diffs[pointer - 1].op == DiffOp::Equal && diffs[pointer + 1].op == DiffOp::Equal {
                let left = &diffs[pointer - 1].text;
                let cur = &diffs[pointer].text;
                let right = &diffs[pointer + 1].text;
                if cur.len() >= left.len() && &cur[cur.len() - left.len()..] == left.as_slice() {
                    let mut new_cur = left.clone();
                    new_cur.extend_from_slice(&cur[..cur.len() - left.len()]);
                    let mut new_right = left.clone();
                    new_right.extend_from_slice(right);
                    diffs[pointer].text = new_cur;
                    diffs[pointer + 1].text = new_right;
                    diffs.remove(pointer - 1);
                    changes = true;
                } else if cur.len() >= right.len() && &cur[..right.len()] == right.as_slice() {
                    let mut new_left = left.clone();
                    new_left.extend_from_slice(right);
                    let mut new_cur = cur[right.len()..].to_vec();
                    new_cur.extend_from_slice(right);
                    diffs[pointer - 1].text = new_left;
                    diffs[pointer].text = new_cur;
                    diffs.remove(pointer + 1);
                    changes = true;
                }
            }
            pointer += 1;
        }
        if changes {
            self.diff_cleanup_merge(diffs);
        }
    }

    pub fn diff_x_index(&self, diffs: &[Diff], loc: usize) -> usize {
        let mut chars1 = 0usize;
        let mut chars2 = 0usize;
        let mut last_chars1 = 0usize;
        let mut last_chars2 = 0usize;
        let mut found = None;
        for d in diffs {
            if d.op != DiffOp::Insert {
                chars1 += d.text.len();
            }
            if d.op != DiffOp::Delete {
                chars2 += d.text.len();
            }
            if chars1 > loc {
                found = Some(d.op);
                break;
            }
            last_chars1 = chars1;
            last_chars2 = chars2;
        }
        if found == Some(DiffOp::Delete) {
            last_chars2
        } else {
            last_chars2 + (loc - last_chars1)
        }
    }

    pub fn diff_text1(&self, diffs: &[Diff]) -> Vec<u16> {
        let mut out = Vec::new();
        for d in diffs {
            if d.op != DiffOp::Insert {
                out.extend_from_slice(&d.text);
            }
        }
        out
    }

    pub fn diff_text2(&self, diffs: &[Diff]) -> Vec<u16> {
        let mut out = Vec::new();
        for d in diffs {
            if d.op != DiffOp::Delete {
                out.extend_from_slice(&d.text);
            }
        }
        out
    }

    pub fn diff_levenshtein(&self, diffs: &[Diff]) -> usize {
        let mut levenshtein = 0;
        let mut insertions = 0;
        let mut deletions = 0;
        for d in diffs {
            match d.op {
                DiffOp::Insert => insertions += d.text.len(),
                DiffOp::Delete => deletions += d.text.len(),
                DiffOp::Equal => {
                    levenshtein += insertions.max(deletions);
                    insertions = 0;
                    deletions = 0;
                }
            }
        }
        levenshtein + insertions.max(deletions)
    }

    pub fn match_main(&self, text: &[u16], pattern: &[u16], loc: usize) -> Option<usize> {
        let loc = loc.min(text.len());
        if text == pattern {
            return Some(0);
        }
        if text.is_empty() {
            return None;
        }
        if loc + pattern.len() <= text.len() && &text[loc..loc + pattern.len()] == pattern {
            return Some(loc);
        }
        self.match_bitap(text, pattern, loc)
    }

    fn match_alphabet(&self, pattern: &[u16]) -> HashMap<u16, u32> {
        let mut s = HashMap::new();
        let len = pattern.len();
        for (i, &ch) in pattern.iter().enumerate() {
            let bit = 1u32 << (len - i - 1);
            *s.entry(ch).or_insert(0) |= bit;
        }
        s
    }

    fn match_bitap_score(&self, e: usize, x: usize, loc: usize, pattern_len: usize) -> f64 {
        let accuracy = (e as f64) / (pattern_len as f64);
        let proximity = (loc as isize - x as isize).unsigned_abs();
        if self.match_distance == 0 {
            return if proximity == 0 { accuracy } else { 1.0 };
        }
        accuracy + (proximity as f64) / (self.match_distance as f64)
    }

    fn match_bitap(&self, text: &[u16], pattern: &[u16], loc: usize) -> Option<usize> {
        if pattern.is_empty() {
            return Some(loc);
        }
        if pattern.len() > self.match_max_bits {
            return None;
        }
        let s = self.match_alphabet(pattern);
        let mut score_threshold = self.match_threshold;

        if let Some(pos) = find_subslice(&text[loc..], pattern) {
            let found = loc + pos;
            score_threshold = self
                .match_bitap_score(0, found, loc, pattern.len())
                .min(score_threshold);
            // Match JS `text.lastIndexOf(pattern, loc + pattern.length)`:
            // last occurrence whose START index is <= loc + pattern.len().
            let max_end = loc
                .saturating_add(pattern.len().saturating_mul(2))
                .min(text.len());
            if let Some(rpos) = rfind_subslice(&text[..max_end], pattern) {
                if rpos <= loc.saturating_add(pattern.len()) {
                    score_threshold = self
                        .match_bitap_score(0, rpos, loc, pattern.len())
                        .min(score_threshold);
                }
            }
        }
        // Reset best_loc so out-of-threshold exact matches cannot leak out of the Bitap loop.
        let mut best_loc: Option<usize> = None;

        let matchmask = 1u32 << (pattern.len() - 1);
        let mut bin_max = pattern.len() + text.len();
        let mut last_rd: Vec<u32> = Vec::new();

        for d in 0..pattern.len() {
            let mut bin_min = 0usize;
            let mut bin_mid = bin_max;
            while bin_min < bin_mid {
                if self.match_bitap_score(d, loc + bin_mid, loc, pattern.len()) <= score_threshold {
                    bin_min = bin_mid;
                } else {
                    bin_max = bin_mid;
                }
                bin_mid = (bin_max - bin_min) / 2 + bin_min;
            }
            bin_max = bin_mid;
            let mut start = if loc + 1 > bin_mid {
                (loc + 1) - bin_mid
            } else {
                1
            };
            let finish = (loc + bin_mid).min(text.len()) + pattern.len();

            let mut rd = vec![0u32; finish + 2];
            rd[finish + 1] = (1u32 << d).wrapping_sub(1);
            let mut j = finish;
            while j >= start {
                let char_match = if j == 0 || j > text.len() {
                    0
                } else {
                    *s.get(&text[j - 1]).unwrap_or(&0)
                };
                if d == 0 {
                    rd[j] = ((rd[j + 1] << 1) | 1) & char_match;
                } else {
                    let prev_j = last_rd.get(j).copied().unwrap_or(0);
                    let prev_j1 = last_rd.get(j + 1).copied().unwrap_or(0);
                    rd[j] = (((rd[j + 1] << 1) | 1) & char_match)
                        | (((prev_j1 | prev_j) << 1) | 1)
                        | prev_j1;
                }
                if (rd[j] & matchmask) != 0 {
                    let score = self.match_bitap_score(d, j - 1, loc, pattern.len());
                    if score <= score_threshold {
                        score_threshold = score;
                        best_loc = Some(j - 1);
                        if j - 1 > loc {
                            start = if 2 * loc > j - 1 {
                                (2 * loc) - (j - 1)
                            } else {
                                1
                            };
                        } else {
                            break;
                        }
                    }
                }
                if j == 0 {
                    break;
                }
                j -= 1;
            }
            if self.match_bitap_score(d + 1, loc, loc, pattern.len()) > score_threshold {
                break;
            }
            last_rd = rd;
        }
        best_loc
    }

    pub fn diff_cleanup_surrogates(&self, diffs: &mut Vec<Diff>) {
        if diffs.is_empty() {
            return;
        }
        enum Seg {
            Equal(Vec<u16>),
            Change { del: Vec<u16>, ins: Vec<u16> },
        }

        let mut segs: Vec<Seg> = Vec::with_capacity(diffs.len());
        for d in diffs.drain(..) {
            if d.text.is_empty() {
                continue;
            }
            match d.op {
                DiffOp::Equal => {
                    if let Some(Seg::Equal(prev)) = segs.last_mut() {
                        prev.extend_from_slice(&d.text);
                    } else {
                        segs.push(Seg::Equal(d.text));
                    }
                }
                DiffOp::Delete => {
                    if let Some(Seg::Change { del, .. }) = segs.last_mut() {
                        del.extend_from_slice(&d.text);
                    } else {
                        segs.push(Seg::Change {
                            del: d.text,
                            ins: Vec::new(),
                        });
                    }
                }
                DiffOp::Insert => {
                    if let Some(Seg::Change { ins, .. }) = segs.last_mut() {
                        ins.extend_from_slice(&d.text);
                    } else {
                        segs.push(Seg::Change {
                            del: Vec::new(),
                            ins: d.text,
                        });
                    }
                }
            }
        }

        loop {
            let mut changed = false;
            for i in 0..segs.len() {
                let pull_right = if let Seg::Equal(eq) = &segs[i] {
                    i + 1 < segs.len()
                        && eq.last().copied().is_some_and(is_high_surrogate)
                        && matches!(segs[i + 1], Seg::Change { .. })
                } else {
                    false
                };
                if pull_right {
                    let h = match &mut segs[i] {
                        Seg::Equal(eq) => eq.pop().unwrap(),
                        _ => unreachable!(),
                    };
                    if let Seg::Change { del, ins } = &mut segs[i + 1] {
                        del.insert(0, h);
                        ins.insert(0, h);
                    }
                    changed = true;
                }

                let pull_left = if let Seg::Equal(eq) = &segs[i] {
                    i > 0
                        && eq.first().copied().is_some_and(is_low_surrogate)
                        && matches!(segs[i - 1], Seg::Change { .. })
                } else {
                    false
                };
                if pull_left {
                    let l = match &mut segs[i] {
                        Seg::Equal(eq) => eq.remove(0),
                        _ => unreachable!(),
                    };
                    if let Seg::Change { del, ins } = &mut segs[i - 1] {
                        del.push(l);
                        ins.push(l);
                    }
                    changed = true;
                }
            }

            if !changed {
                break;
            }

            let mut compacted: Vec<Seg> = Vec::with_capacity(segs.len());
            for seg in segs {
                match seg {
                    Seg::Equal(eq) if eq.is_empty() => continue,
                    Seg::Equal(eq) => {
                        if let Some(Seg::Equal(prev)) = compacted.last_mut() {
                            prev.extend_from_slice(&eq);
                        } else {
                            compacted.push(Seg::Equal(eq));
                        }
                    }
                    Seg::Change { del, ins } => {
                        if del.is_empty() && ins.is_empty() {
                            continue;
                        }
                        if let Some(Seg::Change {
                            del: prev_del,
                            ins: prev_ins,
                        }) = compacted.last_mut()
                        {
                            prev_del.extend_from_slice(&del);
                            prev_ins.extend_from_slice(&ins);
                        } else {
                            compacted.push(Seg::Change { del, ins });
                        }
                    }
                }
            }
            segs = compacted;
        }

        for seg in segs {
            match seg {
                Seg::Equal(eq) => {
                    if !eq.is_empty() {
                        diffs.push(Diff::new(DiffOp::Equal, eq));
                    }
                }
                Seg::Change { del, ins } => {
                    if !del.is_empty() {
                        diffs.push(Diff::new(DiffOp::Delete, del));
                    }
                    if !ins.is_empty() {
                        diffs.push(Diff::new(DiffOp::Insert, ins));
                    }
                }
            }
        }
    }

    pub fn patch_add_context(&self, patch: &mut Patch, text: &[u16]) {
        if text.is_empty() {
            return;
        }
        let mut pattern_start = patch.start2.min(text.len());
        let mut pattern_end = (patch.start2 + patch.length1).min(text.len());
        let mut padding = 0usize;

        while find_subslice(text, &text[pattern_start..pattern_end])
            != rfind_subslice(text, &text[pattern_start..pattern_end])
            && (pattern_end - pattern_start)
                < self.match_max_bits.saturating_sub(2 * self.patch_margin)
        {
            padding += self.patch_margin;
            pattern_start = patch.start2.saturating_sub(padding).min(text.len());
            pattern_end = (patch.start2 + patch.length1 + padding).min(text.len());
            if pattern_start == 0 && pattern_end == text.len() {
                break;
            }
        }
        padding += self.patch_margin;

        let mut prefix_start = patch.start2.saturating_sub(padding);
        let prefix_end = patch.start2.min(text.len());
        if prefix_start > 0
            && prefix_start < prefix_end
            && is_low_surrogate(text[prefix_start])
            && is_high_surrogate(text[prefix_start - 1])
        {
            prefix_start -= 1;
        }
        let prefix = &text[prefix_start..prefix_end];
        if !prefix.is_empty() {
            patch
                .diffs
                .insert(0, Diff::new(DiffOp::Equal, prefix.to_vec()));
        }

        let suffix_start = (patch.start2 + patch.length1).min(text.len());
        let mut suffix_end = (patch.start2 + patch.length1 + padding).min(text.len());
        if suffix_end > suffix_start
            && suffix_end < text.len()
            && is_high_surrogate(text[suffix_end - 1])
            && is_low_surrogate(text[suffix_end])
        {
            suffix_end += 1;
        }
        let suffix = &text[suffix_start..suffix_end];
        if !suffix.is_empty() {
            patch.diffs.push(Diff::new(DiffOp::Equal, suffix.to_vec()));
        }

        patch.start1 = patch.start1.saturating_sub(prefix.len());
        patch.start2 = patch.start2.saturating_sub(prefix.len());
        patch.length1 += prefix.len() + suffix.len();
        patch.length2 += prefix.len() + suffix.len();
    }

    pub fn patch_make_str(&self, text1: &str, text2: &str) -> Vec<Patch> {
        let a: Vec<u16> = text1.encode_utf16().collect();
        let b: Vec<u16> = text2.encode_utf16().collect();
        self.patch_make(&a, &b)
    }

    pub fn patch_make(&self, text1: &[u16], text2: &[u16]) -> Vec<Patch> {
        let mut diffs = self.diff_main(text1, text2, true);
        if diffs.len() > 2 {
            self.diff_cleanup_semantic(&mut diffs);
            self.diff_cleanup_efficiency(&mut diffs);
        }
        self.diff_cleanup_surrogates(&mut diffs);
        self.patch_make_from_diffs(text1, &diffs)
    }

    fn patch_make_from_diffs(&self, text1: &[u16], diffs: &[Diff]) -> Vec<Patch> {
        let mut patches = Vec::new();
        if diffs.is_empty() {
            return patches;
        }
        let mut patch = Patch::new();
        let mut char_count1 = 0usize;
        let mut char_count2 = 0usize;
        let mut prepatch_text = text1.to_vec();
        let mut postpatch_text = text1.to_vec();

        for (x, diff) in diffs.iter().enumerate() {
            if patch.diffs.is_empty() && diff.op != DiffOp::Equal {
                patch.start1 = char_count1;
                patch.start2 = char_count2;
            }
            match diff.op {
                DiffOp::Insert => {
                    patch.diffs.push(diff.clone());
                    patch.length2 += diff.text.len();
                    postpatch_text.splice(char_count2..char_count2, diff.text.iter().copied());
                }
                DiffOp::Delete => {
                    patch.length1 += diff.text.len();
                    patch.diffs.push(diff.clone());
                    let end = (char_count2 + diff.text.len()).min(postpatch_text.len());
                    postpatch_text.drain(char_count2..end);
                }
                DiffOp::Equal => {
                    if diff.text.len() <= 2 * self.patch_margin
                        && !patch.diffs.is_empty()
                        && x + 1 != diffs.len()
                    {
                        patch.diffs.push(diff.clone());
                        patch.length1 += diff.text.len();
                        patch.length2 += diff.text.len();
                    } else if diff.text.len() >= 2 * self.patch_margin && !patch.diffs.is_empty() {
                        self.patch_add_context(&mut patch, &prepatch_text);
                        patches.push(patch);
                        patch = Patch::new();
                        prepatch_text = postpatch_text.clone();
                        char_count1 = char_count2;
                    }
                }
            }
            if diff.op != DiffOp::Insert {
                char_count1 += diff.text.len();
            }
            if diff.op != DiffOp::Delete {
                char_count2 += diff.text.len();
            }
        }
        if !patch.diffs.is_empty() {
            self.patch_add_context(&mut patch, &prepatch_text);
            patches.push(patch);
        }
        patches
    }

    pub fn patch_to_text(&self, patches: &[Patch]) -> String {
        let mut out = String::new();
        for p in patches {
            p.format_into(&mut out);
        }
        out
    }

    pub fn patch_from_text(&self, textline: &str) -> Result<Vec<Patch>, String> {
        let mut patches = Vec::new();
        if textline.is_empty() {
            return Ok(patches);
        }
        let lines: Vec<&str> = textline.split('\n').collect();
        let mut pointer = 0usize;
        while pointer < lines.len() {
            let (start1, length1, start2, length2) = parse_header(lines[pointer])?;
            let mut patch = Patch::new();
            patch.start1 = start1;
            patch.length1 = length1;
            patch.start2 = start2;
            patch.length2 = length2;
            pointer += 1;

            while pointer < lines.len() {
                let raw_line = lines[pointer];
                let Some(sign) = raw_line.chars().next() else {
                    pointer += 1;
                    continue;
                };
                if sign == '@' {
                    break;
                }
                let decoded = decode_uri_strict(&raw_line[sign.len_utf8()..])?;
                let units: Vec<u16> = decoded.encode_utf16().collect();
                match sign {
                    '-' => patch.diffs.push(Diff::new(DiffOp::Delete, units)),
                    '+' => patch.diffs.push(Diff::new(DiffOp::Insert, units)),
                    ' ' => patch.diffs.push(Diff::new(DiffOp::Equal, units)),
                    _ => {
                        return Err(format!("Invalid patch mode \"{sign}\" in: {decoded}"));
                    }
                }
                pointer += 1;
            }
            if patches.len() >= MAX_PATCH_HUNKS {
                return Err(format!("Too many patch hunks (max {MAX_PATCH_HUNKS})"));
            }
            patches.push(patch);
        }
        Ok(patches)
    }

    fn patch_add_padding(&self, patches: &mut [Patch]) -> Vec<u16> {
        let padding_len = self.patch_margin;
        let null_padding: Vec<u16> = (1..=padding_len as u16).collect();
        for p in patches.iter_mut() {
            p.start1 = p.start1.saturating_add(padding_len);
            p.start2 = p.start2.saturating_add(padding_len);
        }
        if let Some(first) = patches.first_mut() {
            if first.diffs.is_empty() || first.diffs[0].op != DiffOp::Equal {
                first
                    .diffs
                    .insert(0, Diff::new(DiffOp::Equal, null_padding.clone()));
                first.start1 = first.start1.saturating_sub(padding_len);
                first.start2 = first.start2.saturating_sub(padding_len);
                first.length1 = first.length1.saturating_add(padding_len);
                first.length2 = first.length2.saturating_add(padding_len);
            } else if padding_len > first.diffs[0].text.len() {
                let extra = padding_len - first.diffs[0].text.len();
                let mut new_t = null_padding[first.diffs[0].text.len()..].to_vec();
                new_t.extend_from_slice(&first.diffs[0].text);
                first.diffs[0].text = new_t;
                first.start1 = first.start1.saturating_sub(extra);
                first.start2 = first.start2.saturating_sub(extra);
                first.length1 = first.length1.saturating_add(extra);
                first.length2 = first.length2.saturating_add(extra);
            }
        }
        if let Some(last) = patches.last_mut() {
            if last.diffs.is_empty() || last.diffs.last().unwrap().op != DiffOp::Equal {
                last.diffs
                    .push(Diff::new(DiffOp::Equal, null_padding.clone()));
                last.length1 = last.length1.saturating_add(padding_len);
                last.length2 = last.length2.saturating_add(padding_len);
            } else if padding_len > last.diffs.last().unwrap().text.len() {
                let cur_len = last.diffs.last().unwrap().text.len();
                let extra = padding_len - cur_len;
                last.diffs
                    .last_mut()
                    .unwrap()
                    .text
                    .extend_from_slice(&null_padding[..extra]);
                last.length1 = last.length1.saturating_add(extra);
                last.length2 = last.length2.saturating_add(extra);
            }
        }
        null_padding
    }

    fn patch_split_max(&self, patches: &mut Vec<Patch>) {
        let patch_size = self.match_max_bits;
        let mut x = 0usize;
        while x < patches.len() {
            if patches[x].length1 <= patch_size {
                x += 1;
                continue;
            }
            let mut bigpatch = patches.remove(x);
            let mut start1 = bigpatch.start1;
            let mut start2 = bigpatch.start2;
            let mut precontext: Vec<u16> = Vec::new();
            while !bigpatch.diffs.is_empty() {
                let mut patch = Patch::new();
                let mut empty = true;
                patch.start1 = start1.saturating_sub(precontext.len());
                patch.start2 = start2.saturating_sub(precontext.len());
                if !precontext.is_empty() {
                    patch.length1 = precontext.len();
                    patch.length2 = precontext.len();
                    patch
                        .diffs
                        .push(Diff::new(DiffOp::Equal, precontext.clone()));
                }
                while !bigpatch.diffs.is_empty()
                    && patch.length1 < patch_size.saturating_sub(self.patch_margin)
                {
                    let diff_type = bigpatch.diffs[0].op;
                    let diff_text = std::mem::take(&mut bigpatch.diffs[0].text);
                    if diff_type == DiffOp::Insert {
                        patch.length2 += diff_text.len();
                        start2 += diff_text.len();
                        patch.diffs.push(Diff::new(DiffOp::Insert, diff_text));
                        bigpatch.diffs.remove(0);
                        empty = false;
                    } else if diff_type == DiffOp::Delete
                        && patch.diffs.len() == 1
                        && patch.diffs[0].op == DiffOp::Equal
                        && diff_text.len() > 2 * patch_size
                    {
                        patch.length1 += diff_text.len();
                        start1 += diff_text.len();
                        empty = false;
                        patch.diffs.push(Diff::new(DiffOp::Delete, diff_text));
                        bigpatch.diffs.remove(0);
                    } else {
                        let take = diff_text.len().min(
                            patch_size
                                .saturating_sub(patch.length1)
                                .saturating_sub(self.patch_margin),
                        );
                        let head = diff_text[..take].to_vec();
                        let rest = diff_text[take..].to_vec();
                        patch.length1 += head.len();
                        start1 += head.len();
                        if diff_type == DiffOp::Equal {
                            patch.length2 += head.len();
                            start2 += head.len();
                        } else {
                            empty = false;
                        }
                        patch.diffs.push(Diff::new(diff_type, head));
                        if rest.is_empty() {
                            bigpatch.diffs.remove(0);
                        } else {
                            bigpatch.diffs[0].text = rest;
                        }
                    }
                }
                precontext = self.diff_text2(&patch.diffs);
                if precontext.len() > self.patch_margin {
                    precontext = precontext[precontext.len() - self.patch_margin..].to_vec();
                }
                let postcontext = {
                    let t1 = self.diff_text1(&bigpatch.diffs);
                    if t1.len() > self.patch_margin {
                        t1[..self.patch_margin].to_vec()
                    } else {
                        t1
                    }
                };
                if !postcontext.is_empty() {
                    patch.length1 += postcontext.len();
                    patch.length2 += postcontext.len();
                    if let Some(last) = patch.diffs.last_mut().filter(|d| d.op == DiffOp::Equal) {
                        last.text.extend_from_slice(&postcontext);
                    } else {
                        patch.diffs.push(Diff::new(DiffOp::Equal, postcontext));
                    }
                }
                if !empty {
                    patches.insert(x, patch);
                    x += 1;
                }
            }
        }
    }

    pub fn patch_apply_str(&self, patches: &[Patch], text: &str) -> (String, Vec<bool>) {
        let units: Vec<u16> = text.encode_utf16().collect();
        let (out_units, results) = self.patch_apply(patches, &units);
        (String::from_utf16_lossy(&out_units), results)
    }

    pub fn patch_apply(&self, patches: &[Patch], text: &[u16]) -> (Vec<u16>, Vec<bool>) {
        if patches.is_empty() {
            return (text.to_vec(), Vec::new());
        }
        let mut patches = patches.to_vec();
        let null_padding = self.patch_add_padding(&mut patches);
        let mut cur = Vec::with_capacity(text.len() + 2 * null_padding.len());
        cur.extend_from_slice(&null_padding);
        cur.extend_from_slice(text);
        cur.extend_from_slice(&null_padding);

        self.patch_split_max(&mut patches);
        let mut delta: isize = 0;
        let mut results = vec![false; patches.len()];

        for (x, p) in patches.iter().enumerate() {
            let start2_i = p.start2.min(isize::MAX as usize) as isize;
            let expected_loc = start2_i.saturating_add(delta).max(0) as usize;
            let text1 = self.diff_text1(&p.diffs);
            let mut end_loc: Option<usize> = None;
            let start_loc = if text1.len() > self.match_max_bits {
                let s = self.match_main(&cur, &text1[..self.match_max_bits], expected_loc);
                if let Some(sl) = s {
                    let e_expected = expected_loc
                        .saturating_add(text1.len().saturating_sub(self.match_max_bits));
                    let e = self.match_main(
                        &cur,
                        &text1[text1.len() - self.match_max_bits..],
                        e_expected,
                    );
                    if let Some(el) = e {
                        if sl < el {
                            end_loc = Some(el);
                            Some(sl)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                self.match_main(&cur, &text1, expected_loc)
            };

            let Some(start_loc) = start_loc else {
                results[x] = false;
                let len2_i = p.length2.min(isize::MAX as usize) as isize;
                let len1_i = p.length1.min(isize::MAX as usize) as isize;
                delta = delta.saturating_sub(len2_i.saturating_sub(len1_i));
                continue;
            };

            results[x] = true;
            delta = (start_loc.min(isize::MAX as usize) as isize)
                .saturating_sub(expected_loc.min(isize::MAX as usize) as isize);
            let text2 = match end_loc {
                None => {
                    cur[start_loc..start_loc.saturating_add(text1.len()).min(cur.len())].to_vec()
                }
                Some(el) => {
                    cur[start_loc..el.saturating_add(self.match_max_bits).min(cur.len())].to_vec()
                }
            };
            if text1 == text2 {
                let repl = self.diff_text2(&p.diffs);
                let tail_start = start_loc.saturating_add(text1.len()).min(cur.len());
                cur.splice(start_loc..tail_start, repl);
            } else {
                let mut diffs = self.diff_main(&text1, &text2, false);
                if text1.len() > self.match_max_bits
                    && (self.diff_levenshtein(&diffs) as f64) / (text1.len() as f64)
                        > self.patch_delete_threshold
                {
                    results[x] = false;
                } else {
                    self.diff_cleanup_semantic_lossless(&mut diffs);
                    let mut index1 = 0usize;
                    for m in &p.diffs {
                        if m.op != DiffOp::Equal {
                            let index2 = self.diff_x_index(&diffs, index1);
                            match m.op {
                                DiffOp::Insert => {
                                    let at = start_loc.saturating_add(index2).min(cur.len());
                                    cur.splice(at..at, m.text.iter().copied());
                                }
                                DiffOp::Delete => {
                                    let at = start_loc.saturating_add(index2).min(cur.len());
                                    let end = start_loc
                                        .saturating_add(self.diff_x_index(
                                            &diffs,
                                            index1.saturating_add(m.text.len()),
                                        ))
                                        .min(cur.len());
                                    if at < end {
                                        cur.drain(at..end);
                                    }
                                }
                                DiffOp::Equal => {}
                            }
                        }
                        if m.op != DiffOp::Delete {
                            index1 = index1.saturating_add(m.text.len());
                        }
                    }
                }
            }
        }
        let pad_len = null_padding.len();
        if cur.len() >= 2 * pad_len {
            let trimmed = cur[pad_len..cur.len() - pad_len].to_vec();
            (trimmed, results)
        } else {
            (Vec::new(), results)
        }
    }
}

struct HalfMatch {
    text1_a: Vec<u16>,
    text1_b: Vec<u16>,
    text2_a: Vec<u16>,
    text2_b: Vec<u16>,
    mid_common: Vec<u16>,
}

fn find_subslice(haystack: &[u16], needle: &[u16]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn rfind_subslice(haystack: &[u16], needle: &[u16]) -> Option<usize> {
    if needle.is_empty() {
        return Some(haystack.len());
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

fn common_prefix_u32(a: &[u32], b: &[u32]) -> usize {
    let n = a.len().min(b.len());
    for i in 0..n {
        if a[i] != b[i] {
            return i;
        }
    }
    n
}

fn common_suffix_u32(a: &[u32], b: &[u32]) -> usize {
    let l1 = a.len();
    let l2 = b.len();
    let n = l1.min(l2);
    for i in 1..=n {
        if a[l1 - i] != b[l2 - i] {
            return i - 1;
        }
    }
    n
}

fn diff_lines_to_u32(text1: &[u16], text2: &[u16]) -> (Vec<u32>, Vec<u32>, Vec<Vec<u16>>) {
    let mut line_array: Vec<Vec<u16>> = vec![Vec::new()];
    let mut line_hash: HashMap<Vec<u16>, u32> = HashMap::new();
    let mut encode = |text: &[u16]| -> Vec<u32> {
        let mut chars = Vec::new();
        let mut line_start = 0usize;
        while line_start < text.len() {
            let line_end = text[line_start..]
                .iter()
                .position(|&c| c == b'\n' as u16)
                .map(|p| line_start + p)
                .unwrap_or(text.len() - 1);
            let line = text[line_start..=line_end].to_vec();
            let id = if let Some(&existing) = line_hash.get(&line) {
                existing
            } else {
                let next = line_array.len() as u32;
                line_array.push(line.clone());
                line_hash.insert(line, next);
                next
            };
            chars.push(id);
            line_start = line_end + 1;
        }
        chars
    };
    let c1 = encode(text1);
    let c2 = encode(text2);
    (c1, c2, line_array)
}
