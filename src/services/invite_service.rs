use serde_json::{json, Value};

use crate::db::invitations::AddGrantError;
use crate::db::SqliteDb;
use crate::error::AppError;
use crate::types::{AccessGrant, Invitation};
use crate::utils::crypto::generate_invite_token;
use crate::utils::now_ms;
use crate::ws::connections::WsHub;

#[derive(Clone)]
pub struct InviteService {
    db: SqliteDb,
    hub: WsHub,
}

impl InviteService {
    pub fn new(db: SqliteDb, hub: WsHub) -> Self {
        Self { db, hub }
    }

    pub fn create(
        &self,
        user_id: &str,
        max_uses: i64,
        expires_in_hours: f64,
    ) -> Result<Value, AppError> {
        let token = generate_invite_token();
        let normalized_max = if max_uses > 0 { max_uses } else { 0 };
        let expires_at = if expires_in_hours > 0.0 {
            Some(now_ms() + (expires_in_hours * 3_600_000.0) as i64)
        } else {
            None
        };
        let invite = Invitation {
            token: token.clone(),
            creator_code: Some(user_id.to_string()),
            max_uses: normalized_max,
            use_count: 0,
            expires_at,
            created_at: now_ms(),
        };
        self.db.create_invitation(&invite)?;
        let expires_val = if expires_in_hours > 0.0 {
            if expires_in_hours.fract() == 0.0
                && expires_in_hours >= i64::MIN as f64
                && expires_in_hours <= i64::MAX as f64
            {
                Value::from(expires_in_hours as i64)
            } else {
                Value::from(expires_in_hours)
            }
        } else {
            Value::Null
        };
        Ok(json!({
            "token": token,
            "maxUses": max_uses,
            "expiresInHours": expires_val,
        }))
    }

    pub fn redeem(&self, user_id: &str, token: &str) -> Result<Value, AppError> {
        let invite = self
            .db
            .find_invitation_by_token(token)
            .ok_or_else(|| AppError::not_found("Invalid invitation token"))?;
        if let Some(exp) = invite.expires_at {
            if now_ms() > exp {
                return Err(AppError::gone("Invitation expired"));
            }
        }
        if invite.max_uses > 0 && invite.use_count >= invite.max_uses {
            return Err(AppError::gone("Invitation fully redeemed"));
        }
        let creator = invite.creator_code.as_deref().unwrap_or("");
        if creator == user_id {
            return Err(AppError::bad_request("Cannot redeem your own invitation"));
        }
        if self.db.has_access_grant(creator, user_id) {
            return Err(AppError::conflict("Already have access from this inviter"));
        }
        let grant = AccessGrant {
            invite_token: token.to_string(),
            grantor_code: Some(creator.to_string()),
            grantee_code: Some(user_id.to_string()),
            granted_at: now_ms(),
        };
        match self.db.add_access_grant(&grant) {
            Ok(()) => Ok(json!({ "ok": true, "grantorCode": creator })),
            Err(AddGrantError::LimitReached) => Err(AppError::gone("Invitation fully redeemed")),
            Err(AddGrantError::AlreadyExists) => {
                Err(AppError::conflict("Already have access from this inviter"))
            }
            Err(AddGrantError::Db(e)) => Err(e),
        }
    }

    pub fn list(&self, user_id: &str) -> Value {
        json!({
            "created": self.db.list_invitations_by_creator(user_id),
            "received": self.db.list_grants_by_grantee(user_id),
        })
    }

    pub fn delete(&self, user_id: &str, token: &str) -> Result<Value, AppError> {
        let invite = self
            .db
            .find_invitation_by_token(token)
            .ok_or_else(|| AppError::not_found("Token not found"))?;
        if invite.creator_code.as_deref() != Some(user_id) {
            return Err(AppError::forbidden("Not your invitation"));
        }
        let revoked_grants = self
            .db
            .remove_invitation(token)?
            .ok_or_else(|| AppError::not_found("Token not found"))?;
        self.close_revoked_clients(user_id);
        Ok(json!({ "ok": true, "revokedGrants": revoked_grants }))
    }

    pub fn close_revoked_clients(&self, owner_user_id: &str) {
        let pads = self.db.find_all_pad_meta();
        for pad in pads {
            if pad.owner_user_id.as_deref() != Some(owner_user_id) {
                continue;
            }
            for client in self.hub.get_pad_clients(pad.id) {
                if client.user_id.as_deref() == Some(owner_user_id) {
                    continue;
                }
                if let Some(ref uid) = client.user_id {
                    if self.db.has_access_grant(owner_user_id, uid) {
                        continue;
                    }
                }
                client.safe_close(4401, "Access revoked");
            }
        }
    }
}
