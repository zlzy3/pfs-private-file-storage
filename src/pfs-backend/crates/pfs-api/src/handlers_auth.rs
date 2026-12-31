//! 认证接口（7.4）。

use crate::dto::*;
use crate::error::{ApiError, PfsJson};
use crate::state::{request_id_of, AppState, AuthUser, ClientMeta};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::Json;
use pfs_auth::{check_password_strength, hash_password, verify_password};
use pfs_core::{AuditEvent, AuditResult, PfsError, Role, UserStatus};
use pfs_store::NewUser;
use std::sync::Arc;

fn rid(h: &HeaderMap) -> String {
    request_id_of(h)
}

/// POST /api/v1/auth/login
///
/// PFS-S01：账号维度失败计数 + 锁定（默认连续 5 次失败锁定 15 分钟），
/// 审计写入真实来源 IP 与 User-Agent。
pub async fn login(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    meta: ClientMeta,
    PfsJson(req): PfsJson<LoginReq>,
) -> Result<Json<LoginResp>, ApiError> {
    let now = st.now();
    let user = st
        .repo
        .get_user_by_username(&req.username)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;

    // 统一提示，不区分用户不存在/密码错误（7.4）
    let user = match user {
        Some(u) => u,
        None => {
            // 仍执行一次哈希校验，避免时序差异
            let _ = verify_password(&req.password, "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$0000000000000000000000000000000000000000000");
            return Err(ApiError::new(
                PfsError::Unauthorized("invalid credentials".into()),
                rid(&headers),
            ));
        }
    };

    // 锁定检查：锁定期间直接拒绝，不进行密码校验（避免继续消耗 Argon2 算力）
    if let Some(until) = user.locked_until {
        if until > now {
            let _ = st
                .repo
                .append_audit(&AuditEvent {
                    id: 0,
                    actor_id: Some(user.id),
                    action: pfs_core::audit_actions::AUTH_LOGIN.into(),
                    target: Some(user.username.clone()),
                    result: AuditResult::Denied,
                    ip: meta.ip.clone(),
                    user_agent: meta.user_agent.clone(),
                    detail: Some("account locked".into()),
                    created_at: now,
                })
                .await;
            return Err(ApiError::new(
                PfsError::TooManyRequests("account temporarily locked".into()),
                rid(&headers),
            ));
        }
    }

    let pw = req.password.clone();
    let hash = user.password_hash.clone();
    let ok = tokio::task::spawn_blocking(move || verify_password(&pw, &hash))
        .await
        .unwrap_or(false);
    if !ok {
        // 失败计数 + 达到阈值则锁定
        let (attempts, locked_until) = st
            .repo
            .record_login_failure(
                user.id,
                now,
                st.cfg.auth.login_max_failures,
                st.cfg.auth.login_lock_secs,
            )
            .await
            .unwrap_or((0, None));
        let detail = match locked_until {
            Some(_) => Some(format!(
                "account locked for {}s after {} failures",
                st.cfg.auth.login_lock_secs, st.cfg.auth.login_max_failures
            )),
            None => Some(format!("failed_attempts={attempts}")),
        };
        let _ = st
            .repo
            .append_audit(&AuditEvent {
                id: 0,
                actor_id: Some(user.id),
                action: pfs_core::audit_actions::AUTH_LOGIN.into(),
                target: Some(user.username.clone()),
                result: AuditResult::Denied,
                ip: meta.ip.clone(),
                user_agent: meta.user_agent.clone(),
                detail,
                created_at: now,
            })
            .await;
        return Err(ApiError::new(
            PfsError::Unauthorized("invalid credentials".into()),
            rid(&headers),
        ));
    }
    if user.status != UserStatus::Active {
        return Err(ApiError::new(
            PfsError::Forbidden("account disabled".into()),
            rid(&headers),
        ));
    }
    // 登录成功：清零失败计数与锁定
    let _ = st.repo.clear_login_failures(user.id).await;
    let (token, exp) = st
        .jwt
        .issue(user.id, user.token_version, now)
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    let _ = st
        .repo
        .append_audit(&AuditEvent {
            id: 0,
            actor_id: Some(user.id),
            action: pfs_core::audit_actions::AUTH_LOGIN.into(),
            target: Some(user.username.clone()),
            result: AuditResult::Ok,
            ip: meta.ip.clone(),
            user_agent: meta.user_agent.clone(),
            detail: None,
            created_at: now,
        })
        .await;
    Ok(Json(LoginResp {
        token,
        expires_at: exp.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        user: UserBrief::from(&user),
    }))
}

/// POST /api/v1/auth/register（仅创建 role=user；role 字段被忽略）
///
/// PFS-S02：默认关闭（auth.allow_register=false），返回 403；
/// 若开启，则必须提供与 auth.register_invite_code 一致的邀请码。
pub async fn register(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    meta: ClientMeta,
    PfsJson(req): PfsJson<RegisterReq>,
) -> Result<(axum::http::StatusCode, Json<RegisterResp>), ApiError> {
    let now = st.now();
    if !st.cfg.auth.allow_register {
        return Err(ApiError::new(
            PfsError::Forbidden("registration disabled".into()),
            rid(&headers),
        ));
    }
    if !st.cfg.auth.register_invite_code.is_empty()
        && req.invite_code.as_deref() != Some(st.cfg.auth.register_invite_code.as_str())
    {
        return Err(ApiError::new(
            PfsError::Forbidden("invalid invite code".into()),
            rid(&headers),
        ));
    }
    let username = req.username.trim().to_string();
    if username.is_empty() || username.len() > 64 {
        return Err(ApiError::new(
            PfsError::BadRequest("invalid username".into()),
            rid(&headers),
        ));
    }
    if username.eq_ignore_ascii_case("admin") {
        return Err(ApiError::new(
            PfsError::Conflict("username reserved".into()),
            rid(&headers),
        ));
    }
    check_password_strength(&req.password, &username, st.cfg.auth.password_min_len)
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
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
    let uid = next_uid(&st).await.map_err(|e| ApiError::new(e, rid(&headers)))?;
    let user = st
        .repo
        .create_user(NewUser {
            username: username.clone(),
            password_hash: hash,
            role: Role::User,
            quota_bytes: st.cfg.quota.default_quota_bytes,
            uid,
            gid: uid,
            now,
        })
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    // 创建用户根目录（0700，属主 uid:gid）
    ensure_user_root(&st, uid).map_err(|e| ApiError::new(e, rid(&headers)))?;
    let _ = st
        .repo
        .append_audit(&AuditEvent {
            id: 0,
            actor_id: Some(user.id),
            action: pfs_core::audit_actions::USER_CREATE.into(),
            target: Some(user.username.clone()),
            result: AuditResult::Ok,
            ip: meta.ip.clone(),
            user_agent: meta.user_agent.clone(),
            detail: Some("self-register".into()),
            created_at: now,
        })
        .await;
    Ok((
        axum::http::StatusCode::CREATED,
        Json(RegisterResp {
            id: user.id,
            username: user.username,
            role: user.role.as_str().to_string(),
        }),
    ))
}

/// 分配下一个 uid（uid_base 起，取 max(uid)+1）。
pub async fn next_uid(st: &AppState) -> Result<u32, PfsError> {
    let max = st.repo.max_uid().await?;
    let base = st.cfg.uid.base;
    Ok(match max {
        Some(m) if m >= base => m + 1,
        _ => base + 1,
    })
}

/// 创建用户根目录并设置属主/权限（8.1）。
pub fn ensure_user_root(st: &AppState, uid: u32) -> Result<(), PfsError> {
    let root = st.cfg.user_root(uid);
    std::fs::create_dir_all(&root)
        .map_err(|e| PfsError::Internal(format!("create user root: {e}")))?;
    let c = std::ffi::CString::new(root.as_str())
        .map_err(|_| PfsError::Internal("bad user root path".into()))?;
    unsafe {
        if libc::chown(c.as_ptr(), uid, uid) != 0 {
            return Err(PfsError::Internal("chown user root failed".into()));
        }
        if libc::chmod(c.as_ptr(), 0o700) != 0 {
            return Err(PfsError::Internal("chmod user root failed".into()));
        }
    }
    Ok(())
}

/// GET /api/v1/auth/me
pub async fn me(State(st): State<Arc<AppState>>, user: AuthUser) -> Json<MeResp> {
    let _ = &st;
    Json(MeResp::from(&user.0))
}

/// POST /api/v1/auth/password
pub async fn change_password(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
    PfsJson(req): PfsJson<ChangePasswordReq>,
) -> Result<axum::http::StatusCode, ApiError> {
    let now = st.now();
    let pw = req.old_password.clone();
    let hash = user.0.password_hash.clone();
    let ok = tokio::task::spawn_blocking(move || verify_password(&pw, &hash))
        .await
        .unwrap_or(false);
    if !ok {
        return Err(ApiError::new(
            PfsError::Unauthorized("old password incorrect".into()),
            rid(&headers),
        ));
    }
    check_password_strength(
        &req.new_password,
        &user.0.username,
        st.cfg.auth.password_min_len,
    )
    .map_err(|e| ApiError::new(e, rid(&headers)))?;
    let np = req.new_password.clone();
    let new_hash = tokio::task::spawn_blocking(move || hash_password(&np))
        .await
        .map_err(|e| ApiError::new(PfsError::Internal(format!("hash task: {e}")), rid(&headers)))?
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    st.repo
        .update_user(
            user.0.id,
            pfs_store::UserPatch {
                password_hash: Some(new_hash),
                bump_token_version: true,
                now: Some(now),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// POST /api/v1/auth/logout → 204；token_version += 1
pub async fn logout(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
) -> Result<axum::http::StatusCode, ApiError> {
    let now = st.now();
    st.repo
        .update_user(
            user.0.id,
            pfs_store::UserPatch {
                bump_token_version: true,
                now: Some(now),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}
