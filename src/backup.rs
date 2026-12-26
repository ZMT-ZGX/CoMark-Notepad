use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::backup::Backup;
use rusqlite::{params, Connection, OptionalExtension};

struct FileRow {
    id: String,
    filename: String,
    size: Option<i64>,
}

fn is_valid_stamp(stamp: &str) -> bool {
    !stamp.is_empty()
        && !stamp.contains("..")
        && stamp
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn list_sample(rows: &[FileRow]) {
    for row in rows.iter().take(5) {
        eprintln!("    {} -> {}", row.id, row.filename);
    }
    if rows.len() > 5 {
        eprintln!("    ... and {} more", rows.len() - 5);
    }
}

/// Verify a finished SQLite snapshot against `files_dir` (and optionally the `live` DB
/// to distinguish concurrent deletes from genuine data loss).
///
/// Exit codes:
/// - `0`: snapshot is integral and nothing it references has been lost
/// - `1`: snapshot could not be opened or fails `PRAGMA integrity_check`
/// - `2`: snapshot is sound, but referenced uploads are missing or size-mismatched on disk
pub fn verify_snapshot(snapshot_path: &Path, live: Option<&Connection>, files_dir: &Path) -> i32 {
    let snapshot = match Connection::open(snapshot_path) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("  integrity check FAILED to open snapshot: {err}");
            return 1;
        }
    };

    let integrity: String = match snapshot.query_row("PRAGMA integrity_check", [], |r| r.get(0)) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("  integrity check FAILED on the snapshot: {err}");
            return 1;
        }
    };
    if integrity != "ok" {
        eprintln!("  integrity check FAILED on the snapshot: {integrity}");
        return 1;
    }

    let file_count: i64 = match snapshot.query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0)) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("  integrity check FAILED to count files: {err}");
            return 1;
        }
    };
    let (live_pads, trashed_pads): (i64, i64) = match snapshot.query_row(
        "SELECT COUNT(*), COALESCE(SUM(deleted_at IS NOT NULL), 0) FROM pads",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("  integrity check FAILED to count pads: {err}");
            return 1;
        }
    };
    let revisions: i64 =
        match snapshot.query_row("SELECT COUNT(*) FROM pad_revisions", [], |r| r.get(0)) {
            Ok(v) => v,
            Err(err) => {
                eprintln!("  integrity check FAILED to count revisions: {err}");
                return 1;
            }
        };
    println!(
        "  integrity check: ok — {live_pads} pads ({trashed_pads} in trash), {file_count} files, {revisions} revisions"
    );

    let has_size_col = snapshot
        .prepare("PRAGMA table_info(files)")
        .and_then(|mut stmt| {
            let names: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .filter_map(Result::ok)
                .collect();
            Ok(names.iter().any(|n| n == "size"))
        })
        .unwrap_or(false);

    let sql = if has_size_col {
        "SELECT id, filename, size FROM files"
    } else {
        "SELECT id, filename, NULL FROM files"
    };

    let rows: Vec<FileRow> = match snapshot.prepare(sql).and_then(|mut stmt| {
        stmt.query_map([], |r| {
            Ok(FileRow {
                id: r.get(0)?,
                filename: r.get(1)?,
                size: r.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()
    }) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("  failed to read files table from snapshot: {err}");
            return 1;
        }
    };

    let missing: Vec<FileRow> = rows
        .into_iter()
        .filter(|row| {
            if !is_safe_upload_filename(&row.filename) {
                return true;
            }
            let path = files_dir.join(&row.filename);
            let Ok(meta) = fs::symlink_metadata(&path) else {
                return true;
            };
            if !meta.is_file() {
                return true;
            }
            if has_size_col {
                if let Some(expected) = row.size {
                    if expected < 0 || meta.len() != expected as u64 {
                        return true;
                    }
                }
            }
            false
        })
        .collect();

    if missing.is_empty() {
        println!("  uploads: all {file_count} files present on disk");
        println!("  sqlite snapshot ok -> {}", snapshot_path.display());
        return 0;
    }

    let mut lost = Vec::new();
    let mut raced = Vec::new();
    for row in missing {
        let deleted_since = live
            .and_then(|conn| {
                conn.query_row("SELECT 1 FROM files WHERE id = ?1", params![row.id], |r| {
                    r.get::<_, i64>(0)
                })
                .optional()
                .ok()
            })
            .is_some_and(|opt| opt.is_none());
        if deleted_since {
            raced.push(row);
        } else {
            lost.push(row);
        }
    }

    if !lost.is_empty() {
        eprintln!(
            "  {} of {file_count} uploaded files are missing on disk — the archive would be incomplete:",
            lost.len()
        );
        list_sample(&lost);
        return 2;
    }

    println!(
        "  uploads: {} file(s) deleted while the backup was running (not an error)",
        raced.len()
    );
    println!("  sqlite snapshot ok -> {}", snapshot_path.display());
    0
}

fn is_safe_upload_filename(filename: &str) -> bool {
    !filename.is_empty()
        && filename != "."
        && filename != ".."
        && filename
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Verify a staged restore directory (`<incoming>/store.db.tmp` and `<incoming>/files/*`).
/// Returns `0` on success, `1` on any integrity, schema, filename, or missing-file error.
pub fn verify_restore_dir(incoming_dir: &Path) -> i32 {
    let db_path = incoming_dir.join("store.db.tmp");
    if !db_path.is_file() {
        eprintln!("verify-restore FAILED: missing {}", db_path.display());
        return 1;
    }
    let db = match Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    {
        Ok(c) => c,
        Err(err) => {
            eprintln!("verify-restore FAILED to open database: {err}");
            return 1;
        }
    };

    let integrity_rows: Vec<String> =
        match db.prepare("PRAGMA integrity_check").and_then(|mut stmt| {
            stmt.query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()
        }) {
            Ok(rows) => rows,
            Err(err) => {
                eprintln!("verify-restore FAILED integrity_check query: {err}");
                return 1;
            }
        };
    if integrity_rows.len() != 1 || integrity_rows[0] != "ok" {
        eprintln!(
            "verify-restore FAILED SQLite integrity check: {}",
            integrity_rows.join("; ")
        );
        return 1;
    }

    if let Err(err) = db.execute_batch(
        "SELECT id, text, text_version FROM pads LIMIT 0; SELECT code FROM users LIMIT 0;",
    ) {
        eprintln!("verify-restore FAILED schema check: {err}");
        return 1;
    }

    let mut stmt = match db.prepare("SELECT filename, size FROM files") {
        Ok(s) => s,
        Err(err) => {
            eprintln!("verify-restore FAILED to read files table: {err}");
            return 1;
        }
    };
    let rows = match stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("verify-restore FAILED to query files rows: {err}");
            return 1;
        }
    };

    let files_dir = incoming_dir.join("files");
    for row in rows {
        let (filename, size) = match row {
            Ok(pair) => pair,
            Err(err) => {
                eprintln!("verify-restore FAILED reading files row: {err}");
                return 1;
            }
        };
        if !is_safe_upload_filename(&filename) {
            eprintln!("verify-restore FAILED invalid stored upload name: {filename}");
            return 1;
        }
        let path = files_dir.join(&filename);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            eprintln!("verify-restore FAILED missing upload: {filename}");
            return 1;
        };
        if !meta.is_file() || size < 0 || meta.len() != size as u64 {
            eprintln!("verify-restore FAILED incomplete or invalid upload: {filename}");
            return 1;
        }
    }

    0
}

pub fn run_verify_restore_cli(arg: Option<String>) -> i32 {
    let Some(dir) = arg.filter(|s| !s.is_empty()) else {
        eprintln!("Usage: comark-notepad verify-restore <incoming_dir>");
        return 1;
    };
    verify_restore_dir(Path::new(&dir))
}

pub fn run_cli() -> i32 {
    let stamp = match std::env::var("STAMP") {
        Ok(s) if is_valid_stamp(&s) => s,
        _ => {
            eprintln!("Valid STAMP env var is required");
            return 1;
        }
    };

    let data_dir = PathBuf::from(
        std::env::var("DATA_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/app/data".to_string()),
    );
    let src = data_dir.join("store.db");
    let dest = data_dir.join("backups").join(format!("{stamp}.db"));
    let files_dir = std::env::var("FILES_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir.join("files"));

    if let Some(parent) = dest.parent() {
        if let Err(err) = fs::create_dir_all(parent) {
            eprintln!("  sqlite snapshot FAILED to create backup dir: {err}");
            return 1;
        }
    }

    let src_conn = match Connection::open(&src) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("  sqlite snapshot FAILED to open source DB: {err}");
            return 1;
        }
    };
    if let Err(err) = src_conn.pragma_update(None, "busy_timeout", 5000) {
        eprintln!("  sqlite snapshot FAILED to set busy_timeout: {err}");
        return 1;
    }

    let mut dst_conn = match Connection::open(&dest) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("  sqlite snapshot FAILED to open destination DB: {err}");
            return 1;
        }
    };

    let backup_res = Backup::new(&src_conn, &mut dst_conn)
        .and_then(|b| b.run_to_completion(100, Duration::from_millis(10), None));
    if let Err(err) = backup_res {
        eprintln!("  sqlite snapshot FAILED: {err}");
        return 1;
    }
    drop(dst_conn);

    verify_snapshot(&dest, Some(&src_conn), &files_dir)
}
