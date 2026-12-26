mod common;

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use comark_notepad::utils::dmp::DiffMatchPatch;
use common::TestServer;
use futures_util::{SinkExt, StreamExt};
use reqwest::multipart;
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message as WsMessage;

const BIN_PATH: &str = env!("CARGO_BIN_EXE_comark-notepad");

struct SpawnedBin {
    child: Child,
    port: u16,
    base_url: String,
}

impl SpawnedBin {
    fn start(data_dir: &std::path::Path, extra_env: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(BIN_PATH);
        cmd.env("PORT", "0")
            .env("DATA_DIR", data_dir)
            .env(
                "PUBLIC_DIR",
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("public"),
            )
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn binary");
        let stdout = child.stdout.take().expect("stdout pipe");
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut port = None;
        for _ in 0..40 {
            line.clear();
            let n = reader.read_line(&mut line).expect("read stdout");
            if n == 0 {
                break;
            }
            if let Some(pos) = line.find("http://localhost:") {
                let tail = &line[pos + "http://localhost:".len()..];
                let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(p) = digits.parse::<u16>() {
                    port = Some(p);
                    break;
                }
            }
        }
        let port = port.expect("server printed Local: http://localhost:<port>");
        let stderr = child.stderr.take().expect("stderr pipe");
        std::thread::spawn(move || {
            let mut buf = String::new();
            while reader.read_line(&mut buf).unwrap_or(0) > 0 {
                buf.clear();
            }
        });
        std::thread::spawn(move || {
            let mut err_reader = BufReader::new(stderr);
            let mut buf = String::new();
            while err_reader.read_line(&mut buf).unwrap_or(0) > 0 {
                eprint!("[bin stderr] {buf}");
                buf.clear();
            }
        });
        let base_url = format!("http://127.0.0.1:{port}");
        Self {
            child,
            port,
            base_url,
        }
    }

    fn stop(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test]
async fn revisions_anchor_throttle_prune_cross_pad_and_conflict_zero_side_effect() {
    let srv = TestServer::start(&[
        ("REVISION_SNAPSHOT_INTERVAL_MS", "600000"),
        ("REVISION_MAX_VERSION_GAP", "3"),
        ("MAX_REVISIONS_PER_PAD", "4"),
    ])
    .await;
    let c = srv.client();
    let (_u, cookie, _) = srv.register(Some("RevOwner")).await;
    let p1 = srv.create_pad(Some(&cookie)).await;
    let p2 = srv.create_pad(Some(&cookie)).await;

    // Initial anchor exists at version 0
    let revs0: Vec<Value> = c
        .get(format!("{}/api/pads/{p1}/revisions", srv.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(revs0.len(), 1);
    assert_eq!(revs0[0]["textVersion"], 0);
    assert!(revs0[0].get("text").is_none()); // meta-only

    // Write 12 versions so gap=3 triggers snapshots and prunes down to MAX=4 while preserving anchor v0
    for v in 0..12 {
        c.put(format!("{}/api/pads/{p1}/text", srv.base_url))
            .header("Origin", &srv.base_url)
            .header("Cookie", &cookie)
            .json(&json!({ "text": format!("body version {v}"), "baseVersion": v }))
            .send()
            .await
            .unwrap();
    }
    let revs: Vec<Value> = c
        .get(format!("{}/api/pads/{p1}/revisions", srv.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // Keeps max_revisions_per_pad (4) newest PLUS preserved anchor v0 = 5
    assert_eq!(revs.len(), 5);
    assert!(revs.iter().any(|r| r["textVersion"] == 0)); // oldest anchor preserved
    let rev_id_p1 = revs[0]["id"].as_i64().unwrap();

    // Cross-pad lookup returns 404
    assert_eq!(
        c.get(format!(
            "{}/api/pads/{p2}/revisions/{rev_id_p1}",
            srv.base_url
        ))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .status(),
        404
    );

    // Rollback without baseVersion returns 400
    assert_eq!(
        c.post(format!(
            "{}/api/pads/{p1}/revisions/{rev_id_p1}/restore",
            srv.base_url
        ))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .status(),
        400
    );

    // Rollback with stale baseVersion returns 409 with ZERO side effects
    let conflict = c
        .post(format!(
            "{}/api/pads/{p1}/revisions/{rev_id_p1}/restore",
            srv.base_url
        ))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .json(&json!({ "baseVersion": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), 409);
    let revs_after_conflict: Vec<Value> = c
        .get(format!("{}/api/pads/{p1}/revisions", srv.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(revs_after_conflict, revs);

    // Valid rollback succeeds
    let restore = c
        .post(format!(
            "{}/api/pads/{p1}/revisions/{rev_id_p1}/restore",
            srv.base_url
        ))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .json(&json!({ "baseVersion": 12 }))
        .send()
        .await
        .unwrap();
    assert_eq!(restore.status(), 200);
    let rj: Value = restore.json().await.unwrap();
    assert_eq!(rj["ok"], true);
    assert_eq!(rj["textVersion"], 13);
}

#[tokio::test]
async fn trash_soft_delete_restore_max_pads_purge_and_ws_close() {
    let srv = TestServer::start(&[("MAX_PADS", "2")]).await;
    let c = srv.client();
    let (_u, cookie, _) = srv.register(Some("TrashUser")).await;
    let p1 = srv.create_pad(Some(&cookie)).await;
    c.put(format!("{}/api/pads/{p1}/text", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .json(&json!({ "text": "trashed secret", "baseVersion": 0 }))
        .send()
        .await
        .unwrap();

    // Upload an attachment to p1
    let part = multipart::Part::bytes(b"hello file".to_vec())
        .file_name("note.txt")
        .mime_str("text/plain")
        .unwrap();
    let form = multipart::Form::new()
        .part("file", part)
        .text("padId", p1.to_string());
    let file_json: Value = c
        .post(format!("{}/api/upload", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .multipart(form)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let fid = file_json["id"].as_str().unwrap().to_string();
    let disk_path = srv
        .data_dir()
        .join("files")
        .join(file_json["filename"].as_str().unwrap());
    assert!(disk_path.exists());

    // Open WS on p1, soft-delete -> WS closes 4404, hidden from state/search, file frozen
    let mut ws = srv.connect_ws(p1, Some(&cookie), None).await;
    let _ = TestServer::recv_type(&mut ws, "hello", 2000).await;
    let del = c
        .delete(format!("{}/api/pads/{p1}", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 200);
    let (cc, _) = TestServer::recv_close(&mut ws, 2000).await;
    assert_eq!(cc, 4404);

    assert_eq!(
        c.get(format!("{}/api/files/{fid}", srv.base_url))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Fill MAX_PADS=2 -> restore fails with 400
    let _p2 = srv.create_pad(Some(&cookie)).await;
    let p3 = srv.create_pad(Some(&cookie)).await;
    let blocked_restore = c
        .post(format!("{}/api/trash/{p1}/restore", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_restore.status(), 400);

    // Delete p3 -> restore p1 succeeds and attachment is back
    c.delete(format!("{}/api/pads/{p3}", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        c.post(format!("{}/api/trash/{p1}/restore", srv.base_url))
            .header("Origin", &srv.base_url)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        c.get(format!("{}/api/files/{fid}", srv.base_url))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Purge p3 permanently
    let purge = c
        .delete(format!("{}/api/trash/{p3}", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(purge.status(), 200);
}

#[tokio::test]
async fn files_acl_order_lock_before_rename_quota_toctou_xss_and_convert() {
    let srv = TestServer::start(&[("MAX_STORAGE_BYTES", "20000")]).await;
    let c = srv.client();
    let (_owner, owner_cookie, _) = srv.register(Some("Owner")).await;
    let (_stranger, stranger_cookie, _) = srv.register(Some("Stranger")).await;
    let pid = srv.create_pad(Some(&owner_cookie)).await;

    // Field-order-independent ACL: file part sent BEFORE padId
    let form_before = multipart::Form::new()
        .part(
            "file",
            multipart::Part::bytes(b"sneaky".to_vec())
                .file_name("sneaky.txt")
                .mime_str("text/plain")
                .unwrap(),
        )
        .text("padId", pid.to_string());
    let denied = c
        .post(format!("{}/api/upload", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &stranger_cookie)
        .multipart(form_before)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    // No leftover files on disk after rejected upload
    let entries: Vec<_> = std::fs::read_dir(srv.data_dir().join("files"))
        .unwrap()
        .collect();
    assert_eq!(entries.len(), 0);

    // Chinese filename + XSS HTML MIME neutralization
    let form_html = multipart::Form::new().text("padId", pid.to_string()).part(
        "file",
        multipart::Part::bytes(b"<script>alert(1)</script>".to_vec())
            .file_name("测试文档.html")
            .mime_str("text/html")
            .unwrap(),
    );
    let uploaded: Value = c
        .post(format!("{}/api/upload", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &owner_cookie)
        .multipart(form_html)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let html_id = uploaded["id"].as_str().unwrap().to_string();

    let dl = c
        .get(format!("{}/api/files/{html_id}", srv.base_url))
        .header("Cookie", &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(dl.status(), 200);
    assert_eq!(
        dl.headers().get("content-type").unwrap().to_str().unwrap(),
        "application/octet-stream"
    );
    assert_eq!(
        dl.headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap(),
        "sandbox"
    );
    assert_eq!(
        dl.headers()
            .get("x-content-type-options")
            .unwrap()
            .to_str()
            .unwrap(),
        "nosniff"
    );
    assert!(dl
        .headers()
        .get("content-disposition")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("filename*=UTF-8''"));

    // DELETE /api/files missing padId returns 400 before lock check
    assert_eq!(
        c.delete(format!("{}/api/files", srv.base_url))
            .header("Origin", &srv.base_url)
            .header("Cookie", &owner_cookie)
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );

    // Convert CSV -> Markdown
    let csv_form = multipart::Form::new().text("padId", pid.to_string()).part(
        "file",
        multipart::Part::bytes(b"k,v\na,1\n".to_vec())
            .file_name("table.csv")
            .mime_str("text/csv")
            .unwrap(),
    );
    let csv_up: Value = c
        .post(format!("{}/api/upload", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &owner_cookie)
        .multipart(csv_form)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let csv_id = csv_up["id"].as_str().unwrap().to_string();
    let conv_res = c
        .post(format!("{}/api/convert/{csv_id}", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(conv_res.status(), 200);
    let md_info: Value = conv_res.json().await.unwrap();
    assert!(md_info["originalName"].as_str().unwrap().ends_with(".md"));

    // 16-way concurrent quota TOCTOU check (each 4000B, global cap 20000B -> <= 5 succeed)
    let mut handles = Vec::new();
    for i in 0..16 {
        let cli = srv.client();
        let url = format!("{}/api/upload", srv.base_url);
        let orig = srv.base_url.clone();
        let ck = owner_cookie.clone();
        handles.push(tokio::spawn(async move {
            let f = multipart::Form::new().text("padId", pid.to_string()).part(
                "file",
                multipart::Part::bytes(vec![b'x'; 4000])
                    .file_name(format!("c{i}.txt"))
                    .mime_str("text/plain")
                    .unwrap(),
            );
            cli.post(url)
                .header("Origin", orig)
                .header("Cookie", ck)
                .multipart(f)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }));
    }
    let mut ok_count = 0;
    for h in handles {
        let st = h.await.unwrap();
        if st == 200 {
            ok_count += 1;
        } else {
            assert_eq!(st, 413);
        }
    }
    assert!(
        (1..=5).contains(&ok_count),
        "expected 1..=5 uploads, got {ok_count}"
    );
}

#[tokio::test]
async fn binary_lifecycle_restart_degraded_db_and_backup_cli() {
    let dir = TempDir::new().unwrap();
    let c = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // 1. Start binary, register session (persisted .session_secret), create pad, write text
    let b1 = SpawnedBin::start(dir.path(), &[("TRASH_TTL_DAYS", "30")]);
    let reg = c
        .post(format!("{}/api/auth/register", b1.base_url))
        .header("Origin", &b1.base_url)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    let cookie = reg
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let pad: Value = c
        .post(format!("{}/api/pads", b1.base_url))
        .header("Origin", &b1.base_url)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pid = pad["id"].as_i64().unwrap();
    c.put(format!("{}/api/pads/{pid}/text", b1.base_url))
        .header("Origin", &b1.base_url)
        .header("Cookie", &cookie)
        .json(&json!({ "text": "persist me", "baseVersion": 0 }))
        .send()
        .await
        .unwrap();

    // Backup CLI against live binary -> exit 0
    let backup_ok = Command::new(BIN_PATH)
        .arg("backup")
        .env("STAMP", "test-ok")
        .env("DATA_DIR", dir.path())
        .status()
        .unwrap();
    assert_eq!(backup_ok.code(), Some(0));
    b1.stop();

    // 2. Restart with same DATA_DIR -> session persists via .session_secret
    let b2 = SpawnedBin::start(dir.path(), &[]);
    assert_eq!(
        c.get(format!("{}/api/auth/me", b2.base_url))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let _ = b2.port;
    b2.stop();

    // 3. Restart with rotated SESSION_SECRET -> session rejected (401)
    let b3 = SpawnedBin::start(
        dir.path(),
        &[("SESSION_SECRET", "rotated-secret-0123456789")],
    );
    assert_eq!(
        c.get(format!("{}/api/auth/me", b3.base_url))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    b3.stop();

    // 4. Corrupt SQLite DB -> degraded read-only mode
    let corrupt_dir = TempDir::new().unwrap();
    let mut f = std::fs::File::create(corrupt_dir.path().join("store.db")).unwrap();
    f.write_all(&vec![0xDEu8; 8192]).unwrap();
    drop(f);
    let b_bad = SpawnedBin::start(corrupt_dir.path(), &[]);
    assert_eq!(
        c.get(format!("{}/api/health", b_bad.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        c.get(format!("{}/api/health/ready", b_bad.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    assert_eq!(
        c.get(format!("{}/api/state", b_bad.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let write_bad = c
        .post(format!("{}/api/pads", b_bad.base_url))
        .header("Origin", &b_bad.base_url)
        .send()
        .await
        .unwrap();
    assert_eq!(write_bad.status(), 503);
    assert_eq!(
        write_bad.json::<Value>().await.unwrap()["code"],
        "DB_INTEGRITY"
    );
    b_bad.stop();

    // 5. Backdated trashed pad is purged during startup before banner
    let trash_dir = TempDir::new().unwrap();
    let b_t1 = SpawnedBin::start(trash_dir.path(), &[("TRASH_TTL_DAYS", "1")]);
    let t_pid: i64 = c
        .post(format!("{}/api/pads", b_t1.base_url))
        .header("Origin", &b_t1.base_url)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    c.delete(format!("{}/api/pads/{t_pid}", b_t1.base_url))
        .header("Origin", &b_t1.base_url)
        .send()
        .await
        .unwrap();
    b_t1.stop();
    {
        let conn = Connection::open(trash_dir.path().join("store.db")).unwrap();
        conn.execute("UPDATE pads SET deleted_at = 1000 WHERE id = ?1", [t_pid])
            .unwrap();
    }
    let b_t2 = SpawnedBin::start(trash_dir.path(), &[("TRASH_TTL_DAYS", "1")]);
    let trash_list: Vec<Value> = c
        .get(format!("{}/api/trash", b_t2.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(trash_list.is_empty());
    b_t2.stop();

    // 6. Backup CLI missing upload file -> exit 2
    let b_miss = SpawnedBin::start(dir.path(), &[]);
    {
        let conn = Connection::open(dir.path().join("store.db")).unwrap();
        conn.execute(
            "INSERT INTO files (id, filename, original_name, size, mime_type, created_at, pad_id)
             VALUES ('ghost', 'ghost.txt', 'ghost.txt', 10, 'text/plain', 1000, ?1)",
            [pid],
        )
        .unwrap();
    }
    let backup_missing = Command::new(BIN_PATH)
        .arg("backup")
        .env("STAMP", "test-miss")
        .env("DATA_DIR", dir.path())
        .status()
        .unwrap();
    assert_eq!(backup_missing.code(), Some(2));
    b_miss.stop();

    // 7. pad_file_refs protects referenced expired files while sweeping unreferenced ones
    let ref_srv = TestServer::start(&[("FILE_TTL_HOURS", "1")]).await;
    let ref_c = ref_srv.client();
    let (_ru, ref_cookie, _) = ref_srv.register(Some("RefOwner")).await;
    let rpid = ref_srv.create_pad(Some(&ref_cookie)).await;
    let upload_txt = |name: &'static str| {
        let cli = ref_c.clone();
        let url = format!("{}/api/upload", ref_srv.base_url);
        let orig = ref_srv.base_url.clone();
        let ck = ref_cookie.clone();
        async move {
            let f = multipart::Form::new().text("padId", rpid.to_string()).part(
                "file",
                multipart::Part::bytes(b"keep or drop".to_vec())
                    .file_name(name)
                    .mime_str("text/plain")
                    .unwrap(),
            );
            cli.post(url)
                .header("Origin", orig)
                .header("Cookie", ck)
                .multipart(f)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()["id"]
                .as_str()
                .unwrap()
                .to_string()
        }
    };
    let keep_id = upload_txt("keep.txt").await;
    let drop_id = upload_txt("drop.txt").await;
    ref_c
        .put(format!("{}/api/pads/{rpid}/text", ref_srv.base_url))
        .header("Origin", &ref_srv.base_url)
        .header("Cookie", &ref_cookie)
        .json(&json!({ "text": format!("See /api/files/{keep_id}"), "baseVersion": 0 }))
        .send()
        .await
        .unwrap();
    assert!(ref_srv.state.db.flush_search_sync_now());
    {
        let conn = Connection::open(ref_srv.data_dir().join("store.db")).unwrap();
        conn.execute("UPDATE files SET created_at = 1000", [])
            .unwrap();
    }
    let swept = ref_srv.state.db.remove_expired_files(3_600_000).unwrap();
    assert_eq!(swept.len(), 1);
    assert_eq!(swept[0].id, drop_id);

    // 8. Convert forged XLSX zip bomb returns 422 CONVERSION_INPUT_ERROR
    let bomb = build_forged_xlsx();
    let bomb_up: Value = ref_c
        .post(format!("{}/api/upload", ref_srv.base_url))
        .header("Origin", &ref_srv.base_url)
        .header("Cookie", &ref_cookie)
        .multipart(
            multipart::Form::new().text("padId", rpid.to_string()).part(
                "file",
                multipart::Part::bytes(bomb)
                    .file_name("bomb.xlsx")
                    .mime_str("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bomb_id = bomb_up["id"].as_str().unwrap();
    let bomb_res = ref_c
        .post(format!("{}/api/convert/{bomb_id}", ref_srv.base_url))
        .header("Origin", &ref_srv.base_url)
        .header("Cookie", &ref_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(bomb_res.status(), 422);
    assert_eq!(
        bomb_res.json::<Value>().await.unwrap()["code"],
        "CONVERSION_INPUT_ERROR"
    );

    // 9. Graceful SIGTERM shutdown exits cleanly and degraded-mode WS patch closes with 1013
    let sig_dir = TempDir::new().unwrap();
    let mut b_sig = SpawnedBin::start(sig_dir.path(), &[]);
    let _ = Command::new("kill")
        .args(["-TERM", &b_sig.child.id().to_string()])
        .status()
        .unwrap();
    let exit_status = b_sig.child.wait().unwrap();
    assert!(
        exit_status.success(),
        "SIGTERM should exit cleanly: {exit_status}"
    );

    // Flip a byte in a secondary index/table? Test degraded WS patch 1013 via corrupted extra table
    let deg_dir = TempDir::new().unwrap();
    {
        let conn = Connection::open(deg_dir.path().join("store.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE pads (id INTEGER PRIMARY KEY, text TEXT NOT NULL DEFAULT '', text_version INTEGER NOT NULL DEFAULT 0, password TEXT, created_at INTEGER NOT NULL, owner_user_id TEXT, creator_code TEXT, deleted_at INTEGER, last_revision_at INTEGER, last_revision_version INTEGER, title TEXT, folder TEXT, tags TEXT, pinned INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE users (code TEXT PRIMARY KEY, created_at INTEGER NOT NULL, display_name TEXT);
             CREATE TABLE files (id TEXT PRIMARY KEY, filename TEXT NOT NULL, original_name TEXT NOT NULL, size INTEGER NOT NULL, mime_type TEXT NOT NULL, created_at INTEGER NOT NULL, owner_user_id TEXT, pad_id INTEGER);
             CREATE TABLE pad_revisions (id INTEGER PRIMARY KEY, pad_id INTEGER NOT NULL, text TEXT NOT NULL, text_version INTEGER NOT NULL, author_code TEXT, created_at INTEGER NOT NULL);
             CREATE TABLE invitations (token TEXT PRIMARY KEY, creator_code TEXT, max_uses INTEGER NOT NULL DEFAULT 1, use_count INTEGER NOT NULL DEFAULT 0, expires_at INTEGER, created_at INTEGER NOT NULL);
             CREATE TABLE access_grants (invite_token TEXT NOT NULL, grantor_code TEXT, grantee_code TEXT, granted_at INTEGER NOT NULL);
             CREATE TABLE revoked_tokens (token TEXT PRIMARY KEY, expires_at INTEGER NOT NULL);
             CREATE TABLE write_grants (user_code TEXT PRIMARY KEY, source TEXT NOT NULL, granted_at INTEGER NOT NULL, expires_at INTEGER, last_used_at INTEGER, granted_by TEXT);
             CREATE TABLE extra_corrupt (id INTEGER PRIMARY KEY, payload TEXT);
             CREATE INDEX idx_extra_payload ON extra_corrupt(payload);
             INSERT INTO pads (id, text, text_version, created_at) VALUES (1, 'hello', 0, 1000);
             INSERT INTO extra_corrupt VALUES (1, 'abcdefghij');",
        )
        .unwrap();
    }
    // Corrupt the last page (the extra_corrupt index page) so quick_check fails while pads table stays readable
    let db_path = deg_dir.path().join("store.db");
    let mut raw = std::fs::read(&db_path).unwrap();
    let len = raw.len();
    for b in &mut raw[len - 20..len - 4] {
        *b ^= 0xFF;
    }
    std::fs::write(&db_path, raw).unwrap();
    let b_deg = SpawnedBin::start(deg_dir.path(), &[]);
    let ws_url = format!("ws://127.0.0.1:{}/?pad=1", b_deg.port);
    let mut req = ws_url.into_client_request().unwrap();
    req.headers_mut()
        .insert("Origin", HeaderValue::from_str(&b_deg.base_url).unwrap());
    let (mut ws, _) = connect_async(req).await.unwrap();
    let dmp = DiffMatchPatch::default();
    let ptxt = dmp.patch_to_text(&dmp.patch_make_str("hello", "hello!"));
    ws.send(WsMessage::Text(
        json!({ "type": "patch", "padId": 1, "data": ptxt, "seq": 1, "baseVersion": 0 })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let mut got_1013 = false;
    while let Ok(Some(Ok(msg))) = tokio::time::timeout(Duration::from_secs(2), ws.next()).await {
        if let WsMessage::Close(Some(frame)) = msg {
            let code: u16 = frame.code.into();
            if code == 1013 {
                got_1013 = true;
            }
            break;
        }
    }
    assert!(got_1013, "expected WS close 1013 on degraded DB patch");
    b_deg.stop();
}

fn build_forged_xlsx() -> Vec<u8> {
    let name = b"xl/workbook.xml";
    let mut out = Vec::new();
    let mut cd = Vec::new();
    out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&1024u32.to_le_bytes());
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(name);

    cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    cd.extend_from_slice(&20u16.to_le_bytes());
    cd.extend_from_slice(&20u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u32.to_le_bytes());
    cd.extend_from_slice(&0u32.to_le_bytes()); // forged zero compressed length
    cd.extend_from_slice(&1024u32.to_le_bytes()); // non-zero uncompressed length
    cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u32.to_le_bytes());
    cd.extend_from_slice(&0u32.to_le_bytes());
    cd.extend_from_slice(name);

    let cd_off = out.len() as u32;
    let cd_len = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&cd_len.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}
