mod common;

use std::time::Duration;

use common::TestServer;
use serde_json::{json, Value};

#[tokio::test]
async fn smoke_health_static_pwa_and_qrcode() {
    let srv = TestServer::start(&[]).await;
    let c = srv.client();

    // Fresh install has 0 pads
    let state: Value = c
        .get(format!("{}/api/state", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(state["pads"].as_array().unwrap().len(), 0);
    assert!(state["userCode"].is_null());

    // Health and readiness
    let h = c
        .get(format!("{}/api/health", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(h.status(), 200);
    let h_json: Value = h.json().await.unwrap();
    assert_eq!(h_json["status"], "ok");
    assert!(h_json["uptime"].as_f64().is_some());

    let r = c
        .get(format!("{}/api/health/ready", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let r_json: Value = r.json().await.unwrap();
    assert_eq!(r_json["pads"], 0);
    assert_eq!(r_json["files"], 0);

    // Static & PWA caching + Helmet security headers
    let idx = c.get(format!("{}/", srv.base_url)).send().await.unwrap();
    assert_eq!(idx.status(), 200);
    assert!(idx.headers().get("x-powered-by").is_none());
    assert_eq!(
        idx.headers()
            .get("x-content-type-options")
            .unwrap()
            .to_str()
            .unwrap(),
        "nosniff"
    );
    assert!(idx
        .headers()
        .get("content-security-policy")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("default-src 'self'"));
    assert!(idx
        .headers()
        .get("cache-control")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("no-store"));

    let sw = c
        .get(format!("{}/sw.js", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(sw.status(), 200);
    assert!(sw
        .headers()
        .get("cache-control")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("no-store"));

    let vendor = c
        .get(format!("{}/vendor/diff_match_patch.js", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(vendor.status(), 200);
    assert!(vendor
        .headers()
        .get("cache-control")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("max-age=604800"));

    // Unmatched /api/* returns JSON 404
    let nf = c
        .get(format!("{}/api/nonexistent", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(nf.status(), 404);
    let nf_json: Value = nf.json().await.unwrap();
    assert_eq!(nf_json["error"], "Not found");

    // QR code SVG
    let qr = c
        .get(format!("{}/api/qrcode", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(qr.status(), 200);
    assert!(qr
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("image/svg+xml"));
    assert!(qr.text().await.unwrap().contains("<svg"));
}

#[tokio::test]
async fn identity_auth_cookies_ttl_clamp_profile_and_logout_ws() {
    let srv = TestServer::start(&[("SESSION_TOKEN_TTL_DAYS", "14")]).await;
    let c = srv.client();

    // Register with excessive expiresInDays -> clamped to 14; raw token never in JSON body
    let reg = c
        .post(format!("{}/api/auth/register", srv.base_url))
        .header("Origin", &srv.base_url)
        .json(&json!({ "expiresInDays": 365, "displayName": "  Alice  " }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg.status(), 200);
    let set_cookie = reg
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));
    assert!(set_cookie.contains(&format!("Max-Age={}", 14 * 86400)));
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();
    let token = cookie_pair.split_once('=').unwrap().1.to_string();
    let reg_json: Value = reg.json().await.unwrap();
    assert_eq!(reg_json["expiresInDays"], 14);
    assert!(reg_json.get("token").is_none());
    let code = reg_json["code"].as_str().unwrap().to_string();

    // Verify endpoint (valid, invalid, multibyte)
    let v_ok: Value = c
        .post(format!("{}/api/auth/verify", srv.base_url))
        .header("Origin", &srv.base_url)
        .json(&json!({ "token": token }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v_ok["valid"], true);
    assert_eq!(v_ok["code"], code);

    let v_bad: Value = c
        .post(format!("{}/api/auth/verify", srv.base_url))
        .header("Origin", &srv.base_url)
        .json(&json!({ "token": "bad.签名.🔒" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v_bad["valid"], false);

    // /me GET & PATCH
    let me: Value = c
        .get(format!("{}/api/auth/me", srv.base_url))
        .header("Cookie", &cookie_pair)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me["displayName"], "Alice");

    let patched: Value = c
        .patch(format!("{}/api/auth/me", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie_pair)
        .json(&json!({ "displayName": "Bob" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched["displayName"], "Bob");

    // Open WS, then logout -> WS closes with 4401 and token is revoked
    let pad_id = srv.create_pad(Some(&cookie_pair)).await;
    let mut ws = srv.connect_ws(pad_id, Some(&cookie_pair), None).await;
    let _hello = TestServer::recv_type(&mut ws, "hello", 2000).await;

    let logout = c
        .post(format!("{}/api/auth/logout", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie_pair)
        .header("x-session-token", &token)
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), 200);
    assert!(logout
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("Max-Age=0"));

    let (close_code, _) = TestServer::recv_close(&mut ws, 2000).await;
    assert_eq!(close_code, 4401);

    let after = c
        .get(format!("{}/api/auth/me", srv.base_url))
        .header("Cookie", &cookie_pair)
        .send()
        .await
        .unwrap();
    assert_eq!(after.status(), 401);
}

#[tokio::test]
async fn pad_acl_password_lock_metadata_and_zero_leak() {
    let srv = TestServer::start(&[("ADMIN_TOKEN", "admin-secret-token-1234567890")]).await;
    let c = srv.client();
    let (_owner_code, owner_cookie, _) = srv.register(Some("Owner")).await;
    let (_stranger_code, stranger_cookie, _) = srv.register(Some("Stranger")).await;

    let pad_id = srv.create_pad(Some(&owner_cookie)).await;

    // Update text (requires baseVersion)
    let conflict = c
        .put(format!("{}/api/pads/{pad_id}/text", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &owner_cookie)
        .json(&json!({ "text": "missing base" }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), 409);

    let ok_write = c
        .put(format!("{}/api/pads/{pad_id}/text", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &owner_cookie)
        .json(&json!({ "text": "# Secret Heading\nSensitive body", "baseVersion": 0 }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_write.status(), 200);

    // Update metadata
    let meta = c
        .patch(format!("{}/api/pads/{pad_id}", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &owner_cookie)
        .json(&json!({
            "title": "Top Secret",
            "folder": "Private",
            "tags": ["alpha", "secret"],
            "pinned": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(meta.status(), 200);

    // Stranger cannot read private pad
    let denied = c
        .get(format!("{}/api/pads/{pad_id}", srv.base_url))
        .header("Cookie", &stranger_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);

    // Connect two WS clients on the pad; owner passes its _wsId when setting password
    let mut owner_ws = srv.connect_ws(pad_id, Some(&owner_cookie), None).await;
    let owner_hello = TestServer::recv_type(&mut owner_ws, "hello", 2000).await;
    let owner_ws_id = owner_hello["wsId"].as_str().unwrap().to_string();

    let mut other_ws = srv.connect_ws(pad_id, Some(&owner_cookie), None).await;
    let _other_hello = TestServer::recv_type(&mut other_ws, "hello", 2000).await;

    let set_pw: Value = c
        .post(format!("{}/api/pads/{pad_id}/password", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &owner_cookie)
        .json(&json!({ "password": "pw123", "_wsId": owner_ws_id }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(set_pw["hasPassword"], true);
    let unlock_tok = set_pw["token"].as_str().unwrap().to_string();

    // Other WS closed with 4403; owner WS stays open and receives pad-updated without title
    let (other_code, _) = TestServer::recv_close(&mut other_ws, 2000).await;
    assert_eq!(other_code, 4403);
    let pad_updated = TestServer::recv_type(&mut owner_ws, "pad-updated", 2000).await;
    assert!(pad_updated["pad"].get("title").is_none());
    assert!(pad_updated["pad"].get("folder").is_none());

    // Locked pad hides metadata in /api/state without X-Pad-Token (zero-leak)
    let locked_state: Value = c
        .get(format!("{}/api/state", srv.base_url))
        .header("Cookie", &owner_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sp = &locked_state["pads"][0];
    assert_eq!(sp["hasPassword"], true);
    assert!(sp["title"].is_null());
    assert!(sp["explicitTitle"].is_null());
    assert!(sp["folder"].is_null());
    assert_eq!(sp["tags"].as_array().unwrap().len(), 0);
    assert_eq!(sp["pinned"], false);

    // Query-string padToken must NOT unlock (header only)
    let qs_attempt = c
        .get(format!(
            "{}/api/pads/{pad_id}?padToken={unlock_tok}",
            srv.base_url
        ))
        .header("Cookie", &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(qs_attempt.status(), 403);
    assert_eq!(
        qs_attempt.json::<Value>().await.unwrap()["hasPassword"],
        true
    );

    // Header X-Pad-Token (comma-separated) unlocks state & GET
    let unlocked_state: Value = c
        .get(format!("{}/api/state", srv.base_url))
        .header("Cookie", &owner_cookie)
        .header("X-Pad-Token", format!("bogus,{unlock_tok}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unlocked_state["pads"][0]["title"], "Top Secret");
    assert_eq!(unlocked_state["pads"][0]["folder"], "Private");

    // Unlock endpoint returns fresh token
    let reunlock: Value = c
        .post(format!("{}/api/pads/{pad_id}/unlock", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &owner_cookie)
        .json(&json!({ "password": "pw123" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reunlock["ok"], true);
    assert!(reunlock["token"].as_str().is_some());
}

#[tokio::test]
async fn fts5_search_cjk_meta_filters_and_permission_scoping() {
    let srv = TestServer::start(&[]).await;
    let c = srv.client();
    let (_u1, c1, _) = srv.register(Some("U1")).await;
    let (_u2, c2, _) = srv.register(Some("U2")).await;

    // U2 creates 22 pads containing "sharedword" to test permission filter before 20-cap
    for i in 0..22 {
        let pid = srv.create_pad(Some(&c2)).await;
        c.put(format!("{}/api/pads/{pid}/text", srv.base_url))
            .header("Origin", &srv.base_url)
            .header("Cookie", &c2)
            .json(&json!({ "text": format!("sharedword secret {i}"), "baseVersion": 0 }))
            .send()
            .await
            .unwrap();
    }

    // U1 creates target pad with CJK, folder, tags
    let my_pid = srv.create_pad(Some(&c1)).await;
    c.put(format!("{}/api/pads/{my_pid}/text", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &c1)
        .json(&json!({ "text": "sharedword 协作记事本 Rust 测试", "baseVersion": 0 }))
        .send()
        .await
        .unwrap();
    c.patch(format!("{}/api/pads/{my_pid}", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &c1)
        .json(&json!({ "title": "我的笔记", "folder": "Work", "tags": ["rust"] }))
        .send()
        .await
        .unwrap();

    // Wait past debounce and verify FTS MATCH finds U1's pad despite U2's 22 pads
    tokio::time::sleep(Duration::from_millis(180)).await;
    let res: Value = c
        .get(format!("{}/api/search?q=sharedword", srv.base_url))
        .header("Cookie", &c1)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let arr = res["results"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["id"], my_pid);

    // Short CJK LIKE query
    let cjk: Value = c
        .get(format!("{}/api/search?q=协作", srv.base_url))
        .header("Cookie", &c1)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cjk["results"].as_array().unwrap().len(), 1);

    // Numeric pad-id jump
    let num: Value = c
        .get(format!("{}/api/search?q={my_pid}", srv.base_url))
        .header("Cookie", &c1)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(num["results"][0]["kind"], "pad-id");

    // tag: and folder: filter
    let meta_q: Value = c
        .get(format!(
            "{}/api/search?q=tag:rust%20folder:work",
            srv.base_url
        ))
        .header("Cookie", &c1)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(meta_q["results"][0]["kind"], "meta-filter");
    assert_eq!(meta_q["results"][0]["id"], my_pid);

    // Invalid UTF-8 uppercase/unicode prefix near tag: does not panic
    let safe_unicode = c
        .get(format!("{}/api/search?q=İag:foo", srv.base_url))
        .header("Cookie", &c1)
        .send()
        .await
        .unwrap();
    assert_eq!(safe_unicode.status(), 200);
}

#[tokio::test]
async fn legacy_store_json_migration() {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("store.json"),
        serde_json::to_string(&json!({
            "pads": [
                { "id": 1, "text": "migrated hello world", "textVersion": 3, "createdAt": 1700000000000i64 }
            ],
            "files": []
        }))
        .unwrap(),
    )
    .unwrap();
    let srv = TestServer::start_with_dir(dir, &[]).await;
    let c = srv.client();

    let pad: Value = c
        .get(format!("{}/api/pads/1", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pad["text"], "migrated hello world");
    assert_eq!(pad["textVersion"], 3);
}
