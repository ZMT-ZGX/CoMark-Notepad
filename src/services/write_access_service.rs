use std::collections::HashMap;

use serde::Serialize;

use crate::config::{Config, WriteAccessMode};
use crate::db::SqliteDb;
use crate::error::AppError;
use crate::types::{WriteAccessStatus, WriteGrant};
use crate::utils::crypto::constant_time_sha256_eq;
use crate::utils::now_ms;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberInfo {
    pub code: String,
    pub display_name: Option<String>,
    pub created_at: i64,
    pub write_access: WriteAccessStatus,
}

#[derive(Clone)]
pub struct WriteAccessService {
    db: SqliteDb,
    mode: WriteAccessMode,
    passphrases: Vec<String>,
    ttl_days: i64,
    renew_threshold_ms: i64,
}

impl WriteAccessService {
    pub fn new(db: SqliteDb, config: &Config) -> Self {
        let ttl_days = config.write_grant_ttl_days as i64;
        let configured_threshold = config.write_grant_renew_threshold_days as i64;
        let renew_threshold_ms = if configured_threshold >= ttl_days {
            (ttl_days * DAY_MS) / 2
        } else {
            configured_threshold * DAY_MS
        };
        Self {
            db,
            mode: config.write_access_mode,
            passphrases: config.write_passphrases.clone(),
            ttl_days,
            renew_threshold_ms,
        }
    }

    pub fn gated(&self) -> bool {
        self.mode == WriteAccessMode::Gated
    }

    pub fn mode_str(&self) -> &'static str {
        self.mode.as_str()
    }

    fn matches_passphrase(&self, candidate: &str) -> (bool, Option<i64>) {
        for entry in &self.passphrases {
            let (phrase, days) = match entry.rfind(':') {
                Some(sep) if sep > 0 => {
                    let suffix = &entry[sep + 1..];
                    if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
                        let parsed = suffix.parse::<i64>().ok();
                        (&entry[..sep], parsed)
                    } else {
                        (entry.as_str(), None)
                    }
                }
                _ => (entry.as_str(), None),
            };
            if constant_time_sha256_eq(candidate, phrase) {
                return (true, days);
            }
        }
        (false, None)
    }

    fn to_status(grant: Option<&WriteGrant>, now: i64) -> WriteAccessStatus {
        let Some(g) = grant else {
            return WriteAccessStatus::denied();
        };
        let permanent = g.expires_at.is_none();
        if let Some(exp) = g.expires_at {
            if exp <= now {
                return WriteAccessStatus::denied();
            }
        }
        let days_remaining = g.expires_at.map(|exp| {
            let rem = ((exp - now) as f64 / DAY_MS as f64).ceil() as i64;
            rem.max(0)
        });
        WriteAccessStatus {
            allowed: true,
            source: Some(g.source.clone()),
            expires_at: g.expires_at,
            permanent,
            days_remaining,
        }
    }

    pub fn status(&self, user_id: Option<&str>, is_admin: bool) -> WriteAccessStatus {
        if !self.gated() {
            return WriteAccessStatus::open();
        }
        if is_admin {
            return WriteAccessStatus::admin();
        }
        let Some(uid) = user_id else {
            return WriteAccessStatus::denied();
        };
        let grant = self.db.find_write_grant(uid);
        Self::to_status(grant.as_ref(), now_ms())
    }

    pub fn redeem(
        &self,
        user_id: Option<&str>,
        passphrase: &str,
    ) -> Result<(bool, WriteAccessStatus), AppError> {
        if !self.gated() || passphrase.is_empty() {
            return Ok((false, WriteAccessStatus::denied()));
        }
        let Some(uid) = user_id else {
            return Ok((false, WriteAccessStatus::denied()));
        };
        let (ok, custom_days) = self.matches_passphrase(passphrase);
        if !ok {
            return Ok((false, WriteAccessStatus::denied()));
        }

        let now = now_ms();
        let existing = self.db.find_write_grant(uid);
        if let Some(ref ex) = existing {
            if ex.expires_at.is_none() {
                return Ok((true, Self::to_status(Some(ex), now)));
            }
        }

        let days = match custom_days {
            Some(d) if d > 0 => d,
            _ => self.ttl_days,
        };
        let candidate_expires_at = now + days * DAY_MS;
        let expires_at = match existing.and_then(|ex| ex.expires_at) {
            Some(existing_exp) if existing_exp > candidate_expires_at => existing_exp,
            _ => candidate_expires_at,
        };
        let grant = WriteGrant {
            user_code: uid.to_string(),
            source: "passphrase".to_string(),
            granted_at: now,
            expires_at: Some(expires_at),
            last_used_at: Some(now),
            granted_by: Some("passphrase".to_string()),
        };
        self.db.upsert_write_grant(&grant)?;
        Ok((true, Self::to_status(Some(&grant), now_ms())))
    }

    pub fn grant_trusted(
        &self,
        target_code: &str,
        admin_code: Option<&str>,
    ) -> Result<WriteGrant, AppError> {
        let grant = WriteGrant {
            user_code: target_code.to_string(),
            source: "admin".to_string(),
            granted_at: now_ms(),
            expires_at: None,
            last_used_at: None,
            granted_by: admin_code.map(|s| s.to_string()),
        };
        self.db.upsert_write_grant(&grant)
    }

    pub fn revoke(&self, target_code: &str) -> Result<bool, AppError> {
        self.db.remove_write_grant(target_code)
    }

    pub fn renew_from_status(&self, user_id: Option<&str>, status: &WriteAccessStatus) {
        if !self.gated() || !status.allowed {
            return;
        }
        let Some(uid) = user_id else {
            return;
        };
        let Some(expires_at) = status.expires_at else {
            return;
        };
        let now = now_ms();
        if expires_at - now > self.renew_threshold_ms {
            return;
        }
        let Some(grant) = self.db.find_write_grant(uid) else {
            return;
        };
        let Some(g_exp) = grant.expires_at else {
            return;
        };
        if g_exp - grant.granted_at < self.ttl_days * DAY_MS - 1000 {
            return;
        }
        self.db
            .touch_write_grant(uid, Some(now + self.ttl_days * DAY_MS));
    }

    pub fn list(&self) -> Vec<MemberInfo> {
        let now = now_ms();
        let grants: HashMap<String, WriteGrant> = self
            .db
            .find_all_write_grants()
            .into_iter()
            .map(|g| (g.user_code.clone(), g))
            .collect();
        self.db
            .find_all_users()
            .into_iter()
            .map(|u| {
                let status = Self::to_status(grants.get(&u.code), now);
                MemberInfo {
                    code: u.code,
                    display_name: u.display_name,
                    created_at: u.created_at,
                    write_access: status,
                }
            })
            .collect()
    }
}
