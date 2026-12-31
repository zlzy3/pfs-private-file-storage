//! 用户管理接口（7.5，全部要求 role=admin）。

use crate::dto::*;
use crate::error::{ApiError, PfsJson};
use crate::handlers_auth::{ensure_user_root, next_uid};
use crate::state::{request_id_of, AdminUser, AppState, ClientMeta};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use pfs_auth::{check_password_strength, hash_password};
use pfs_core::{AuditEvent, AuditResult, PfsError, Role, UserStatus};
use pfs_store::{AuditQuery, NewUser, UserPatch, UserQuery};
use serde::Deserialize;
use std::sync::Arc;

fn rid(h: &HeaderMap) -> String {
    request_id_of(h)
}

#[derive(Debug, Deserialize)]
pub struct ListUsersQuery {
    pub cursor: Option<String>,
    pub limit: Option<i64>,
    pub q: Option<String>,
}

fn parse_cursor(c: Option<String>) -> Result<Option<i64>, PfsError> {
    match c {
        None => Ok(None),
        Some(s) if s.is_empty() => Ok(None),
        Some(s) => s
            .parse::<i64>()
            .map(Some)
            .map_err(|_| PfsError::BadRequest("invalid cursor".into())),
    }
}

/// GET /api/v1/admin/users
pub async fn list_users(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    _admin: AdminUser,
    Query(q): Query<ListUsersQuery>,
) -> Result<Json<ListResp<AdminUserItem>>, ApiError> {
    let cursor = parse_cursor(q.cursor).map_err(|e| ApiError::new(e, rid(&headers)))?;
    let (users, next) = st
        .repo
        .list_users(UserQuery {
            q: q.q,
            cursor,
            limit: q.limit.unwrap_or(50),
        })
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    Ok(Json(ListResp {
        items: users.iter().map(AdminUserItem::from).collect(),
        next_cursor: next.map(|n| n.to_string()),
    }))
}

/// POST /api/v1/admin/users
pub async fn create_user(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    meta: ClientMeta,
    admin: AdminUser,
    PfsJson(req): PfsJson<CreateUserReq>,
) -> Result<(StatusCode, Json<AdminUserItem>), ApiError> {
    let now = st.now();
    let username = req.username.trim().to_string();
    if username.is_empty() || username.len() > 64 {
        return Err(ApiError::new(
            PfsError::BadRequest("invalid username".into()),
            rid(&headers),
        ));
    }
    check_password_strength(&req.password, &username, st.cfg.auth.password_min_len)
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    let role = match req.role.as_deref() {
        None => Role::User,
        Some(s) => role_from_str(s)
            .ok_or_else(|| ApiError::new(PfsError::BadRequest("invalid role".into()), rid(&headers)))?,
    };
    let quota = req.quota_bytes.unwrap_or(st.cfg.quota.default_quota_bytes);
    if quota < 0 {
        return Err(ApiError::new(
            PfsError::BadRequest("quota_bytes must be >= 0".into()),
            rid(&headers),
        ));
    }
    if st
        .repo
        .get_user_by_username(&username)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .is_some()
    {
        return Err(ApiError::new(
            PfsError::Conflict("username exists".into()),
            rid(&headers),
        ));
    }
    let pw = req.password.clone();
    let hash = tokio::task::spawn_blocking(move || hash_password(&pw))
        .await
        .map_err(|e| ApiError::new(PfsError::Internal(format!("hash task: {e}")), rid(&headers)))?
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    let _quota_guard = QUOTA_GUARD.lock().await;
    check_pool_quota(&st, quota).await.map_err(|e| ApiError::new(e, rid(&headers)))?;
    let uid = next_uid(&st).await.map_err(|e| ApiError::new(e, rid(&headers)))?;
    let user = st
        .repo
        .create_user(NewUser {
            username: username.clone(),
            password_hash: hash,
            role,
            quota_bytes: quota,
            uid,
            gid: uid,
            now,
        })
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    ensure_user_root(&st, uid).map_err(|e| ApiError::new(e, rid(&headers)))?;
    let _ = st
        .repo
        .append_audit(&AuditEvent {
            id: 0,
            actor_id: Some(admin.0.id),
            action: pfs_core::audit_actions::USER_CREATE.into(),
            target: Some(user.username.clone()),
            result: AuditResult::Ok,
            ip: meta.ip.clone(),
            user_agent: meta.user_agent.clone(),
            detail: None,
            created_at: now,
        })
        .await;
    Ok((StatusCode::CREATED, Json(AdminUserItem::from(&user))))
}

/// GET /api/v1/admin/users/{id}
pub async fn get_user(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    _admin: AdminUser,
    Path(id): Path<i64>,
) -> Result<Json<AdminUserItem>, ApiError> {
    let user = st
        .repo
        .get_user(id)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("user not found".into()), rid(&headers)))?;
    Ok(Json(AdminUserItem::from(&user)))
}

/// PATCH /api/v1/admin/users/{id}
pub async fn patch_user(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    meta: ClientMeta,
    admin: AdminUser,
    Path(id): Path<i64>,
    PfsJson(req): PfsJson<PatchUserReq>,
) -> Result<Json<AdminUserItem>, ApiError> {
    let now = st.now();
    let cur = st
        .repo
        .get_user(id)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("user not found".into()), rid(&headers)))?;

    let new_role = match req.role.as_deref() {
        None => cur.role,
        Some(s) => role_from_str(s)
            .ok_or_else(|| ApiError::new(PfsError::BadRequest("invalid role".into()), rid(&headers)))?,
    };
    let new_status = match req.status.as_deref() {
        None => cur.status,
        Some(s) => status_from_str(s).ok_or_else(|| {
            ApiError::new(PfsError::BadRequest("invalid status".into()), rid(&headers))
        })?,
    };
    if let Some(q) = req.quota_bytes {
        if q < 0 {
            return Err(ApiError::new(
                PfsError::BadRequest("quota_bytes must be >= 0".into()),
                rid(&headers),
            ));
        }
    }

    // 不能将最后一个 admin 降级或禁用（7.5）
    let losing_admin = cur.role == Role::Admin
        && cur.status == UserStatus::Active
        && (new_role != Role::Admin || new_status != UserStatus::Active);
    if losing_admin {
        let admins = st
            .repo
            .count_admins()
            .await
            .map_err(|e| ApiError::new(e, rid(&headers)))?;
        if admins <= 1 {
            return Err(ApiError::new(
                PfsError::Conflict("cannot demote or disable the last admin".into()),
                rid(&headers),
            ));
        }
    }

    let delta = req.quota_bytes.map(|q| q - cur.quota_bytes).unwrap_or(0);
    let _quota_guard = QUOTA_GUARD.lock().await;
    check_pool_quota(&st, delta).await.map_err(|e| ApiError::new(e, rid(&headers)))?;

    let mut patch = UserPatch {
        role: req.role.as_deref().and_then(role_from_str),
        status: req.status.as_deref().and_then(status_from_str),
        quota_bytes: req.quota_bytes,
        now: Some(now),
        ..Default::default()
    };
    // 禁用时令牌立即失效
    if new_status == UserStatus::Disabled && cur.status != UserStatus::Disabled {
        patch.bump_token_version = true;
    }
    let updated = st
        .repo
        .update_user(id, patch)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;

    // 审计
    let mut actions = Vec::new();
    if req.quota_bytes.is_some() {
        actions.push(pfs_core::audit_actions::QUOTA_UPDATE);
    }
    if req.role.is_some() && new_role != cur.role {
        actions.push(pfs_core::audit_actions::ROLE_UPDATE);
    }
    if new_status == UserStatus::Disabled && cur.status != UserStatus::Disabled {
        actions.push(pfs_core::audit_actions::USER_DISABLE);
    }
    for a in actions {
        let _ = st
            .repo
            .append_audit(&AuditEvent {
                id: 0,
                actor_id: Some(admin.0.id),
                action: a.into(),
                target: Some(updated.username.clone()),
                result: AuditResult::Ok,
                ip: meta.ip.clone(),
                user_agent: meta.user_agent.clone(),
                detail: None,
                created_at: now,
            })
            .await;
    }
    // 禁用时撤销其全部分享（7.5 DELETE 语义；PATCH status=disabled 同样处理）
    if new_status == UserStatus::Disabled && cur.status != UserStatus::Disabled {
        let _ = st
            .repo
            .revoke_all_shares_of_user(id, "owner_disabled", now)
            .await;
    }
    Ok(Json(AdminUserItem::from(&updated)))
}

/// POST /api/v1/admin/users/{id}/password
pub async fn admin_reset_password(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    meta: ClientMeta,
    admin: AdminUser,
    Path(id): Path<i64>,
    PfsJson(req): PfsJson<AdminPasswordReq>,
) -> Result<StatusCode, ApiError> {
    let now = st.now();
    let user = st
        .repo
        .get_user(id)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("user not found".into()), rid(&headers)))?;
    check_password_strength(
        &req.new_password,
        &user.username,
        st.cfg.auth.password_min_len,
    )
    .map_err(|e| ApiError::new(e, rid(&headers)))?;
    let np = req.new_password.clone();
    let hash = tokio::task::spawn_blocking(move || hash_password(&np))
        .await
        .map_err(|e| ApiError::new(PfsError::Internal(format!("hash task: {e}")), rid(&headers)))?
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    st.repo
        .update_user(
            id,
            UserPatch {
                password_hash: Some(hash),
                bump_token_version: true,
                now: Some(now),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    let _ = st
        .repo
        .append_audit(&AuditEvent {
            id: 0,
            actor_id: Some(admin.0.id),
            action: pfs_core::audit_actions::USER_PASSWORD_RESET.into(),
            target: Some(user.username.clone()),
            result: AuditResult::Ok,
            ip: meta.ip.clone(),
            user_agent: meta.user_agent.clone(),
            detail: None,
            created_at: now,
        })
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct DeleteUserQuery {
    #[serde(default)]
    pub purge: bool,
}

/// DELETE /api/v1/admin/users/{id}?purge=false
/// 默认：status=disabled + token_version+1 + 撤销全部分享，文件与配额保留（审计 user.delete）。
/// purge=true：同步物理删除根目录与用户元数据，释放配额并允许用户名复用（审计 user.purge）。
pub async fn delete_user(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    meta: ClientMeta,
    admin: AdminUser,
    Path(id): Path<i64>,
    Query(q): Query<DeleteUserQuery>,
) -> Result<Response, ApiError> {
    let now = st.now();
    let user = st
        .repo
        .get_user(id)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("user not found".into()), rid(&headers)))?;
    if user.role == Role::Admin && user.status == UserStatus::Active {
        let admins = st
            .repo
            .count_admins()
            .await
            .map_err(|e| ApiError::new(e, rid(&headers)))?;
        if admins <= 1 {
            return Err(ApiError::new(
                PfsError::Conflict("cannot disable the last admin".into()),
                rid(&headers),
            ));
        }
    }

    if q.purge {
        // 与配额分配共用串行锁，避免并发创建/调整配额绕过上限。
        let _quota_guard = QUOTA_GUARD.lock().await;
        let root = st.cfg.user_root(user.uid);
        let rm = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&root))
            .await
            .map_err(|e| ApiError::new(PfsError::Internal(format!("purge task: {e}")), rid(&headers)));
        match rm {
            Ok(Ok(())) => {}
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            Ok(Err(e)) => {
                return Err(ApiError::new(
                    PfsError::Internal(format!("remove user root: {e}")),
                    rid(&headers),
                ));
            }
            Err(_) => return Err(ApiError::new(PfsError::Internal("purge task failed".into()), rid(&headers))),
        }
        st.repo
            .delete_user_purge(id)
            .await
            .map_err(|e| ApiError::new(e, rid(&headers)))?;
        let _ = st
            .repo
            .append_audit(&AuditEvent {
                id: 0,
                actor_id: Some(admin.0.id),
                action: pfs_core::audit_actions::USER_PURGE.into(),
                target: Some(user.username.clone()),
                result: AuditResult::Ok,
                ip: meta.ip.clone(),
                user_agent: meta.user_agent.clone(),
                detail: Some(format!("uid={}", user.uid)),
                created_at: now,
            })
            .await;
        return Ok((
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "purged": true, "id": id })),
        )
            .into_response());
    }

    st.repo
        .update_user(
            id,
            UserPatch {
                status: Some(UserStatus::Disabled),
                bump_token_version: true,
                now: Some(now),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    let _ = st
        .repo
        .revoke_all_shares_of_user(id, "owner_disabled", now)
        .await;
    let _ = st
        .repo
        .append_audit(&AuditEvent {
            id: 0,
            actor_id: Some(admin.0.id),
            action: pfs_core::audit_actions::USER_DELETE.into(),
            target: Some(user.username.clone()),
            result: AuditResult::Ok,
            ip: meta.ip.clone(),
            user_agent: meta.user_agent.clone(),
            detail: Some("soft delete: status=disabled".into()),
            created_at: now,
        })
        .await;
    // 标准 204：不携带响应体，也不得带 Content-Length（RFC 7230 §3.3.2）。
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Debug, Deserialize)]
pub struct AuditListQuery {
    pub actor_id: Option<i64>,
    pub action: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<i64>,
}

/// GET /api/v1/admin/audit
pub async fn list_audit(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    _admin: AdminUser,
    Query(q): Query<AuditListQuery>,
) -> Result<Json<ListResp<AuditItem>>, ApiError> {
    let parse_time = |s: Option<String>| -> Result<Option<chrono::DateTime<chrono::Utc>>, PfsError> {
        match s {
            None => Ok(None),
            Some(v) if v.is_empty() => Ok(None),
            Some(v) => chrono::DateTime::parse_from_rfc3339(&v)
                .map(|d| Some(d.with_timezone(&chrono::Utc)))
                .map_err(|_| PfsError::BadRequest("invalid time".into())),
        }
    };
    let (items, next) = st
        .repo
        .list_audit(AuditQuery {
            actor_id: q.actor_id,
            action: q.action,
            from: parse_time(q.from).map_err(|e| ApiError::new(e, rid(&headers)))?,
            to: parse_time(q.to).map_err(|e| ApiError::new(e, rid(&headers)))?,
            cursor: parse_cursor(q.cursor).map_err(|e| ApiError::new(e, rid(&headers)))?,
            limit: q.limit.unwrap_or(50),
        })
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    Ok(Json(ListResp {
        items: items.iter().map(AuditItem::from).collect(),
        next_cursor: next.map(|n| n.to_string()),
    }))
}

/// GET /api/v1/admin/stats
pub async fn stats(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    _admin: AdminUser,
) -> Result<Json<StatsResp>, ApiError> {
    let s = st
        .repo
        .stats()
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    let disk_free = disk_free_bytes(&st.cfg.storage.data_dir).unwrap_or(0);
    let pool = disk_total_bytes(&st.cfg.storage.data_dir).unwrap_or(0);
    let allocatable = pool as i64 - s.allocated_quota_bytes;
    Ok(Json(StatsResp {
        users: s.users,
        files: s.files,
        total_bytes: s.total_bytes,
        disk_free_bytes: disk_free,
        pool_bytes: pool,
        allocated_quota_bytes: s.allocated_quota_bytes,
        allocatable_bytes: allocatable,
    }))
}

fn statvfs_of(path: &str) -> Option<libc::statvfs> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(st)
}

fn disk_free_bytes(path: &str) -> Option<u64> {
    let st = statvfs_of(path)?;
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

fn disk_total_bytes(path: &str) -> Option<u64> {
    let st = statvfs_of(path)?;
    Some(st.f_blocks as u64 * st.f_frsize as u64)
}

/// 配额分配串行化，避免并发请求各自通过校验后总和超出存储池。
static QUOTA_GUARD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 校验变更后「已分配配额总和 <= 存储池容量」，Δ 为本次增量（可为负）。
async fn check_pool_quota(st: &AppState, delta: i64) -> Result<(), PfsError> {
    let pool = disk_total_bytes(&st.cfg.storage.data_dir).unwrap_or(0) as i64;
    let allocated = st.repo.stats().await?.allocated_quota_bytes;
    let next = allocated.saturating_add(delta);
    if next > pool {
        return Err(PfsError::BadRequest(format!(
            "quota exceeds storage pool: {} bytes allocatable",
            (pool - allocated).max(0)
        )));
    }
    Ok(())
}
