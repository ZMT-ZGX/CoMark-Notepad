use crate::utils::dmp::{Diff, DiffMatchPatch, DiffOp};

#[derive(Debug, Clone)]
pub struct TextOp {
    pub start: usize,
    pub end: usize,
    pub insert: Vec<u16>,
}

#[derive(Debug, Clone)]
pub struct RebaseResult {
    pub merged_text: String,
    pub server_patch_text: String,
}

/// Convert a diff list against `baseText` into contiguous replacement spans
/// in `baseText` UTF-16 coordinates.
fn diff_to_ops(diffs: &[Diff]) -> Vec<TextOp> {
    let mut ops = Vec::new();
    let mut base_pos = 0usize;
    let mut pending: Option<TextOp> = None;

    for diff in diffs {
        if diff.text.is_empty() {
            continue;
        }
        match diff.op {
            DiffOp::Equal => {
                if let Some(p) = pending.take() {
                    ops.push(p);
                }
                base_pos += diff.text.len();
            }
            DiffOp::Delete => {
                match &mut pending {
                    None => {
                        pending = Some(TextOp {
                            start: base_pos,
                            end: base_pos + diff.text.len(),
                            insert: Vec::new(),
                        });
                    }
                    Some(p) => p.end += diff.text.len(),
                }
                base_pos += diff.text.len();
            }
            DiffOp::Insert => match &mut pending {
                None => {
                    pending = Some(TextOp {
                        start: base_pos,
                        end: base_pos,
                        insert: diff.text.clone(),
                    });
                }
                Some(p) => p.insert.extend_from_slice(&diff.text),
            },
        }
    }
    if let Some(p) = pending {
        ops.push(p);
    }
    ops
}

/// Transform a concurrent client edit onto the current server document when all
/// edited spans relative to `base_text` are strictly disjoint (at least one
/// untouched UTF-16 code unit between every server and client edit span).
pub fn rebase_disjoint(
    dmp: &DiffMatchPatch,
    base_text: &str,
    server_text: &str,
    client_text: &str,
) -> Option<RebaseResult> {
    if base_text == server_text || base_text == client_text {
        return None;
    }

    let base_u16: Vec<u16> = base_text.encode_utf16().collect();
    let server_u16: Vec<u16> = server_text.encode_utf16().collect();
    let client_u16: Vec<u16> = client_text.encode_utf16().collect();

    let mut server_diffs = dmp.diff_main(&base_u16, &server_u16, true);
    dmp.diff_cleanup_surrogates(&mut server_diffs);
    let mut client_diffs = dmp.diff_main(&base_u16, &client_u16, true);
    dmp.diff_cleanup_surrogates(&mut client_diffs);
    let server_ops = diff_to_ops(&server_diffs);
    let client_ops = diff_to_ops(&client_diffs);
    if server_ops.is_empty() || client_ops.is_empty() {
        return None;
    }

    for s_op in &server_ops {
        for c_op in &client_ops {
            let strictly_separated = s_op.end < c_op.start || c_op.end < s_op.start;
            if !strictly_separated {
                return None;
            }
        }
    }

    let mut all_ops = Vec::with_capacity(server_ops.len() + client_ops.len());
    all_ops.extend(server_ops);
    all_ops.extend(client_ops);
    all_ops.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| a.end.cmp(&b.end)));

    let mut cursor = 0usize;
    let mut merged_u16 = Vec::new();
    for op in &all_ops {
        if op.start < cursor || op.end > base_u16.len() {
            return None;
        }
        merged_u16.extend_from_slice(&base_u16[cursor..op.start]);
        merged_u16.extend_from_slice(&op.insert);
        cursor = op.end;
    }
    merged_u16.extend_from_slice(&base_u16[cursor..]);

    let merged_text = String::from_utf16_lossy(&merged_u16);
    if merged_text == server_text {
        return None;
    }
    let server_patches = dmp.patch_make(&server_u16, &merged_u16);
    let server_patch_text = dmp.patch_to_text(&server_patches);
    if server_patch_text.is_empty() {
        return None;
    }

    Some(RebaseResult {
        merged_text,
        server_patch_text,
    })
}
