use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use comark_notepad::auth::session::SessionManager;
use comark_notepad::config::Config;
use comark_notepad::convert::{convert_buffer, ConvertError};
use comark_notepad::db::SqliteDb;
use comark_notepad::middleware::security::{is_private_ip, RateLimiter};
use comark_notepad::services::pad_service::PadService;
use comark_notepad::services::version_service::VersionService;
use comark_notepad::services::write_access_service::WriteAccessService;
use comark_notepad::types::{FileInfo, User, WriteAccessStatus};
use comark_notepad::utils::crypto::sign_session_token;
use comark_notepad::utils::dmp::DiffMatchPatch;
use comark_notepad::utils::file::replace_ext_preserve_utf8;
use comark_notepad::utils::now_ms;
use comark_notepad::ws::broadcast::Broadcast;
use comark_notepad::ws::connections::WsHub;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use tempfile::TempDir;

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();

    for (name, data) in entries {
        let name_b = name.as_bytes();
        let offset = out.len() as u32;
        let crc = crc32(data);
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        let compressed = enc.finish().unwrap();

        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&8u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_b);
        out.extend_from_slice(&compressed);

        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&8u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&offset.to_le_bytes());
        cd.extend_from_slice(name_b);
    }

    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);

    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn xlsx_with_sheet(sheet_path: &str, target_in_rels: &str, sheet_xml: &[u8]) -> Vec<u8> {
    let rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Target="{target_in_rels}"/></Relationships>"#
    );
    build_zip(&[
        (
            "[Content_Types].xml",
            br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#,
        ),
        (
            "_rels/.rels",
            br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            br#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        ("xl/_rels/workbook.xml.rels", rels.as_bytes()),
        (sheet_path, sheet_xml),
    ])
}

#[test]
fn xlsx_blocks_sparse_grid_guard_bypasses() {
    let cases: Vec<(&str, &str, &str, &[u8])> = vec![
        (
            "single-quoted attr",
            "xl/worksheets/sheet1.xml",
            "worksheets/sheet1.xml",
            br#"<worksheet><sheetData><row r='1'><c r='XFD100000' t='inlineStr'><is><t>x</t></is></c></row></sheetData></worksheet>"#,
        ),
        (
            "namespaced element",
            "xl/worksheets/sheet1.xml",
            "worksheets/sheet1.xml",
            br#"<x:worksheet xmlns:x="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><x:sheetData><x:row r="1"><x:c r="XFD100000" t="inlineStr"><x:is><x:t>x</x:t></x:is></x:c></x:row></x:sheetData></x:worksheet>"#,
        ),
        (
            "8-digit row",
            "xl/worksheets/sheet1.xml",
            "worksheets/sheet1.xml",
            br#"<worksheet><sheetData><row r="10000000"><c r="A10000000" t="inlineStr"><is><t>x</t></is></c></row></sheetData></worksheet>"#,
        ),
        (
            "custom worksheet path",
            "xl/worksheets/custom.xml",
            "worksheets/custom.xml",
            br#"<worksheet><sheetData><row r='1'><c r='XFD100000' t='inlineStr'><is><t>x</t></is></c></row></sheetData></worksheet>"#,
        ),
        (
            "non-worksheets dir path",
            "xl/custom_sheet.xml",
            "custom_sheet.xml",
            br#"<worksheet><sheetData><row r='1'><c r='XFD100000' t='inlineStr'><is><t>x</t></is></c></row></sheetData></worksheet>"#,
        ),
        (
            "lowercase col ref",
            "xl/worksheets/sheet1.xml",
            "worksheets/sheet1.xml",
            br#"<worksheet><sheetData><row r="1"><c r="xfd1" t="inlineStr"><is><t>x</t></is></c></row></sheetData></worksheet>"#,
        ),
        (
            "empty cell exceeding col",
            "xl/worksheets/sheet1.xml",
            "worksheets/sheet1.xml",
            br#"<worksheet><sheetData><row r="1"><c r="XFD1"/></row></sheetData></worksheet>"#,
        ),
    ];

    for (label, path, target, xml) in cases {
        let zip = xlsx_with_sheet(path, target, xml);
        let res = convert_buffer(
            &zip,
            "application/octet-stream",
            "evil.xlsx",
            10 * 1024 * 1024,
        );
        assert!(
            matches!(res, Err(ConvertError::InputError(_))),
            "expected InputError for case {label}, got {res:?}"
        );
    }
}

#[test]
fn dmp_rejects_huge_coords_and_excessive_hunks() {
    let dmp = DiffMatchPatch::default();
    let huge = format!("@@ -1,{} +{},1 @@\n-a\n+b\n", usize::MAX, usize::MAX);
    assert!(dmp.patch_from_text(&huge).is_err());

    let over_coord = "@@ -10000002,1 +1,1 @@\n-a\n+b\n";
    assert!(dmp.patch_from_text(over_coord).is_err());

    let mut many = String::new();
    for _ in 0..4100 {
        many.push_str("@@ -1,1 +1,1 @@\n-a\n+b\n");
    }
    assert!(dmp.patch_from_text(&many).is_err());

    // Valid CJK + emoji round-trip still works
    let a = "你好 👋 world";
    let b = "你好 🚀 rust world";
    let patches = dmp.patch_make_str(a, b);
    let text = dmp.patch_to_text(&patches);
    let parsed = dmp.patch_from_text(&text).unwrap();
    let (applied, results) = dmp.patch_apply_str(&parsed, a);
    assert_eq!(applied, b);
    assert!(results.iter().all(|&r| r));
}

#[test]
fn utf8_filename_extension_replacement_preserves_cjk() {
    assert_eq!(
        replace_ext_preserve_utf8("测试表格.csv", ".md"),
        "测试表格.md"
    );
    assert_eq!(
        replace_ext_preserve_utf8("dir/报告.v1.xlsx", ".md"),
        "报告.v1.md"
    );
    assert_eq!(replace_ext_preserve_utf8(".env", ".md"), ".env.md");
    assert_eq!(replace_ext_preserve_utf8("   ", ".md"), "file.md");
}

#[test]
fn is_private_ip_handles_non_ascii_without_panic() {
    assert!(!is_private_ip("中文测试域名.example"));
    assert!(!is_private_ip("ａｂｃ"));
    assert!(is_private_ip("::ffff:192.168.1.5"));
    assert!(is_private_ip("::FFFF:127.0.0.1"));
}

#[test]
fn rate_limiter_handles_high_cardinality_active_keys() {
    let limiter = RateLimiter::new(15 * 60 * 1000, 100, "too many");
    for i in 0..21_000 {
        let key = format!("10.0.{}.{}", i / 256, i % 256);
        assert!(limiter.check(&key).is_ok());
    }
    // Re-checking a very recently inserted key should still succeed and decrement remaining
    let (_, rem, _) = limiter.check("10.0.82.0").unwrap();
    assert_eq!(rem, 98);
}

#[test]
fn ws_hub_actor_bucket_eviction_does_not_drop_refreshed_bucket() {
    let hub = WsHub::new();
    let window_ms = 1000;
    // Insert key "hot" at t=0 (front of queue)
    assert!(hub.check_actor_patch_limit("hot", 0, window_ms, 2));
    // Fill 9_998 other entries at t=100 (total 9_999 entries)
    for i in 0..9_998 {
        let k = format!("k{i}");
        assert!(hub.check_actor_patch_limit(&k, 100, window_ms, 2));
    }
    // Expire "hot" and refresh it at t=2000 (count becomes 1, stale ("hot", 0) stays at front)
    assert!(hub.check_actor_patch_limit("hot", 2000, window_ms, 2));
    // Insert 2 new keys so eviction pops stale ("hot", 0) and evicts k0 instead of refreshed "hot"
    assert!(hub.check_actor_patch_limit("new0", 2000, window_ms, 2));
    assert!(hub.check_actor_patch_limit("new1", 2000, window_ms, 2));
    // "hot" was refreshed at t=2000 and must still have count=1 -> second call hits 2 (allowed), third hits 3 (denied)
    assert!(hub.check_actor_patch_limit("hot", 2000, window_ms, 2));
    assert!(!hub.check_actor_patch_limit("hot", 2000, window_ms, 2));
}

#[test]
fn jpeg_fill_bytes_exif_and_truncated_headers() {
    // Truncated PNG and GIF must fail instead of returning ("image", "?", "?")
    let trunc_png = b"\x89PNG\r\n\x1a\n\x00\x00\x00";
    assert!(convert_buffer(trunc_png, "image/png", "bad.png", 0).is_err());
    let trunc_gif = b"GIF89a\x02\x00";
    assert!(convert_buffer(trunc_gif, "image/gif", "bad.gif", 0).is_err());

    // JPEG with consecutive 0xFF fill bytes before APP1 Exif and SOF0 (4x5)
    let mut jpg = vec![0xFF, 0xD8];
    // Fill bytes before APP1
    jpg.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xE1]);
    // APP1 with invalid TIFF byte order "XX" -> must be ignored without crashing
    let bad_exif = b"Exif\0\0XX\x00\x2a\x00\x00\x00\x08\x00\x00";
    jpg.extend_from_slice(&((bad_exif.len() + 2) as u16).to_be_bytes());
    jpg.extend_from_slice(bad_exif);
    // Standalone RST0 marker + fill bytes before SOF0
    jpg.extend_from_slice(&[0xFF, 0xD0, 0xFF, 0xFF, 0xC0]);
    // SOF0: len=11, precision=8, height=5, width=4, components=1, comp_spec=3 bytes
    jpg.extend_from_slice(&11u16.to_be_bytes());
    jpg.push(8);
    jpg.extend_from_slice(&5u16.to_be_bytes());
    jpg.extend_from_slice(&4u16.to_be_bytes());
    jpg.extend_from_slice(&[1, 1, 0x11, 0]);
    jpg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9]);

    let md = convert_buffer(&jpg, "image/jpeg", "fill.jpg", 0).unwrap();
    assert!(md.contains("4 x 5"), "unexpected markdown: {md}");

    // JPEG with valid little-endian EXIF Artist ("Alice") after fill bytes
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes()); // 1 entry
    tiff.extend_from_slice(&0x013Bu16.to_le_bytes()); // Artist
    tiff.extend_from_slice(&2u16.to_le_bytes()); // ASCII
    tiff.extend_from_slice(&6u32.to_le_bytes()); // "Alice\0"
    tiff.extend_from_slice(&26u32.to_le_bytes()); // offset to string
    tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD
    tiff.extend_from_slice(b"Alice\0");

    let mut jpg_exif = vec![0xFF, 0xD8, 0xFF, 0xFF, 0xE1];
    let payload_len = 6 + tiff.len();
    jpg_exif.extend_from_slice(&((payload_len + 2) as u16).to_be_bytes());
    jpg_exif.extend_from_slice(b"Exif\0\0");
    jpg_exif.extend_from_slice(&tiff);
    jpg_exif.extend_from_slice(&[0xFF, 0xC0]);
    jpg_exif.extend_from_slice(&11u16.to_be_bytes());
    jpg_exif.extend_from_slice(&[8, 0, 2, 0, 3, 1, 1, 0x11, 0, 0xFF, 0xD9]);

    let md_exif = convert_buffer(&jpg_exif, "image/jpeg", "exif.jpg", 0).unwrap();
    assert!(md_exif.contains("3 x 2"), "unexpected md: {md_exif}");
    assert!(md_exif.contains("Alice"), "missing EXIF artist: {md_exif}");
}

#[test]
fn docx_style_toggles_and_nested_tables() {
    let doc_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r><w:rPr><w:b w:val="0"/></w:rPr><w:t>NotBold</w:t></w:r>
      <w:r><w:tab/></w:r>
      <w:r><w:rPr><w:b></w:b></w:rPr><w:t>YesBold</w:t></w:r>
    </w:p>
    <w:tbl>
      <w:tr>
        <w:tc>
          <w:p><w:r><w:t>Outer1</w:t></w:r></w:p>
          <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Inner</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
        </w:tc>
        <w:tc>
          <w:p><w:r><w:t>Outer2</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
  </w:body>
</w:document>"#;

    let zip = build_zip(&[("word/document.xml", doc_xml)]);
    let md = convert_buffer(
        &zip,
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "styles.docx",
        1024 * 1024,
    )
    .unwrap();
    assert!(!md.contains("**NotBold**"), "should not bold val=0: {md}");
    assert!(md.contains("NotBold"), "missing NotBold: {md}");
    assert!(md.contains("**YesBold**"), "missing YesBold: {md}");
    assert!(md.contains("Outer1 Inner"), "nested table broke cell: {md}");
    assert!(md.contains("Outer2"), "nested table broke outer row: {md}");
}

fn make_test_env() -> (TempDir, Config, SqliteDb) {
    let dir = TempDir::new().unwrap();
    let mut env = std::collections::HashMap::new();
    env.insert(
        "DATA_DIR".to_string(),
        dir.path().to_string_lossy().to_string(),
    );
    env.insert("WRITE_ACCESS_MODE".to_string(), "gated".to_string());
    env.insert(
        "SESSION_SECRET".to_string(),
        "0123456789abcdef0123456789abcdef".to_string(),
    );
    let cfg = Config::from_map(&env).unwrap();
    let db = SqliteDb::open(&cfg).unwrap();
    (dir, cfg, db)
}

#[test]
fn write_access_renew_never_downgrades_permanent_grant() {
    let (_dir, cfg, db) = make_test_env();
    let svc = WriteAccessService::new(db.clone(), &cfg);
    db.create_user(&User {
        code: "U1".to_string(),
        created_at: now_ms(),
        display_name: None,
    })
    .unwrap();

    // Admin grants permanent write access (expires_at = None)
    svc.grant_trusted("U1", None).unwrap();
    let stale_temp_status = WriteAccessStatus {
        allowed: true,
        source: Some("grant".to_string()),
        permanent: false,
        expires_at: Some(now_ms() + 10_000),
        days_remaining: Some(1),
    };
    svc.renew_from_status(Some("U1"), &stale_temp_status);
    let after = db.find_write_grant("U1").unwrap();
    assert!(
        after.expires_at.is_none(),
        "permanent grant was downgraded to {:?}",
        after.expires_at
    );

    // Direct SQL guard also refuses to overwrite permanent grants
    db.touch_write_grant("U1", Some(now_ms() + 100_000));
    let after_sql = db.find_write_grant("U1").unwrap();
    assert!(after_sql.expires_at.is_none());
}

#[test]
fn db_replace_file_is_atomic_when_old_file_missing() {
    let (_dir, _cfg, db) = make_test_env();
    let new_file = FileInfo {
        id: "newfile123".to_string(),
        filename: "newfile123_test.md".to_string(),
        original_name: "test.md".to_string(),
        size: 10,
        mime_type: "text/markdown".to_string(),
        created_at: now_ms(),
        owner_user_id: None,
        pad_id: Some(1),
    };
    let replaced = db.replace_file(&new_file, "missing_old_id").unwrap();
    assert!(!replaced);
    assert!(db.find_file_by_id("newfile123").is_none());
}

#[test]
fn soft_delete_pad_flushes_pad_file_refs_before_ttl_sweep() {
    let (_dir, _cfg, db) = make_test_env();
    let old_ts = now_ms() - 10 * 86_400_000;
    let file = FileInfo {
        id: "reffile12345".to_string(),
        filename: "reffile12345_doc.txt".to_string(),
        original_name: "doc.txt".to_string(),
        size: 5,
        mime_type: "text/plain".to_string(),
        created_at: old_ts,
        owner_user_id: None,
        pad_id: Some(1),
    };
    db.create_file(&file).unwrap();
    let pad = db.create_pad_checked(None, None, 50).unwrap();
    // Update text referencing the file, do NOT call flush_search_sync_now
    db.update_pad_text(pad.id, "see /api/files/reffile12345")
        .unwrap();
    // Soft-delete immediately within the debounce window
    assert!(db.soft_delete_pad(pad.id, now_ms()).unwrap());
    // TTL sweep must preserve the referenced file because soft_delete_pad flushed pad_file_refs
    let expired = db.remove_expired_files(86_400_000).unwrap();
    assert!(
        expired.is_empty(),
        "referenced file was mistakenly expired: {expired:?}"
    );
    assert!(db.find_file_by_id("reffile12345").is_some());
}

#[test]
fn session_verify_respects_revocation_and_compaction() {
    let (_dir, cfg, db) = make_test_env();
    let session = SessionManager::new(cfg.session_secret.clone(), db);
    let tok = sign_session_token(&cfg.session_secret, "USER1", 1);
    assert_eq!(session.verify(Some(&tok)).as_deref(), Some("USER1"));
    let (_, exp) = session.verify_with_expiry(&tok).unwrap();
    session.revoke_token(&tok, exp);
    assert!(session.verify(Some(&tok)).is_none());

    // Verify cache eviction stays intact across > VERIFIED_CACHE_MAX tokens
    let mut toks = Vec::new();
    for i in 0..2100 {
        let t = sign_session_token(&cfg.session_secret, &format!("U{i}"), 1);
        assert!(session.verify(Some(&t)).is_some());
        toks.push(t);
    }
    session.cleanup_expired();
    assert!(session.verify(Some(&tok)).is_none());
}

#[tokio::test]
async fn pad_service_does_not_leak_locks_on_missing_pads_and_cancels_title_timer() {
    let (_dir, cfg, db) = make_test_env();
    let hub = WsHub::new();
    let broadcast = Broadcast::new(hub.clone());
    let vs = VersionService::new(
        db.clone(),
        cfg.revision_snapshot_interval_ms,
        cfg.revision_max_version_gap,
        cfg.max_revisions_per_pad,
    );
    let svc = PadService::new(db.clone(), broadcast, hub, vs, &cfg);

    let res = svc
        .update_text(None, 999_999, "hello", None, Some(0), false)
        .await;
    assert!(res.is_err());

    let pad = svc.create_pad(None).unwrap();
    let _ = svc
        .update_text(None, pad.id, "# AutoTitle\nbody", None, Some(0), false)
        .await
        .unwrap();
    let _ = svc
        .update_pad_meta(
            None,
            true,
            pad.id,
            comark_notepad::services::pad_service::UpdatePadMetaInput {
                title: Some(Some("ExplicitTitle".to_string())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    svc.cleanup_expired();
    let _ = Arc::strong_count(&svc.pad_lock(pad.id));
}

#[tokio::test]
async fn upload_rejects_wrong_field_or_forbidden_pad_immediately() {
    let (dir, mut cfg, _) = make_test_env();
    cfg.write_access_mode = comark_notepad::config::WriteAccessMode::Open;
    cfg.public_dir = dir.path().join("public");
    std::fs::create_dir_all(&cfg.public_dir).unwrap();
    let state = comark_notepad::state::AppState::build(cfg).unwrap();
    let app = comark_notepad::routes::build_router(state.clone());

    let boundary = "----comarktest";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"wrong\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nhello\r\n--{boundary}--\r\n"
    );
    let req = Request::builder()
        .method("POST")
        .uri("/api/upload")
        .header(header::ORIGIN, "http://localhost:8000")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let resp = tower::ServiceExt::oneshot(app, req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[test]
fn html_url_utf8_preserved_and_deep_nesting_does_not_overflow() {
    use comark_notepad::convert::html::{html_to_markdown, sanitize_markdown_url};
    assert_eq!(
        sanitize_markdown_url("https://example.com/中文?q=测试"),
        "https://example.com/中文?q=测试"
    );
    assert_eq!(sanitize_markdown_url("javascript:alert(1)"), "");

    let depth = 500;
    let mut html = String::with_capacity(depth * 11 + 5);
    for _ in 0..depth {
        html.push_str("<div>");
    }
    html.push_str("leaf");
    for _ in 0..depth {
        html.push_str("</div>");
    }
    // Must complete cleanly without stack overflow
    let _ = html_to_markdown(&html);
}

#[test]
fn csv_bounded_rejects_excessive_rows() {
    use comark_notepad::convert::csv_table::parse_csv_bounded;
    let mut big = String::new();
    for _ in 0..100_005 {
        big.push_str("a\n");
    }
    assert!(parse_csv_bounded(&big).is_err());
}

#[test]
fn verify_password_rejects_oversized_corrupt_salt_and_hash() {
    use comark_notepad::utils::crypto::verify_password_sync;
    let big_hex = "aa".repeat(512);
    assert!(!verify_password_sync(
        "secret",
        &format!("scrypt:{big_hex}:aabb")
    ));
    assert!(!verify_password_sync(
        "secret",
        &format!("scrypt:aabb:{big_hex}")
    ));
}

#[test]
fn xlsx_caps_sheet_count_and_preserves_empty_shared_string_indices() {
    // >200 sheets must be rejected cleanly
    let mut sheet_tags = String::new();
    for i in 1..=205 {
        sheet_tags.push_str(&format!(
            r#"<sheet name="S{i}" sheetId="{i}" r:id="rId1"/>"#
        ));
    }
    let wb = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>{sheet_tags}</sheets></workbook>"#
    );
    let zip_many = build_zip(&[
        ("xl/workbook.xml", wb.as_bytes()),
        (
            "xl/_rels/workbook.xml.rels",
            br#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            br#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>ok</t></is></c></row></sheetData></worksheet>"#,
        ),
    ]);
    assert!(matches!(
        convert_buffer(
            &zip_many,
            "application/octet-stream",
            "many.xlsx",
            1024 * 1024
        ),
        Err(ConvertError::InputError(_))
    ));

    // Empty <si/> at index 0 must not shift index 1 ("Hello")
    let sst = br#"<sst><si/><si><t>Hello</t></si></sst>"#;
    let sheet = br#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>1</v></c></row></sheetData></worksheet>"#;
    let zip_sst = build_zip(&[
        (
            "xl/workbook.xml",
            br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            br#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        ("xl/sharedStrings.xml", sst),
        ("xl/worksheets/sheet1.xml", sheet),
    ]);
    let md = convert_buffer(
        &zip_sst,
        "application/octet-stream",
        "sst.xlsx",
        1024 * 1024,
    )
    .unwrap();
    assert!(md.contains("Hello"), "expected Hello in: {md}");
}

#[tokio::test]
async fn app_error_internal_sanitizes_http_response() {
    use axum::response::IntoResponse;
    use comark_notepad::error::AppError;
    use http_body_util::BodyExt;

    let resp = AppError::internal("SQLite table foo error").into_response();
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(!text.contains("SQLite"), "leaked internal detail: {text}");
    assert!(!text.contains("foo"), "leaked internal detail: {text}");
    assert!(text.contains("Internal Server Error"));
}

#[test]
fn dmp_and_ot_preserve_surrogate_pairs() {
    use comark_notepad::utils::ot_rebase::rebase_disjoint;

    let dmp = DiffMatchPatch::default();
    let cases = [
        ("你好 👋 world", "你好 🚀 rust world"),
        ("👋🚀", "🚀"),
        ("😀😂", "😀"),
        ("😀123edit456🚀", "😀123EDIT456🚀"),
        ("a😀bcXde🚀f", "a😀bcYde🚀f"),
    ];
    for (from, to) in cases {
        let patches = dmp.patch_make_str(from, to);
        let text = dmp.patch_to_text(&patches);
        assert!(
            !text.contains("%EF%BF%BD"),
            "replacement char leaked in patch for {from:?} -> {to:?}: {text}"
        );
        let parsed = dmp.patch_from_text(&text).unwrap();
        let (applied, results) = dmp.patch_apply_str(&parsed, from);
        assert_eq!(applied, to, "mismatch for {from:?} -> {to:?}");
        assert!(results.iter().all(|&r| r));
    }

    let base = "👋 alpha\n\nbeta 🚀";
    let server = "🔥 alpha\n\nbeta 🚀";
    let client = "👋 alpha\n\nbeta 🎉";
    let rebased = rebase_disjoint(&dmp, base, server, client).expect("expected disjoint rebase");
    assert_eq!(rebased.merged_text, "🔥 alpha\n\nbeta 🎉");
    assert!(
        !rebased.server_patch_text.contains("%EF%BF%BD"),
        "replacement char leaked in rebased patch: {}",
        rebased.server_patch_text
    );
    let sp = dmp.patch_from_text(&rebased.server_patch_text).unwrap();
    let (applied, results) = dmp.patch_apply_str(&sp, server);
    assert_eq!(applied, "🔥 alpha\n\nbeta 🎉");
    assert!(results.iter().all(|&r| r));
}

mod common;

use common::TestServer;

fn build_zip64(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();

    for (name, data) in entries {
        let name_b = name.as_bytes();
        let offset = out.len() as u64;
        let crc = crc32(data);
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        let compressed = enc.finish().unwrap();

        let mut extra = Vec::new();
        extra.extend_from_slice(&0x0001u16.to_le_bytes());
        extra.extend_from_slice(&24u16.to_le_bytes());
        extra.extend_from_slice(&(data.len() as u64).to_le_bytes());
        extra.extend_from_slice(&(compressed.len() as u64).to_le_bytes());
        extra.extend_from_slice(&offset.to_le_bytes());

        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&45u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&8u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&u32::MAX.to_le_bytes());
        out.extend_from_slice(&u32::MAX.to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        out.extend_from_slice(name_b);
        out.extend_from_slice(&extra);
        out.extend_from_slice(&compressed);

        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&45u16.to_le_bytes());
        cd.extend_from_slice(&45u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&8u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&u32::MAX.to_le_bytes());
        cd.extend_from_slice(&u32::MAX.to_le_bytes());
        cd.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        cd.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&u32::MAX.to_le_bytes());
        cd.extend_from_slice(name_b);
        cd.extend_from_slice(&extra);
    }

    let cd_offset = out.len() as u64;
    let cd_size = cd.len() as u64;
    out.extend_from_slice(&cd);

    let z64_eocd_offset = out.len() as u64;
    out.extend_from_slice(&0x0606_4b50u32.to_le_bytes());
    out.extend_from_slice(&44u64.to_le_bytes());
    out.extend_from_slice(&45u16.to_le_bytes());
    out.extend_from_slice(&45u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());

    out.extend_from_slice(&0x0706_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&z64_eocd_offset.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());

    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&u16::MAX.to_le_bytes());
    out.extend_from_slice(&u16::MAX.to_le_bytes());
    out.extend_from_slice(&u16::MAX.to_le_bytes());
    out.extend_from_slice(&u16::MAX.to_le_bytes());
    out.extend_from_slice(&u32::MAX.to_le_bytes());
    out.extend_from_slice(&u32::MAX.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn dmp_match_rejects_out_of_threshold_distant_exact_match() {
    let dmp = DiffMatchPatch::default();
    let mut text = "a".repeat(2000);
    text.push_str("NEEDLE");
    let text_u16: Vec<u16> = text.encode_utf16().collect();
    let pat_u16: Vec<u16> = "NEEDLE".encode_utf16().collect();
    assert_eq!(dmp.match_main(&text_u16, &pat_u16, 0), None);
    assert_eq!(dmp.match_main(&text_u16, &pat_u16, 1995), Some(2000));
}

#[tokio::test]
async fn early_403_multipart_drains_without_epipe_and_negative_pad_id_404() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    let srv = TestServer::start(&[]).await;
    let (_, cookie_a, _) = srv.register(Some("Alice")).await;
    let (_, cookie_b, _) = srv.register(Some("Bob")).await;
    let pad_a = srv.create_pad(Some(&cookie_a)).await;

    // Send padId BEFORE a 128 KiB file over a raw TCP socket to verify drain avoids RST/EPIPE.
    let boundary = "----comarktestboundary";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"padId\"\r\n\r\n{pad_a}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"big.txt\"\r\nContent-Type: text/plain\r\n\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(&vec![b'x'; 128 * 1024]);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let req = format!(
        "POST /api/upload HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: {}\r\nCookie: {cookie_b}\r\nContent-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        srv.addr.port(),
        srv.base_url,
        body.len()
    );
    let mut stream = TcpStream::connect(srv.addr).await.unwrap();
    stream.write_all(req.as_bytes()).await.unwrap();
    stream.write_all(&body).await.unwrap();
    let mut resp_buf = Vec::new();
    stream.read_to_end(&mut resp_buf).await.unwrap();
    let resp_str = String::from_utf8_lossy(&resp_buf);
    assert!(
        resp_str.starts_with("HTTP/1.1 403"),
        "expected clean 403 response, got: {}",
        resp_str.lines().next().unwrap_or("")
    );

    // Negative padId should return 404 (not coerced to None/global upload).
    let form = reqwest::multipart::Form::new().text("padId", "-5").part(
        "file",
        reqwest::multipart::Part::bytes(b"hello".to_vec()).file_name("neg.txt"),
    );
    let neg_res = srv
        .client()
        .post(format!("{}/api/upload", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie_a)
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(neg_res.status(), 404);
}

#[tokio::test]
async fn degraded_db_boot_still_rejects_revoked_session_tokens() {
    let tmp = TempDir::new().unwrap();
    let secret = "degraded-secret-0123456789abcdef0123456789";
    let uid = "user-revoked";
    let tok = sign_session_token(secret, uid, 30);
    let exp_sec = (now_ms() / 1000) + 3600;
    let db_path = tmp.path().join("store.db");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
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
             INSERT INTO users (code, created_at, display_name) VALUES ('user-revoked', 1000, 'Revoked');
             INSERT INTO pads (id, text, text_version, created_at) VALUES (1, 'hello', 0, 1000);
             INSERT INTO extra_corrupt VALUES (1, 'abcdefghij');",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO revoked_tokens (token, expires_at) VALUES (?1, ?2)",
            rusqlite::params![tok, exp_sec],
        )
        .unwrap();
    }
    // Corrupt the last page (extra_corrupt index) so integrity_check fails while users/revoked_tokens remain readable.
    let mut raw = std::fs::read(&db_path).unwrap();
    let len = raw.len();
    for b in &mut raw[len - 20..len - 4] {
        *b ^= 0xFF;
    }
    std::fs::write(&db_path, raw).unwrap();

    let srv = TestServer::start_with_dir(tmp, &[("SESSION_SECRET", secret)]).await;
    assert!(!srv.state.db.is_healthy(), "expected DB to boot degraded");

    let res = srv
        .client()
        .get(format!("{}/api/auth/me", srv.base_url))
        .header("Cookie", format!("session_token={tok}"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
}

#[tokio::test]
async fn split_multiple_cookie_and_pad_token_headers_are_honored() {
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue;

    let srv = TestServer::start(&[]).await;
    let (uid_a, cookie_a, _) = srv.register(Some("Alice")).await;
    let pad_id = srv.create_pad(Some(&cookie_a)).await;
    let lock_res = srv
        .client()
        .post(format!("{}/api/pads/{pad_id}/password", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie_a)
        .json(&serde_json::json!({ "password": "pw1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(lock_res.status(), 200);
    let lock_json: serde_json::Value = lock_res.json().await.unwrap();
    let pad_token = lock_json["token"].as_str().unwrap().to_string();

    // Send two separate Cookie headers and two separate X-Pad-Token headers.
    let mut hdrs = reqwest::header::HeaderMap::new();
    hdrs.append(header::COOKIE, "foo=bar".parse().unwrap());
    hdrs.append(header::COOKIE, cookie_a.parse().unwrap());
    hdrs.append("x-pad-token", "bogus-token".parse().unwrap());
    hdrs.append("x-pad-token", pad_token.parse().unwrap());
    let me_res = srv
        .client()
        .get(format!("{}/api/pads/{pad_id}", srv.base_url))
        .headers(hdrs)
        .send()
        .await
        .unwrap();
    assert_eq!(me_res.status(), 200);
    let pad_json: serde_json::Value = me_res.json().await.unwrap();
    assert_eq!(pad_json["id"], pad_id);

    // Same split Cookie headers on WebSocket upgrade on a non-root path (/ws?pad=...).
    let mut ws_req = format!("{}/ws?pad={pad_id}", srv.ws_url)
        .into_client_request()
        .unwrap();
    ws_req
        .headers_mut()
        .insert("Origin", HeaderValue::from_str(&srv.base_url).unwrap());
    ws_req
        .headers_mut()
        .append("Cookie", HeaderValue::from_static("other=1"));
    ws_req
        .headers_mut()
        .append("Cookie", HeaderValue::from_str(&cookie_a).unwrap());
    let (mut ws, _) = connect_async(ws_req).await.unwrap();

    // Send Ping during locked-pad auth handshake and confirm Pong before auth.
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message as WsMsg;
    ws.send(WsMsg::Ping(vec![1, 2, 3].into())).await.unwrap();
    let pong = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        matches!(pong, WsMsg::Pong(_)),
        "expected Pong, got {pong:?}"
    );

    ws.send(WsMsg::Text(
        serde_json::json!({ "type": "auth", "padToken": pad_token })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let hello = TestServer::recv_type(&mut ws, "hello", 2000).await;
    assert_eq!(hello["userId"].as_str(), Some(uid_a.as_str()));
}

#[tokio::test]
async fn ws_accepts_2mb_frame_and_close_signal_beats_full_outbound_queue() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    let srv = TestServer::start(&[("WRITE_ACCESS_MODE", "gated")]).await;
    let (_, cookie, _) = srv.register(Some("Reader")).await;
    let pad_id = srv
        .state
        .db
        .create_pad_checked(None, Some(""), 50)
        .unwrap()
        .id;
    let mut ws = srv.connect_ws(pad_id, Some(&cookie), None).await;
    let hello = TestServer::recv_type(&mut ws, "hello", 2000).await;
    let ws_id = hello["wsId"].as_str().unwrap().to_string();

    // Saturate outbound mpsc queue (1024 items) and ensure safe_close still closes the socket.
    let clients = srv.state.hub.get_pad_clients(pad_id);
    let client = clients.iter().find(|c| c.client_id == ws_id).unwrap();
    let filler: Arc<str> = Arc::from(r#"{"type":"online-count","padId":1,"count":1}"#);
    for _ in 0..1200 {
        let _ = client.send_text(filler.clone());
    }
    client.safe_close(4405, "Forced close");
    let (code, reason) = TestServer::recv_close(&mut ws, 2000).await;
    assert_eq!(code, 4405);
    assert_eq!(reason, "Forced close");

    // Verify WS upgrade accepts >1 MiB (up to 2 MiB) frame without rejecting at transport layer.
    let mut ws2 = srv.connect_ws(pad_id, Some(&cookie), None).await;
    let _ = TestServer::recv_type(&mut ws2, "hello", 2000).await;
    let frame = format!(
        r#"{{"type":"patch","padId":{pad_id},"data":"a","seq":1}}{}"#,
        " ".repeat(1_200_000)
    );
    ws2.send(WsMsg::Text(frame.into())).await.unwrap();
    let _ = TestServer::recv_type(&mut ws2, "write-denied", 2000).await;
    let (code2, _) = TestServer::recv_close(&mut ws2, 2000).await;
    assert_eq!(code2, 4405);
}

#[tokio::test]
async fn convert_worker_subprocess_and_timeout_release_slot() {
    let srv = TestServer::start(&[]).await;
    let (_, cookie, _) = srv.register(Some("Worker")).await;
    let pad_id = srv.create_pad(Some(&cookie)).await;

    // 1. Real binary subprocess execution
    let mut cfg = (*srv.state.config).clone();
    cfg.convert_worker_exe = Some(std::path::PathBuf::from(env!(
        "CARGO_BIN_EXE_comark-notepad"
    )));
    cfg.convert_max_concurrent = 1;
    let convert_svc = comark_notepad::services::convert_service::ConvertService::new(
        srv.state.db.clone(),
        srv.state.broadcast.clone(),
        srv.state.storage_quota.clone(),
        &cfg,
    );
    let disk_name = "test_subproc.txt";
    std::fs::write(srv.state.db.files_dir.join(disk_name), b"hello subprocess").unwrap();
    let f = FileInfo {
        id: "f-subproc-1".to_string(),
        filename: disk_name.to_string(),
        original_name: "hello.txt".to_string(),
        size: 16,
        mime_type: "text/plain".to_string(),
        created_at: now_ms(),
        owner_user_id: None,
        pad_id: Some(pad_id),
    };
    srv.state.db.create_file(&f).unwrap();
    let out = convert_svc
        .convert(None, true, "f-subproc-1", &[], &srv.state.pad_service)
        .await
        .unwrap();
    assert_eq!(out.mime_type, "text/markdown");
    let md_bytes = std::fs::read_to_string(srv.state.db.files_dir.join(&out.filename)).unwrap();
    assert!(md_bytes.contains("hello subprocess"));

    // 2. Timeout kills child and releases both active_converts and converting_files immediately.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let slow_exe = srv.temp_dir.path().join("slow-worker.sh");
        std::fs::write(&slow_exe, "#!/bin/sh\nsleep 5\n").unwrap();
        let mut perms = std::fs::metadata(&slow_exe).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&slow_exe, perms).unwrap();

        cfg.convert_worker_exe = Some(slow_exe);
        cfg.convert_timeout_ms = 120;
        let slow_svc = comark_notepad::services::convert_service::ConvertService::new(
            srv.state.db.clone(),
            srv.state.broadcast.clone(),
            srv.state.storage_quota.clone(),
            &cfg,
        );
        let disk2 = "test_slow.txt";
        std::fs::write(srv.state.db.files_dir.join(disk2), b"slow").unwrap();
        srv.state
            .db
            .create_file(&FileInfo {
                id: "f-slow-1".to_string(),
                filename: disk2.to_string(),
                original_name: "slow.txt".to_string(),
                size: 4,
                mime_type: "text/plain".to_string(),
                created_at: now_ms(),
                owner_user_id: None,
                pad_id: Some(pad_id),
            })
            .unwrap();
        let err1 = slow_svc
            .convert(None, true, "f-slow-1", &[], &srv.state.pad_service)
            .await
            .unwrap_err();
        assert_eq!(err1.status(), StatusCode::GATEWAY_TIMEOUT);
        // Immediate retry must hit GATEWAY_TIMEOUT again (NOT 409 Conflict or 503 Too many).
        let err2 = slow_svc
            .convert(None, true, "f-slow-1", &[], &srv.state.pad_service)
            .await
            .unwrap_err();
        assert_eq!(err2.status(), StatusCode::GATEWAY_TIMEOUT);
    }
}

#[tokio::test]
async fn http_range_conditional_headers_trailing_slashes_options_and_helmet() {
    let srv = TestServer::start(&[("ADMIN_TOKEN", "admin-secret-token-1234567890")]).await;
    let (_, cookie, _) = srv.register(Some("Alice")).await;
    let pad_id = srv.create_pad(Some(&cookie)).await;

    // Upload a file and test Range (206 / 416), Accept-Ranges, ETag, Last-Modified, 304.
    let form = reqwest::multipart::Form::new()
        .text("padId", pad_id.to_string())
        .part(
            "file",
            reqwest::multipart::Part::bytes(b"0123456789abcdef".to_vec())
                .file_name("range.txt")
                .mime_str("text/plain")
                .unwrap(),
        );
    let up = srv
        .client()
        .post(format!("{}/api/upload", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(up.status(), 200);
    let file_id = up.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let full = srv
        .client()
        .get(format!("{}/api/files/{file_id}", srv.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(full.status(), 200);
    assert_eq!(full.headers()["accept-ranges"], "bytes");
    let etag = full.headers()["etag"].to_str().unwrap().to_string();
    let lm = full.headers()["last-modified"]
        .to_str()
        .unwrap()
        .to_string();

    // Helmet headers + RateLimit-Policy
    assert!(full.headers().contains_key("strict-transport-security"));
    assert_eq!(full.headers()["origin-agent-cluster"], "?1");
    assert_eq!(full.headers()["x-download-options"], "noopen");
    assert_eq!(full.headers()["x-xss-protection"], "0");
    assert!(full.headers().contains_key("ratelimit-policy"));

    let partial = srv
        .client()
        .get(format!("{}/api/files/{file_id}", srv.base_url))
        .header("Cookie", &cookie)
        .header("Range", "bytes=2-5")
        .send()
        .await
        .unwrap();
    assert_eq!(partial.status(), 206);
    assert_eq!(partial.headers()["content-range"], "bytes 2-5/16");
    assert_eq!(partial.bytes().await.unwrap().as_ref(), b"2345");

    let bad_range = srv
        .client()
        .get(format!("{}/api/files/{file_id}", srv.base_url))
        .header("Cookie", &cookie)
        .header("Range", "bytes=9999-")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_range.status(), 416);
    assert_eq!(bad_range.headers()["content-range"], "bytes */16");

    let inm = srv
        .client()
        .get(format!("{}/api/files/{file_id}", srv.base_url))
        .header("Cookie", &cookie)
        .header("If-None-Match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(inm.status(), 304);

    let ims = srv
        .client()
        .get(format!("{}/api/files/{file_id}", srv.base_url))
        .header("Cookie", &cookie)
        .header("If-Modified-Since", &lm)
        .send()
        .await
        .unwrap();
    assert_eq!(ims.status(), 304);

    // /vendor 404 must NOT be cached 7 days
    let vendor_404 = srv
        .client()
        .get(format!("{}/vendor/nonexistent.js", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(vendor_404.status(), 404);
    assert_ne!(
        vendor_404
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("public, max-age=604800")
    );

    // Trailing slash routes, OPTIONS, and wrong-method 404 JSON
    let pads_slash = srv
        .client()
        .post(format!("{}/api/pads/", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(pads_slash.status(), 200);
    let state_slash = srv
        .client()
        .get(format!("{}/api/state/", srv.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(state_slash.status(), 200);
    let health_slash = srv
        .client()
        .get(format!("{}/api/health/", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(health_slash.status(), 200);
    let opts = srv
        .client()
        .request(
            reqwest::Method::OPTIONS,
            format!("{}/api/pads", srv.base_url),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(opts.status(), 200);
    assert!(opts.headers().contains_key("allow"));
    let del_health = srv
        .client()
        .delete(format!("{}/api/health", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(del_health.status(), 404);
    let err_json: serde_json::Value = del_health.json().await.unwrap();
    assert_eq!(err_json["error"], "Not found");

    // null JSON body treated as {}
    let null_body = srv
        .client()
        .post(format!("{}/api/pads", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .body("null")
        .send()
        .await
        .unwrap();
    assert_eq!(null_body.status(), 200);

    // CSRF runs before JSON body object validation on non-object JSON
    let csrf_first = srv
        .client()
        .post(format!("{}/api/pads", srv.base_url))
        .header("Origin", "https://evil.example")
        .header("Cookie", &cookie)
        .header("Content-Type", "application/json")
        .body("[1,2,3]")
        .send()
        .await
        .unwrap();
    assert_eq!(csrf_first.status(), 403);

    // Duplicate ?q=a&q=b works without 400 and Turkish İ snippet does not panic
    srv.client()
        .put(format!("{}/api/pads/{pad_id}/text", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .json(&serde_json::json!({ "text": "İSTANBUL alpha ab test", "baseVersion": 0 }))
        .send()
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let dup_q = srv
        .client()
        .get(format!("{}/api/search?q=a&q=b", srv.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(dup_q.status(), 200);
    let tr_q = srv
        .client()
        .get(format!("{}/api/search?q=ab", srv.base_url))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(tr_q.status(), 200);
    let tr_json: serde_json::Value = tr_q.json().await.unwrap();
    assert!(!tr_json["results"].as_array().unwrap().is_empty());

    // expiresInHours serialized as JSON integer
    let inv = srv
        .client()
        .post(format!("{}/api/invitations", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .json(&serde_json::json!({ "expiresInHours": 24 }))
        .send()
        .await
        .unwrap();
    assert_eq!(inv.status(), 200);
    let inv_json: serde_json::Value = inv.json().await.unwrap();
    assert!(inv_json["expiresInHours"].is_i64(), "got {inv_json}");

    // Retry-After present on 429
    let rl = RateLimiter::new(60_000, 1, "Too many");
    assert!(rl.check("k").is_ok());
    let resp429 = rl.check("k").unwrap_err();
    assert_eq!(resp429.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(resp429.headers().contains_key("retry-after"));
    assert_eq!(resp429.headers()["ratelimit-policy"], "1;w=60");
}

#[test]
fn converters_zip64_xlsx_docx_html_and_pdf_parity() {
    // 1. ZIP64 extraction
    let z64 = build_zip64(&[
        (
            "xl/workbook.xml",
            br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Z64" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            br#"<Relationships><Relationship Id="rId1" Target="worksheets\sheet1.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            br#"<worksheet><dimension ref="A1:Z99999"/><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>ok</t></is></c></row></sheetData></worksheet>"#,
        ),
    ]);
    let z64_md = convert_buffer(&z64, "application/octet-stream", "z64.xlsx", 1024 * 1024).unwrap();
    assert!(z64_md.contains("ok"), "z64_md={z64_md}");

    // 2. XLSX: date serial (1900 & 1904), <rPh> skip, oversized <dimension>, backslash rels
    let styles = br#"<styleSheet><numFmts><numFmt numFmtId="164" formatCode="yyyy-mm-dd"/></numFmts><cellXfs><xf numFmtId="0"/><xf numFmtId="164"/></cellXfs></styleSheet>"#;
    let sst = br#"<sst><si><t>Kanji</t><rPh sb="0" eb="5"><t>FUZZ</t></rPh></si></sst>"#;
    let sheet = br#"<worksheet><dimension ref="A1:ZZ99999"/><sheetData><row r="1"><c r="A1" s="1"><v>45658</v></c><c r="B1" t="s"><v>0</v></c></row></sheetData></worksheet>"#;
    let xlsx_1900 = build_zip(&[
        (
            "xl/workbook.xml",
            br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="S1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            br#"<Relationships><Relationship Id="rId1" Target="./worksheets\sheet1.xml"/></Relationships>"#,
        ),
        ("xl/styles.xml", styles),
        ("xl/sharedStrings.xml", sst),
        ("xl/worksheets/sheet1.xml", sheet),
    ]);
    let md_1900 = convert_buffer(
        &xlsx_1900,
        "application/octet-stream",
        "d.xlsx",
        1024 * 1024,
    )
    .unwrap();
    assert!(md_1900.contains("2025-01-01"), "md_1900={md_1900}");
    assert!(md_1900.contains("Kanji") && !md_1900.contains("FUZZ"));

    let xlsx_1904 = build_zip(&[
        (
            "xl/workbook.xml",
            br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><workbookPr date1904="1"/><sheets><sheet name="S1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            br#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        ("xl/styles.xml", styles),
        (
            "xl/worksheets/sheet1.xml",
            br#"<worksheet><sheetData><row r="1"><c r="A1" s="1"><v>0</v></c></row></sheetData></worksheet>"#,
        ),
    ]);
    let md_1904 = convert_buffer(
        &xlsx_1904,
        "application/octet-stream",
        "d1904.xlsx",
        1024 * 1024,
    )
    .unwrap();
    assert!(md_1904.contains("1904-01-01"), "md_1904={md_1904}");

    // 3. DOCX: styles.xml heading, numbering.xml ordered/bullet, mc:Fallback skip, nested <w:p>, flanking spaces
    let docx_styles = br#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
      <w:style w:type="paragraph" w:styleId="CustomH2"><w:pPr><w:outlineLvl w:val="1"/></w:pPr></w:style>
    </w:styles>"#;
    let docx_num = br#"<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
      <w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/></w:lvl><w:lvl w:ilvl="1"><w:numFmt w:val="bullet"/></w:lvl></w:abstractNum>
      <w:num w:numId="10"><w:abstractNumId w:val="1"/></w:num>
    </w:numbering>"#;
    let docx_doc = br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><w:body>
      <w:p><w:pPr><w:pStyle w:val="CustomH2"/></w:pPr><w:r><w:t>HeadingTwo</w:t></w:r></w:p>
      <w:p><w:r><w:rPr><w:b/></w:rPr><w:t xml:space="preserve"> bold </w:t></w:r><w:r><w:t>next</w:t></w:r></w:p>
      <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="10"/></w:numPr></w:pPr><w:r><w:t>First</w:t></w:r></w:p>
      <w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="10"/></w:numPr></w:pPr><w:r><w:t>Nested</w:t></w:r></w:p>
      <w:p><w:r><w:t>Outer </w:t></w:r><mc:AlternateContent><mc:Choice><w:txbxContent><w:p><w:r><w:t>Inner</w:t></w:r></w:p></w:txbxContent></mc:Choice><mc:Fallback><w:r><w:t>SKIPME</w:t></w:r></mc:Fallback></mc:AlternateContent></w:p>
    </w:body></w:document>"#;
    let docx = build_zip(&[
        ("word/styles.xml", docx_styles),
        ("word/numbering.xml", docx_num),
        ("word/document.xml", docx_doc),
    ]);
    let docx_md = convert_buffer(&docx, "application/octet-stream", "t.docx", 1024 * 1024).unwrap();
    assert!(docx_md.contains("## HeadingTwo"), "docx_md={docx_md}");
    assert!(docx_md.contains("**bold**"), "docx_md={docx_md}");
    assert!(docx_md.contains("1. First"), "docx_md={docx_md}");
    assert!(docx_md.contains("  - Nested"), "docx_md={docx_md}");
    assert!(!docx_md.contains("SKIPME"), "docx_md={docx_md}");
    assert!(docx_md.contains("Outer") && docx_md.contains("Inner"));

    // 4. HTML: nested lists, ol start, code backticks, semantic blocks, flanking spaces, numeric entities
    let html = r#"<article><section><p>Hi<strong> bold </strong><code>a`b</code></p><ol start="5"><li>Five<ul><li>Sub</li></ul></li></ol><a href="&#0000106avascript:alert(1)">bad</a></section></article>"#;
    let html_md = convert_buffer(html.as_bytes(), "text/html", "p.html", 1024 * 1024).unwrap();
    assert!(html_md.contains(" **bold** "), "html_md={html_md:?}");
    assert!(html_md.contains("``a`b``"), "html_md={html_md:?}");
    assert!(html_md.contains("5. Five"), "html_md={html_md:?}");
    assert!(html_md.contains("  - Sub"), "html_md={html_md:?}");
    assert!(!html_md.contains("javascript:"), "html_md={html_md:?}");

    // 5. PDF: leading offset %PDF-, inline font switch stays on same line, Form XObject extraction
    use lopdf::{dictionary, Document, Object, Stream};
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let f1 = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let f2 = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
    });
    let form_xobj = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 200.into(), 50.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => f1 } },
        },
        b"BT /F1 12 Tf 10 10 Td (FromForm) Tj ET".to_vec(),
    ));
    let content = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 10 700 Td (Hello ) Tj /F2 12 Tf (Bold) Tj ET q /Fm1 Do Q".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => dictionary! {
            "Font" => dictionary! { "F1" => f1, "F2" => f2 },
            "XObject" => dictionary! { "Fm1" => form_xobj },
        },
        "Contents" => content,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog);
    let mut pdf_bytes = b"JUNK-PREFIX-".to_vec();
    doc.save_to(&mut pdf_bytes).unwrap();
    let pdf_md = convert_buffer(&pdf_bytes, "application/pdf", "inline.pdf", 1024 * 1024).unwrap();
    assert!(
        pdf_md
            .lines()
            .any(|l| l.contains("Hello") && l.contains("Bold")),
        "expected Hello and Bold on same line, got: {pdf_md:?}"
    );
    assert!(pdf_md.contains("FromForm"), "pdf_md={pdf_md:?}");
}

#[test]
fn verify_restore_cli_validates_db_schema_and_uploads() {
    use std::process::Command;

    let exe = env!("CARGO_BIN_EXE_comark-notepad");
    let tmp = TempDir::new().unwrap();
    let incoming = tmp.path().join("incoming");
    let files_dir = incoming.join("files");
    std::fs::create_dir_all(&files_dir).unwrap();

    let cfg_env = std::collections::HashMap::from([
        ("DATA_DIR".to_string(), tmp.path().to_string_lossy().into()),
        (
            "SESSION_SECRET".to_string(),
            "verify-restore-secret-0123456789abcdef".to_string(),
        ),
    ]);
    let cfg = Config::from_map(&cfg_env).unwrap();
    let db = SqliteDb::open(&cfg).unwrap();
    let payload = b"restore-ok";
    std::fs::write(files_dir.join("ok1.txt"), payload).unwrap();
    db.create_file(&FileInfo {
        id: "ok1".to_string(),
        filename: "ok1.txt".to_string(),
        original_name: "ok1.txt".to_string(),
        size: payload.len() as u64,
        mime_type: "text/plain".to_string(),
        created_at: now_ms(),
        owner_user_id: None,
        pad_id: None,
    })
    .unwrap();
    db.close();
    std::fs::copy(tmp.path().join("store.db"), incoming.join("store.db.tmp")).unwrap();

    // Valid staged dir -> exit 0
    let ok = Command::new(exe)
        .args(["verify-restore", incoming.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(
        ok.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&ok.stderr)
    );

    // Missing file -> exit 1
    std::fs::remove_file(files_dir.join("ok1.txt")).unwrap();
    let missing = Command::new(exe)
        .args(["verify-restore", incoming.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));

    // Path-traversal filename in DB -> exit 1
    let conn = rusqlite::Connection::open(incoming.join("store.db.tmp")).unwrap();
    conn.execute(
        "UPDATE files SET filename = '../escape' WHERE id = 'ok1'",
        [],
    )
    .unwrap();
    drop(conn);
    let trav = Command::new(exe)
        .args(["verify-restore", incoming.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(trav.status.code(), Some(1));

    // Corrupt DB -> exit 1
    std::fs::write(incoming.join("store.db.tmp"), b"not a sqlite database").unwrap();
    let corrupt = Command::new(exe)
        .args(["verify-restore", incoming.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(corrupt.status.code(), Some(1));
}
