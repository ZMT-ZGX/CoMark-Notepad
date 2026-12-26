use std::collections::HashSet;

use rusqlite::{params, OptionalExtension, Row};

use crate::db::SqliteDb;
use crate::error::AppError;
use crate::types::{AccessGrant, Invitation};
use crate::utils::now_ms;

fn row_to_invitation(row: &Row<'_>) -> Result<Invitation, rusqlite::Error> {
    Ok(Invitation {
        token: row.get("token")?,
        creator_code: row.get("creator_code")?,
        max_uses: row.get("max_uses")?,
        use_count: row.get("use_count")?,
        expires_at: row.get("expires_at")?,
        created_at: row.get("created_at")?,
    })
}

fn row_to_grant(row: &Row<'_>) -> Result<AccessGrant, rusqlite::Error> {
    Ok(AccessGrant {
        invite_token: row.get("invite_token")?,
        grantor_code: row.get("grantor_code")?,
        grantee_code: row.get("grantee_code")?,
        granted_at: row.get("granted_at")?,
    })
}

pub enum AddGrantError {
    AlreadyExists,
    LimitReached,
    Db(AppError),
}

impl SqliteDb {
    pub fn find_invitation_by_token(&self, token: &str) -> Option<Invitation> {
        let inner = self.inner.lock();
        let conn = inner.conn.as_ref()?;
        let res = conn
            .prepare("SELECT * FROM invitations WHERE token = ?1")
            .ok()?
            .query_row(params![token], row_to_invitation)
            .optional()
            .ok()?;
        res
    }

    pub fn create_invitation(&self, invite: &Invitation) -> Result<Invitation, AppError> {
        let inner = self.inner.lock();
        let conn = inner
            .conn
            .as_ref()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        let created = if invite.created_at > 0 {
            invite.created_at
        } else {
            now_ms()
        };
        conn.execute(
            "INSERT INTO invitations (token, creator_code, max_uses, use_count, expires_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                invite.token,
                invite.creator_code.as_deref().unwrap_or(""),
                invite.max_uses,
                invite.use_count,
                invite.expires_at,
                created,
            ],
        )
        .map_err(|e| AppError::internal(e.to_string()))?;
        Ok(invite.clone())
    }

    pub fn remove_invitation(&self, token: &str) -> Result<Option<usize>, AppError> {
        let mut inner = self.inner.lock();
        let conn = inner
            .conn
            .as_mut()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        let tx = conn
            .transaction()
            .map_err(|e| AppError::internal(e.to_string()))?;
        let grants_before: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM access_grants WHERE invite_token = ?1",
                params![token],
                |r| r.get(0),
            )
            .map_err(|e| AppError::internal(e.to_string()))?;
        let changes = tx
            .execute("DELETE FROM invitations WHERE token = ?1", params![token])
            .map_err(|e| AppError::internal(e.to_string()))?;
        if changes == 0 {
            return Ok(None);
        }
        tx.commit().map_err(|e| AppError::internal(e.to_string()))?;
        Ok(Some(grants_before.max(0) as usize))
    }

    pub fn has_access_grant(&self, grantor_code: &str, grantee_code: &str) -> bool {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return false;
        };
        conn.prepare_cached(
            "SELECT 1 FROM access_grants WHERE grantor_code = ?1 AND grantee_code = ?2 LIMIT 1",
        )
        .ok()
        .and_then(|mut s| {
            s.query_row(params![grantor_code, grantee_code], |_| Ok(()))
                .optional()
                .ok()
        })
        .flatten()
        .is_some()
    }

    pub fn list_grantor_codes_by_grantee(&self, grantee_code: &str) -> HashSet<String> {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return HashSet::new();
        };
        let Ok(mut stmt) =
            conn.prepare_cached("SELECT grantor_code FROM access_grants WHERE grantee_code = ?1")
        else {
            return HashSet::new();
        };
        stmt.query_map(params![grantee_code], |r| r.get::<_, String>(0))
            .map(|iter| iter.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    pub fn add_access_grant(&self, grant: &AccessGrant) -> Result<(), AddGrantError> {
        let mut inner = self.inner.lock();
        let conn = inner
            .conn
            .as_mut()
            .ok_or_else(|| AddGrantError::Db(AppError::internal("DB unavailable")))?;
        let tx = conn
            .transaction()
            .map_err(|e| AddGrantError::Db(AppError::internal(e.to_string())))?;
        let dup: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM access_grants WHERE grantor_code = ?1 AND grantee_code = ?2",
                params![grant.grantor_code, grant.grantee_code],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| AddGrantError::Db(AppError::internal(e.to_string())))?;
        if dup.is_some() {
            return Err(AddGrantError::AlreadyExists);
        }
        let now = now_ms();
        let upd = tx
            .execute(
                "UPDATE invitations SET use_count = use_count + 1
                 WHERE token = ?1
                   AND (expires_at IS NULL OR expires_at >= ?2)
                   AND (max_uses = 0 OR use_count < max_uses)",
                params![grant.invite_token, now],
            )
            .map_err(|e| AddGrantError::Db(AppError::internal(e.to_string())))?;
        if upd == 0 {
            return Err(AddGrantError::LimitReached);
        }
        let granted_at = if grant.granted_at > 0 {
            grant.granted_at
        } else {
            now
        };
        tx.execute(
            "INSERT INTO access_grants (invite_token, grantor_code, grantee_code, granted_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                grant.invite_token,
                grant.grantor_code,
                grant.grantee_code,
                granted_at,
            ],
        )
        .map_err(|e| AddGrantError::Db(AppError::internal(e.to_string())))?;
        tx.commit()
            .map_err(|e| AddGrantError::Db(AppError::internal(e.to_string())))?;
        Ok(())
    }

    pub fn list_invitations_by_creator(&self, creator_code: &str) -> Vec<Invitation> {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare("SELECT * FROM invitations WHERE creator_code = ?1") else {
            return Vec::new();
        };
        stmt.query_map(params![creator_code], row_to_invitation)
            .map(|iter| iter.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    pub fn list_grants_by_grantee(&self, grantee_code: &str) -> Vec<AccessGrant> {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare("SELECT * FROM access_grants WHERE grantee_code = ?1")
        else {
            return Vec::new();
        };
        stmt.query_map(params![grantee_code], row_to_grant)
            .map(|iter| iter.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }
}
