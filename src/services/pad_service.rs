use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::config::{Config, MAX_PAD_TEXT_UTF16_LEN};
use crate::db::pads::PadMetaPatch;
use crate::db::SqliteDb;
use crate::error::AppError;
use crate::services::version_service::VersionService;
use crate::types::{
    FileInfo, Pad, PadMeta, PadRevisionDetailResponse, PadRevisionMetaResponse, SearchResult,
    StatePad, TrashPad, WsServerMessage,
};
use crate::utils::auth::{can_access_file, can_access_pad, can_manage_pad};
use crate::utils::crypto::{generate_id, hash_password, verify_password};
use crate::utils::dmp::DiffMatchPatch;
use crate::utils::file::{resolve_safe_file_path, safe_unlink};
use crate::utils::now_ms;
use crate::utils::ot_rebase::rebase_disjoint;
use crate::utils::pad_title::{
    derive_pad_title, normalize_folder, normalize_pad_title, normalize_tags, title_length,
    TITLE_MAX,
};
use crate::ws::broadcast::Broadcast;
use crate::ws::connections::WsHub;

const MAX_RECENT_VERSIONS: usize = 16;
const MAX_UNLOCK_TOKENS: usize = 10_000;
const MAX_PATCH_RECEIPTS: usize = 10_000;
const PATCH_RECEIPT_TTL_MS: i64 = 24 * 60 * 60 * 1000;
const DAY_MS: i64 = 86_400_000;

struct UnlockEntry {
    pad_id: i64,
    expires: i64,
    seq: u64,
}

struct PatchReceipt {
    result_version: i64,
    expires: i64,
}

struct RecentVersionMap {
    order: VecDeque<i64>,
    by_version: HashMap<i64, String>,
}

impl RecentVersionMap {
    fn new() -> Self {
        Self {
            order: VecDeque::new(),
            by_version: HashMap::new(),
        }
    }

    fn insert(&mut self, version: i64, text: String) {
        if self.by_version.contains_key(&version) {
            self.order.retain(|&v| v != version);
        }
        self.by_version.insert(version, text);
        self.order.push_back(version);
        while self.order.len() > MAX_RECENT_VERSIONS {
            if let Some(oldest) = self.order.pop_front() {
                self.by_version.remove(&oldest);
            }
        }
    }

    fn get(&self, version: i64) -> Option<&str> {
        self.by_version.get(&version).map(String::as_str)
    }
}

struct PadServiceInner {
    unlock_tokens: HashMap<String, UnlockEntry>,
    unlock_order: VecDeque<(String, u64)>,
    next_unlock_seq: u64,
    patch_receipts: HashMap<String, PatchReceipt>,
    receipt_order: VecDeque<(String, i64)>,
    recent_versions: HashMap<i64, RecentVersionMap>,
    announced_titles: HashMap<i64, Option<String>>,
    last_title_heads: HashMap<i64, String>,
    title_timers: HashMap<i64, oneshot::Sender<()>>,
    pad_locks: HashMap<i64, Arc<tokio::sync::Mutex<()>>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateResponse {
    pub pads: Vec<StatePad>,
    pub files: Vec<FileInfo>,
    pub user_code: Option<String>,
}

pub enum ApplyPatchResult {
    Ok { pad: Pad, rebased: bool },
    NotFound,
    Denied,
    Locked,
    Nack { reason: &'static str, pad: Pad },
}

pub enum UpdateTextResult {
    Updated(Pad),
    Conflict(Pad),
}

#[derive(Debug, Default)]
pub struct UpdatePadMetaInput {
    pub title: Option<Option<String>>,
    pub folder: Option<Option<String>>,
    pub tags: Option<Vec<String>>,
    pub pinned: Option<bool>,
}

#[derive(Clone)]
pub struct PadService {
    db: SqliteDb,
    broadcast: Broadcast,
    hub: WsHub,
    version_service: VersionService,
    max_pads: usize,
    unlock_token_ttl_ms: i64,
    trash_ttl_days: i64,
    fts_sync_debounce_ms: u64,
    dmp: Arc<DiffMatchPatch>,
    inner: Arc<Mutex<PadServiceInner>>,
}

impl PadService {
    pub fn new(
        db: SqliteDb,
        broadcast: Broadcast,
        hub: WsHub,
        version_service: VersionService,
        config: &Config,
    ) -> Self {
        Self {
            db,
            broadcast,
            hub,
            version_service,
            max_pads: config.max_pads,
            unlock_token_ttl_ms: config.unlock_token_ttl_ms,
            trash_ttl_days: config.trash_ttl_days as i64,
            fts_sync_debounce_ms: config.fts_sync_debounce_ms,
            dmp: Arc::new(DiffMatchPatch::default()),
            inner: Arc::new(Mutex::new(PadServiceInner {
                unlock_tokens: HashMap::new(),
                unlock_order: VecDeque::new(),
                next_unlock_seq: 0,
                patch_receipts: HashMap::new(),
                receipt_order: VecDeque::new(),
                recent_versions: HashMap::new(),
                announced_titles: HashMap::new(),
                last_title_heads: HashMap::new(),
                title_timers: HashMap::new(),
                pad_locks: HashMap::new(),
            })),
        }
    }

    pub fn pad_lock(&self, pad_id: i64) -> Arc<tokio::sync::Mutex<()>> {
        let mut inner = self.inner.lock();
        if !inner.pad_locks.contains_key(&pad_id) && inner.pad_locks.len() >= 2048 {
            inner.pad_locks.retain(|_, v| Arc::strong_count(v) > 1);
        }
        inner
            .pad_locks
            .entry(pad_id)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub fn pad_meta(pad: &Pad) -> PadMeta {
        let has_password = pad.password.is_some();
        if has_password {
            PadMeta {
                id: pad.id,
                has_password: true,
                created_at: pad.created_at,
                owner_user_id: pad.owner_user_id.clone(),
                folder: None,
                tags: None,
                pinned: None,
            }
        } else {
            PadMeta {
                id: pad.id,
                has_password: false,
                created_at: pad.created_at,
                owner_user_id: pad.owner_user_id.clone(),
                folder: Some(pad.folder.clone()),
                tags: Some(pad.tags.clone()),
                pinned: Some(pad.pinned),
            }
        }
    }

    fn title_of(pad: &Pad) -> Option<String> {
        if let Some(ref t) = pad.title {
            if !t.is_empty() {
                return Some(t.clone());
            }
        }
        let source = pad.head.as_deref().unwrap_or(&pad.text);
        derive_pad_title(source)
    }

    fn record_version_snapshot(&self, pad_id: i64, version: i64, text: &str) {
        let mut inner = self.inner.lock();
        inner
            .recent_versions
            .entry(pad_id)
            .or_insert_with(RecentVersionMap::new)
            .insert(version, text.to_string());
    }

    fn clear_recent_versions(&self, pad_id: i64) {
        self.inner.lock().recent_versions.remove(&pad_id);
    }

    pub fn cleanup_expired(&self) {
        let now = now_ms();
        let mut inner = self.inner.lock();
        inner.unlock_tokens.retain(|_, e| now <= e.expires);
        let live_unlocks: HashMap<String, u64> = inner
            .unlock_tokens
            .iter()
            .map(|(k, e)| (k.clone(), e.seq))
            .collect();
        inner
            .unlock_order
            .retain(|(k, seq)| live_unlocks.get(k) == Some(seq));

        inner.patch_receipts.retain(|_, e| now <= e.expires);
        let live_receipts: HashMap<String, i64> = inner
            .patch_receipts
            .iter()
            .map(|(k, e)| (k.clone(), e.expires))
            .collect();
        inner
            .receipt_order
            .retain(|(k, exp)| live_receipts.get(k) == Some(exp));

        inner.pad_locks.retain(|_, v| Arc::strong_count(v) > 1);
    }

    pub fn clear_title_timers(&self) {
        let mut inner = self.inner.lock();
        for (_, tx) in inner.title_timers.drain() {
            let _ = tx.send(());
        }
    }

    fn broadcast_pad_event(&self, owner_user_id: Option<&str>, msg: &WsServerMessage) {
        let owner_owned = owner_user_id.map(|s| s.to_string());
        let db = self.db.clone();
        self.broadcast.to_all(msg, move |client| {
            let Some(ref owner) = owner_owned else {
                return true;
            };
            let Some(ref uid) = client.user_id else {
                return false;
            };
            uid == owner || db.has_access_grant(owner, uid)
        });
    }

    fn announce_title_if_changed(&self, pad: &Pad) {
        if pad.title.is_some() || pad.password.is_some() {
            return;
        }
        let head = crate::utils::crypto::truncate_utf16(&pad.text, 400).to_string();
        let rx = {
            let mut inner = self.inner.lock();
            if inner.last_title_heads.get(&pad.id).map(String::as_str) == Some(head.as_str()) {
                return;
            }
            inner.last_title_heads.insert(pad.id, head.clone());
            let label = derive_pad_title(&head);
            if inner.announced_titles.get(&pad.id) == Some(&label) {
                return;
            }
            inner.announced_titles.insert(pad.id, label);
            if inner.title_timers.contains_key(&pad.id) {
                return;
            }
            let (tx, rx) = oneshot::channel::<()>();
            inner.title_timers.insert(pad.id, tx);
            rx
        };
        let pad_id = pad.id;
        let svc = self.clone();
        let delay = Duration::from_millis(self.fts_sync_debounce_ms);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                tokio::select! {
                    _ = rx => return,
                    _ = tokio::time::sleep(delay) => {}
                }
                svc.inner.lock().title_timers.remove(&pad_id);
                if let Some(latest) = svc.db.find_pad_meta_by_id(pad_id) {
                    if latest.title.is_none() && latest.password.is_none() {
                        let msg = WsServerMessage::PadUpdated {
                            pad: Self::pad_meta(&latest),
                        };
                        svc.broadcast_pad_event(latest.owner_user_id.as_deref(), &msg);
                    }
                }
            });
        } else {
            self.inner.lock().title_timers.remove(&pad_id);
        }
    }

    pub fn create_unlock_token(&self, pad_id: i64) -> String {
        let token = format!("{}{}", generate_id(), generate_id());
        let mut inner = self.inner.lock();
        while inner.unlock_tokens.len() >= MAX_UNLOCK_TOKENS {
            if let Some((oldest, seq)) = inner.unlock_order.pop_front() {
                if inner
                    .unlock_tokens
                    .get(&oldest)
                    .is_some_and(|e| e.seq == seq)
                {
                    inner.unlock_tokens.remove(&oldest);
                }
            } else {
                break;
            }
        }
        let seq = inner.next_unlock_seq;
        inner.next_unlock_seq = inner.next_unlock_seq.wrapping_add(1);
        inner.unlock_order.push_back((token.clone(), seq));
        inner.unlock_tokens.insert(
            token.clone(),
            UnlockEntry {
                pad_id,
                expires: now_ms() + self.unlock_token_ttl_ms,
                seq,
            },
        );
        if inner.unlock_order.len() > MAX_UNLOCK_TOKENS * 2 {
            let live: HashMap<String, u64> = inner
                .unlock_tokens
                .iter()
                .map(|(k, e)| (k.clone(), e.seq))
                .collect();
            inner.unlock_order.retain(|(k, s)| live.get(k) == Some(s));
        }
        token
    }

    pub fn is_valid_unlock_token(&self, token: Option<&str>, pad_id: i64) -> bool {
        let Some(tok) = token.filter(|s| !s.is_empty()) else {
            return false;
        };
        let mut inner = self.inner.lock();
        let Some(entry) = inner.unlock_tokens.get(tok) else {
            return false;
        };
        if now_ms() > entry.expires {
            inner.unlock_tokens.remove(tok);
            return false;
        }
        entry.pad_id == pad_id
    }

    fn revoke_unlock_tokens_for_pad(&self, pad_id: i64) {
        let mut inner = self.inner.lock();
        inner.unlock_tokens.retain(|_, e| e.pad_id != pad_id);
        let live: HashMap<String, u64> = inner
            .unlock_tokens
            .iter()
            .map(|(k, e)| (k.clone(), e.seq))
            .collect();
        inner.unlock_order.retain(|(k, s)| live.get(k) == Some(s));
    }

    pub fn can_access_pad(&self, user_id: Option<&str>, pad: &Pad) -> bool {
        can_access_pad(user_id, pad, |owner, uid| {
            self.db.has_access_grant(owner, uid)
        })
    }

    pub fn can_access_file(&self, user_id: Option<&str>, file: &FileInfo) -> bool {
        can_access_file(
            user_id,
            file,
            |pid| self.db.find_pad_by_id(pid),
            |owner, uid| self.db.has_access_grant(owner, uid),
        )
    }

    pub fn can_manage_pad(&self, user_id: Option<&str>, is_admin: bool, pad: &Pad) -> bool {
        can_manage_pad(user_id, is_admin, pad)
    }

    pub fn get_pad_meta_by_id(&self, pad_id: i64) -> Option<Pad> {
        self.db.find_pad_meta_by_id(pad_id)
    }

    pub fn get_pad(&self, user_id: Option<&str>, pad_id: i64) -> Result<Pad, AppError> {
        let pad = self
            .db
            .find_pad_by_id(pad_id)
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        if !self.can_access_pad(user_id, &pad) {
            return Err(AppError::forbidden("Access denied"));
        }
        Ok(pad)
    }

    pub fn get_state(&self, user_id: Option<&str>, unlock_tokens: &[String]) -> StateResponse {
        let pads = self.db.find_all_pad_meta_with_head();
        let granted_owners = user_id.map(|uid| self.db.list_grantor_codes_by_grantee(uid));

        let accessible: Vec<Pad> = pads
            .into_iter()
            .filter(|p| match p.owner_user_id.as_deref() {
                None => true,
                Some(owner) => match user_id {
                    Some(uid) => {
                        owner == uid
                            || granted_owners
                                .as_ref()
                                .is_some_and(|set| set.contains(owner))
                    }
                    None => false,
                },
            })
            .collect();

        let mut unlocked_ids = Vec::new();
        let mut unlocked_set = HashSet::new();
        for p in &accessible {
            let is_unlocked = p.password.is_none()
                || unlock_tokens
                    .iter()
                    .any(|t| self.is_valid_unlock_token(Some(t), p.id));
            if is_unlocked {
                unlocked_ids.push(p.id);
                unlocked_set.insert(p.id);
            }
        }

        let pad_files = self.db.find_files_by_pad_ids(&unlocked_ids);
        let visible_pad_files: Vec<FileInfo> = if user_id.is_some() {
            pad_files
        } else {
            pad_files
                .into_iter()
                .filter(|f| f.owner_user_id.is_none())
                .collect()
        };

        let orphan_files = self.db.find_files_without_pad();
        let files = if orphan_files.is_empty() {
            visible_pad_files
        } else {
            let visible_orphans: Vec<FileInfo> = orphan_files
                .into_iter()
                .filter(|f| match f.owner_user_id.as_deref() {
                    None => true,
                    Some(owner) => user_id == Some(owner),
                })
                .collect();
            if visible_orphans.is_empty() {
                visible_pad_files
            } else {
                let mut combined = visible_pad_files;
                combined.extend(visible_orphans);
                combined.sort_by_key(|a| std::cmp::Reverse(a.created_at));
                combined
            }
        };

        let state_pads = accessible
            .into_iter()
            .map(|pad| {
                let is_unlocked = unlocked_set.contains(&pad.id);
                let title = if is_unlocked {
                    Self::title_of(&pad)
                } else {
                    None
                };
                StatePad {
                    id: pad.id,
                    has_password: pad.password.is_some(),
                    created_at: pad.created_at,
                    owner_user_id: pad.owner_user_id,
                    title,
                    explicit_title: if is_unlocked { pad.title } else { None },
                    folder: if is_unlocked { pad.folder } else { None },
                    tags: if is_unlocked { pad.tags } else { Vec::new() },
                    pinned: if is_unlocked { pad.pinned } else { false },
                }
            })
            .collect();

        StateResponse {
            pads: state_pads,
            files,
            user_code: user_id.map(|s| s.to_string()),
        }
    }

    pub fn search(
        &self,
        user_id: Option<&str>,
        raw_query: &str,
        unlock_tokens: &[String],
    ) -> Vec<SearchResult> {
        let cleaned: String = raw_query
            .chars()
            .map(|c| {
                let code = c as u32;
                if code <= 0x1F || code == 0x7F {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        let raw: String = cleaned.trim().chars().take(200).collect();
        if raw.is_empty() {
            return Vec::new();
        }

        let granted_owners = user_id.map(|uid| self.db.list_grantor_codes_by_grantee(uid));
        let accessible: Vec<Pad> = self
            .db
            .find_all_pad_meta_with_head()
            .into_iter()
            .filter(|pad| match pad.owner_user_id.as_deref() {
                None => true,
                Some(owner) => match user_id {
                    Some(uid) => {
                        owner == uid
                            || granted_owners
                                .as_ref()
                                .is_some_and(|set| set.contains(owner))
                    }
                    None => false,
                },
            })
            .collect();

        let mut readable: HashMap<i64, Pad> = HashMap::new();
        let mut readable_order: Vec<i64> = Vec::new();
        for pad in &accessible {
            let is_unlocked = pad.password.is_none()
                || unlock_tokens
                    .iter()
                    .any(|t| self.is_valid_unlock_token(Some(t), pad.id));
            if is_unlocked {
                readable_order.push(pad.id);
                readable.insert(pad.id, pad.clone());
            }
        }

        let mut tag_filters: Vec<String> = Vec::new();
        let mut folder_filter: Option<String> = None;
        let mut text_tokens: Vec<String> = Vec::new();
        for token in raw.split_whitespace() {
            if token
                .get(..4)
                .is_some_and(|p| p.eq_ignore_ascii_case("tag:"))
                && token.len() > 4
            {
                let tag = token[4..].trim_start_matches('#').trim().to_lowercase();
                if !tag.is_empty() {
                    tag_filters.push(tag);
                }
                continue;
            }
            if token
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("folder:"))
                && token.len() > 7
            {
                folder_filter = Some(token[7..].trim().to_lowercase());
                continue;
            }
            text_tokens.push(token.to_string());
        }

        let has_meta_filter = !tag_filters.is_empty() || folder_filter.is_some();
        let mut results = Vec::new();

        if !has_meta_filter && raw.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(target_id) = raw.parse::<i64>() {
                if let Some(pad) = accessible.iter().find(|p| p.id == target_id) {
                    let title = if readable.contains_key(&pad.id) {
                        Self::title_of(pad)
                    } else {
                        None
                    };
                    results.push(SearchResult {
                        id: pad.id,
                        title: Some(title),
                        kind: Some("pad-id".to_string()),
                        content: None,
                        snippet: None,
                    });
                }
            }
        }

        let filtered_pads: Vec<&Pad> = readable_order
            .iter()
            .filter_map(|id| readable.get(id))
            .filter(|pad| {
                if !tag_filters.is_empty() {
                    let lower_tags: HashSet<String> =
                        pad.tags.iter().map(|t| t.to_lowercase()).collect();
                    if !tag_filters.iter().all(|tf| lower_tags.contains(tf)) {
                        return false;
                    }
                }
                if let Some(ref ff) = folder_filter {
                    let f = pad.folder.as_deref().unwrap_or("").to_lowercase();
                    if ff == "none" || ff == "未分组" {
                        if !f.is_empty() {
                            return false;
                        }
                    } else if f != *ff {
                        return false;
                    }
                }
                true
            })
            .collect();

        let pad_ids: Vec<i64> = filtered_pads.iter().map(|p| p.id).collect();
        if pad_ids.is_empty() {
            return results;
        }

        if has_meta_filter && text_tokens.is_empty() {
            let mut sorted = filtered_pads;
            sorted.sort_by(|a, b| b.pinned.cmp(&a.pinned).then_with(|| a.id.cmp(&b.id)));
            for pad in sorted.into_iter().take(20) {
                results.push(SearchResult {
                    id: pad.id,
                    title: Some(Self::title_of(pad)),
                    kind: Some("meta-filter".to_string()),
                    content: None,
                    snippet: None,
                });
            }
            return results;
        }

        let words: Vec<String> = text_tokens.into_iter().take(10).collect();
        if words.is_empty() {
            return results;
        }
        let long: Vec<String> = words
            .iter()
            .filter(|w| w.chars().count() >= 3)
            .cloned()
            .collect();
        let short: Vec<String> = words
            .iter()
            .filter(|w| w.chars().count() < 3)
            .cloned()
            .collect();

        let rows = if !long.is_empty() {
            let match_query = long
                .iter()
                .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" AND ");
            match self.db.search_pads(&match_query, &pad_ids, &short) {
                Ok(r) => r,
                Err(err) => {
                    tracing::warn!(error = %err, "FTS5 search failed, returning empty match set");
                    Vec::new()
                }
            }
        } else {
            self.db
                .search_pads_like(&short, &pad_ids)
                .unwrap_or_else(|err| {
                    tracing::warn!(error = %err, "LIKE search failed");
                    Vec::new()
                })
        };

        for r in rows {
            let title = readable.get(&r.id).and_then(Self::title_of);
            results.push(SearchResult {
                id: r.id,
                title: Some(title),
                kind: None,
                content: Some(r.content),
                snippet: Some(r.snippet),
            });
        }
        results
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn apply_patch(
        &self,
        user_id: Option<&str>,
        pad_id: i64,
        patch_text: &str,
        exclude_ws_id: Option<&str>,
        operation_id: Option<&str>,
        base_version: Option<i64>,
        unlock_token: Option<&str>,
    ) -> ApplyPatchResult {
        if self.db.find_pad_meta_by_id(pad_id).is_none() {
            tracing::warn!(pad_id, "applyPatch: pad not found");
            return ApplyPatchResult::NotFound;
        }
        let lock = self.pad_lock(pad_id);
        let _guard = lock.lock().await;

        let Some(pad) = self.db.find_pad_by_id(pad_id) else {
            tracing::warn!(pad_id, "applyPatch: pad not found");
            return ApplyPatchResult::NotFound;
        };
        if !self.can_access_pad(user_id, &pad) {
            tracing::warn!(pad_id, ?user_id, "applyPatch: access denied");
            return ApplyPatchResult::Denied;
        }
        if pad.password.is_some() && !self.is_valid_unlock_token(unlock_token, pad_id) {
            tracing::warn!(
                pad_id,
                ?user_id,
                "applyPatch: pad locked / unlock token invalid"
            );
            return ApplyPatchResult::Locked;
        }

        let receipt_key =
            operation_id.map(|op| format!("{pad_id}:{}:{op}", user_id.unwrap_or("anon")));
        if let Some(ref key) = receipt_key {
            let check = {
                let mut inner = self.inner.lock();
                if let Some(receipt) = inner.patch_receipts.get(key) {
                    if now_ms() <= receipt.expires {
                        Some(receipt.result_version)
                    } else {
                        inner.patch_receipts.remove(key);
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(result_version) = check {
                if pad.text_version == result_version {
                    return ApplyPatchResult::Ok {
                        pad,
                        rebased: false,
                    };
                }
                return ApplyPatchResult::Nack {
                    reason: "version_conflict",
                    pad,
                };
            }
        }

        let Some(base_ver) = base_version else {
            return ApplyPatchResult::Nack {
                reason: "missing_base_version",
                pad,
            };
        };

        let needs_blocking =
            base_ver < pad.text_version || pad.text.len() > 8192 || patch_text.len() > 4096;
        let compute_res: Result<(String, String, bool), &'static str> = if needs_blocking {
            let dmp = self.dmp.clone();
            let patch_owned = patch_text.to_string();
            let pad_text_owned = pad.text.clone();
            let pad_ver = pad.text_version;
            let base_text_opt = if base_ver < pad_ver {
                let inner = self.inner.lock();
                inner
                    .recent_versions
                    .get(&pad_id)
                    .and_then(|m| m.get(base_ver))
                    .map(|s| s.to_string())
            } else {
                None
            };
            match tokio::task::spawn_blocking(move || {
                let patches = match dmp.patch_from_text(&patch_owned) {
                    Ok(p) if !p.is_empty() => p,
                    Ok(_) => return Err("version_conflict"),
                    Err(err) => {
                        tracing::warn!(pad_id, error = %err, "applyPatch: malformed patch");
                        return Err("version_conflict");
                    }
                };
                if pad_ver == base_ver {
                    let (applied, results) = dmp.patch_apply_str(&patches, &pad_text_owned);
                    if results.is_empty()
                        || results.iter().any(|&r| !r)
                        || applied == pad_text_owned
                    {
                        tracing::warn!(pad_id, ?results, "applyPatch: patch_apply failed");
                        return Err("version_conflict");
                    }
                    Ok((applied, patch_owned, false))
                } else if base_ver < pad_ver {
                    let Some(base_text) = base_text_opt else {
                        return Err("version_conflict");
                    };
                    let (client_text, results) = dmp.patch_apply_str(&patches, &base_text);
                    if results.is_empty() || results.iter().any(|&r| !r) || client_text == base_text
                    {
                        return Err("version_conflict");
                    }
                    let Some(transformed) =
                        rebase_disjoint(&dmp, &base_text, &pad_text_owned, &client_text)
                    else {
                        return Err("version_conflict");
                    };
                    Ok((transformed.merged_text, transformed.server_patch_text, true))
                } else {
                    Err("version_conflict")
                }
            })
            .await
            {
                Ok(res) => res,
                Err(join_err) => {
                    tracing::error!(pad_id, error = %join_err, "applyPatch: blocking task failed");
                    Err("version_conflict")
                }
            }
        } else {
            (|| {
                let patches = match self.dmp.patch_from_text(patch_text) {
                    Ok(p) if !p.is_empty() => p,
                    Ok(_) => return Err("version_conflict"),
                    Err(err) => {
                        tracing::warn!(pad_id, error = %err, "applyPatch: malformed patch");
                        return Err("version_conflict");
                    }
                };
                if pad.text_version == base_ver {
                    let (applied, results) = self.dmp.patch_apply_str(&patches, &pad.text);
                    if results.is_empty() || results.iter().any(|&r| !r) || applied == pad.text {
                        tracing::warn!(pad_id, ?results, "applyPatch: patch_apply failed");
                        return Err("version_conflict");
                    }
                    Ok((applied, patch_text.to_string(), false))
                } else {
                    Err("version_conflict")
                }
            })()
        };

        let (next_text, outbound_patch_text, rebased) = match compute_res {
            Ok(v) => v,
            Err(reason) => return ApplyPatchResult::Nack { reason, pad },
        };

        if next_text.encode_utf16().count() > MAX_PAD_TEXT_UTF16_LEN {
            tracing::warn!(
                pad_id,
                length = next_text.encode_utf16().count(),
                "applyPatch: resulting text exceeds 100000 char limit"
            );
            return ApplyPatchResult::Nack {
                reason: "text_too_long",
                pad,
            };
        }

        self.record_version_snapshot(pad_id, pad.text_version, &pad.text);
        let updated = match self.db.update_pad_text(pad_id, &next_text) {
            Ok(Some(p)) => p,
            Ok(None) => {
                tracing::warn!(pad_id, "applyPatch: update_pad_text returned None");
                return ApplyPatchResult::Nack {
                    reason: "version_conflict",
                    pad,
                };
            }
            Err(err) => {
                tracing::warn!(pad_id, error = %err, "applyPatch: db update failed");
                return ApplyPatchResult::Nack {
                    reason: "version_conflict",
                    pad,
                };
            }
        };
        self.version_service.maybe_snapshot(&updated, user_id);
        self.announce_title_if_changed(&updated);

        if let Some(key) = receipt_key {
            let mut inner = self.inner.lock();
            let expires = now_ms() + PATCH_RECEIPT_TTL_MS;
            inner.receipt_order.push_back((key.clone(), expires));
            inner.patch_receipts.insert(
                key,
                PatchReceipt {
                    result_version: updated.text_version,
                    expires,
                },
            );
            while inner.patch_receipts.len() > MAX_PATCH_RECEIPTS {
                if let Some((oldest, exp)) = inner.receipt_order.pop_front() {
                    if inner
                        .patch_receipts
                        .get(&oldest)
                        .is_some_and(|r| r.expires == exp)
                    {
                        inner.patch_receipts.remove(&oldest);
                    }
                } else {
                    break;
                }
            }
            if inner.receipt_order.len() > MAX_PATCH_RECEIPTS * 2 {
                let live: HashMap<String, i64> = inner
                    .patch_receipts
                    .iter()
                    .map(|(k, e)| (k.clone(), e.expires))
                    .collect();
                inner
                    .receipt_order
                    .retain(|(k, exp)| live.get(k) == Some(exp));
            }
        }

        let msg = WsServerMessage::Patch {
            pad_id,
            data: outbound_patch_text,
            text_version: updated.text_version,
            sender_id: exclude_ws_id.map(|s| s.to_string()),
            operation_id: operation_id.map(|s| s.to_string()),
        };
        self.broadcast
            .to_pad(pad_id, &msg, exclude_ws_id, None::<fn(&_) -> bool>);

        ApplyPatchResult::Ok {
            pad: updated,
            rebased,
        }
    }

    pub async fn update_text(
        &self,
        user_id: Option<&str>,
        pad_id: i64,
        text: &str,
        exclude_ws_id: Option<&str>,
        base_version: Option<i64>,
        is_admin: bool,
    ) -> Result<UpdateTextResult, AppError> {
        if self.db.find_pad_meta_by_id(pad_id).is_none() {
            return Err(AppError::not_found("Pad not found"));
        }
        let lock = self.pad_lock(pad_id);
        let _guard = lock.lock().await;
        self.update_text_locked(user_id, pad_id, text, exclude_ws_id, base_version, is_admin)
    }

    fn update_text_locked(
        &self,
        user_id: Option<&str>,
        pad_id: i64,
        text: &str,
        exclude_ws_id: Option<&str>,
        base_version: Option<i64>,
        is_admin: bool,
    ) -> Result<UpdateTextResult, AppError> {
        let pad = self
            .db
            .find_pad_meta_by_id(pad_id)
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        if !is_admin && !self.can_access_pad(user_id, &pad) {
            return Err(AppError::forbidden("Access denied"));
        }
        if base_version.is_none() || base_version != Some(pad.text_version) {
            let full = self.db.find_pad_by_id(pad_id).unwrap_or(pad);
            return Ok(UpdateTextResult::Conflict(full));
        }

        if let Some(prev_full) = self.db.find_pad_by_id(pad_id) {
            self.record_version_snapshot(pad_id, prev_full.text_version, &prev_full.text);
        }

        let updated = self
            .db
            .update_pad_text(pad_id, text)?
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        self.version_service.maybe_snapshot(&updated, user_id);
        self.announce_title_if_changed(&updated);
        let msg = WsServerMessage::TextUpdate {
            pad_id: updated.id,
            text: updated.text.clone(),
            text_version: updated.text_version,
        };
        self.broadcast
            .to_pad(pad_id, &msg, exclude_ws_id, None::<fn(&_) -> bool>);
        Ok(UpdateTextResult::Updated(updated))
    }

    pub fn create_pad(&self, user_id: Option<&str>) -> Result<Pad, AppError> {
        let pad = self
            .db
            .create_pad_checked(user_id, user_id, self.max_pads)?;
        self.version_service.force_snapshot(&pad, user_id)?;
        let msg = WsServerMessage::PadCreated {
            pad: Self::pad_meta(&pad),
        };
        self.broadcast_pad_event(pad.owner_user_id.as_deref(), &msg);
        Ok(pad)
    }

    pub async fn update_pad_meta(
        &self,
        user_id: Option<&str>,
        is_admin: bool,
        pad_id: i64,
        raw_patch: UpdatePadMetaInput,
    ) -> Result<Value, AppError> {
        if self.db.find_pad_meta_by_id(pad_id).is_none() {
            return Err(AppError::not_found("Pad not found"));
        }
        let lock = self.pad_lock(pad_id);
        let _guard = lock.lock().await;

        let pad = self
            .db
            .find_pad_meta_by_id(pad_id)
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        if !self.can_manage_pad(user_id, is_admin, &pad) {
            if user_id.is_none() {
                return Err(AppError::unauthorized("Authentication required"));
            }
            return Err(AppError::forbidden("Access denied"));
        }

        let mut patch = PadMetaPatch::default();
        let mut has_field = false;

        if let Some(raw_title) = raw_patch.title {
            let title = match raw_title {
                None => None,
                Some(ref s) => normalize_pad_title(s)?,
            };
            if let Some(ref t) = title {
                if title_length(t) > TITLE_MAX {
                    return Err(AppError::bad_request(format!(
                        "Title is too long (max {TITLE_MAX} characters)"
                    )));
                }
            }
            patch.title = Some(title);
            has_field = true;
        }
        if let Some(raw_folder) = raw_patch.folder {
            patch.folder = Some(normalize_folder(raw_folder.as_deref())?);
            has_field = true;
        }
        if let Some(raw_tags) = raw_patch.tags {
            patch.tags = Some(normalize_tags(&raw_tags)?);
            has_field = true;
        }
        if let Some(pinned) = raw_patch.pinned {
            patch.pinned = Some(pinned);
            has_field = true;
        }

        if !has_field {
            return Err(AppError::bad_request(
                "At least one metadata field is required",
            ));
        }

        let updated = self
            .db
            .update_pad_meta(pad_id, &patch)?
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        if patch.title.is_some() {
            let mut inner = self.inner.lock();
            inner.announced_titles.remove(&pad_id);
            inner.last_title_heads.remove(&pad_id);
            if let Some(tx) = inner.title_timers.remove(&pad_id) {
                let _ = tx.send(());
            }
        }
        let msg = WsServerMessage::PadUpdated {
            pad: Self::pad_meta(&updated),
        };
        self.broadcast_pad_event(updated.owner_user_id.as_deref(), &msg);
        Ok(json!({
            "ok": true,
            "title": updated.title,
            "folder": updated.folder,
            "tags": updated.tags,
            "pinned": updated.pinned,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn set_password(
        &self,
        user_id: Option<&str>,
        is_admin: bool,
        pad_id: i64,
        new_password: Option<String>,
        current_password: Option<String>,
        unlock_token: Option<String>,
        exclude_ws_id: Option<String>,
    ) -> Result<Value, AppError> {
        let pad = self
            .db
            .find_pad_by_id(pad_id)
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        if !self.can_manage_pad(user_id, is_admin, &pad) {
            if user_id.is_none() {
                return Err(AppError::unauthorized("Authentication required"));
            }
            return Err(AppError::forbidden("Access denied"));
        }

        if let Some(ref existing_hash) = pad.password {
            let has_valid_tok = self.is_valid_unlock_token(unlock_token.as_deref(), pad.id);
            if !has_valid_tok {
                let Some(cur_pw) = current_password.filter(|s| !s.is_empty()) else {
                    return Err(AppError::forbidden("Current password incorrect"));
                };
                if !verify_password(cur_pw, existing_hash.clone()).await {
                    return Err(AppError::forbidden("Current password incorrect"));
                }
            }
        }

        let new_hash = match new_password {
            Some(pw) if !pw.is_empty() => hash_password(pw)
                .await
                .map_err(AppError::internal)?
                .ok_or_else(|| AppError::bad_request("Invalid password"))
                .map(Some)?,
            _ => None,
        };

        let lock = self.pad_lock(pad_id);
        let _guard = lock.lock().await;

        let updated = self
            .db
            .update_pad_password(pad_id, new_hash.as_deref(), Some(pad.password.as_deref()))?
            .ok_or_else(|| {
                if self.db.find_pad_meta_by_id(pad_id).is_some() {
                    AppError::conflict("Pad password changed concurrently")
                } else {
                    AppError::not_found("Pad not found")
                }
            })?;

        self.revoke_unlock_tokens_for_pad(pad_id);
        self.clear_recent_versions(pad_id);

        let clients = self.hub.get_pad_clients(pad_id);
        let new_token = if updated.password.is_some() {
            let tok = self.create_unlock_token(pad_id);
            for client in clients {
                if exclude_ws_id.as_deref() == Some(client.client_id.as_str()) {
                    client.set_unlock_token(Some(tok.clone()));
                    continue;
                }
                client.safe_close(4403, "Pad locked");
            }
            Some(tok)
        } else {
            for client in clients {
                client.set_unlock_token(None);
            }
            None
        };

        let msg = WsServerMessage::PadUpdated {
            pad: Self::pad_meta(&updated),
        };
        self.broadcast_pad_event(updated.owner_user_id.as_deref(), &msg);
        Ok(json!({
            "ok": true,
            "hasPassword": updated.password.is_some(),
            "token": new_token,
        }))
    }

    pub async fn delete_pad(
        &self,
        user_id: Option<&str>,
        is_admin: bool,
        pad_id: i64,
    ) -> Result<Value, AppError> {
        if self.db.find_pad_meta_by_id(pad_id).is_none() {
            return Err(AppError::not_found("Pad not found"));
        }
        let lock = self.pad_lock(pad_id);
        let _guard = lock.lock().await;

        let pad = self
            .db
            .find_pad_by_id(pad_id)
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        if !self.can_manage_pad(user_id, is_admin, &pad) {
            return Err(AppError::forbidden("Access denied"));
        }

        self.version_service.force_snapshot(&pad, user_id)?;
        self.db.soft_delete_pad(pad_id, now_ms())?;
        {
            let mut inner = self.inner.lock();
            inner.recent_versions.remove(&pad_id);
            inner.announced_titles.remove(&pad_id);
            inner.last_title_heads.remove(&pad_id);
            if let Some(tx) = inner.title_timers.remove(&pad_id) {
                let _ = tx.send(());
            }
        }
        self.revoke_unlock_tokens_for_pad(pad_id);

        let msg = WsServerMessage::PadDeleted { pad_id };
        self.broadcast_pad_event(pad.owner_user_id.as_deref(), &msg);
        Ok(json!({ "ok": true, "trashed": true }))
    }

    fn require_manageable_pad(
        &self,
        user_id: Option<&str>,
        is_admin: bool,
        pad_id: i64,
    ) -> Result<Pad, AppError> {
        let pad = self
            .db
            .find_pad_meta_by_id(pad_id)
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        if !self.can_manage_pad(user_id, is_admin, &pad) {
            return Err(AppError::forbidden("Access denied"));
        }
        Ok(pad)
    }

    fn author_name(
        &self,
        author_code: Option<&str>,
        cache: &mut HashMap<String, Option<String>>,
    ) -> Option<String> {
        let code = author_code?;
        if let Some(cached) = cache.get(code) {
            return cached.clone();
        }
        let name = self.db.find_user_by_code(code).and_then(|u| u.display_name);
        cache.insert(code.to_string(), name.clone());
        name
    }

    pub fn list_revisions(
        &self,
        user_id: Option<&str>,
        is_admin: bool,
        pad_id: i64,
    ) -> Result<Vec<PadRevisionMetaResponse>, AppError> {
        self.require_manageable_pad(user_id, is_admin, pad_id)?;
        let rows = self.db.list_revisions(pad_id);
        let mut cache = HashMap::new();
        Ok(rows
            .into_iter()
            .map(|r| {
                let author_name = self.author_name(r.author_code.as_deref(), &mut cache);
                PadRevisionMetaResponse {
                    id: r.id,
                    pad_id: r.pad_id,
                    text_version: r.text_version,
                    author_code: r.author_code,
                    created_at: r.created_at,
                    char_count: r.char_count,
                    author_name,
                }
            })
            .collect())
    }

    pub fn get_revision(
        &self,
        user_id: Option<&str>,
        is_admin: bool,
        pad_id: i64,
        revision_id: i64,
    ) -> Result<PadRevisionDetailResponse, AppError> {
        self.require_manageable_pad(user_id, is_admin, pad_id)?;
        let rev = self.db.find_revision(pad_id, revision_id).ok_or_else(|| {
            AppError::new(
                axum::http::StatusCode::NOT_FOUND,
                "Revision not found",
                "revision-not-found",
            )
        })?;
        let mut cache = HashMap::new();
        let author_name = self.author_name(rev.author_code.as_deref(), &mut cache);
        let char_count = rev.text.encode_utf16().count();
        Ok(PadRevisionDetailResponse {
            id: rev.id,
            pad_id: rev.pad_id,
            text: rev.text,
            text_version: rev.text_version,
            author_code: rev.author_code,
            created_at: rev.created_at,
            author_name,
            char_count,
        })
    }

    pub async fn restore_revision(
        &self,
        user_id: Option<&str>,
        is_admin: bool,
        pad_id: i64,
        revision_id: i64,
        base_version: i64,
        exclude_ws_id: Option<&str>,
    ) -> Result<UpdateTextResult, AppError> {
        if self.db.find_pad_meta_by_id(pad_id).is_none() {
            return Err(AppError::not_found("Pad not found"));
        }
        let lock = self.pad_lock(pad_id);
        let _guard = lock.lock().await;

        let pad = self.require_manageable_pad(user_id, is_admin, pad_id)?;
        let rev = self.db.find_revision(pad_id, revision_id).ok_or_else(|| {
            AppError::new(
                axum::http::StatusCode::NOT_FOUND,
                "Revision not found",
                "revision-not-found",
            )
        })?;
        if pad.text_version != base_version {
            let full = self.db.find_pad_by_id(pad_id).unwrap_or(pad);
            return Ok(UpdateTextResult::Conflict(full));
        }
        let full = self
            .db
            .find_pad_by_id(pad_id)
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        self.version_service.force_snapshot(&full, user_id)?;

        match self.update_text_locked(
            user_id,
            pad_id,
            &rev.text,
            exclude_ws_id,
            Some(base_version),
            is_admin,
        )? {
            UpdateTextResult::Conflict(c) => Ok(UpdateTextResult::Conflict(c)),
            UpdateTextResult::Updated(updated) => {
                self.version_service.force_snapshot(&updated, user_id)?;
                Ok(UpdateTextResult::Updated(updated))
            }
        }
    }

    pub fn list_trash(&self, user_id: Option<&str>, is_admin: bool) -> Vec<TrashPad> {
        let ttl_ms = self.trash_ttl_days * DAY_MS;
        self.db
            .list_trash_meta()
            .into_iter()
            .filter(|row| self.can_manage_pad(user_id, is_admin, &row.pad))
            .map(|row| {
                let p = row.pad;
                let has_pw = p.password.is_some();
                let expires_at = p.deleted_at.map(|d| d + ttl_ms);
                let title = if has_pw { None } else { Self::title_of(&p) };
                TrashPad {
                    id: p.id,
                    created_at: p.created_at,
                    deleted_at: p.deleted_at,
                    expires_at,
                    has_password: has_pw,
                    char_count: row.char_count,
                    title,
                    folder: if has_pw { None } else { p.folder },
                    tags: if has_pw { Vec::new() } else { p.tags },
                    pinned: if has_pw { false } else { p.pinned },
                }
            })
            .collect()
    }

    fn require_trashed_pad(
        &self,
        user_id: Option<&str>,
        is_admin: bool,
        pad_id: i64,
    ) -> Result<Pad, AppError> {
        let row = self
            .db
            .find_trash_pad_meta_by_id(pad_id)
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        if !self.can_manage_pad(user_id, is_admin, &row.pad) {
            return Err(AppError::forbidden("Access denied"));
        }
        if row.pad.deleted_at.is_none() {
            return Err(AppError::new(
                axum::http::StatusCode::CONFLICT,
                "Pad is not in the trash",
                "not-in-trash",
            ));
        }
        Ok(row.pad)
    }

    pub async fn restore_trash_pad(
        &self,
        user_id: Option<&str>,
        is_admin: bool,
        pad_id: i64,
    ) -> Result<Value, AppError> {
        if self.db.find_trash_pad_meta_by_id(pad_id).is_none() {
            return Err(AppError::not_found("Pad not found"));
        }
        let lock = self.pad_lock(pad_id);
        let _guard = lock.lock().await;

        self.require_trashed_pad(user_id, is_admin, pad_id)?;
        let restored = self
            .db
            .restore_pad_checked(pad_id, self.max_pads)?
            .ok_or_else(|| {
                AppError::new(
                    axum::http::StatusCode::CONFLICT,
                    "Pad is not in the trash",
                    "not-in-trash",
                )
            })?;
        self.clear_recent_versions(pad_id);
        let meta = Self::pad_meta(&restored);
        let msg = WsServerMessage::PadRestored { pad: meta.clone() };
        self.broadcast_pad_event(restored.owner_user_id.as_deref(), &msg);
        Ok(json!({ "ok": true, "pad": meta }))
    }

    async fn purge_pad_physically(&self, pad_id: i64) -> Result<(bool, usize), AppError> {
        {
            let mut inner = self.inner.lock();
            if let Some(tx) = inner.title_timers.remove(&pad_id) {
                let _ = tx.send(());
            }
        }
        let (purged, files_to_delete) = self.db.purge_trashed_pad(pad_id)?;
        if !purged {
            return Ok((false, 0));
        }
        for (file_id, _) in &files_to_delete {
            let msg = WsServerMessage::FileDeleted {
                pad_id,
                file_id: file_id.clone(),
            };
            self.broadcast
                .to_pad(pad_id, &msg, None, None::<fn(&_) -> bool>);
        }
        {
            let mut inner = self.inner.lock();
            inner.announced_titles.remove(&pad_id);
            inner.last_title_heads.remove(&pad_id);
            inner.recent_versions.remove(&pad_id);
        }
        let count = files_to_delete.len();
        for (_, filename) in files_to_delete {
            if let Ok(path) = resolve_safe_file_path(&self.db.files_dir, &filename) {
                safe_unlink(path).await;
            }
        }
        Ok((true, count))
    }

    pub async fn purge_trash_pad(
        &self,
        user_id: Option<&str>,
        is_admin: bool,
        pad_id: i64,
    ) -> Result<Value, AppError> {
        if self.db.find_trash_pad_meta_by_id(pad_id).is_none() {
            return Err(AppError::not_found("Pad not found"));
        }
        let lock = self.pad_lock(pad_id);
        let _guard = lock.lock().await;

        let meta = self.require_trashed_pad(user_id, is_admin, pad_id)?;
        let (purged, deleted_files) = self.purge_pad_physically(pad_id).await?;
        if !purged {
            return Err(AppError::new(
                axum::http::StatusCode::CONFLICT,
                "Pad is not in the trash",
                "not-in-trash",
            ));
        }
        let msg = WsServerMessage::PadDeleted { pad_id };
        self.broadcast_pad_event(meta.owner_user_id.as_deref(), &msg);
        Ok(json!({ "ok": true, "deletedFiles": deleted_files }))
    }

    pub async fn purge_expired_trash(&self, ttl_ms: i64) -> usize {
        let expired = self.db.find_expired_trash(ttl_ms);
        let mut purged_count = 0usize;
        for pad_id in expired {
            let lock = self.pad_lock(pad_id);
            let _guard = lock.lock().await;
            match self.purge_pad_physically(pad_id).await {
                Ok((true, _)) => {
                    purged_count += 1;
                    tracing::info!(pad_id, "Trash TTL: purged expired pad");
                }
                Ok((false, _)) => {}
                Err(err) => {
                    tracing::warn!(error = %err, pad_id, "Trash TTL purge failed");
                }
            }
        }
        purged_count
    }

    pub async fn unlock_pad(
        &self,
        user_id: Option<&str>,
        pad_id: i64,
        password: String,
    ) -> Result<Value, AppError> {
        let pad = self
            .db
            .find_pad_by_id(pad_id)
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        if !self.can_access_pad(user_id, &pad) {
            return Err(AppError::forbidden("Access denied"));
        }
        let Some(ref hash) = pad.password else {
            return Ok(json!({ "ok": true, "token": Value::Null }));
        };

        if !verify_password(password, hash.clone()).await {
            return Err(AppError::forbidden("Wrong password"));
        }

        // Re-check after async scrypt to prevent issuing unlock tokens from stale state.
        let latest = self
            .db
            .find_pad_by_id(pad_id)
            .ok_or_else(|| AppError::not_found("Pad not found"))?;
        if !self.can_access_pad(user_id, &latest) {
            return Err(AppError::forbidden("Access denied"));
        }
        if latest.password != pad.password {
            return Err(AppError::forbidden("Wrong password"));
        }

        let token = self.create_unlock_token(pad_id);
        Ok(json!({ "ok": true, "token": token }))
    }
}
