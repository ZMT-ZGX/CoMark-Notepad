use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::{params, params_from_iter, Connection};

static REF_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"files/([A-Za-z0-9_-]+)").unwrap());

const RESOLVE_CHUNK: usize = 500;

pub fn file_id_lengths(conn: &Connection) -> Result<Vec<usize>, rusqlite::Error> {
    let mut stmt = conn.prepare("SELECT DISTINCT LENGTH(id) AS len FROM files")?;
    let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
    let mut lengths = Vec::new();
    for r in rows {
        let len = r?;
        if len > 0 {
            lengths.push(len as usize);
        }
    }
    Ok(lengths)
}

fn candidate_file_ids(text: &str, id_lengths: &[usize]) -> Vec<String> {
    if text.is_empty() || id_lengths.is_empty() {
        return Vec::new();
    }
    let mut candidates = HashSet::new();
    for caps in REF_TOKEN_RE.captures_iter(text) {
        if let Some(m) = caps.get(1) {
            let token = m.as_str();
            for &len in id_lengths {
                if len <= token.len() {
                    candidates.insert(token[..len].to_string());
                }
            }
        }
    }
    candidates.into_iter().collect()
}

pub fn refresh(
    conn: &Connection,
    pad_id: i64,
    text: &str,
    lengths: &[usize],
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "DELETE FROM pad_file_refs WHERE pad_id = ?1",
        params![pad_id],
    )?;
    let candidates = candidate_file_ids(text, lengths);
    if candidates.is_empty() {
        return Ok(());
    }

    let mut referenced = Vec::new();
    for chunk in candidates.chunks(RESOLVE_CHUNK) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!("SELECT id FROM files WHERE id IN ({placeholders})");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk.iter()), |row| {
            row.get::<_, String>(0)
        })?;
        for r in rows {
            referenced.push(r?);
        }
    }

    let mut ins = conn
        .prepare_cached("INSERT OR IGNORE INTO pad_file_refs (pad_id, file_id) VALUES (?1, ?2)")?;
    for file_id in referenced {
        ins.execute(params![pad_id, file_id])?;
    }
    Ok(())
}

pub fn rebuild_all(conn: &Connection) -> Result<(), rusqlite::Error> {
    let pads: Vec<(i64, String)> = {
        let mut stmt = conn.prepare("SELECT id, text FROM pads")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    let lengths = file_id_lengths(conn)?;
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM pad_file_refs", [])?;
    for (pad_id, text) in &pads {
        refresh(&tx, *pad_id, text, &lengths)?;
    }
    tx.commit()?;
    Ok(())
}
