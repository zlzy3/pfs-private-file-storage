//! pfs-store：SQLite Repository、迁移、事务（架构文档 5.2 / 6.4）。
//! 禁止业务规则判断（规则在 pfs-core）。

pub mod repo;
pub mod sqlite;

pub use repo::*;
pub use sqlite::SqliteRepo;

use pfs_core::PfsError;

/// 存储层错误 → PfsError 的统一映射。
pub fn map_db_err(e: sqlx::Error) -> PfsError {
    match &e {
        sqlx::Error::Database(db) => {
            let msg = db.message().to_string();
            if msg.contains("UNIQUE constraint failed") {
                PfsError::Conflict("unique constraint violated".into())
            } else if msg.contains("CHECK constraint failed") {
                PfsError::BadRequest("constraint violated".into())
            } else if msg.contains("FOREIGN KEY constraint failed") {
                PfsError::NotFound("referenced row missing".into())
            } else {
                PfsError::Internal(format!("database error: {msg}"))
            }
        }
        _ => PfsError::Internal(format!("database error: {e}")),
    }
}

/// 时间统一序列化为 ISO 8601 UTC（7.1）。
pub fn fmt_ts(t: chrono::DateTime<chrono::Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub fn parse_ts(s: &str) -> Result<chrono::DateTime<chrono::Utc>, PfsError> {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&chrono::Utc))
        .map_err(|_| PfsError::Internal(format!("bad timestamp in db: {s}")))
}
