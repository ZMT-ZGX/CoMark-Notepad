use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use qrcode::render::unicode;
use qrcode::QrCode;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

use comark_notepad::backup;
use comark_notepad::config::Config;
use comark_notepad::convert::worker as convert_worker;
use comark_notepad::routes::build_router;
use comark_notepad::state::AppState;
use comark_notepad::types::WsServerMessage;
use comark_notepad::utils::file::{resolve_safe_file_path, safe_unlink};

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("backup") => std::process::exit(backup::run_cli()),
        Some("verify-restore") => {
            std::process::exit(backup::run_verify_restore_cli(std::env::args().nth(2)))
        }
        Some("convert-worker") => std::process::exit(convert_worker::run_convert_worker_cli()),
        _ => {}
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(err) => {
            eprintln!("Failed to initialize async runtime: {err}");
            std::process::exit(1);
        }
    };
    rt.block_on(run_server());
}

fn trash_ttl_ms_from_days(days: u64) -> i64 {
    let max_days = (i64::MAX / 86_400_000) as u64;
    (days.min(max_days) as i64).saturating_mul(86_400_000)
}

async fn run_server() {
    let mut config = match Config::from_env() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("Failed to load config: {err}");
            std::process::exit(1);
        }
    };
    config.convert_worker_exe = std::env::current_exe().ok();

    init_tracing(config.is_production);

    let state = match AppState::build(config) {
        Ok(s) => s,
        Err(err) => {
            tracing::error!(error = %err, "Failed to initialize application state");
            std::process::exit(1);
        }
    };

    let bind_addr = SocketAddr::from(([0, 0, 0, 0], state.config.port));
    let listener = match TcpListener::bind(bind_addr).await {
        Ok(l) => l,
        Err(err) => {
            tracing::error!(error = %err, addr = %bind_addr, "Failed to bind TCP listener");
            std::process::exit(1);
        }
    };

    let actual_port = listener
        .local_addr()
        .map(|a| a.port())
        .unwrap_or(state.config.port);
    state.set_bound_port(actual_port);

    let db_healthy = state.db.is_healthy();
    let url = format!("http://{}:{actual_port}", state.lan_ip);

    // Register SIGTERM before announcing readiness so an immediate SIGTERM
    // triggers graceful shutdown instead of default signal termination.
    #[cfg(unix)]
    let sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();

    // Initial TTL cleanup run (files + orphan `.part` + trash) awaited before
    // announcing readiness so connecting clients/tests never race with it.
    if db_healthy {
        cleanup_expired_files(&state).await;
        let trash_ttl_ms = trash_ttl_ms_from_days(state.config.trash_ttl_days);
        state.pad_service.purge_expired_trash(trash_ttl_ms).await;
    }

    // Emit startup banner directly to stdout and flush so integration tests
    // waiting on `Local:   http://localhost:<port>` see it immediately.
    println!("CoMark-Notepad is running!");
    println!("  Local:   http://localhost:{actual_port}");
    println!("  Network: {url}");
    if db_healthy {
        let pad_count = state.db.count_pads().unwrap_or(0);
        println!("  Pads:    {pad_count}");
    } else {
        tracing::warn!(
            "Database integrity check failed: skipping startup TTL cleanup and pad count"
        );
    }
    if !state.config.is_production && std::io::stdout().is_terminal() {
        if let Ok(code) = QrCode::new(url.as_bytes()) {
            let qr = code
                .render::<unicode::Dense1x2>()
                .dark_color(unicode::Dense1x2::Light)
                .light_color(unicode::Dense1x2::Dark)
                .quiet_zone(true)
                .build();
            println!("Scan QR code to connect from phone:\n{qr}");
        }
    }
    let _ = std::io::stdout().flush();

    if state.config.is_production {
        for warning in state.config.production_config_warnings() {
            tracing::warn!("{warning}");
        }
        if db_healthy {
            let public_pads: Vec<i64> = state
                .db
                .find_all_pad_meta()
                .into_iter()
                .filter(|p| p.owner_user_id.is_none() && p.creator_code.is_none())
                .map(|p| p.id)
                .collect();
            if !public_pads.is_empty() {
                tracing::warn!(
                    padIds = ?public_pads,
                    "Public pad(s) detected (no owner): on a public deployment every registered user can read them and manage unowned uploads. Delete them via the admin API, or set a pad password to lock them, if this is not intended."
                );
            }
        }
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Hourly file & trash TTL sweep loop
    let ttl_task = {
        let st = state.clone();
        let mut rx = shutdown_rx.clone();
        let interval_ms = st.config.file_ttl_check_interval_ms;
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = rx.changed() => break,
                    _ = ticker.tick() => {
                        if !st.db.is_healthy() {
                            continue;
                        }
                        cleanup_expired_files(&st).await;
                        let trash_ttl_ms = trash_ttl_ms_from_days(st.config.trash_ttl_days);
                        st.pad_service.purge_expired_trash(trash_ttl_ms).await;
                    }
                }
            }
        })
    };

    // 10-minute in-memory token / patch receipt / session cache cleanup loop
    let cleanup_task = {
        let st = state.clone();
        let mut rx = shutdown_rx.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(600));
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = rx.changed() => break,
                    _ = ticker.tick() => {
                        st.pad_service.cleanup_expired();
                        st.session.cleanup_expired();
                    }
                }
            }
        })
    };

    let app = build_router(state.clone());
    let serve_state = state.clone();
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        #[cfg(unix)]
        wait_for_shutdown_signal(sigterm).await;
        #[cfg(not(unix))]
        wait_for_shutdown_signal().await;
        tracing::info!("Shutdown signal received, shutting down...");
        let _ = shutdown_tx.send(true);
        serve_state.pad_service.clear_title_timers();
        if serve_state.db.is_healthy() {
            let _ = serve_state.db.flush_search_sync_now();
        }
        serve_state.hub.close_all(1001, "Server shutting down");
    });

    if let Err(err) = server.await {
        tracing::error!(error = %err, "Server error");
    }

    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        let _ = ttl_task.await;
        let _ = cleanup_task.await;
    })
    .await;

    state.pad_service.clear_title_timers();
    if state.db.is_healthy() {
        let _ = state.db.flush_search_sync_now();
    }
    state.db.close();
    tracing::info!("Server closed.");
}

fn resolve_log_filter() -> EnvFilter {
    if let Ok(filter) = EnvFilter::try_from_default_env() {
        return filter;
    }
    if let Ok(raw) = std::env::var("LOG_LEVEL") {
        let mapped = match raw.trim().to_ascii_lowercase().as_str() {
            "fatal" => Some("error"),
            "silent" => Some("off"),
            "error" => Some("error"),
            "warn" => Some("warn"),
            "info" => Some("info"),
            "debug" => Some("debug"),
            "trace" => Some("trace"),
            _ => None,
        };
        if let Some(level) = mapped {
            if let Ok(filter) = EnvFilter::try_new(level) {
                return filter;
            }
        }
    }
    EnvFilter::new("info")
}

fn init_tracing(is_production: bool) {
    let filter = resolve_log_filter();
    if is_production {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .json()
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .compact()
            .try_init();
    }
}

#[cfg(unix)]
async fn wait_for_shutdown_signal(mut sigterm: Option<tokio::signal::unix::Signal>) {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let terminate = async {
        if let Some(ref mut s) = sigterm {
            s.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[cfg(not(unix))]
async fn wait_for_shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

async fn cleanup_expired_files(state: &AppState) {
    if !state.db.is_healthy() {
        return;
    }

    // Sweep orphaned `.part` temp files older than 1 hour.
    if let Ok(mut entries) = tokio::fs::read_dir(&state.db.files_dir).await {
        let cutoff = SystemTime::now()
            .checked_sub(Duration::from_secs(3600))
            .unwrap_or(UNIX_EPOCH);
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name();
            if !name.to_string_lossy().ends_with(".part") {
                continue;
            }
            let path = entry.path();
            if let Ok(meta) = tokio::fs::symlink_metadata(&path).await {
                if meta.is_file() {
                    if let Ok(mtime) = meta.modified() {
                        if mtime < cutoff {
                            safe_unlink(path).await;
                        }
                    }
                }
            }
        }
    }

    let ttl_ms = (state.config.file_ttl_hours as i64).saturating_mul(3_600_000);
    if ttl_ms <= 0 {
        return;
    }
    // Drain debounced FTS + pad_file_refs junction flush before sweeping.
    if !state.db.flush_search_sync_now() {
        return;
    }
    let expired = match state.db.remove_expired_files(ttl_ms) {
        Ok(list) => list,
        Err(err) => {
            tracing::warn!(error = %err, "Failed to sweep expired files");
            return;
        }
    };
    if expired.is_empty() {
        return;
    }
    for file in &expired {
        if let Ok(path) = resolve_safe_file_path(&state.db.files_dir, &file.filename) {
            safe_unlink(path).await;
        }
    }
    let default_pad_id = state.db.find_all_pad_meta().first().map(|p| p.id);
    for file in &expired {
        let Some(pad_id) = file.pad_id.or(default_pad_id) else {
            continue;
        };
        let msg = WsServerMessage::FileDeleted {
            pad_id,
            file_id: file.id.clone(),
        };
        state
            .broadcast
            .to_pad(pad_id, &msg, None, None::<fn(&_) -> bool>);
    }
    tracing::info!(
        count = expired.len(),
        ttlHours = state.config.file_ttl_hours,
        "Cleaned up expired file(s)"
    );
}
