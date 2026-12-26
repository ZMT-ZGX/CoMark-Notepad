use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;

use crate::auth::session::SessionManager;
use crate::config::Config;
use crate::db::SqliteDb;
use crate::middleware::security::RateLimiters;
use crate::services::convert_service::ConvertService;
use crate::services::file_service::FileService;
use crate::services::invite_service::InviteService;
use crate::services::pad_service::PadService;
use crate::services::storage_quota::StorageQuota;
use crate::services::version_service::VersionService;
use crate::services::write_access_service::WriteAccessService;
use crate::utils::file::get_lan_ip;
use crate::ws::broadcast::Broadcast;
use crate::ws::connections::WsHub;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub db: SqliteDb,
    pub session: SessionManager,
    pub hub: WsHub,
    pub broadcast: Broadcast,
    pub storage_quota: StorageQuota,
    pub version_service: VersionService,
    pub pad_service: PadService,
    pub file_service: FileService,
    pub invite_service: InviteService,
    pub convert_service: ConvertService,
    pub write_access_service: WriteAccessService,
    pub limiters: RateLimiters,
    pub lan_ip: String,
    pub bound_port: Arc<AtomicU16>,
    pub qr_cache: Arc<Mutex<Option<(String, String)>>>,
    pub started_at: Instant,
}

impl AppState {
    pub fn build(config: Config) -> Result<Self, String> {
        let db = SqliteDb::open(&config)?;
        let session = SessionManager::new(config.session_secret.clone(), db.clone());
        session.restore_from_store();
        let hub = WsHub::new();
        let broadcast = Broadcast::new(hub.clone());
        let storage_quota =
            StorageQuota::new(config.max_storage_bytes, config.max_storage_bytes_per_user);
        let version_service = VersionService::new(
            db.clone(),
            config.revision_snapshot_interval_ms,
            config.revision_max_version_gap,
            config.max_revisions_per_pad,
        );
        let pad_service = PadService::new(
            db.clone(),
            broadcast.clone(),
            hub.clone(),
            version_service.clone(),
            &config,
        );
        let file_service = FileService::new(
            db.clone(),
            broadcast.clone(),
            pad_service.clone(),
            storage_quota.clone(),
            &config,
        );
        let invite_service = InviteService::new(db.clone(), hub.clone());
        let convert_service = ConvertService::new(
            db.clone(),
            broadcast.clone(),
            storage_quota.clone(),
            &config,
        );
        let write_access_service = WriteAccessService::new(db.clone(), &config);
        let initial_port = config.port;

        Ok(Self {
            config: Arc::new(config),
            db,
            session,
            hub,
            broadcast,
            storage_quota,
            version_service,
            pad_service,
            file_service,
            invite_service,
            convert_service,
            write_access_service,
            limiters: RateLimiters::new(),
            lan_ip: get_lan_ip(),
            bound_port: Arc::new(AtomicU16::new(initial_port)),
            qr_cache: Arc::new(Mutex::new(None)),
            started_at: Instant::now(),
        })
    }

    pub fn current_port(&self) -> u16 {
        self.bound_port.load(Ordering::Relaxed)
    }

    pub fn set_bound_port(&self, port: u16) {
        self.bound_port.store(port, Ordering::Relaxed);
    }

    pub fn uptime_secs(&self) -> f64 {
        self.started_at.elapsed().as_secs_f64()
    }
}
