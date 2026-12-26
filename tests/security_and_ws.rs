mod common;

use comark_notepad::utils::dmp::DiffMatchPatch;
use common::TestServer;
use futures_util::SinkExt;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message as WsMessage;

#[tokio::test]
async fn csrf_origin_referer_public_origin_and_ipv6_ula() {
    let srv = TestServer::start(&[("TRUST_PROXY_HOPS", "1")]).await;
    let c = srv.client();

    // External Origin rejected
    let evil = c
        .post(format!("{}/api/pads", srv.base_url))
        .header("Origin", "https://evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(evil.status(), 403);

    // Private IPv6 ULA Origin allowed
    let ula = c
        .post(format!("{}/api/pads", srv.base_url))
        .header("Origin", "http://[fd00::1]:8000")
        .send()
        .await
        .unwrap();
    assert_eq!(ula.status(), 200);

    // Referer fallback allowed when Origin omitted
    let ref_ok = c
        .post(format!("{}/api/pads", srv.base_url))
        .header("Referer", format!("{}/", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(ref_ok.status(), 200);

    // Register allows no Origin/Referer
    let reg_ok = c
        .post(format!("{}/api/auth/register", srv.base_url))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(reg_ok.status(), 200);

    // Explicit PUBLIC_ORIGIN restricts origins strictly
    let strict = TestServer::start(&[("PUBLIC_ORIGIN", "https://notes.example.com")]).await;
    let r1 = strict
        .client()
        .post(format!("{}/api/pads", strict.base_url))
        .header("Origin", &strict.base_url)
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 403);
    let r2 = strict
        .client()
        .post(format!("{}/api/pads", strict.base_url))
        .header("Origin", "https://notes.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 200);
}

#[tokio::test]
async fn rate_limiting_trust_proxy_hops_and_ipv6_56_collapse() {
    let srv = TestServer::start(&[("TRUST_PROXY_HOPS", "1")]).await;
    let c = srv.client();

    // Unauthenticated public pad creation limit is 5 per 15 min per IP key.
    // Two different addresses inside the same IPv6 /56 share one bucket.
    for i in 0..5 {
        let addr = format!("2001:db8:1234:560{i}::1");
        let res = c
            .post(format!("{}/api/pads", srv.base_url))
            .header("Origin", &srv.base_url)
            .header("X-Forwarded-For", &addr)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "attempt {i} should pass");
    }
    let blocked = c
        .post(format!("{}/api/pads", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("X-Forwarded-For", "2001:db8:1234:56ff::9")
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), 429);

    // Different /56 gets its own bucket
    let other_subnet = c
        .post(format!("{}/api/pads", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("X-Forwarded-For", "2001:db8:1234:5700::1")
        .send()
        .await
        .unwrap();
    assert_eq!(other_subnet.status(), 200);
}

#[tokio::test]
async fn invitations_lifecycle_and_ws_revocation() {
    let srv = TestServer::start(&[]).await;
    let c = srv.client();
    let (_owner, owner_cookie, _) = srv.register(Some("Owner")).await;
    let (_guest, guest_cookie, _) = srv.register(Some("Guest")).await;

    let pad_id = srv.create_pad(Some(&owner_cookie)).await;

    // Guest denied before invite
    assert_eq!(
        c.get(format!("{}/api/pads/{pad_id}", srv.base_url))
            .header("Cookie", &guest_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    // Owner creates invitation
    let inv: Value = c
        .post(format!("{}/api/invitations", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &owner_cookie)
        .json(&json!({ "maxUses": 2, "expiresInHours": 1 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = inv["token"].as_str().unwrap().to_string();

    // Guest redeems invitation
    let redeem = c
        .post(format!("{}/api/invitations/redeem", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &guest_cookie)
        .json(&json!({ "token": token }))
        .send()
        .await
        .unwrap();
    assert_eq!(redeem.status(), 200);

    // Guest can now open pad & connect WS
    assert_eq!(
        c.get(format!("{}/api/pads/{pad_id}", srv.base_url))
            .header("Cookie", &guest_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let mut guest_ws = srv.connect_ws(pad_id, Some(&guest_cookie), None).await;
    let _hello = TestServer::recv_type(&mut guest_ws, "hello", 2000).await;

    // List invitations
    let list: Value = c
        .get(format!("{}/api/invitations", srv.base_url))
        .header("Cookie", &owner_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["created"].as_array().unwrap().len(), 1);

    // Revoking invitation closes guest WS with 4401 and revokes access
    let del = c
        .delete(format!("{}/api/invitations/{token}", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 200);

    let (code, _) = TestServer::recv_close(&mut guest_ws, 2000).await;
    assert_eq!(code, 4401);

    assert_eq!(
        c.get(format!("{}/api/pads/{pad_id}", srv.base_url))
            .header("Cookie", &guest_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
}

#[tokio::test]
async fn websocket_collaboration_ot_rebase_dedup_presence_and_limits() {
    let srv = TestServer::start(&[
        ("MAX_WS_PATCHES_PER_WINDOW", "6"),
        ("MAX_WS_CONNECTIONS_PER_IP", "4"),
    ])
    .await;
    let c = srv.client();
    let (_u, cookie, _) = srv.register(Some("Collab")).await;
    let pad_id = srv.create_pad(Some(&cookie)).await;
    let other_pad_id = srv.create_pad(Some(&cookie)).await;

    let base_text = "Alpha line\n\nMiddle spacer line\n\nOmega line";
    c.put(format!("{}/api/pads/{pad_id}/text", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &cookie)
        .json(&json!({ "text": base_text, "baseVersion": 0 }))
        .send()
        .await
        .unwrap();

    let mut ws1 = srv.connect_ws(pad_id, Some(&cookie), None).await;
    let _h1 = TestServer::recv_type(&mut ws1, "hello", 2000).await;
    let mut ws2 = srv.connect_ws(pad_id, Some(&cookie), None).await;
    let _h2 = TestServer::recv_type(&mut ws2, "hello", 2000).await;
    let mut ws_other = srv.connect_ws(other_pad_id, Some(&cookie), None).await;
    let _h3 = TestServer::recv_type(&mut ws_other, "hello", 2000).await;

    let dmp = DiffMatchPatch::default();
    let server_target = "ALPHA line\n\nMiddle spacer line\n\nOmega line";
    let p1 = dmp.patch_to_text(&dmp.patch_make_str(base_text, server_target));

    // Mandatory baseVersion check
    ws1.send(WsMessage::Text(
        json!({ "type": "patch", "padId": pad_id, "data": p1, "seq": 1 })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let nack_missing = TestServer::recv_type(&mut ws1, "patch-nack", 2000).await;
    assert_eq!(nack_missing["reason"], "missing_base_version");

    // Apply patch 1 with operationId -> ack v2, broadcast to ws2 (NOT ws_other)
    ws1.send(WsMessage::Text(
        json!({ "type": "patch", "padId": pad_id, "data": p1, "seq": 2, "baseVersion": 1, "operationId": "op-1" })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let ack1 = TestServer::recv_type(&mut ws1, "patch-ack", 2000).await;
    assert_eq!(ack1["textVersion"], 2);
    let bcast = TestServer::recv_type(&mut ws2, "patch", 2000).await;
    assert_eq!(bcast["textVersion"], 2);

    // Duplicate operationId returns idempotent ack without bumping version
    ws1.send(WsMessage::Text(
        json!({ "type": "patch", "padId": pad_id, "data": p1, "seq": 3, "baseVersion": 1, "operationId": "op-1" })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let ack_dup = TestServer::recv_type(&mut ws1, "patch-ack", 2000).await;
    assert_eq!(ack_dup["textVersion"], 2);

    // Disjoint OT rebase: ws2 submits patch built against baseVersion 1
    let client_target = "Alpha line\n\nMiddle spacer line\n\nOMEGA 🔒 line";
    let p2 = dmp.patch_to_text(&dmp.patch_make_str(base_text, client_target));
    ws2.send(WsMessage::Text(
        json!({ "type": "patch", "padId": pad_id, "data": p2, "seq": 4, "baseVersion": 1 })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let ack_rebase = TestServer::recv_type(&mut ws2, "patch-ack", 2000).await;
    assert_eq!(ack_rebase["rebased"], true);
    assert_eq!(ack_rebase["textVersion"], 3);
    assert_eq!(
        ack_rebase["text"],
        "ALPHA line\n\nMiddle spacer line\n\nOMEGA 🔒 line"
    );

    // Overlapping edit against stale baseVersion 1 -> patch-nack
    let conflict_target = "CONFLICT line\n\nMiddle spacer line\n\nOmega line";
    let p_conflict = dmp.patch_to_text(&dmp.patch_make_str(base_text, conflict_target));
    ws2.send(WsMessage::Text(
        json!({ "type": "patch", "padId": pad_id, "data": p_conflict, "seq": 5, "baseVersion": 1 })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let nack_conflict = TestServer::recv_type(&mut ws2, "patch-nack", 2000).await;
    assert_eq!(nack_conflict["reason"], "version_conflict");

    // Room isolation: ws_other received no patch messages (ignore its own room bootstrap frames)
    while let Some(msg) = TestServer::recv_json_timeout(&mut ws_other, 100).await {
        assert_ne!(
            msg["type"].as_str(),
            Some("patch"),
            "ws_other should never receive patch from another pad: {msg}"
        );
    }

    // Presence valid line passes; invalid line:0 closes with 4400
    ws1.send(WsMessage::Text(
        json!({ "type": "presence", "name": "Alice", "active": true, "line": 3 })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let pres = TestServer::recv_type(&mut ws2, "presence", 2000).await;
    assert_eq!(pres["line"], 3);

    ws_other
        .send(WsMessage::Text(
            json!({ "type": "presence", "line": 0 }).to_string().into(),
        ))
        .await
        .unwrap();
    let (bad_code, _) = TestServer::recv_close(&mut ws_other, 2000).await;
    assert_eq!(bad_code, 4400);

    // Malformed frame -> 4400
    let mut ws_mal = srv.connect_ws(pad_id, Some(&cookie), None).await;
    let _ = TestServer::recv_type(&mut ws_mal, "hello", 2000).await;
    ws_mal
        .send(WsMessage::Text("{not json".to_string().into()))
        .await
        .unwrap();
    let (mal_code, _) = TestServer::recv_close(&mut ws_mal, 2000).await;
    assert_eq!(mal_code, 4400);

    // Patch rate limit -> 4001
    for seq in 10..20 {
        let _ = ws1
            .send(WsMessage::Text(
                json!({ "type": "patch", "padId": pad_id, "data": p1, "seq": seq, "baseVersion": 99 })
                    .to_string()
                    .into(),
            ))
            .await;
    }
    let (rl_code, _) = TestServer::recv_close(&mut ws1, 2000).await;
    assert_eq!(rl_code, 4001);
}

#[tokio::test]
async fn write_access_gated_mode_all_14_http_paths_ws_and_no_downgrade() {
    let admin_tok = "super-admin-token-0123456789";
    let srv = TestServer::start(&[
        ("WRITE_ACCESS_MODE", "gated"),
        ("WRITE_PASSPHRASES", "weekpass:7,shortpass:1"),
        ("ADMIN_TOKEN", admin_tok),
    ])
    .await;
    let c = srv.client();

    let (owner_code, owner_cookie, _) = srv.register(Some("Owner")).await;
    let (guest_code, guest_cookie, _) = srv.register(Some("Guest")).await;

    // Seed one public pad via admin so guest can try every path against existing IDs
    let admin_pad: Value = c
        .post(format!("{}/api/pads", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("X-Admin-Token", admin_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pid = admin_pad["id"].as_i64().unwrap();

    // Check status
    let st: Value = c
        .get(format!("{}/api/write-access/status", srv.base_url))
        .header("Cookie", &guest_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["gated"], true);
    assert_eq!(st["writeAccess"]["allowed"], false);

    // All 14 gated HTTP write paths must return 403 WRITE_REQUIRED for guest without grant
    let checks = vec![
        c.post(format!("{}/api/upload", srv.base_url)),
        c.delete(format!("{}/api/files/nonexistent", srv.base_url)),
        c.delete(format!("{}/api/files", srv.base_url)),
        c.put(format!("{}/api/pads/{pid}/text", srv.base_url)),
        c.post(format!("{}/api/pads/{pid}/text", srv.base_url)),
        c.patch(format!("{}/api/pads/{pid}", srv.base_url)),
        c.post(format!("{}/api/pads", srv.base_url)),
        c.post(format!("{}/api/pads/{pid}/password", srv.base_url)),
        c.delete(format!("{}/api/pads/{pid}", srv.base_url)),
        c.post(format!(
            "{}/api/pads/{pid}/revisions/1/restore",
            srv.base_url
        )),
        c.post(format!("{}/api/trash/{pid}/restore", srv.base_url)),
        c.delete(format!("{}/api/trash/{pid}", srv.base_url)),
        c.post(format!("{}/api/invitations", srv.base_url)),
        c.post(format!("{}/api/convert/nonexistent", srv.base_url)),
    ];
    for (idx, req) in checks.into_iter().enumerate() {
        let res = req
            .header("Origin", &srv.base_url)
            .header("Cookie", &guest_cookie)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 403, "gated path #{idx} should be 403");
        let v: Value = res.json().await.unwrap();
        assert_eq!(
            v["code"], "WRITE_REQUIRED",
            "gated path #{idx} code mismatch"
        );
        assert_eq!(v["gated"], true);
    }

    // WS patch denied with write-denied + close 4405
    let mut gws = srv.connect_ws(pid, Some(&guest_cookie), None).await;
    let _ = TestServer::recv_type(&mut gws, "hello", 2000).await;
    let dmp = DiffMatchPatch::default();
    let patch_txt = dmp.patch_to_text(&dmp.patch_make_str("", "hack"));
    gws.send(WsMessage::Text(
        json!({ "type": "patch", "padId": pid, "data": patch_txt, "seq": 1, "baseVersion": 0 })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let denied_msg = TestServer::recv_type(&mut gws, "write-denied", 2000).await;
    assert_eq!(denied_msg["reason"], "no_grant");
    let (close_code, _) = TestServer::recv_close(&mut gws, 2000).await;
    assert_eq!(close_code, 4405);

    // Owner gets trusted permanent grant via admin API
    let grant = c
        .post(format!("{}/api/members/{owner_code}/write", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("X-Admin-Token", admin_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(grant.status(), 200);

    // Redeeming short passphrase must NOT downgrade owner's permanent grant
    let no_down: Value = c
        .post(format!("{}/api/write-access/redeem", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &owner_cookie)
        .json(&json!({ "passphrase": "shortpass" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(no_down["writeAccess"]["permanent"], true);

    // Owner creates invitation, then admin revokes owner's write grant;
    // DELETE /api/invitations/{token} must still succeed (exempt from writeGate)!
    let inv: Value = c
        .post(format!("{}/api/invitations", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &owner_cookie)
        .json(&json!({ "maxUses": 1 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let inv_token = inv["token"].as_str().unwrap().to_string();

    // Guest redeeming invite is exempt from writeGate (200)
    assert_eq!(
        c.post(format!("{}/api/invitations/redeem", srv.base_url))
            .header("Origin", &srv.base_url)
            .header("Cookie", &guest_cookie)
            .json(&json!({ "token": inv_token }))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    c.delete(format!("{}/api/members/{owner_code}/write", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("X-Admin-Token", admin_tok)
        .send()
        .await
        .unwrap();

    // Owner can still revoke its own invite without write grant
    assert_eq!(
        c.delete(format!("{}/api/invitations/{inv_token}", srv.base_url))
            .header("Origin", &srv.base_url)
            .header("Cookie", &owner_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Guest redeems wrong passphrase -> 403 INVALID_PASSPHRASE, then valid, then releases
    let bad_pw = c
        .post(format!("{}/api/write-access/redeem", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &guest_cookie)
        .json(&json!({ "passphrase": "nope" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_pw.status(), 403);
    assert_eq!(
        bad_pw.json::<Value>().await.unwrap()["code"],
        "INVALID_PASSPHRASE"
    );

    let good_pw: Value = c
        .post(format!("{}/api/write-access/redeem", srv.base_url))
        .header("Origin", &srv.base_url)
        .header("Cookie", &guest_cookie)
        .json(&json!({ "passphrase": "weekpass" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(good_pw["writeAccess"]["daysRemaining"], 7);

    assert_eq!(
        c.delete(format!("{}/api/write-access/release", srv.base_url))
            .header("Origin", &srv.base_url)
            .header("Cookie", &guest_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let members: Value = c
        .get(format!("{}/api/members", srv.base_url))
        .header("X-Admin-Token", admin_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(members["members"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["code"] == guest_code));
}
