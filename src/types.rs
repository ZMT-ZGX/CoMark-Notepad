use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pad {
    pub id: i64,
    pub text: String,
    pub text_version: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    pub created_at: i64,
    pub owner_user_id: Option<String>,
    pub creator_code: Option<String>,
    pub deleted_at: Option<i64>,
    pub last_revision_at: Option<i64>,
    pub last_revision_version: i64,
    pub title: Option<String>,
    pub folder: Option<String>,
    pub tags: Vec<String>,
    pub pinned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

/// Broadcast metadata safe for every connected client.
/// Never carries `title`; hides `folder`/`tags`/`pinned` when locked.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PadMeta {
    pub id: i64,
    pub has_password: bool,
    pub created_at: i64,
    pub owner_user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

/// Pad entry inside `GET /api/state`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatePad {
    pub id: i64,
    pub has_password: bool,
    pub created_at: i64,
    pub owner_user_id: Option<String>,
    pub title: Option<String>,
    pub explicit_title: Option<String>,
    pub folder: Option<String>,
    pub tags: Vec<String>,
    pub pinned: bool,
}

#[derive(Debug, Clone)]
pub struct TrashPadRow {
    pub pad: Pad,
    pub char_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashPad {
    pub id: i64,
    pub created_at: i64,
    pub deleted_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub has_password: bool,
    pub char_count: usize,
    pub title: Option<String>,
    pub folder: Option<String>,
    pub tags: Vec<String>,
    pub pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PadRevision {
    pub id: i64,
    pub pad_id: i64,
    pub text: String,
    pub text_version: i64,
    pub author_code: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PadRevisionMeta {
    pub id: i64,
    pub pad_id: i64,
    pub text_version: i64,
    pub author_code: Option<String>,
    pub created_at: i64,
    pub char_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PadRevisionMetaResponse {
    pub id: i64,
    pub pad_id: i64,
    pub text_version: i64,
    pub author_code: Option<String>,
    pub created_at: i64,
    pub char_count: usize,
    pub author_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PadRevisionDetailResponse {
    pub id: i64,
    pub pad_id: i64,
    pub text: String,
    pub text_version: i64,
    pub author_code: Option<String>,
    pub created_at: i64,
    pub author_name: Option<String>,
    pub char_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileInfo {
    pub id: String,
    pub filename: String,
    pub original_name: String,
    pub size: u64,
    pub mime_type: String,
    pub created_at: i64,
    pub owner_user_id: Option<String>,
    pub pad_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub code: String,
    pub created_at: i64,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteAccessStatus {
    pub allowed: bool,
    pub source: Option<String>,
    pub expires_at: Option<i64>,
    pub permanent: bool,
    pub days_remaining: Option<i64>,
}

impl WriteAccessStatus {
    pub fn denied() -> Self {
        Self {
            allowed: false,
            source: None,
            expires_at: None,
            permanent: false,
            days_remaining: None,
        }
    }

    pub fn open() -> Self {
        Self {
            allowed: true,
            source: Some("open".to_string()),
            expires_at: None,
            permanent: true,
            days_remaining: None,
        }
    }

    pub fn admin() -> Self {
        Self {
            allowed: true,
            source: Some("admin".to_string()),
            expires_at: None,
            permanent: true,
            days_remaining: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteGrant {
    pub user_code: String,
    pub source: String,
    pub granted_at: i64,
    pub expires_at: Option<i64>,
    pub last_used_at: Option<i64>,
    pub granted_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Invitation {
    pub token: String,
    pub creator_code: Option<String>,
    pub max_uses: i64,
    pub use_count: i64,
    pub expires_at: Option<i64>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessGrant {
    pub invite_token: String,
    pub grantor_code: Option<String>,
    pub grantee_code: Option<String>,
    pub granted_at: i64,
}

#[derive(Debug, Clone)]
pub struct SearchRow {
    pub id: i64,
    pub content: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum WsServerMessage {
    #[serde(rename_all = "camelCase")]
    Hello {
        ws_id: String,
        pad_id: i64,
        user_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    TextUpdate {
        pad_id: i64,
        text: String,
        text_version: i64,
    },
    #[serde(rename_all = "camelCase")]
    Patch {
        pad_id: i64,
        data: String,
        text_version: i64,
        sender_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        operation_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    PatchAck {
        text_version: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        seq: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        rebased: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    PatchNack {
        pad_id: i64,
        reason: String,
        text: String,
        text_version: i64,
    },
    #[serde(rename_all = "camelCase")]
    FileAdded { pad_id: i64, file: FileInfo },
    #[serde(rename_all = "camelCase")]
    FileDeleted { pad_id: i64, file_id: String },
    #[serde(rename_all = "camelCase")]
    PadCreated { pad: PadMeta },
    #[serde(rename_all = "camelCase")]
    PadDeleted { pad_id: i64 },
    #[serde(rename_all = "camelCase")]
    PadRestored { pad: PadMeta },
    #[serde(rename_all = "camelCase")]
    PadUpdated { pad: PadMeta },
    #[serde(rename_all = "camelCase")]
    OnlineCount { pad_id: i64, count: usize },
    #[serde(rename_all = "camelCase")]
    Presence {
        pad_id: i64,
        ws_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        active: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        line: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        gone: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    PresenceRequest { pad_id: i64 },
    #[serde(rename_all = "camelCase")]
    WriteDenied { pad_id: i64, reason: String },
}
