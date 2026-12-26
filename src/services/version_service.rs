use crate::db::SqliteDb;
use crate::error::AppError;
use crate::types::Pad;
use crate::utils::now_ms;

#[derive(Clone)]
pub struct VersionService {
    db: SqliteDb,
    interval_ms: i64,
    max_version_gap: i64,
    max_revisions_per_pad: usize,
}

impl VersionService {
    pub fn new(
        db: SqliteDb,
        interval_ms: i64,
        max_version_gap: i64,
        max_revisions_per_pad: usize,
    ) -> Self {
        Self {
            db,
            interval_ms,
            max_version_gap,
            max_revisions_per_pad,
        }
    }

    /// Best-effort throttled snapshot after a committed text write.
    /// Never propagates snapshot failures to callers.
    pub fn maybe_snapshot(&self, pad: &Pad, author_code: Option<&str>) {
        let now = now_ms();
        let last_at = pad.last_revision_at.unwrap_or(0);
        let last_version = pad.last_revision_version;
        let time_triggered = now - last_at >= self.interval_ms;
        let gap_triggered = pad.text_version - last_version >= self.max_version_gap;
        if !time_triggered && !gap_triggered {
            return;
        }
        if let Err(err) = self.force_snapshot(pad, author_code) {
            tracing::error!(
                error = %err,
                pad_id = pad.id,
                text_version = pad.text_version,
                "Revision snapshot failed; pad body itself is saved and snapshot will retry on next write"
            );
        }
    }

    pub fn force_snapshot(&self, pad: &Pad, author_code: Option<&str>) -> Result<(), AppError> {
        self.db.write_snapshot(
            pad.id,
            &pad.text,
            pad.text_version,
            author_code,
            self.max_revisions_per_pad,
        )?;
        Ok(())
    }
}
