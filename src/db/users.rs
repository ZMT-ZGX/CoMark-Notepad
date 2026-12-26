use rusqlite::{params, OptionalExtension, Row};

use crate::db::{DbInner, SqliteDb};
use crate::error::AppError;
use crate::types::User;
use crate::utils::now_ms;

const KNOWN_USERS_MAX: usize = 10_000;

fn row_to_user(row: &Row<'_>) -> Result<User, rusqlite::Error> {
    Ok(User {
        code: row.get("code")?,
        created_at: row.get("created_at")?,
        display_name: row.get("display_name")?,
    })
}

fn remember_known_user(inner: &mut DbInner, code: &str) {
    if inner.known_users_set.contains(code) {
        return;
    }
    while inner.known_users_order.len() >= KNOWN_USERS_MAX {
        if let Some(oldest) = inner.known_users_order.pop_front() {
            inner.known_users_set.remove(&oldest);
        } else {
            break;
        }
    }
    let s = code.to_string();
    inner.known_users_set.insert(s.clone());
    inner.known_users_order.push_back(s);
}

impl SqliteDb {
    pub fn user_exists(&self, code: &str) -> bool {
        let mut inner = self.inner.lock();
        if inner.known_users_set.contains(code) {
            return true;
        }
        let exists = inner
            .conn
            .as_ref()
            .and_then(|c| {
                c.prepare_cached("SELECT 1 FROM users WHERE code = ?1")
                    .ok()?
                    .query_row(params![code], |_| Ok(()))
                    .optional()
                    .ok()
            })
            .flatten()
            .is_some();
        if exists {
            remember_known_user(&mut inner, code);
        }
        exists
    }

    pub fn create_user(&self, user: &User) -> Result<User, AppError> {
        let mut inner = self.inner.lock();
        let conn = inner
            .conn
            .as_ref()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        let created = if user.created_at > 0 {
            user.created_at
        } else {
            now_ms()
        };
        conn.prepare_cached(
            "INSERT INTO users (code, created_at, display_name) VALUES (?1, ?2, ?3)",
        )
        .map_err(|e| AppError::internal(e.to_string()))?
        .execute(params![user.code, created, user.display_name])
        .map_err(|e| AppError::internal(e.to_string()))?;
        remember_known_user(&mut inner, &user.code);
        Ok(User {
            code: user.code.clone(),
            created_at: created,
            display_name: user.display_name.clone(),
        })
    }

    pub fn find_user_by_code(&self, code: &str) -> Option<User> {
        let inner = self.inner.lock();
        let conn = inner.conn.as_ref()?;
        let res = conn
            .prepare_cached("SELECT * FROM users WHERE code = ?1")
            .ok()?
            .query_row(params![code], row_to_user)
            .optional()
            .ok()?;
        res
    }

    pub fn find_all_users(&self) -> Vec<User> {
        let inner = self.inner.lock();
        let Some(conn) = inner.conn.as_ref() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare("SELECT * FROM users ORDER BY created_at") else {
            return Vec::new();
        };
        stmt.query_map([], row_to_user)
            .map(|iter| iter.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    pub fn set_user_display_name(
        &self,
        code: &str,
        display_name: Option<&str>,
    ) -> Result<bool, AppError> {
        let inner = self.inner.lock();
        let conn = inner
            .conn
            .as_ref()
            .ok_or_else(|| AppError::internal("DB unavailable"))?;
        let cleaned = display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(64).collect::<String>());
        let changes = conn
            .execute(
                "UPDATE users SET display_name = ?1 WHERE code = ?2",
                params![cleaned, code],
            )
            .map_err(|e| AppError::internal(e.to_string()))?;
        Ok(changes > 0)
    }
}
