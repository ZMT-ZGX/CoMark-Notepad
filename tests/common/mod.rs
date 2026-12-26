#![allow(dead_code)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use comark_notepad::config::Config;
use comark_notepad::routes::build_router;
use comark_notepad::state::AppState;
use futures_util::{SinkExt, StreamExt};
use reqwest::{Client, Response};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

pub type WsStream = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

pub struct TestServer {
    pub addr: SocketAddr,
    pub base_url: String,
    pub ws_url: String,
    pub state: AppState,
    pub temp_dir: TempDir,
    handle: JoinHandle<()>,
}

impl TestServer {
    pub async fn start(extra_env: &[(&str, &str)]) -> Self {
        let temp_dir = TempDir::new().expect("tempdir");
        Self::start_with_dir(temp_dir, extra_env).await
    }

    pub async fn start_with_dir(temp_dir: TempDir, extra_env: &[(&str, &str)]) -> Self {
        let mut env = HashMap::new();
        env.insert("PORT".to_string(), "0".to_string());
        env.insert(
            "DATA_DIR".to_string(),
            temp_dir.path().to_string_lossy().to_string(),
        );
        env.insert(
            "PUBLIC_DIR".to_string(),
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("public")
                .to_string_lossy()
                .to_string(),
        );
        env.insert(
            "SESSION_SECRET".to_string(),
            "test-secret-0123456789abcdef0123456789abcdef".to_string(),
        );
        env.insert("FTS_SYNC_DEBOUNCE_MS".to_string(), "60".to_string());
        for (k, v) in extra_env {
            env.insert((*k).to_string(), (*v).to_string());
        }
        let config = Config::from_map(&env).expect("config from map");
        let state = AppState::build(config).expect("app state build");
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind listener");
        let addr = listener.local_addr().expect("local addr");
        state.set_bound_port(addr.port());
        let app = build_router(state.clone());
        let handle = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        let base_url = format!("http://127.0.0.1:{}", addr.port());
        let ws_url = format!("ws://127.0.0.1:{}", addr.port());
        Self {
            addr,
            base_url,
            ws_url,
            state,
            temp_dir,
            handle,
        }
    }

    pub fn data_dir(&self) -> &Path {
        self.temp_dir.path()
    }

    pub fn client(&self) -> Client {
        Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("reqwest client")
    }

    pub async fn register(&self, display_name: Option<&str>) -> (String, String, Response) {
        let client = self.client();
        let mut body = json!({});
        if let Some(name) = display_name {
            body["displayName"] = json!(name);
        }
        let res = client
            .post(format!("{}/api/auth/register", self.base_url))
            .header("Origin", &self.base_url)
            .json(&body)
            .send()
            .await
            .expect("register request");
        assert_eq!(res.status(), 200, "register should succeed");
        let set_cookie = res
            .headers()
            .get("set-cookie")
            .expect("set-cookie header")
            .to_str()
            .expect("cookie utf8")
            .to_string();
        let cookie_pair = set_cookie
            .split(';')
            .next()
            .expect("cookie pair")
            .to_string();
        let data: Value = res.json().await.expect("register json");
        let code = data["code"].as_str().expect("code").to_string();
        // Rebuild a dummy check? Return cookie_pair + code + fresh response not needed — keep set_cookie string via separate helper.
        let _ = set_cookie;
        let check = client
            .get(format!("{}/api/auth/me", self.base_url))
            .header("Cookie", &cookie_pair)
            .send()
            .await
            .expect("me");
        (code, cookie_pair, check)
    }

    pub async fn create_pad(&self, cookie: Option<&str>) -> i64 {
        let mut req = self
            .client()
            .post(format!("{}/api/pads", self.base_url))
            .header("Origin", &self.base_url);
        if let Some(c) = cookie {
            req = req.header("Cookie", c);
        }
        let res = req.send().await.expect("create pad");
        assert_eq!(res.status(), 200, "create pad failed");
        let v: Value = res.json().await.expect("pad json");
        v["id"].as_i64().expect("pad id")
    }

    pub async fn connect_ws(
        &self,
        pad_id: i64,
        cookie: Option<&str>,
        origin: Option<&str>,
    ) -> WsStream {
        let url = format!("{}/?pad={pad_id}", self.ws_url);
        let mut req = url.into_client_request().expect("ws request");
        let orig = origin.unwrap_or(&self.base_url);
        if !orig.is_empty() {
            req.headers_mut()
                .insert("Origin", HeaderValue::from_str(orig).expect("origin hv"));
        }
        if let Some(c) = cookie {
            req.headers_mut()
                .insert("Cookie", HeaderValue::from_str(c).expect("cookie hv"));
        }
        let (ws, _) = connect_async(req).await.expect("ws connect");
        ws
    }

    pub async fn recv_json_timeout(ws: &mut WsStream, ms: u64) -> Option<Value> {
        let deadline = tokio::time::sleep(Duration::from_millis(ms));
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => return None,
                msg = ws.next() => {
                    match msg {
                        Some(Ok(WsMessage::Text(t))) => {
                            return serde_json::from_str(&t).ok();
                        }
                        Some(Ok(WsMessage::Ping(p))) => {
                            let _ = ws.send(WsMessage::Pong(p)).await;
                        }
                        Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => return None,
                        _ => {}
                    }
                }
            }
        }
    }

    pub async fn recv_type(ws: &mut WsStream, expected_type: &str, ms: u64) -> Value {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        loop {
            let now = tokio::time::Instant::now();
            assert!(
                now < deadline,
                "timed out waiting for WS message type '{expected_type}'"
            );
            let rem = deadline - now;
            let next = tokio::time::timeout(rem, ws.next()).await;
            match next {
                Ok(Some(Ok(WsMessage::Text(t)))) => {
                    let v: Value = serde_json::from_str(&t).expect("ws json");
                    if v["type"].as_str() == Some(expected_type) {
                        return v;
                    }
                }
                Ok(Some(Ok(WsMessage::Ping(p)))) => {
                    let _ = ws.send(WsMessage::Pong(p)).await;
                }
                other => panic!("expected WS message '{expected_type}', got {other:?}"),
            }
        }
    }

    pub async fn recv_close(ws: &mut WsStream, ms: u64) -> (u16, String) {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        loop {
            let now = tokio::time::Instant::now();
            assert!(now < deadline, "timed out waiting for WS close frame");
            let rem = deadline - now;
            match tokio::time::timeout(rem, ws.next()).await {
                Ok(Some(Ok(WsMessage::Close(Some(frame))))) => {
                    return (frame.code.into(), frame.reason.to_string());
                }
                Ok(Some(Ok(WsMessage::Close(None)))) => return (1005, String::new()),
                Ok(Some(Ok(WsMessage::Ping(p)))) => {
                    let _ = ws.send(WsMessage::Pong(p)).await;
                }
                Ok(Some(Ok(_))) => continue,
                other => panic!("expected WS close frame, got {other:?}"),
            }
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
        self.state.pad_service.clear_title_timers();
        self.state.db.close();
    }
}
