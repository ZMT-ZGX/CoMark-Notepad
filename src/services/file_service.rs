use std::path::PathBuf;

use axum::extract::Multipart;
use axum::http::StatusCode;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use crate::config::Config;
use crate::db::SqliteDb;
use crate::error::AppError;
use crate::services::pad_service::PadService;
use crate::services::storage_quota::StorageQuota;
use crate::types::{FileInfo, Pad, WsServerMessage};
use crate::utils::auth::{can_access_pad, can_manage_pad, can_modify_file, resolve_file_owner};
use crate::utils::crypto::generate_id;
use crate::utils::file::{
    download_basename, format_bytes, resolve_safe_file_path, safe_disk_name, safe_unlink,
};
use crate::utils::now_ms;
use crate::ws::broadcast::Broadcast;

fn is_public_pad(pad: &Pad) -> bool {
    pad.owner_user_id.is_none() && pad.creator_code.is_none()
}

struct UploadTempGuard {
    part_path: Option<PathBuf>,
    final_path: Option<PathBuf>,
    committed: bool,
}

impl UploadTempGuard {
    fn new() -> Self {
        Self {
            part_path: None,
            final_path: None,
            committed: false,
        }
    }

    async fn cleanup_now(&mut self) {
        if let Some(p) = self.part_path.take() {
            safe_unlink(p).await;
        }
        if !self.committed {
            if let Some(f) = self.final_path.take() {
                safe_unlink(f).await;
            }
        }
    }
}

impl Drop for UploadTempGuard {
    fn drop(&mut self) {
        // Best-effort synchronous cleanup if future is cancelled (e.g. client abort).
        if let Some(p) = self.part_path.take() {
            let _ = std::fs::remove_file(p);
        }
        if !self.committed {
            if let Some(f) = self.final_path.take() {
                let _ = std::fs::remove_file(f);
            }
        }
    }
}

#[derive(Clone)]
pub struct FileService {
    db: SqliteDb,
    broadcast: Broadcast,
    pad_service: PadService,
    storage_quota: StorageQuota,
    max_file_bytes: u64,
}

const MAX_MULTIPART_DRAIN_BYTES: usize = 256 * 1024;

async fn drain_field_chunks(
    field: &mut axum::extract::multipart::Field<'_>,
    max_bytes: usize,
) -> usize {
    let mut drained = 0usize;
    while drained < max_bytes {
        match field.chunk().await {
            Ok(Some(c)) => drained = drained.saturating_add(c.len()),
            _ => break,
        }
    }
    drained
}

async fn drain_multipart_tail(multipart: &mut Multipart, already_drained: usize, max_bytes: usize) {
    let mut drained = already_drained;
    while drained < max_bytes {
        match multipart.next_field().await {
            Ok(Some(mut field)) => {
                drained = drained.saturating_add(
                    drain_field_chunks(&mut field, max_bytes.saturating_sub(drained)).await,
                );
            }
            _ => break,
        }
    }
}

impl FileService {
    pub fn new(
        db: SqliteDb,
        broadcast: Broadcast,
        pad_service: PadService,
        storage_quota: StorageQuota,
        config: &Config,
    ) -> Self {
        Self {
            db,
            broadcast,
            pad_service,
            storage_quota,
            max_file_bytes: config.max_file_bytes,
        }
    }

    pub fn get_file_by_id(&self, file_id: &str) -> Option<FileInfo> {
        self.db.find_file_by_id(file_id)
    }

    fn has_valid_unlock_token(&self, tokens: &[String], pad_id: i64) -> bool {
        tokens
            .iter()
            .any(|t| self.pad_service.is_valid_unlock_token(Some(t), pad_id))
    }

    fn can_access_pad(&self, user_id: Option<&str>, pad: &Pad) -> bool {
        can_access_pad(user_id, pad, |o, u| self.db.has_access_grant(o, u))
    }

    pub async fn upload(
        &self,
        user_id: Option<&str>,
        unlock_tokens: &[String],
        content_type: &str,
        mut multipart: Multipart,
    ) -> Result<FileInfo, AppError> {
        if !content_type
            .to_ascii_lowercase()
            .starts_with("multipart/form-data")
        {
            drain_multipart_tail(&mut multipart, 0, MAX_MULTIPART_DRAIN_BYTES).await;
            return Err(AppError::bad_request("multipart/form-data required"));
        }

        let mut exclude_ws_id: Option<String> = None;
        let mut pad_id_field: Option<i64> = None;
        let mut file_info: Option<FileInfo> = None;
        let mut guard = UploadTempGuard::new();
        let mut parts_count = 0usize;
        let mut fields_count = 0usize;
        let mut files_count = 0usize;
        let mut file_seen = false;

        while let Some(mut field) = multipart
            .next_field()
            .await
            .map_err(|_| AppError::bad_request("Invalid multipart form data"))?
        {
            parts_count += 1;
            if parts_count > 9 {
                guard.cleanup_now().await;
                let d = drain_field_chunks(&mut field, MAX_MULTIPART_DRAIN_BYTES).await;
                drop(field);
                drain_multipart_tail(&mut multipart, d, MAX_MULTIPART_DRAIN_BYTES).await;
                return Err(AppError::message_only(
                    StatusCode::BAD_REQUEST,
                    "Too many form parts",
                ));
            }
            let name = field.name().unwrap_or("").to_string();
            let is_file = field.file_name().is_some();

            if !is_file {
                fields_count += 1;
                if fields_count > 8 {
                    guard.cleanup_now().await;
                    let d = drain_field_chunks(&mut field, MAX_MULTIPART_DRAIN_BYTES).await;
                    drop(field);
                    drain_multipart_tail(&mut multipart, d, MAX_MULTIPART_DRAIN_BYTES).await;
                    return Err(AppError::message_only(
                        StatusCode::BAD_REQUEST,
                        "Too many form fields",
                    ));
                }
                let mut buf = Vec::new();
                while let Some(chunk) = field
                    .chunk()
                    .await
                    .map_err(|_| AppError::bad_request("Invalid multipart form data"))?
                {
                    if buf.len().saturating_add(chunk.len()) > 4096 {
                        guard.cleanup_now().await;
                        let d = drain_field_chunks(&mut field, MAX_MULTIPART_DRAIN_BYTES).await;
                        drop(field);
                        drain_multipart_tail(&mut multipart, d, MAX_MULTIPART_DRAIN_BYTES).await;
                        return Err(AppError::bad_request("Invalid multipart form data"));
                    }
                    buf.extend_from_slice(&chunk);
                }
                let text = String::from_utf8(buf)
                    .map_err(|_| AppError::bad_request("Invalid multipart form data"))?;
                if name == "_wsId" {
                    exclude_ws_id = Some(text);
                } else if name == "padId" {
                    // Match JS `Number(value) || null`: empty / "0" / non-numeric -> None (default pad),
                    // while negative or fractional non-zero numbers stay non-null and fail with 404.
                    let trimmed = text.trim();
                    pad_id_field = if trimmed.is_empty() {
                        None
                    } else if let Ok(num) = trimmed.parse::<f64>() {
                        if num.is_finite() && num != 0.0 {
                            if num.fract() == 0.0 && num > 0.0 && num <= 9_007_199_254_740_991.0 {
                                Some(num as i64)
                            } else {
                                Some(-1)
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                }
                continue;
            }

            files_count += 1;
            if files_count > 1 {
                guard.cleanup_now().await;
                let d = drain_field_chunks(&mut field, MAX_MULTIPART_DRAIN_BYTES).await;
                drop(field);
                drain_multipart_tail(&mut multipart, d, MAX_MULTIPART_DRAIN_BYTES).await;
                return Err(AppError::message_only(
                    StatusCode::BAD_REQUEST,
                    "Only one file allowed",
                ));
            }
            if name != "file" || file_seen {
                guard.cleanup_now().await;
                let d = drain_field_chunks(&mut field, MAX_MULTIPART_DRAIN_BYTES).await;
                drop(field);
                drain_multipart_tail(&mut multipart, d, MAX_MULTIPART_DRAIN_BYTES).await;
                return Err(AppError::message_only(
                    StatusCode::BAD_REQUEST,
                    "file required",
                ));
            }
            file_seen = true;

            let raw_filename = field.file_name().unwrap_or("");
            let original_name = download_basename(Some(raw_filename), "");
            if original_name.is_empty() {
                guard.cleanup_now().await;
                let d = drain_field_chunks(&mut field, MAX_MULTIPART_DRAIN_BYTES).await;
                drop(field);
                drain_multipart_tail(&mut multipart, d, MAX_MULTIPART_DRAIN_BYTES).await;
                return Err(AppError::message_only(
                    StatusCode::BAD_REQUEST,
                    "file required",
                ));
            }

            // Early access check when padId precedes file part.
            if let Some(pid) = pad_id_field {
                if let Some(early_pad) = self.db.find_pad_by_id(pid) {
                    if !self.can_access_pad(user_id, &early_pad) {
                        guard.cleanup_now().await;
                        let d = drain_field_chunks(&mut field, MAX_MULTIPART_DRAIN_BYTES).await;
                        drop(field);
                        drain_multipart_tail(&mut multipart, d, MAX_MULTIPART_DRAIN_BYTES).await;
                        return Err(AppError::message_only(
                            StatusCode::FORBIDDEN,
                            "Access denied",
                        ));
                    }
                }
            }

            let id = generate_id();
            let filename = safe_disk_name(&id, &original_name, None);
            let final_path = self.db.files_dir.join(&filename);
            let part_path = self.db.files_dir.join(format!("{filename}.part"));
            guard.part_path = Some(part_path.clone());
            guard.final_path = Some(final_path.clone());

            let mime_type = field
                .content_type()
                .unwrap_or("application/octet-stream")
                .to_lowercase();

            let base_global_used = self.storage_quota.used(self.db.sum_file_bytes(None));
            let mut size = 0u64;

            let mut out_file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&part_path)
                .await
                .map_err(|err| {
                    tracing::error!(error = %err, "Failed to open upload temp file");
                    AppError::message_only(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Failed to save upload",
                    )
                })?;

            while let Some(chunk) = field.chunk().await.map_err(|_| {
                AppError::message_only(StatusCode::BAD_REQUEST, "Invalid multipart form data")
            })? {
                size = size.saturating_add(chunk.len() as u64);
                if size > self.max_file_bytes {
                    drop(out_file);
                    guard.cleanup_now().await;
                    return Err(AppError::message_only(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        format!("File too large (max {})", format_bytes(self.max_file_bytes)),
                    ));
                }
                if base_global_used.saturating_add(size) > self.storage_quota.max_total_bytes() {
                    drop(out_file);
                    guard.cleanup_now().await;
                    return Err(AppError::message_only(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "Storage quota exceeded",
                    ));
                }
                if let Err(err) = out_file.write_all(&chunk).await {
                    tracing::error!(error = %err, "Failed to write upload chunk");
                    drop(out_file);
                    guard.cleanup_now().await;
                    return Err(AppError::message_only(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Failed to save upload",
                    ));
                }
            }
            if let Err(err) = out_file.flush().await {
                tracing::error!(error = %err, "Failed to flush upload temp file");
                drop(out_file);
                guard.cleanup_now().await;
                return Err(AppError::message_only(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to save upload",
                ));
            }
            drop(out_file);

            file_info = Some(FileInfo {
                id,
                filename,
                original_name,
                size,
                mime_type,
                created_at: now_ms(),
                owner_user_id: None,
                pad_id: Some(1),
            });
        }

        let Some(mut info) = file_info else {
            guard.cleanup_now().await;
            let _ = file_seen;
            return Err(AppError::message_only(
                StatusCode::BAD_REQUEST,
                "file required",
            ));
        };

        // Authoritative target pad resolution, ACL, and lock check BEFORE rename.
        let target_pad_id =
            pad_id_field.unwrap_or_else(|| self.db.find_all_pad_meta().first().map_or(1, |p| p.id));
        let Some(target_pad) = self.db.find_pad_by_id(target_pad_id) else {
            guard.cleanup_now().await;
            return Err(AppError::message_only(
                StatusCode::NOT_FOUND,
                "Pad not found",
            ));
        };
        if !self.can_access_pad(user_id, &target_pad) {
            guard.cleanup_now().await;
            return Err(AppError::message_only(
                StatusCode::FORBIDDEN,
                "Access denied",
            ));
        }
        if target_pad.password.is_some()
            && !self.has_valid_unlock_token(unlock_tokens, target_pad.id)
        {
            guard.cleanup_now().await;
            return Err(AppError::message_only(StatusCode::FORBIDDEN, "Pad locked"));
        }

        let quota_owner = resolve_file_owner(user_id, Some(&target_pad));
        let mut quota_res =
            match self
                .storage_quota
                .reserve_checked(&self.db, info.size, quota_owner.as_deref())
            {
                Ok(r) => r,
                Err(err) => {
                    guard.cleanup_now().await;
                    return Err(AppError::message_only(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        err.to_string(),
                    ));
                }
            };

        let (part_path, final_path) = match (guard.part_path.clone(), guard.final_path.clone()) {
            (Some(p), Some(f)) => (p, f),
            _ => {
                guard.cleanup_now().await;
                return Err(AppError::message_only(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Upload target missing",
                ));
            }
        };

        if let Err(err) = tokio::fs::rename(&part_path, &final_path).await {
            tracing::error!(error = %err, "Failed to finalize upload");
            guard.cleanup_now().await;
            return Err(AppError::message_only(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to save upload",
            ));
        }
        guard.part_path = None;

        // Re-check pad existence, access, and lock synchronously after async rename.
        let Some(confirmed_pad) = self.db.find_pad_by_id(target_pad_id) else {
            guard.cleanup_now().await;
            return Err(AppError::message_only(
                StatusCode::NOT_FOUND,
                "Pad not found",
            ));
        };
        if !self.can_access_pad(user_id, &confirmed_pad) {
            guard.cleanup_now().await;
            return Err(AppError::message_only(
                StatusCode::FORBIDDEN,
                "Access denied",
            ));
        }
        if confirmed_pad.password.is_some()
            && !self.has_valid_unlock_token(unlock_tokens, confirmed_pad.id)
        {
            guard.cleanup_now().await;
            return Err(AppError::message_only(StatusCode::FORBIDDEN, "Pad locked"));
        }

        info.owner_user_id = quota_owner;
        info.pad_id = Some(target_pad_id);

        if let Err(err) = self.db.create_file(&info) {
            tracing::error!(error = %err, "Failed to save upload metadata");
            guard.cleanup_now().await;
            return Err(AppError::message_only(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to save upload",
            ));
        }
        guard.committed = true;
        quota_res.release();

        let msg = WsServerMessage::FileAdded {
            pad_id: target_pad_id,
            file: info.clone(),
        };
        if info.owner_user_id.is_some() {
            self.broadcast.to_pad(
                target_pad_id,
                &msg,
                exclude_ws_id.as_deref(),
                Some(|ws: &crate::ws::connections::ClientHandle| ws.user_id.is_some()),
            );
        } else {
            self.broadcast.to_pad(
                target_pad_id,
                &msg,
                exclude_ws_id.as_deref(),
                None::<fn(&_) -> bool>,
            );
        }

        Ok(info)
    }

    pub fn download_file(
        &self,
        user_id: Option<&str>,
        file_id: &str,
        unlock_tokens: &[String],
    ) -> Result<(FileInfo, PathBuf), AppError> {
        let file = self
            .db
            .find_file_by_id(file_id)
            .ok_or_else(|| AppError::not_found("File not found"))?;
        if !self.pad_service.can_access_file(user_id, &file) {
            return Err(AppError::not_found("File not found"));
        }
        let pad_id = file
            .pad_id
            .ok_or_else(|| AppError::not_found("File not found"))?;
        let pad = self
            .db
            .find_pad_by_id(pad_id)
            .ok_or_else(|| AppError::not_found("File not found"))?;
        if pad.password.is_some() && !self.has_valid_unlock_token(unlock_tokens, pad.id) {
            return Err(AppError::forbidden("Pad locked"));
        }
        let filepath = resolve_safe_file_path(&self.db.files_dir, &file.filename)?;
        Ok((file, filepath))
    }

    pub async fn delete_file(
        &self,
        user_id: Option<&str>,
        is_admin: bool,
        file_id: &str,
        exclude_ws_id: Option<&str>,
    ) -> Result<Value, AppError> {
        let file = self
            .db
            .find_file_by_id(file_id)
            .ok_or_else(|| AppError::not_found("File not found"))?;
        let pad_id = file
            .pad_id
            .ok_or_else(|| AppError::not_found("File not found"))?;
        let pad = self
            .db
            .find_pad_by_id(pad_id)
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        if !can_modify_file(user_id, is_admin, &file, &pad) {
            return Err(AppError::forbidden("Access denied"));
        }
        let filepath = resolve_safe_file_path(&self.db.files_dir, &file.filename)?;
        self.db.remove_file(file_id)?;
        safe_unlink(filepath).await;
        let msg = WsServerMessage::FileDeleted {
            pad_id,
            file_id: file_id.to_string(),
        };
        self.broadcast
            .to_pad(pad_id, &msg, exclude_ws_id, None::<fn(&_) -> bool>);
        Ok(json!({ "ok": true }))
    }

    pub async fn clear_files(
        &self,
        user_id: Option<&str>,
        is_admin: bool,
        pad_id: i64,
        exclude_ws_id: Option<&str>,
    ) -> Result<Value, AppError> {
        let pad = self
            .db
            .find_pad_by_id(pad_id)
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        let pad_is_public = is_public_pad(&pad);
        if !pad_is_public {
            if !can_manage_pad(user_id, is_admin, &pad) {
                return Err(AppError::forbidden("Access denied"));
            }
        } else if user_id.is_none() && !is_admin {
            return Err(AppError::forbidden("Access denied"));
        }

        let mut to_delete = self.db.find_files_by_pad_id(pad_id);
        if pad_is_public && !is_admin {
            to_delete
                .retain(|f| f.owner_user_id.is_none() || f.owner_user_id.as_deref() == user_id);
        }
        if !to_delete.is_empty() {
            let ids: Vec<String> = to_delete.iter().map(|f| f.id.clone()).collect();
            self.db.remove_files_many(&ids)?;
        }
        for file in &to_delete {
            let msg = WsServerMessage::FileDeleted {
                pad_id,
                file_id: file.id.clone(),
            };
            self.broadcast
                .to_pad(pad_id, &msg, exclude_ws_id, None::<fn(&_) -> bool>);
        }
        let cleared = to_delete.len();
        for file in to_delete {
            if let Ok(path) = resolve_safe_file_path(&self.db.files_dir, &file.filename) {
                safe_unlink(path).await;
            }
        }
        Ok(json!({ "ok": true, "cleared": cleared }))
    }
}
