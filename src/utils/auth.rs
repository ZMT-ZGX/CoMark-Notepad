use crate::types::{FileInfo, Pad};

pub fn can_access_pad<F>(user_id: Option<&str>, pad: &Pad, has_access_grant: F) -> bool
where
    F: FnOnce(&str, &str) -> bool,
{
    let Some(owner) = pad.owner_user_id.as_deref() else {
        return true; // public pad
    };
    let Some(uid) = user_id else {
        return false;
    };
    if owner == uid {
        return true;
    }
    has_access_grant(owner, uid)
}

pub fn can_access_file<P, F>(
    user_id: Option<&str>,
    file: &FileInfo,
    find_pad_by_id: P,
    has_access_grant: F,
) -> bool
where
    P: FnOnce(i64) -> Option<Pad>,
    F: FnOnce(&str, &str) -> bool,
{
    let Some(owner) = file.owner_user_id.as_deref() else {
        return true; // public file
    };
    let Some(uid) = user_id else {
        return false;
    };
    if owner == uid {
        return true;
    }
    if let Some(pad_id) = file.pad_id {
        if let Some(pad) = find_pad_by_id(pad_id) {
            return can_access_pad(Some(uid), &pad, has_access_grant);
        }
    }
    false
}

pub fn can_manage_pad(user_id: Option<&str>, is_admin: bool, pad: &Pad) -> bool {
    if let Some(owner) = pad.owner_user_id.as_deref() {
        return user_id == Some(owner) || is_admin;
    }
    if let Some(creator) = pad.creator_code.as_deref() {
        return user_id == Some(creator) || is_admin;
    }
    // Pad has no owner and no creator — only admins can manage
    is_admin
}

pub fn resolve_file_owner(user_id: Option<&str>, pad: Option<&Pad>) -> Option<String> {
    if let Some(p) = pad {
        if let Some(owner) = p.owner_user_id.as_deref() {
            return Some(owner.to_string());
        }
    }
    user_id.map(|s| s.to_string())
}

/// Destructive file operations (delete / convert): permitted for pad managers,
/// the file's owner, or any authenticated user for unowned legacy uploads.
pub fn can_modify_file(user_id: Option<&str>, is_admin: bool, file: &FileInfo, pad: &Pad) -> bool {
    if can_manage_pad(user_id, is_admin, pad) {
        return true;
    }
    if let Some(owner) = file.owner_user_id.as_deref() {
        return user_id == Some(owner);
    }
    pad.owner_user_id.is_none() && user_id.is_some()
}
