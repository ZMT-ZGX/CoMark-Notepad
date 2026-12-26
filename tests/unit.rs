use std::collections::HashMap;
use std::io::Write;
use std::net::SocketAddr;

use axum::http::HeaderMap;
use comark_notepad::backup::verify_snapshot;
use comark_notepad::config::{Config, INVALID_PUBLIC_ORIGIN_SENTINEL};
use comark_notepad::convert::{convert_buffer, detect_file_type, ConvertError};
use comark_notepad::middleware::security::{is_allowed_origin, is_private_ip};
use comark_notepad::utils::client_ip::{client_ip_key, resolve_client_ip};
use comark_notepad::utils::crypto::{
    constant_time_sha256_eq, hash_password_sync, sign_session_token, verify_password_sync,
    verify_session_token_with_expiry,
};
use comark_notepad::utils::dmp::DiffMatchPatch;
use comark_notepad::utils::ot_rebase::rebase_disjoint;
use comark_notepad::utils::pad_title::{
    derive_pad_title, normalize_folder, normalize_pad_title, normalize_tags,
};
use flate2::write::DeflateEncoder;
use flate2::Compression;
use rusqlite::Connection;
use tempfile::TempDir;

// ── Minimal ZIP builder for converter unit tests ────────────────────────────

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

        // Local file header
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&8u16.to_le_bytes()); // deflate
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_b);
        out.extend_from_slice(&compressed);

        // Central directory header
        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
        cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
        cd.extend_from_slice(&0u16.to_le_bytes()); // flags
        cd.extend_from_slice(&8u16.to_le_bytes()); // deflate
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // extra
        cd.extend_from_slice(&0u16.to_le_bytes()); // comment
        cd.extend_from_slice(&0u16.to_le_bytes()); // disk
        cd.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        cd.extend_from_slice(&0u32.to_le_bytes()); // external attr
        cd.extend_from_slice(&offset.to_le_bytes());
        cd.extend_from_slice(name_b);
    }

    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);

    // EOCD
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

fn minimal_xlsx() -> Vec<u8> {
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
        (
            "xl/_rels/workbook.xml.rels",
            br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            br#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>ColA</t></is></c><c r="B1" t="inlineStr"><is><t>ColB</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>ok</t></is></c><c r="B2"><v>42</v></c></row></sheetData></worksheet>"#,
        ),
    ])
}

fn minimal_pptx(include_notes: bool) -> Vec<u8> {
    let slide = br#"<?xml version="1.0" encoding="UTF-8"?><p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:p><a:r><a:t>Welcome Slide</a:t></a:r></a:p></p:txBody></p:sp><p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="3" name="Table 1"/><p:nvPr/></p:nvGraphicFramePr><p:graphic><p:graphicData><a:tbl><a:tr><a:tc><a:txBody><a:p><a:r><a:t>Name</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:p><a:r><a:t>Age</a:t></a:r></a:p></a:txBody></a:tc></a:tr><a:tr><a:tc><a:txBody><a:p><a:r><a:t>Alice</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:p><a:r><a:t>30</a:t></a:r></a:p></a:txBody></a:tc></a:tr></a:tbl></p:graphicData></p:graphic></p:graphicFrame><p:sp><p:nvSpPr><p:cNvPr id="4" name="Body 1"/><p:nvPr/></p:nvSpPr><p:spPr/><p:txBody><a:p><a:r><a:t>Some body text here</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#;
    let mut entries: Vec<(&str, &[u8])> = vec![
        (
            "ppt/presentation.xml",
            br#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:sldIdLst><p:sldId id="256" r:id="rId2"/></p:sldIdLst></p:presentation>"#,
        ),
        (
            "ppt/_rels/presentation.xml.rels",
            br#"<Relationships><Relationship Id="rId2" Target="slides/slide1.xml"/></Relationships>"#,
        ),
        ("ppt/slides/slide1.xml", slide),
    ];
    if include_notes {
        entries.push((
            "ppt/notesSlides/notesSlide1.xml",
            br#"<p:notes xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:nvPr/></p:nvSpPr><p:txBody><a:p><a:r><a:t>Speaker notes content</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:notes>"#,
        ));
    }
    build_zip(&entries)
}

// ── Crypto tests ────────────────────────────────────────────────────────────

#[test]
fn crypto_node_scrypt_compatibility_and_session_tokens() {
    let node_vector = "scrypt:00112233445566778899aabbccddeeff:bb5763cd0aa58f4f6bd470955578cce309c95417610e44a74e32c7734c001653caa4c075aa3648e1a7aa94eebf7e441d911daedbda4f5cf386adc0b6e6450506";
    assert!(verify_password_sync("p@ssw0rd🔒", node_vector));
    assert!(!verify_password_sync("wrong", node_vector));

    let hashed = hash_password_sync("中文密码🎉").unwrap().unwrap();
    assert!(verify_password_sync("中文密码🎉", &hashed));
    assert!(!verify_password_sync("中文密码", &hashed));
    assert!(hash_password_sync("").unwrap().is_none());

    let secret = "super-secret-key-for-hmac";
    let tok = sign_session_token(secret, "UserAb12", 7);
    let (uid, exp) = verify_session_token_with_expiry(secret, &tok).expect("valid token");
    assert_eq!(uid, "UserAb12");
    assert!(exp > 0);
    assert!(verify_session_token_with_expiry("other-secret", &tok).is_none());
    assert!(verify_session_token_with_expiry(secret, "bad.tok.中文签名").is_none());
    assert!(constant_time_sha256_eq("admin-tok", "admin-tok"));
    assert!(!constant_time_sha256_eq("admin-tok", "admin-toX"));
}

// ── Client IP & Security tests ──────────────────────────────────────────────

#[test]
fn client_ip_and_origin_security_checks() {
    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-for", "1.2.3.4, 10.0.0.5".parse().unwrap());
    let sock: SocketAddr = "127.0.0.1:12345".parse().unwrap();

    assert_eq!(resolve_client_ip(&headers, Some(sock), 0), "127.0.0.1");
    assert_eq!(resolve_client_ip(&headers, Some(sock), 1), "10.0.0.5");
    assert_eq!(resolve_client_ip(&headers, Some(sock), 2), "1.2.3.4");
    // Short header distrusts spoofed hops
    assert_eq!(resolve_client_ip(&headers, Some(sock), 3), "127.0.0.1");

    assert_eq!(client_ip_key("::ffff:192.168.1.9"), "192.168.1.9");
    assert_eq!(
        client_ip_key("2001:0db8:0001:00ab:1111:2222:3333:4444"),
        client_ip_key("2001:0db8:0001:00ff:9999:8888:7777:6666")
    );

    assert!(is_private_ip("localhost"));
    assert!(is_private_ip("127.0.0.1"));
    assert!(is_private_ip("10.1.2.3"));
    assert!(is_private_ip("172.16.0.1"));
    assert!(is_private_ip("192.168.1.20"));
    assert!(is_private_ip("[::1]"));
    assert!(is_private_ip("[fd00::1]"));
    assert!(is_private_ip("fe80::1"));
    assert!(!is_private_ip("8.8.8.8"));
    assert!(!is_private_ip("evil.example.com"));

    assert!(is_allowed_origin("http://localhost:8000", None));
    assert!(is_allowed_origin("http://[fd00::1]:8000", None));
    assert!(!is_allowed_origin("https://evil.example.com", None));
    assert!(!is_allowed_origin("null", None));
    assert!(is_allowed_origin(
        "https://notes.example.com",
        Some("https://notes.example.com")
    ));
    assert!(!is_allowed_origin(
        "http://localhost:8000",
        Some("https://notes.example.com")
    ));
    assert!(!is_allowed_origin(
        "https://notes.example.com",
        Some(INVALID_PUBLIC_ORIGIN_SENTINEL)
    ));
}

// ── Pad Title & Metadata tests ──────────────────────────────────────────────

#[test]
fn pad_title_and_metadata_normalization() {
    assert_eq!(
        derive_pad_title("# [项目计划](https://example.com) 2026").as_deref(),
        Some("项目计划 2026")
    );
    assert_eq!(derive_pad_title("   \n  \t  "), None);
    assert_eq!(
        normalize_pad_title("  Hello World  ").unwrap().as_deref(),
        Some("Hello World")
    );
    assert_eq!(normalize_pad_title("   ").unwrap(), None);
    assert_eq!(
        normalize_folder(Some("  工作/文档  ")).unwrap().as_deref(),
        Some("工作/文档")
    );
    assert_eq!(
        normalize_tags(&["#rust".into(), "Rust".into(), "  note  ".into(), "".into(),]).unwrap(),
        vec!["rust", "note"]
    );
}

// ── DMP & OT Rebase tests ───────────────────────────────────────────────────

#[test]
fn dmp_utf16_roundtrip_and_ot_rebase() {
    let dmp = DiffMatchPatch::default();
    let cases = [
        ("hello world", "hello rust world"),
        ("第一行\n第二行\n第三行", "第一行\n修改后的第二行\n第三行"),
        (
            "Lock 🔒 and party 🎉 here",
            "Lock 🔒, celebrate 🎉 & ship 🚀!",
        ),
    ];
    for (from, to) in cases {
        let patches = dmp.patch_make_str(from, to);
        let text = dmp.patch_to_text(&patches);
        let parsed = dmp.patch_from_text(&text).expect("parse generated patch");
        let (applied, results) = dmp.patch_apply_str(&parsed, from);
        assert!(results.iter().all(|&r| r));
        assert_eq!(applied, to);
    }

    assert!(dmp
        .patch_from_text("@@ -999,abc +1,2 @@\n garbage")
        .is_err());

    // Disjoint edits rebase cleanly
    let base = "Alpha line\n\nMiddle spacer line\n\nOmega line";
    let server = "ALPHA line\n\nMiddle spacer line\n\nOmega line";
    let client = "Alpha line\n\nMiddle spacer line\n\nOMEGA 🔒 line";
    let rebased = rebase_disjoint(&dmp, base, server, client).expect("should rebase");
    assert_eq!(
        rebased.merged_text,
        "ALPHA line\n\nMiddle spacer line\n\nOMEGA 🔒 line"
    );
    let sp = dmp.patch_from_text(&rebased.server_patch_text).unwrap();
    let (server_after, ok) = dmp.patch_apply_str(&sp, server);
    assert!(ok.iter().all(|&r| r));
    assert_eq!(server_after, rebased.merged_text);

    // Overlapping edits return None (must NACK)
    assert!(rebase_disjoint(&dmp, "abcdef", "aXdef", "aYdef").is_none());
}

// ── Converter tests (matching tests/convert.test.js) ────────────────────────

#[test]
fn convert_mime_sniff_and_csv_cases() {
    let jpeg_hdr = [
        0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xff, 0xd9,
    ];
    assert_eq!(detect_file_type(&jpeg_hdr, "fake.bin"), ".jpg");

    let pdf_err =
        convert_buffer(b"this is not a pdf at all", "application/pdf", "not.pdf", 0).unwrap_err();
    assert!(!pdf_err.to_string().is_empty());

    let mut bom_csv = vec![0xef, 0xbb, 0xbf];
    bom_csv.extend_from_slice(b"name,age\nAlice,30\n");
    let bom_md = convert_buffer(&bom_csv, "text/csv", "export.csv", 0).unwrap();
    assert!(!bom_md.contains('\u{feff}'));
    assert!(bom_md.starts_with("| name | age |"));
    assert!(bom_md.contains("| Alice | 30 |"));

    for input in ["\nname,age\nAlice,30\n", "name,age\nAlice,30\n\n\n"] {
        assert_eq!(
            convert_buffer(input.as_bytes(), "text/csv", "d.csv", 0).unwrap(),
            "| name | age |\n| --- | --- |\n| Alice | 30 |"
        );
    }

    let interior =
        convert_buffer(b"name,age\n\nAlice,30\n\nBob,40\n", "text/csv", "d.csv", 0).unwrap();
    assert_eq!(
        interior,
        "| name | age |\n| --- | --- |\n| Alice | 30 |\n|  |  |\n| Bob | 40 |"
    );

    let blank_err = convert_buffer(b"\n\n\n", "text/csv", "d.csv", 0).unwrap_err();
    assert!(blank_err.to_string().contains("empty result"));

    assert_eq!(
        convert_buffer(b"a,b\r1,2\r3,4", "text/csv", "cr.csv", 0).unwrap(),
        "| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |"
    );
    assert_eq!(
        convert_buffer(b"a,b\n1,2,3,4\n", "text/csv", "wide.csv", 0).unwrap(),
        "| a | b |  |  |\n| --- | --- | --- | --- |\n| 1 | 2 | 3 | 4 |"
    );
    assert_eq!(
        convert_buffer(b"col\n\"a\\|b\"\n\"a\\\\|b\"\n", "text/csv", "p.csv", 0).unwrap(),
        "| col |\n| --- |\n| a\\\\\\|b |\n| a\\\\\\\\\\|b |"
    );

    let exe_err =
        convert_buffer(b"binary data", "application/x-msdownload", "app.exe", 0).unwrap_err();
    assert!(matches!(exe_err, ConvertError::UnsupportedFileType));
}

#[test]
fn convert_html_security_and_features() {
    let stripped = convert_buffer(
        b"<p>safe paragraph</p><script>var evil = \"xss\"</script><style>body { background: red }</style><iframe src=\"evil.com\"></iframe><noscript>enable js</noscript><p>also safe</p>",
        "text/html",
        "page.html",
        0,
    )
    .unwrap();
    assert!(stripped.contains("safe paragraph"));
    assert!(stripped.contains("also safe"));
    for bad in ["evil", "var ", "background", "evil.com", "enable js"] {
        assert!(!stripped.contains(bad), "should strip {bad}");
    }

    let links = convert_buffer(
        b"<a href=\"javascript:alert(1)\">click</a><a href=\"data:text/html,<h1>xss</h1>\">d</a><a href=\"vbscript:msgbox(1)\">v</a><a href=\"https://example.com\">safe link</a>",
        "text/html",
        "links.html",
        0,
    )
    .unwrap();
    assert!(!links.contains("javascript:"));
    assert!(!links.contains("data:text"));
    assert!(!links.contains("vbscript:"));
    assert!(links.contains("https://example.com"));
    assert!(links.contains("safe link"));

    let todo = convert_buffer(
        b"<ul><li><input type=\"checkbox\" checked> Done</li><li><input type=\"checkbox\"> Todo</li></ul>",
        "text/html",
        "todo.html",
        0,
    )
    .unwrap();
    assert!(todo.contains("[x]"));
    assert!(todo.contains("[ ]"));

    let lazy = convert_buffer(
        b"<img src=\"data:image/gif;base64,R0lGOD==\" data-src=\"https://example.com/real.png\" alt=\"lazy\"><img src=\"data:image/gif;base64,R0lGOD==\" data-src=\"javascript:alert(1)\" alt=\"blocked\">",
        "text/html",
        "lazy.html",
        0,
    )
    .unwrap();
    assert!(lazy.contains("![lazy](https://example.com/real.png)"));
    assert!(!lazy.contains("javascript:"));

    let strike = convert_buffer(
        b"<p><strike>old</strike> and <span style=\"text-decoration: line-through\">gone</span></p>",
        "text/html",
        "strike.html",
        0,
    )
    .unwrap();
    assert!(strike.contains("~~old~~"));
    assert!(strike.contains("~~gone~~"));

    let fenced = convert_buffer(
        b"<pre><code>```js\nconsole.log(1)\n```</code></pre>",
        "text/html",
        "code.html",
        0,
    )
    .unwrap();
    assert!(fenced.contains("````"));
}

#[test]
fn convert_pptx_xlsx_docx_and_image_hardening() {
    let pptx = minimal_pptx(true);
    let md = convert_buffer(&pptx, "", "notes.pptx", 0).unwrap();
    assert!(md.contains("## Welcome Slide"));
    assert!(md.contains("| Name | Age |"));
    assert!(md.contains("| Alice | 30 |"));
    assert!(md.contains("Some body text here"));
    assert!(md.contains("Speaker notes content"));
    assert!(md.contains("**Notes:**"));

    let empty_meta_pptx = build_zip(&[
        (
            "ppt/slides/slide1.xml",
            br#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>   </a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:nvPr/></p:nvSpPr><p:txBody><a:p><a:r><a:t>Slide body</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#,
        ),
        (
            "ppt/notesSlides/notesSlide1.xml",
            br#"<p:notes xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:nvPr><p:ph type="sldImg"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>Slide 1</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:nvPr/></p:nvSpPr><p:txBody><a:p><a:r><a:t>1</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:notes>"#,
        ),
    ]);
    let meta_md = convert_buffer(&empty_meta_pptx, "", "empty-meta.pptx", 0).unwrap();
    assert!(meta_md.contains("<!-- Slide 1 -->"));
    assert!(!meta_md.contains("## "));
    assert!(!meta_md.contains("Notes:"));

    let no_slides = build_zip(&[("not-a-pptx.txt", b"hello")]);
    let no_slides_err = convert_buffer(&no_slides, "", "empty.pptx", 0).unwrap_err();
    assert!(no_slides_err.to_string().contains("No slide content found"));

    // XLSX polyglot: prepend unindexed 2GB fake LFH and shift CD offsets
    let clean_xlsx = minimal_xlsx();
    let fake_name = b"xl/worksheets/sheet_bomb.xml";
    let fake_data = b"<bad/>";
    let mut fake_lfh = Vec::new();
    fake_lfh.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    fake_lfh.extend_from_slice(&20u16.to_le_bytes());
    fake_lfh.extend_from_slice(&0u16.to_le_bytes());
    fake_lfh.extend_from_slice(&0u16.to_le_bytes());
    fake_lfh.extend_from_slice(&0u16.to_le_bytes());
    fake_lfh.extend_from_slice(&0u16.to_le_bytes());
    fake_lfh.extend_from_slice(&0u32.to_le_bytes());
    fake_lfh.extend_from_slice(&(fake_data.len() as u32).to_le_bytes());
    fake_lfh.extend_from_slice(&0x7fff_ffffu32.to_le_bytes());
    fake_lfh.extend_from_slice(&(fake_name.len() as u16).to_le_bytes());
    fake_lfh.extend_from_slice(&0u16.to_le_bytes());
    fake_lfh.extend_from_slice(fake_name);
    fake_lfh.extend_from_slice(fake_data);

    let shift = fake_lfh.len() as u32;
    let mut combined = fake_lfh;
    combined.extend_from_slice(&clean_xlsx);
    let eocd_off = combined
        .windows(4)
        .rposition(|w| w == [0x50, 0x4b, 0x05, 0x06])
        .unwrap();
    let orig_cd = u32::from_le_bytes(combined[eocd_off + 16..eocd_off + 20].try_into().unwrap());
    let new_cd = orig_cd + shift;
    combined[eocd_off + 16..eocd_off + 20].copy_from_slice(&new_cd.to_le_bytes());
    let cd_count = u16::from_le_bytes(combined[eocd_off + 10..eocd_off + 12].try_into().unwrap());
    let mut ptr = new_cd as usize;
    for _ in 0..cd_count {
        let off = u32::from_le_bytes(combined[ptr + 42..ptr + 46].try_into().unwrap());
        combined[ptr + 42..ptr + 46].copy_from_slice(&(off + shift).to_le_bytes());
        let nlen = u16::from_le_bytes(combined[ptr + 28..ptr + 30].try_into().unwrap()) as usize;
        let elen = u16::from_le_bytes(combined[ptr + 30..ptr + 32].try_into().unwrap()) as usize;
        let clen = u16::from_le_bytes(combined[ptr + 32..ptr + 34].try_into().unwrap()) as usize;
        ptr += 46 + nlen + elen + clen;
    }
    let poly_md = convert_buffer(&combined, "", "polyglot.xlsx", 0).unwrap();
    assert!(poly_md.contains("| ColA | ColB |"));
    assert!(poly_md.contains("| ok | 42 |"));

    // Forged zero-compressed entry
    let mut bad_xlsx = clean_xlsx.clone();
    let bad_eocd = bad_xlsx
        .windows(4)
        .rposition(|w| w == [0x50, 0x4b, 0x05, 0x06])
        .unwrap();
    let bad_cd =
        u32::from_le_bytes(bad_xlsx[bad_eocd + 16..bad_eocd + 20].try_into().unwrap()) as usize;
    bad_xlsx[bad_cd + 20..bad_cd + 24].copy_from_slice(&0u32.to_le_bytes());
    bad_xlsx[bad_cd + 24..bad_cd + 28].copy_from_slice(&1024u32.to_le_bytes());
    let bad_err = convert_buffer(&bad_xlsx, "", "forged.xlsx", 0).unwrap_err();
    assert!(matches!(bad_err, ConvertError::InputError(_)));
    assert!(bad_err
        .to_string()
        .contains("entry declares bytes with zero compressed length"));

    // Sparse XLSX coordinate bomb
    let sparse_xlsx = build_zip(&[
        (
            "xl/workbook.xml",
            br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            br#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:XFD1048576"/><sheetData><row r="1048576"><c r="XFD1048576" t="inlineStr"><is><t>boom</t></is></c></row></sheetData></worksheet>"#,
        ),
    ]);
    let sparse_err = convert_buffer(&sparse_xlsx, "", "sparse.xlsx", 0).unwrap_err();
    assert!(matches!(sparse_err, ConvertError::InputError(_)));

    // Minimal DOCX
    let docx = build_zip(&[
        (
            "word/document.xml",
            br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Doc Title</w:t></w:r></w:p><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>BoldText</w:t></w:r></w:p><w:p><w:hyperlink r:id="rId1"><w:r><w:t>Docs</w:t></w:r></w:hyperlink></w:p></w:body></w:document>"#,
        ),
        (
            "word/_rels/document.xml.rels",
            br#"<Relationships><Relationship Id="rId1" TargetMode="External" Target="https://example.com/docs"/></Relationships>"#,
        ),
    ]);
    let docx_md = convert_buffer(&docx, "", "sample.docx", 0).unwrap();
    assert!(docx_md.contains("# Doc Title"));
    assert!(docx_md.contains("**BoldText**"));
    assert!(docx_md.contains("[Docs](https://example.com/docs)"));

    // 1x1 PNG (valid even-length hex)
    let png = hex::decode(
        "89504e470d0a1a0a0000000d4948445200000001000000010802000000907753de0000000c4944415408d763f8cf000000020001e221bc330000000049454e44ae426082",
    )
    .unwrap();
    let png_md = convert_buffer(&png, "image/png", "test.png", 0).unwrap();
    assert!(png_md.contains("1 x 1"));
    assert!(png_md.to_ascii_lowercase().contains("png"));

    // 2x3 GIF89a
    let gif = b"GIF89a\x02\x00\x03\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x02\x00\x03\x00\x00\x02\x02\x44\x01\x00;";
    let gif_md = convert_buffer(gif, "image/gif", "tiny.gif", 0).unwrap();
    assert!(gif_md.contains("2 x 3"));
    assert!(gif_md.to_ascii_lowercase().contains("gif"));
}

// ── Backup verification tests ───────────────────────────────────────────────

#[test]
fn backup_verify_exit_codes() {
    let dir = TempDir::new().unwrap();
    let files_dir = dir.path().join("files");
    std::fs::create_dir_all(&files_dir).unwrap();
    let db_path = dir.path().join("snap.db");
    let live_path = dir.path().join("live.db");

    let setup = |p: &std::path::Path| {
        let c = Connection::open(p).unwrap();
        c.execute_batch(
            "CREATE TABLE pads (id INTEGER PRIMARY KEY, deleted_at INTEGER);
             CREATE TABLE pad_revisions (id INTEGER PRIMARY KEY);
             CREATE TABLE files (id TEXT PRIMARY KEY, filename TEXT NOT NULL, size INTEGER NOT NULL);
             INSERT INTO pads VALUES (1, NULL);
             INSERT INTO files VALUES ('f1', 'f1.txt', 5);",
        )
        .unwrap();
        c
    };

    let snap = setup(&db_path);
    drop(snap);
    let live = setup(&live_path);

    // Present with matching size -> exit 0
    std::fs::write(files_dir.join("f1.txt"), b"hello").unwrap();
    assert_eq!(verify_snapshot(&db_path, Some(&live), &files_dir), 0);

    // Size mismatch while still in live DB -> exit 2
    std::fs::write(files_dir.join("f1.txt"), b"hi").unwrap();
    assert_eq!(verify_snapshot(&db_path, Some(&live), &files_dir), 2);

    // Missing while still in live DB -> exit 2
    std::fs::remove_file(files_dir.join("f1.txt")).unwrap();
    assert_eq!(verify_snapshot(&db_path, Some(&live), &files_dir), 2);
    // Missing with no live handle -> exit 2
    assert_eq!(verify_snapshot(&db_path, None, &files_dir), 2);

    // Raced delete (removed from live DB) -> exit 0
    live.execute("DELETE FROM files WHERE id = 'f1'", [])
        .unwrap();
    assert_eq!(verify_snapshot(&db_path, Some(&live), &files_dir), 0);

    // Corrupt snapshot -> exit 1
    let corrupt_path = dir.path().join("corrupt.db");
    std::fs::write(&corrupt_path, b"not a sqlite database at all").unwrap();
    assert_eq!(verify_snapshot(&corrupt_path, None, &files_dir), 1);
}

#[test]
fn config_production_warnings_check() {
    let mut env = HashMap::new();
    env.insert("NODE_ENV".to_string(), "production".to_string());
    assert!(Config::from_map(&env).is_err());

    env.insert("SESSION_SECRET".to_string(), "short".to_string());
    env.insert(
        "PUBLIC_ORIGIN".to_string(),
        "http://notes.example.com".to_string(),
    );
    let cfg = Config::from_map(&env).unwrap();
    let warnings = cfg.production_config_warnings();
    assert!(warnings.len() >= 4);
}
