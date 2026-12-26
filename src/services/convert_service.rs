use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use parking_lot::Mutex;
use serde::Serialize;

use crate::config::{Config, ConvertFeatures, CONVERTIBLE_EXTS};
use crate::convert::{convert_buffer, worker as convert_worker, ConvertError, MAX_OUTPUT_BYTES};
use crate::db::SqliteDb;
use crate::error::AppError;
use crate::services::pad_service::PadService;
use crate::services::storage_quota::StorageQuota;
use crate::types::{FileInfo, WsServerMessage};
use crate::utils::auth::{can_access_file, can_modify_file, resolve_file_owner};
use crate::utils::crypto::generate_id;
use crate::utils::file::{
    replace_ext_preserve_utf8, resolve_safe_file_path, safe_disk_name, safe_unlink,
};
use crate::utils::now_ms;
use crate::ws::broadcast::Broadcast;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertCapabilities {
    pub extensions: Vec<&'static str>,
    pub max_bytes: u64,
    pub timeout_ms: u64,
    pub features: ConvertFeatures,
}

struct ConvertState {
    converting_files: HashSet<String>,
    active_converts: usize,
}

#[derive(Clone)]
pub struct ConvertService {
    db: SqliteDb,
    broadcast: Broadcast,
    storage_quota: StorageQuota,
    max_bytes: u64,
    timeout_ms: u64,
    max_concurrent: usize,
    worker_heap_mb: usize,
    worker_exe: Option<PathBuf>,
    features: ConvertFeatures,
    state: Arc<Mutex<ConvertState>>,
}

struct ActiveConvertGuard {
    state: Arc<Mutex<ConvertState>>,
    file_id: Option<String>,
}

impl Drop for ActiveConvertGuard {
    fn drop(&mut self) {
        let mut st = self.state.lock();
        if let Some(id) = self.file_id.take() {
            st.converting_files.remove(&id);
        }
        st.active_converts = st.active_converts.saturating_sub(1);
    }
}

struct TempOutputGuard {
    path: Option<PathBuf>,
}

impl Drop for TempOutputGuard {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

impl ConvertService {
    pub fn new(
        db: SqliteDb,
        broadcast: Broadcast,
        storage_quota: StorageQuota,
        config: &Config,
    ) -> Self {
        Self {
            db,
            broadcast,
            storage_quota,
            max_bytes: config.convert_max_bytes,
            timeout_ms: config.convert_timeout_ms,
            max_concurrent: config.convert_max_concurrent,
            worker_heap_mb: config.convert_worker_heap_mb,
            worker_exe: config.convert_worker_exe.clone(),
            features: config.convert_features.clone(),
            state: Arc::new(Mutex::new(ConvertState {
                converting_files: HashSet::new(),
                active_converts: 0,
            })),
        }
    }

    pub fn get_capabilities(&self) -> ConvertCapabilities {
        ConvertCapabilities {
            extensions: CONVERTIBLE_EXTS.to_vec(),
            max_bytes: self.max_bytes,
            timeout_ms: self.timeout_ms,
            features: self.features.clone(),
        }
    }

    pub fn get_file_by_id(&self, file_id: &str) -> Option<FileInfo> {
        self.db.find_file_by_id(file_id)
    }

    async fn run_conversion_subprocess(
        &self,
        exe: &PathBuf,
        input_path: &PathBuf,
        mime_type: &str,
        original_name: &str,
        timeout_dur: Duration,
    ) -> Result<Result<String, ConvertError>, AppError> {
        let out_path = self.db.files_dir.join(format!("{}.md.part", generate_id()));
        let mut out_guard = TempOutputGuard {
            path: Some(out_path.clone()),
        };

        let mut cmd = tokio::process::Command::new(exe);
        cmd.arg("convert-worker")
            .env(convert_worker::ENV_INPUT, input_path)
            .env(convert_worker::ENV_OUTPUT, &out_path)
            .env(convert_worker::ENV_MIME, mime_type)
            .env(convert_worker::ENV_ORIG_NAME, original_name)
            .env(convert_worker::ENV_MAX_BYTES, self.max_bytes.to_string())
            .env(convert_worker::ENV_HEAP_MB, self.worker_heap_mb.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                tracing::error!(error = %err, "Failed to spawn convert-worker subprocess");
                return Err(AppError::bad_request("Conversion failed"));
            }
        };

        let output = match tokio::time::timeout(timeout_dur, child.wait_with_output()).await {
            Err(_) => {
                // Dropping wait_with_output future kills the child immediately via kill_on_drop(true).
                return Err(AppError::request_timeout("Conversion timed out"));
            }
            Ok(Err(err)) => {
                tracing::error!(error = %err, "convert-worker wait failed");
                return Err(AppError::bad_request("Conversion failed"));
            }
            Ok(Ok(out)) => out,
        };

        let stderr_msg = String::from_utf8_lossy(&output.stderr).trim().to_string();
        match output.status.code() {
            Some(convert_worker::EXIT_OK) => {
                let meta = match tokio::fs::metadata(&out_path).await {
                    Ok(m) => m,
                    Err(err) => {
                        tracing::error!(error = %err, "convert-worker output missing");
                        return Ok(Err(ConvertError::Failed("Conversion failed".to_string())));
                    }
                };
                if meta.len() > MAX_OUTPUT_BYTES as u64 {
                    return Ok(Err(ConvertError::Failed(
                        "Converted output exceeds maximum size".to_string(),
                    )));
                }
                let bytes = match tokio::fs::read(&out_path).await {
                    Ok(b) => b,
                    Err(err) => {
                        tracing::error!(error = %err, "Failed to read convert-worker output");
                        return Ok(Err(ConvertError::Failed("Conversion failed".to_string())));
                    }
                };
                let _ = out_guard.path.take();
                safe_unlink(&out_path).await;
                let md = String::from_utf8(bytes)
                    .map_err(|_| AppError::bad_request("Conversion failed"))?;
                Ok(Ok(md))
            }
            Some(convert_worker::EXIT_UNSUPPORTED) => Ok(Err(ConvertError::UnsupportedFileType)),
            Some(convert_worker::EXIT_INPUT_ERROR) => Ok(Err(ConvertError::InputError(stderr_msg))),
            Some(convert_worker::EXIT_FAILED) => Ok(Err(ConvertError::Failed(stderr_msg))),
            other => {
                tracing::error!(exit_code = ?other, stderr = %stderr_msg, "convert-worker terminated abnormally");
                Ok(Err(ConvertError::Failed(if stderr_msg.is_empty() {
                    "Conversion worker terminated abnormally".to_string()
                } else {
                    stderr_msg
                })))
            }
        }
    }

    pub async fn convert(
        &self,
        user_id: Option<&str>,
        is_admin: bool,
        file_id: &str,
        unlock_tokens: &[String],
        pad_service: &PadService,
    ) -> Result<FileInfo, AppError> {
        {
            let mut st = self.state.lock();
            if st.active_converts >= self.max_concurrent {
                return Err(AppError::service_unavailable(
                    "Too many conversions in progress, try again shortly",
                ));
            }
            st.active_converts += 1;
        }
        let mut guard = ActiveConvertGuard {
            state: self.state.clone(),
            file_id: None,
        };

        let file = self
            .db
            .find_file_by_id(file_id)
            .ok_or_else(|| AppError::not_found("File not found"))?;

        let allowed = is_admin
            || can_access_file(
                user_id,
                &file,
                |pid| self.db.find_pad_by_id(pid),
                |o, u| self.db.has_access_grant(o, u),
            );
        if !allowed {
            return Err(AppError::forbidden("Access denied"));
        }

        if file.original_name.to_ascii_lowercase().ends_with(".md") {
            return Err(AppError::bad_request("Markdown files cannot be converted"));
        }

        let pad_id = file
            .pad_id
            .ok_or_else(|| AppError::not_found("Pad not found on disk"))?;
        let pad = self
            .db
            .find_pad_by_id(pad_id)
            .ok_or_else(|| AppError::not_found("Pad not found on disk"))?;

        if !can_modify_file(user_id, is_admin, &file, &pad) {
            return Err(AppError::forbidden("Access denied"));
        }

        let filepath = resolve_safe_file_path(&self.db.files_dir, &file.filename)?;
        let stat = tokio::fs::metadata(&filepath)
            .await
            .map_err(|_| AppError::not_found("File not found on disk"))?;
        if stat.len() > self.max_bytes {
            return Err(AppError::bad_request("File too large to convert"));
        }

        {
            let mut st = self.state.lock();
            if st.converting_files.contains(file_id) {
                return Err(AppError::conflict("Conversion already in progress"));
            }
            st.converting_files.insert(file_id.to_string());
        }
        guard.file_id = Some(file_id.to_string());

        let timeout_dur = Duration::from_millis(self.timeout_ms);
        let convert_res = if let Some(ref exe) = self.worker_exe {
            self.run_conversion_subprocess(
                exe,
                &filepath,
                &file.mime_type,
                &file.original_name,
                timeout_dur,
            )
            .await?
        } else {
            let buffer = tokio::fs::read(&filepath)
                .await
                .map_err(|_| AppError::not_found("File not found on disk"))?;
            let mime_owned = file.mime_type.clone();
            let orig_owned = file.original_name.clone();
            let max_bytes = self.max_bytes;
            let convert_fut = tokio::task::spawn_blocking(move || {
                convert_buffer(&buffer, &mime_owned, &orig_owned, max_bytes)
            });
            match tokio::time::timeout(timeout_dur, convert_fut).await {
                Err(_) => return Err(AppError::request_timeout("Conversion timed out")),
                Ok(Err(join_err)) => {
                    tracing::error!(error = %join_err, "Convert task panicked");
                    return Err(AppError::bad_request("Conversion failed"));
                }
                Ok(Ok(res)) => res,
            }
        };
        let markdown = match convert_res {
            Err(ConvertError::UnsupportedFileType) => {
                return Err(AppError::new(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "Unsupported file type",
                    "UNSUPPORTED_FILE_TYPE",
                ));
            }
            Err(ConvertError::InputError(msg)) => {
                tracing::warn!(file_id, error = %msg, "Conversion input error");
                return Err(AppError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "File could not be converted",
                    "CONVERSION_INPUT_ERROR",
                ));
            }
            Err(ConvertError::Failed(msg)) => {
                tracing::error!(file_id, error = %msg, "Convert error");
                return Err(AppError::bad_request("Conversion failed"));
            }
            Ok(md) => md,
        };
        // Conversion finished; release slot/lock explicitly before DB commit cleanup.
        drop(guard);

        // Re-validate source file & target pad after async conversion (TOCTOU guard).
        let latest_file = self
            .db
            .find_file_by_id(file_id)
            .ok_or_else(|| AppError::not_found("File not found"))?;
        let latest_pad_id = latest_file
            .pad_id
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        let latest_pad = self
            .db
            .find_pad_by_id(latest_pad_id)
            .ok_or_else(|| AppError::not_found("Pad not found"))?;

        let md_id = generate_id();
        let md_disk_name = safe_disk_name(&md_id, &latest_file.original_name, Some(".md"));
        let safe_md_name = replace_ext_preserve_utf8(&latest_file.original_name, ".md");
        let md_disk_path = self.db.files_dir.join(&md_disk_name);
        let md_size = markdown.len() as u64;
        let quota_owner = resolve_file_owner(user_id, Some(&latest_pad));

        let mut quota_res =
            self.storage_quota
                .reserve_checked(&self.db, md_size, quota_owner.as_deref())?;

        if let Err(err) = tokio::fs::write(&md_disk_path, markdown.as_bytes()).await {
            tracing::error!(error = %err, "Failed to write converted markdown");
            safe_unlink(&md_disk_path).await;
            return Err(AppError::internal("Conversion failed"));
        }

        // Re-verify state & lock synchronously after writing output to disk.
        let confirm = (|| -> Result<FileInfo, AppError> {
            let confirmed_file = self
                .db
                .find_file_by_id(file_id)
                .ok_or_else(|| AppError::not_found("File not found"))?;
            let confirmed_pad_id = confirmed_file
                .pad_id
                .ok_or_else(|| AppError::not_found("Pad not found"))?;
            let confirmed_pad = self
                .db
                .find_pad_by_id(confirmed_pad_id)
                .ok_or_else(|| AppError::not_found("Pad not found"))?;
            if !can_modify_file(user_id, is_admin, &confirmed_file, &confirmed_pad) {
                return Err(AppError::forbidden("Access denied"));
            }
            if confirmed_pad.password.is_some()
                && !unlock_tokens
                    .iter()
                    .any(|t| pad_service.is_valid_unlock_token(Some(t), confirmed_pad.id))
            {
                return Err(AppError::forbidden("Pad locked"));
            }

            let md_file = FileInfo {
                id: md_id,
                filename: md_disk_name,
                original_name: safe_md_name,
                size: md_size,
                mime_type: "text/markdown".to_string(),
                created_at: now_ms(),
                owner_user_id: quota_owner,
                pad_id: Some(confirmed_pad_id),
            };
            if !self.db.replace_file(&md_file, file_id)? {
                return Err(AppError::not_found("File not found"));
            }
            quota_res.release();
            Ok(md_file)
        })();

        let md_file = match confirm {
            Ok(f) => f,
            Err(err) => {
                safe_unlink(&md_disk_path).await;
                return Err(err);
            }
        };

        safe_unlink(&filepath).await;

        let del_msg = WsServerMessage::FileDeleted {
            pad_id,
            file_id: file.id,
        };
        self.broadcast
            .to_pad(pad_id, &del_msg, None, None::<fn(&_) -> bool>);

        let md_pad_id = md_file.pad_id.unwrap_or(pad_id);
        let add_msg = WsServerMessage::FileAdded {
            pad_id: md_pad_id,
            file: md_file.clone(),
        };
        if md_file.owner_user_id.is_some() {
            self.broadcast.to_pad(
                md_pad_id,
                &add_msg,
                None,
                Some(|ws: &crate::ws::connections::ClientHandle| ws.user_id.is_some()),
            );
        } else {
            self.broadcast
                .to_pad(md_pad_id, &add_msg, None, None::<fn(&_) -> bool>);
        }

        Ok(md_file)
    }
}
