//! SqliteRepo：Repository 的 SQLite 实现（WAL、foreign_keys=ON、busy_timeout=5000）。
//! 写事务在进程内用 Mutex 串行化，配合 SQLite 单写者模型，避免 BEGIN 升级时的 SQLITE_BUSY。

use crate::repo::*;
use crate::{fmt_ts, map_db_err, parse_ts};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use pfs_core::{
    AuditEvent, AuditResult, FileKind, FileMeta, NormalizedPath, PfsError, QuotaReservation,
    ReservationState, Role, Share, SharePermission, User, UserStatus,
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions, SqliteRow};
use sqlx::{Row, SqlitePool};
use std::str::FromStr;
use std::time::Duration;

pub struct SqliteRepo {
    pool: SqlitePool,
    write_lock: tokio::sync::Mutex<()>,
}

impl SqliteRepo {
    /// 打开（或创建）数据库并执行迁移。
    pub async fn connect(url: &str) -> Result<Self, PfsError> {
        let opts = SqliteConnectOptions::from_str(url)
            .map_err(|e| PfsError::Internal(format!("bad db url: {e}")))?
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
            .busy_timeout(Duration::from_millis(5000));

        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(opts)
            .await
            .map_err(map_db_err)?;

        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(|e| PfsError::Internal(format!("migration failed: {e}")))?;

        Ok(SqliteRepo {
            pool,
            write_lock: tokio::sync::Mutex::new(()),
        })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// 从用户已提交预占中冲减指定字节（FIFO），保持 INV-1 恒等。
    async fn release_committed_bytes(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        user_id: i64,
        amount: i64,
    ) -> Result<(), PfsError> {
        let mut remaining = amount;
        if remaining <= 0 {
            return Ok(());
        }
        let rows = sqlx::query(
            "SELECT id, bytes FROM quota_reservations
             WHERE user_id = ? AND state = 'committed' AND bytes > 0
             ORDER BY created_at, id",
        )
        .bind(user_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?;
        for r in rows {
            if remaining <= 0 {
                break;
            }
            let rid: String = r.try_get("id").map_err(map_db_err)?;
            let bytes: i64 = r.try_get("bytes").map_err(map_db_err)?;
            let take = remaining.min(bytes);
            let left = bytes - take;
            if left == 0 {
                sqlx::query("UPDATE quota_reservations SET state = 'released' WHERE id = ?")
                    .bind(&rid)
                    .execute(&mut **tx)
                    .await
                    .map_err(map_db_err)?;
            } else {
                sqlx::query("UPDATE quota_reservations SET bytes = ? WHERE id = ?")
                    .bind(left)
                    .bind(&rid)
                    .execute(&mut **tx)
                    .await
                    .map_err(map_db_err)?;
            }
            remaining -= take;
        }
        Ok(())
    }
}

// ---------- row mappers ----------

fn row_to_user(r: &SqliteRow) -> Result<User, PfsError> {
    Ok(User {
        id: r.try_get("id").map_err(map_db_err)?,
        username: r.try_get("username").map_err(map_db_err)?,
        password_hash: r.try_get("password_hash").map_err(map_db_err)?,
        role: Role::parse(r.try_get::<String, _>("role").map_err(map_db_err)?.as_str())
            .ok_or_else(|| PfsError::Internal("bad role in db".into()))?,
        status: UserStatus::parse(
            r.try_get::<String, _>("status").map_err(map_db_err)?.as_str(),
        )
        .ok_or_else(|| PfsError::Internal("bad status in db".into()))?,
        quota_bytes: r.try_get("quota_bytes").map_err(map_db_err)?,
        used_bytes: r.try_get("used_bytes").map_err(map_db_err)?,
        uid: r.try_get::<i64, _>("uid").map_err(map_db_err)? as u32,
        gid: r.try_get::<i64, _>("gid").map_err(map_db_err)? as u32,
        token_version: r.try_get("token_version").map_err(map_db_err)?,
        failed_attempts: r.try_get("failed_attempts").map_err(map_db_err)?,
        locked_until: match r.try_get::<Option<String>, _>("locked_until").map_err(map_db_err)? {
            Some(s) => Some(parse_ts(&s)?),
            None => None,
        },
        created_at: parse_ts(&r.try_get::<String, _>("created_at").map_err(map_db_err)?)?,
        updated_at: parse_ts(&r.try_get::<String, _>("updated_at").map_err(map_db_err)?)?,
    })
}

fn row_to_file(r: &SqliteRow) -> Result<FileMeta, PfsError> {
    let deleted: Option<String> = r.try_get("deleted_at").map_err(map_db_err)?;
    Ok(FileMeta {
        id: r.try_get("id").map_err(map_db_err)?,
        owner_id: r.try_get("owner_id").map_err(map_db_err)?,
        path: NormalizedPath::from_str_unchecked(
            &r.try_get::<String, _>("path").map_err(map_db_err)?,
        ),
        kind: FileKind::parse(r.try_get::<String, _>("kind").map_err(map_db_err)?.as_str())
            .ok_or_else(|| PfsError::Internal("bad kind in db".into()))?,
        size_bytes: r.try_get("size_bytes").map_err(map_db_err)?,
        mime: r.try_get("mime").map_err(map_db_err)?,
        sha256: r.try_get("sha256").map_err(map_db_err)?,
        created_at: parse_ts(&r.try_get::<String, _>("created_at").map_err(map_db_err)?)?,
        updated_at: parse_ts(&r.try_get::<String, _>("updated_at").map_err(map_db_err)?)?,
        deleted_at: match deleted {
            Some(s) => Some(parse_ts(&s)?),
            None => None,
        },
    })
}

fn row_to_share(r: &SqliteRow) -> Result<Share, PfsError> {
    let revoked: Option<String> = r.try_get("revoked_at").map_err(map_db_err)?;
    let last: Option<String> = r.try_get("last_accessed_at").map_err(map_db_err)?;
    Ok(Share {
        id: r.try_get("id").map_err(map_db_err)?,
        token_hash: r.try_get("token_hash").map_err(map_db_err)?,
        owner_id: r.try_get("owner_id").map_err(map_db_err)?,
        target_path: NormalizedPath::from_str_unchecked(
            &r.try_get::<String, _>("target_path").map_err(map_db_err)?,
        ),
        target_kind: FileKind::parse(
            r.try_get::<String, _>("target_kind").map_err(map_db_err)?.as_str(),
        )
        .ok_or_else(|| PfsError::Internal("bad target_kind in db".into()))?,
        recipient_id: r.try_get("recipient_id").map_err(map_db_err)?,
        permission: SharePermission::Read,
        expires_at: parse_ts(&r.try_get::<String, _>("expires_at").map_err(map_db_err)?)?,
        revoked_at: match revoked {
            Some(s) => Some(parse_ts(&s)?),
            None => None,
        },
        revoke_reason: r.try_get("revoke_reason").map_err(map_db_err)?,
        created_at: parse_ts(&r.try_get::<String, _>("created_at").map_err(map_db_err)?)?,
        last_accessed_at: match last {
            Some(s) => Some(parse_ts(&s)?),
            None => None,
        },
    })
}

fn row_to_reservation(r: &SqliteRow) -> Result<QuotaReservation, PfsError> {
    Ok(QuotaReservation {
        id: r.try_get("id").map_err(map_db_err)?,
        user_id: r.try_get("user_id").map_err(map_db_err)?,
        bytes: r.try_get("bytes").map_err(map_db_err)?,
        state: ReservationState::parse(
            r.try_get::<String, _>("state").map_err(map_db_err)?.as_str(),
        )
        .ok_or_else(|| PfsError::Internal("bad reservation state".into()))?,
        created_at: parse_ts(&r.try_get::<String, _>("created_at").map_err(map_db_err)?)?,
        expires_at: parse_ts(&r.try_get::<String, _>("expires_at").map_err(map_db_err)?)?,
    })
}

fn row_to_audit(r: &SqliteRow) -> Result<AuditEvent, PfsError> {
    Ok(AuditEvent {
        id: r.try_get("id").map_err(map_db_err)?,
        actor_id: r.try_get("actor_id").map_err(map_db_err)?,
        action: r.try_get("action").map_err(map_db_err)?,
        target: r.try_get("target").map_err(map_db_err)?,
        result: match r.try_get::<String, _>("result").map_err(map_db_err)?.as_str() {
            "ok" => AuditResult::Ok,
            "denied" => AuditResult::Denied,
            _ => AuditResult::Error,
        },
        ip: r.try_get("ip").map_err(map_db_err)?,
        user_agent: r.try_get("user_agent").map_err(map_db_err)?,
        detail: r.try_get("detail").map_err(map_db_err)?,
        created_at: parse_ts(&r.try_get::<String, _>("created_at").map_err(map_db_err)?)?,
    })
}

/// LIKE 模式转义（% _ \）。
fn like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' | '_' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

#[async_trait]
impl Repository for SqliteRepo {
    // ---------- users ----------

    async fn create_user(&self, new: NewUser) -> Result<User, PfsError> {
        let _g = self.write_lock.lock().await;
        let now = fmt_ts(new.now);
        let res = sqlx::query(
            "INSERT INTO users (username, password_hash, role, status, quota_bytes, used_bytes, uid, gid, token_version, created_at, updated_at)
             VALUES (?, ?, ?, 'active', ?, 0, ?, ?, 1, ?, ?)",
        )
        .bind(&new.username)
        .bind(&new.password_hash)
        .bind(new.role.as_str())
        .bind(new.quota_bytes)
        .bind(new.uid as i64)
        .bind(new.gid as i64)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await
        .map_err(map_db_err)?;
        let id = res.last_insert_rowid();
        self.get_user(id)
            .await?
            .ok_or_else(|| PfsError::Internal("user vanished after insert".into()))
    }

    async fn get_user(&self, id: i64) -> Result<Option<User>, PfsError> {
        let row = sqlx::query("SELECT * FROM users WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_db_err)?;
        row.as_ref().map(row_to_user).transpose()
    }

    async fn get_user_by_username(&self, username: &str) -> Result<Option<User>, PfsError> {
        let row = sqlx::query("SELECT * FROM users WHERE username = ?")
            .bind(username)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_db_err)?;
        row.as_ref().map(row_to_user).transpose()
    }

    async fn list_users(&self, q: UserQuery) -> Result<(Vec<User>, Option<i64>), PfsError> {
        let limit = q.limit.clamp(1, 200);
        let cursor = q.cursor.unwrap_or(0);
        let rows = match &q.q {
            Some(kw) if !kw.is_empty() => {
                let pat = format!("%{}%", like_escape(kw));
                sqlx::query(
                    "SELECT * FROM users WHERE id > ? AND username LIKE ? ESCAPE '\\' ORDER BY id LIMIT ?",
                )
                .bind(cursor)
                .bind(pat)
                .bind(limit + 1)
                .fetch_all(&self.pool)
                .await
            }
            _ => {
                sqlx::query("SELECT * FROM users WHERE id > ? ORDER BY id LIMIT ?")
                    .bind(cursor)
                    .bind(limit + 1)
                    .fetch_all(&self.pool)
                    .await
            }
        }
        .map_err(map_db_err)?;
        let mut items: Vec<User> = rows.iter().map(row_to_user).collect::<Result<_, _>>()?;
        let next = if items.len() as i64 > limit {
            items.truncate(limit as usize);
            items.last().map(|u| u.id)
        } else {
            None
        };
        Ok((items, next))
    }

    async fn update_user(&self, id: i64, patch: UserPatch) -> Result<User, PfsError> {
        let _g = self.write_lock.lock().await;
        let now = fmt_ts(patch.now.unwrap_or_else(Utc::now));
        let mut tx = self.pool.begin().await.map_err(map_db_err)?;
        let row = sqlx::query("SELECT * FROM users WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
        let cur = match row {
            Some(r) => row_to_user(&r)?,
            None => return Err(PfsError::NotFound("user not found".into())),
        };
        let role = patch.role.unwrap_or(cur.role);
        let status = patch.status.unwrap_or(cur.status);
        let quota = patch.quota_bytes.unwrap_or(cur.quota_bytes);
        let hash = patch.password_hash.unwrap_or(cur.password_hash);
        let tv = cur.token_version + if patch.bump_token_version { 1 } else { 0 };
        sqlx::query(
            "UPDATE users SET role=?, status=?, quota_bytes=?, password_hash=?, token_version=?, updated_at=? WHERE id=?",
        )
        .bind(role.as_str())
        .bind(status.as_str())
        .bind(quota)
        .bind(&hash)
        .bind(tv)
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;
        tx.commit().await.map_err(map_db_err)?;
        self.get_user(id)
            .await?
            .ok_or_else(|| PfsError::Internal("user vanished after update".into()))
    }

    async fn delete_user_purge(&self, id: i64) -> Result<(), PfsError> {
        let _g = self.write_lock.lock().await;
        let mut tx = self.pool.begin().await.map_err(map_db_err)?;
        // 显式按依赖顺序清理，避免任何外键/级联配置差异导致残留。
        sqlx::query("DELETE FROM quota_reservations WHERE user_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
        sqlx::query("DELETE FROM shares WHERE owner_id = ? OR recipient_id = ?")
            .bind(id)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
        sqlx::query("DELETE FROM files WHERE owner_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
        sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
        tx.commit().await.map_err(map_db_err)?;
        Ok(())
    }

    async fn count_admins(&self) -> Result<i64, PfsError> {
        let row = sqlx::query(
            "SELECT COUNT(*) AS c FROM users WHERE role='admin' AND status='active'",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(map_db_err)?;
        row.try_get("c").map_err(map_db_err)
    }

    async fn max_uid(&self) -> Result<Option<u32>, PfsError> {
        let row = sqlx::query("SELECT MAX(uid) AS m FROM users")
            .fetch_one(&self.pool)
            .await
            .map_err(map_db_err)?;
        let m: Option<i64> = row.try_get("m").map_err(map_db_err)?;
        Ok(m.map(|v| v as u32))
    }

    // ---------- login lockout（PFS-S01） ----------

    async fn record_login_failure(
        &self,
        user_id: i64,
        now: DateTime<Utc>,
        max_failures: u32,
        lock_secs: i64,
    ) -> Result<(i64, Option<DateTime<Utc>>), PfsError> {
        let _g = self.write_lock.lock().await;
        let mut tx = self.pool.begin().await.map_err(map_db_err)?;
        let row = sqlx::query("SELECT failed_attempts FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
        let cur: i64 = match row {
            Some(r) => r.try_get("failed_attempts").map_err(map_db_err)?,
            None => return Err(PfsError::NotFound("user not found".into())),
        };
        let next = cur + 1;
        let (attempts, locked_until) = if next >= max_failures as i64 {
            let until = now + chrono::Duration::seconds(lock_secs);
            sqlx::query("UPDATE users SET failed_attempts = 0, locked_until = ?, updated_at = ? WHERE id = ?")
                .bind(fmt_ts(until))
                .bind(fmt_ts(now))
                .bind(user_id)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
            (0i64, Some(until))
        } else {
            sqlx::query("UPDATE users SET failed_attempts = ?, updated_at = ? WHERE id = ?")
                .bind(next)
                .bind(fmt_ts(now))
                .bind(user_id)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
            (next, None)
        };
        tx.commit().await.map_err(map_db_err)?;
        Ok((attempts, locked_until))
    }

    async fn clear_login_failures(&self, user_id: i64) -> Result<(), PfsError> {
        let _g = self.write_lock.lock().await;
        sqlx::query("UPDATE users SET failed_attempts = 0, locked_until = NULL WHERE id = ?")
            .bind(user_id)
            .execute(&self.pool)
            .await
            .map_err(map_db_err)?;
        Ok(())
    }

    // ---------- files ----------

    async fn get_file(
        &self,
        owner_id: i64,
        path: &NormalizedPath,
    ) -> Result<Option<FileMeta>, PfsError> {
        let row = sqlx::query(
            "SELECT * FROM files WHERE owner_id = ? AND path = ? AND deleted_at IS NULL",
        )
        .bind(owner_id)
        .bind(path.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(map_db_err)?;
        row.as_ref().map(row_to_file).transpose()
    }

    async fn list_dir(&self, q: FileQuery) -> Result<(Vec<FileMeta>, Option<i64>), PfsError> {
        let limit = q.limit.clamp(1, 200);
        let cursor = q.cursor.unwrap_or(0);
        let parent = q.parent.as_str();
        let (pattern, substr_start) = if parent == "/" {
            ("/%".to_string(), 2i64)
        } else {
            (format!("{}/%", like_escape(parent)), parent.len() as i64 + 2)
        };
        let rows = sqlx::query(
            "SELECT * FROM files
             WHERE owner_id = ? AND deleted_at IS NULL AND id > ?
               AND path LIKE ? ESCAPE '\\'
               AND instr(substr(path, ?), '/') = 0
             ORDER BY path LIMIT ?",
        )
        .bind(q.owner_id)
        .bind(cursor)
        .bind(pattern)
        .bind(substr_start)
        .bind(limit + 1)
        .fetch_all(&self.pool)
        .await
        .map_err(map_db_err)?;
        let mut items: Vec<FileMeta> = rows.iter().map(row_to_file).collect::<Result<_, _>>()?;
        let next = if items.len() as i64 > limit {
            items.truncate(limit as usize);
            items.last().map(|f| f.id)
        } else {
            None
        };
        Ok((items, next))
    }

    async fn upsert_file(&self, meta: &FileMeta) -> Result<FileMeta, PfsError> {
        let _g = self.write_lock.lock().await;
        let mut tx = self.pool.begin().await.map_err(map_db_err)?;
        let existing = sqlx::query(
            "SELECT * FROM files WHERE owner_id = ? AND path = ? AND deleted_at IS NULL",
        )
        .bind(meta.owner_id)
        .bind(meta.path.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let id = match existing {
            Some(r) => {
                let cur = row_to_file(&r)?;
                sqlx::query(
                    "UPDATE files SET kind=?, size_bytes=?, mime=?, sha256=?, updated_at=? WHERE id=?",
                )
                .bind(meta.kind.as_str())
                .bind(meta.size_bytes)
                .bind(&meta.mime)
                .bind(&meta.sha256)
                .bind(fmt_ts(meta.updated_at))
                .bind(cur.id)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
                cur.id
            }
            None => {
                let res = sqlx::query(
                    "INSERT INTO files (owner_id, path, kind, size_bytes, mime, sha256, created_at, updated_at)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(meta.owner_id)
                .bind(meta.path.as_str())
                .bind(meta.kind.as_str())
                .bind(meta.size_bytes)
                .bind(&meta.mime)
                .bind(&meta.sha256)
                .bind(fmt_ts(meta.created_at))
                .bind(fmt_ts(meta.updated_at))
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
                res.last_insert_rowid()
            }
        };
        tx.commit().await.map_err(map_db_err)?;
        let row = sqlx::query("SELECT * FROM files WHERE id = ?")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .map_err(map_db_err)?;
        row_to_file(&row)
    }

    async fn soft_delete_file(
        &self,
        owner_id: i64,
        path: &NormalizedPath,
        now: DateTime<Utc>,
    ) -> Result<(), PfsError> {
        let _g = self.write_lock.lock().await;
        let res = sqlx::query(
            "UPDATE files SET deleted_at = ?, updated_at = ? WHERE owner_id = ? AND path = ? AND deleted_at IS NULL",
        )
        .bind(fmt_ts(now))
        .bind(fmt_ts(now))
        .bind(owner_id)
        .bind(path.as_str())
        .execute(&self.pool)
        .await
        .map_err(map_db_err)?;
        if res.rows_affected() == 0 {
            return Err(PfsError::NotFound("file not found".into()));
        }
        Ok(())
    }

    async fn soft_delete_subtree(
        &self,
        owner_id: i64,
        path: &NormalizedPath,
        now: DateTime<Utc>,
    ) -> Result<Vec<FileMeta>, PfsError> {
        let _g = self.write_lock.lock().await;
        let mut tx = self.pool.begin().await.map_err(map_db_err)?;
        let pattern = if path.is_root() {
            "/%".to_string()
        } else {
            format!("{}/%", like_escape(path.as_str()))
        };
        let rows = sqlx::query(
            "SELECT * FROM files WHERE owner_id = ? AND deleted_at IS NULL
               AND (path = ? OR path LIKE ? ESCAPE '\\')",
        )
        .bind(owner_id)
        .bind(path.as_str())
        .bind(&pattern)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let items: Vec<FileMeta> = rows.iter().map(row_to_file).collect::<Result<_, _>>()?;
        sqlx::query(
            "UPDATE files SET deleted_at = ?, updated_at = ? WHERE owner_id = ? AND deleted_at IS NULL
               AND (path = ? OR path LIKE ? ESCAPE '\\')",
        )
        .bind(fmt_ts(now))
        .bind(fmt_ts(now))
        .bind(owner_id)
        .bind(path.as_str())
        .bind(&pattern)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;
        tx.commit().await.map_err(map_db_err)?;
        Ok(items)
    }

    async fn move_file(
        &self,
        owner_id: i64,
        from: &NormalizedPath,
        to: &NormalizedPath,
        now: DateTime<Utc>,
    ) -> Result<(), PfsError> {
        let _g = self.write_lock.lock().await;
        let mut tx = self.pool.begin().await.map_err(map_db_err)?;
        let exists = sqlx::query(
            "SELECT 1 FROM files WHERE owner_id = ? AND path = ? AND deleted_at IS NULL",
        )
        .bind(owner_id)
        .bind(to.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if exists.is_some() {
            return Err(PfsError::Conflict("target exists".into()));
        }
        let src = sqlx::query(
            "SELECT * FROM files WHERE owner_id = ? AND path = ? AND deleted_at IS NULL",
        )
        .bind(owner_id)
        .bind(from.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let src = match src {
            Some(r) => row_to_file(&r)?,
            None => return Err(PfsError::NotFound("source not found".into())),
        };
        // 目录移动：同步更新子路径
        if src.kind == FileKind::Dir {
            let old_prefix = format!("{}/", from.as_str());
            let new_prefix = format!("{}/", to.as_str());
            let rows = sqlx::query(
                "SELECT id, path FROM files WHERE owner_id = ? AND deleted_at IS NULL AND path LIKE ? ESCAPE '\\'",
            )
            .bind(owner_id)
            .bind(format!("{}%", like_escape(&old_prefix)))
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            for r in rows {
                let p: String = r.try_get("path").map_err(map_db_err)?;
                let id: i64 = r.try_get("id").map_err(map_db_err)?;
                let np = format!("{}{}", new_prefix, &p[old_prefix.len()..]);
                sqlx::query("UPDATE files SET path = ?, updated_at = ? WHERE id = ?")
                    .bind(np)
                    .bind(fmt_ts(now))
                    .bind(id)
                    .execute(&mut *tx)
                    .await
                    .map_err(map_db_err)?;
            }
        }
        sqlx::query("UPDATE files SET path = ?, updated_at = ? WHERE id = ?")
            .bind(to.as_str())
            .bind(fmt_ts(now))
            .bind(src.id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
        tx.commit().await.map_err(map_db_err)?;
        Ok(())
    }

    async fn stats(&self) -> Result<Stats, PfsError> {
        let u = sqlx::query("SELECT COUNT(*) AS c FROM users")
            .fetch_one(&self.pool)
            .await
            .map_err(map_db_err)?;
        let f = sqlx::query(
            "SELECT COUNT(*) AS c, COALESCE(SUM(size_bytes),0) AS s FROM files WHERE deleted_at IS NULL AND kind='file'",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(map_db_err)?;
        let q = sqlx::query("SELECT COALESCE(SUM(quota_bytes),0) AS q FROM users")
            .fetch_one(&self.pool)
            .await
            .map_err(map_db_err)?;
        Ok(Stats {
            users: u.try_get("c").map_err(map_db_err)?,
            files: f.try_get("c").map_err(map_db_err)?,
            total_bytes: f.try_get("s").map_err(map_db_err)?,
            allocated_quota_bytes: q.try_get("q").map_err(map_db_err)?,
        })
    }

    // ---------- quota ----------

    async fn reserve_quota(
        &self,
        upload_id: &str,
        user_id: i64,
        bytes: i64,
        credit_bytes: i64,
        now: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Result<(), PfsError> {
        if bytes <= 0 {
            return Err(PfsError::BadRequest("bytes must be positive".into()));
        }
        let credit = credit_bytes.max(0);
        let _g = self.write_lock.lock().await;
        let mut tx = self.pool.begin().await.map_err(map_db_err)?;
        sqlx::query(
            "INSERT INTO quota_reservations (id, user_id, bytes, state, created_at, expires_at)
             VALUES (?, ?, ?, 'reserved', ?, ?)",
        )
        .bind(upload_id)
        .bind(user_id)
        .bind(bytes)
        .bind(fmt_ts(now))
        .bind(fmt_ts(expires_at))
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;
        // 覆盖写时在预占事务内同步冲减旧文件占用，避免 used_bytes 中间态超过
        // CHECK (used_bytes <= quota_bytes)，同时维持 INV-1 恒等。
        if credit > 0 {
            Self::release_committed_bytes(&mut tx, user_id, credit).await?;
        }
        let res = sqlx::query(
            "UPDATE users SET used_bytes = MAX(0, used_bytes - ? + ?), updated_at = ?
             WHERE id = ? AND quota_bytes > 0 AND used_bytes - ? + ? <= quota_bytes",
        )
        .bind(credit)
        .bind(bytes)
        .bind(fmt_ts(now))
        .bind(user_id)
        .bind(credit)
        .bind(bytes)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if res.rows_affected() == 0 {
            tx.rollback().await.map_err(map_db_err)?;
            return Err(PfsError::PayloadTooLarge("quota exceeded".into()));
        }
        tx.commit().await.map_err(map_db_err)?;
        Ok(())
    }

    async fn commit_upload(
        &self,
        upload_id: &str,
        user_id: i64,
        path: &NormalizedPath,
        size_bytes: i64,
        credit_bytes: i64,
        mime: Option<&str>,
        sha256: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<FileMeta, PfsError> {
        let _g = self.write_lock.lock().await;
        let mut tx = self.pool.begin().await.map_err(map_db_err)?;
        let resv = sqlx::query("SELECT * FROM quota_reservations WHERE id = ?")
            .bind(upload_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
        let resv = match resv {
            Some(r) => row_to_reservation(&r)?,
            None => return Err(PfsError::Internal("reservation missing".into())),
        };
        if resv.state != ReservationState::Reserved || resv.user_id != user_id {
            return Err(PfsError::Internal("reservation not usable".into()));
        }
        // 覆盖已有文件：释放旧文件占用的字节（新字节已在预占中计入）
        let existing = sqlx::query(
            "SELECT * FROM files WHERE owner_id = ? AND path = ? AND deleted_at IS NULL",
        )
        .bind(user_id)
        .bind(path.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let (file_id, old_size) = match existing {
            Some(r) => {
                let cur = row_to_file(&r)?;
                (Some(cur.id), cur.size_bytes)
            }
            None => (None, 0),
        };
        // 若预占阶段已冲减旧文件字节，则此处不再重复扣减。
        if credit_bytes <= 0 && old_size > 0 {
            Self::release_committed_bytes(&mut tx, user_id, old_size).await?;
            sqlx::query(
                "UPDATE users SET used_bytes = MAX(0, used_bytes - ?), updated_at = ? WHERE id = ?",
            )
            .bind(old_size)
            .bind(fmt_ts(now))
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
        }
        let id = match file_id {
            Some(id) => {
                sqlx::query(
                    "UPDATE files SET kind='file', size_bytes=?, mime=?, sha256=?, updated_at=? WHERE id=?",
                )
                .bind(size_bytes)
                .bind(mime)
                .bind(sha256)
                .bind(fmt_ts(now))
                .bind(id)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
                id
            }
            None => {
                let r = sqlx::query(
                    "INSERT INTO files (owner_id, path, kind, size_bytes, mime, sha256, created_at, updated_at)
                     VALUES (?, ?, 'file', ?, ?, ?, ?, ?)",
                )
                .bind(user_id)
                .bind(path.as_str())
                .bind(size_bytes)
                .bind(mime)
                .bind(sha256)
                .bind(fmt_ts(now))
                .bind(fmt_ts(now))
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
                r.last_insert_rowid()
            }
        };
        sqlx::query("UPDATE quota_reservations SET state='committed' WHERE id = ?")
            .bind(upload_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
        tx.commit().await.map_err(map_db_err)?;
        let row = sqlx::query("SELECT * FROM files WHERE id = ?")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .map_err(map_db_err)?;
        row_to_file(&row)
    }

    async fn release_quota(
        &self,
        upload_id: &str,
        user_id: i64,
        bytes: i64,
    ) -> Result<(), PfsError> {
        let _g = self.write_lock.lock().await;
        let mut tx = self.pool.begin().await.map_err(map_db_err)?;
        let res = sqlx::query(
            "UPDATE quota_reservations SET state='released' WHERE id = ? AND state='reserved'",
        )
        .bind(upload_id)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if res.rows_affected() > 0 {
            sqlx::query("UPDATE users SET used_bytes = MAX(0, used_bytes - ?) WHERE id = ?")
                .bind(bytes)
                .bind(user_id)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
        }
        tx.commit().await.map_err(map_db_err)?;
        Ok(())
    }

    async fn get_reservation(&self, upload_id: &str) -> Result<Option<QuotaReservation>, PfsError> {
        let row = sqlx::query("SELECT * FROM quota_reservations WHERE id = ?")
            .bind(upload_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_db_err)?;
        row.as_ref().map(row_to_reservation).transpose()
    }

    async fn release_expired_reservations(&self, now: DateTime<Utc>) -> Result<i64, PfsError> {
        let _g = self.write_lock.lock().await;
        let mut tx = self.pool.begin().await.map_err(map_db_err)?;
        let rows = sqlx::query(
            "SELECT user_id, COALESCE(SUM(bytes),0) AS total FROM quota_reservations
             WHERE state='reserved' AND expires_at < ? GROUP BY user_id",
        )
        .bind(fmt_ts(now))
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let mut released = 0i64;
        for r in rows {
            let uid: i64 = r.try_get("user_id").map_err(map_db_err)?;
            let total: i64 = r.try_get("total").map_err(map_db_err)?;
            sqlx::query("UPDATE users SET used_bytes = MAX(0, used_bytes - ?) WHERE id = ?")
                .bind(total)
                .bind(uid)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
        }
        let res = sqlx::query(
            "UPDATE quota_reservations SET state='released' WHERE state='reserved' AND expires_at < ?",
        )
        .bind(fmt_ts(now))
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;
        released += res.rows_affected() as i64;
        tx.commit().await.map_err(map_db_err)?;
        Ok(released)
    }

    async fn reconcile_inv1(&self) -> Result<Vec<(i64, i64, i64)>, PfsError> {
        let rows = sqlx::query(
            "SELECT u.id AS id, u.used_bytes AS used,
                    COALESCE((SELECT SUM(r.bytes) FROM quota_reservations r
                              WHERE r.user_id = u.id AND r.state IN ('reserved','committed')), 0) AS reserved
             FROM users u
             WHERE u.used_bytes != COALESCE((SELECT SUM(r.bytes) FROM quota_reservations r
                              WHERE r.user_id = u.id AND r.state IN ('reserved','committed')), 0)
             ORDER BY u.id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_db_err)?;
        let mut out = Vec::new();
        for r in rows {
            out.push((
                r.try_get("id").map_err(map_db_err)?,
                r.try_get("used").map_err(map_db_err)?,
                r.try_get("reserved").map_err(map_db_err)?,
            ));
        }
        Ok(out)
    }

    async fn adjust_used_bytes(&self, user_id: i64, delta: i64) -> Result<(), PfsError> {
        let _g = self.write_lock.lock().await;
        let mut tx = self.pool.begin().await.map_err(map_db_err)?;
        if delta < 0 {
            // 扣减时同步冲减已提交预占，保持 INV-1 恒等。
            let mut remaining = -delta;
            let rows = sqlx::query(
                "SELECT id, bytes FROM quota_reservations
                 WHERE user_id = ? AND state = 'committed' AND bytes > 0
                 ORDER BY created_at, id",
            )
            .bind(user_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            for r in rows {
                if remaining <= 0 {
                    break;
                }
                let rid: String = r.try_get("id").map_err(map_db_err)?;
                let bytes: i64 = r.try_get("bytes").map_err(map_db_err)?;
                let take = remaining.min(bytes);
                let left = bytes - take;
                if left == 0 {
                    sqlx::query(
                        "UPDATE quota_reservations SET state = 'released' WHERE id = ?",
                    )
                    .bind(&rid)
                    .execute(&mut *tx)
                    .await
                    .map_err(map_db_err)?;
                } else {
                    sqlx::query("UPDATE quota_reservations SET bytes = ? WHERE id = ?")
                        .bind(left)
                        .bind(&rid)
                        .execute(&mut *tx)
                        .await
                        .map_err(map_db_err)?;
                }
                remaining -= take;
            }
        }
        sqlx::query("UPDATE users SET used_bytes = MAX(0, used_bytes + ?) WHERE id = ?")
            .bind(delta)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
        tx.commit().await.map_err(map_db_err)?;
        Ok(())
    }

    async fn count_user_files(&self, user_id: i64) -> Result<i64, PfsError> {
        let row = sqlx::query(
            "SELECT COUNT(*) AS c FROM files WHERE owner_id = ? AND deleted_at IS NULL AND kind='file'",
        )
        .bind(user_id)
        .fetch_one(&self.pool)
        .await
        .map_err(map_db_err)?;
        row.try_get("c").map_err(map_db_err)
    }

    // ---------- shares ----------

    async fn create_share(&self, new: NewShare) -> Result<Share, PfsError> {
        let _g = self.write_lock.lock().await;
        let res = sqlx::query(
            "INSERT INTO shares (token_hash, owner_id, target_path, target_kind, recipient_id, permission, expires_at, created_at)
             VALUES (?, ?, ?, ?, ?, 'read', ?, ?)",
        )
        .bind(&new.token_hash)
        .bind(new.owner_id)
        .bind(new.target_path.as_str())
        .bind(new.target_kind.as_str())
        .bind(new.recipient_id)
        .bind(fmt_ts(new.expires_at))
        .bind(fmt_ts(new.now))
        .execute(&self.pool)
        .await
        .map_err(map_db_err)?;
        let id = res.last_insert_rowid();
        self.get_share(id)
            .await?
            .ok_or_else(|| PfsError::Internal("share vanished after insert".into()))
    }

    async fn get_share(&self, id: i64) -> Result<Option<Share>, PfsError> {
        let row = sqlx::query("SELECT * FROM shares WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_db_err)?;
        row.as_ref().map(row_to_share).transpose()
    }

    async fn get_share_by_token_hash(&self, hash: &str) -> Result<Option<Share>, PfsError> {
        let row = sqlx::query("SELECT * FROM shares WHERE token_hash = ?")
            .bind(hash)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_db_err)?;
        row.as_ref().map(row_to_share).transpose()
    }

    async fn list_shares(&self, q: ShareQuery) -> Result<(Vec<Share>, Option<i64>), PfsError> {
        let limit = q.limit.clamp(1, 200);
        let cursor = q.cursor.unwrap_or(0);
        let rows = if q.outgoing {
            sqlx::query("SELECT * FROM shares WHERE owner_id = ? AND id > ? ORDER BY id LIMIT ?")
                .bind(q.user_id)
                .bind(cursor)
                .bind(limit + 1)
                .fetch_all(&self.pool)
                .await
        } else {
            sqlx::query(
                "SELECT * FROM shares WHERE recipient_id = ? AND id > ? ORDER BY id LIMIT ?",
            )
            .bind(q.user_id)
            .bind(cursor)
            .bind(limit + 1)
            .fetch_all(&self.pool)
            .await
        }
        .map_err(map_db_err)?;
        let mut items: Vec<Share> = rows.iter().map(row_to_share).collect::<Result<_, _>>()?;
        let next = if items.len() as i64 > limit {
            items.truncate(limit as usize);
            items.last().map(|s| s.id)
        } else {
            None
        };
        Ok((items, next))
    }

    async fn revoke_share(
        &self,
        id: i64,
        owner_id: i64,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<bool, PfsError> {
        let _g = self.write_lock.lock().await;
        let res = sqlx::query(
            "UPDATE shares SET revoked_at = ?, revoke_reason = ?
             WHERE id = ? AND owner_id = ? AND revoked_at IS NULL",
        )
        .bind(fmt_ts(now))
        .bind(reason)
        .bind(id)
        .bind(owner_id)
        .execute(&self.pool)
        .await
        .map_err(map_db_err)?;
        Ok(res.rows_affected() > 0)
    }

    async fn revoke_shares_under_path(
        &self,
        owner_id: i64,
        path: &NormalizedPath,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<u64, PfsError> {
        let _g = self.write_lock.lock().await;
        let pattern = if path.is_root() {
            "/%".to_string()
        } else {
            format!("{}/%", like_escape(path.as_str()))
        };
        let res = sqlx::query(
            "UPDATE shares SET revoked_at = ?, revoke_reason = ?
             WHERE owner_id = ? AND revoked_at IS NULL
               AND (target_path = ? OR target_path LIKE ? ESCAPE '\\')",
        )
        .bind(fmt_ts(now))
        .bind(reason)
        .bind(owner_id)
        .bind(path.as_str())
        .bind(&pattern)
        .execute(&self.pool)
        .await
        .map_err(map_db_err)?;
        Ok(res.rows_affected())
    }

    async fn revoke_all_shares_of_user(
        &self,
        owner_id: i64,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<u64, PfsError> {
        let _g = self.write_lock.lock().await;
        let res = sqlx::query(
            "UPDATE shares SET revoked_at = ?, revoke_reason = ?
             WHERE owner_id = ? AND revoked_at IS NULL",
        )
        .bind(fmt_ts(now))
        .bind(reason)
        .bind(owner_id)
        .execute(&self.pool)
        .await
        .map_err(map_db_err)?;
        Ok(res.rows_affected())
    }

    async fn touch_share_access(&self, id: i64, now: DateTime<Utc>) -> Result<(), PfsError> {
        sqlx::query("UPDATE shares SET last_accessed_at = ? WHERE id = ?")
            .bind(fmt_ts(now))
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(map_db_err)?;
        Ok(())
    }

    // ---------- audit ----------

    async fn append_audit(&self, ev: &AuditEvent) -> Result<(), PfsError> {
        sqlx::query(
            "INSERT INTO audit_logs (actor_id, action, target, result, ip, user_agent, detail, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(ev.actor_id)
        .bind(&ev.action)
        .bind(&ev.target)
        .bind(ev.result.as_str())
        .bind(&ev.ip)
        .bind(&ev.user_agent)
        .bind(&ev.detail)
        .bind(fmt_ts(ev.created_at))
        .execute(&self.pool)
        .await
        .map_err(map_db_err)?;
        Ok(())
    }

    async fn list_audit(
        &self,
        q: AuditQuery,
    ) -> Result<(Vec<AuditEvent>, Option<i64>), PfsError> {
        let limit = q.limit.clamp(1, 200);
        let cursor = q.cursor.unwrap_or(0);
        let mut sql = String::from("SELECT * FROM audit_logs WHERE id > ?");
        if q.actor_id.is_some() {
            sql.push_str(" AND actor_id = ?");
        }
        if q.action.is_some() {
            sql.push_str(" AND action = ?");
        }
        if q.from.is_some() {
            sql.push_str(" AND created_at >= ?");
        }
        if q.to.is_some() {
            sql.push_str(" AND created_at <= ?");
        }
        sql.push_str(" ORDER BY id LIMIT ?");
        let mut query = sqlx::query(&sql).bind(cursor);
        if let Some(a) = q.actor_id {
            query = query.bind(a);
        }
        if let Some(a) = &q.action {
            query = query.bind(a);
        }
        if let Some(f) = q.from {
            query = query.bind(fmt_ts(f));
        }
        if let Some(t) = q.to {
            query = query.bind(fmt_ts(t));
        }
        let rows = query
            .bind(limit + 1)
            .fetch_all(&self.pool)
            .await
            .map_err(map_db_err)?;
        let mut items: Vec<AuditEvent> = rows.iter().map(row_to_audit).collect::<Result<_, _>>()?;
        let next = if items.len() as i64 > limit {
            items.truncate(limit as usize);
            items.last().map(|a| a.id)
        } else {
            None
        };
        Ok((items, next))
    }
}
