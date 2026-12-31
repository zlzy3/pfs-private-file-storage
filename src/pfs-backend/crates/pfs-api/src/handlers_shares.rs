//! 分享接口（7.7）。

use crate::dto::*;
use crate::error::{ApiError, PfsJson};
use crate::state::{request_id_of, AppState, AuthUser, ClientMeta};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use pfs_auth::{hash_token, random_token};
use pfs_core::{
    normalize_user_path, policy, AuditEvent, AuditResult, FileKind, NormalizedPath, PfsError,
};
use pfs_store::{NewShare, ShareQuery};
use serde::Deserialize;
use std::sync::Arc;

fn rid(h: &HeaderMap) -> String {
    request_id_of(h)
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

/// POST /api/v1/shares
pub async fn create_share(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    client: ClientMeta,
    user: AuthUser,
    PfsJson(req): PfsJson<CreateShareReq>,
) -> Result<(StatusCode, Json<CreateShareResp>), ApiError> {
    let now = st.now();
    let path = normalize_user_path(&req.path).map_err(|e| ApiError::new(e, rid(&headers)))?;
    policy::check_share_ttl(req.expires_in_seconds).map_err(|e| ApiError::new(e, rid(&headers)))?;

    let meta = st
        .repo
        .get_file(user.id(), &path)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("path not found".into()), rid(&headers)))?;

    let recipient = st
        .repo
        .get_user_by_username(&req.recipient_username)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("recipient not found".into()), rid(&headers)))?;
    if !recipient.is_active() {
        return Err(ApiError::new(
            PfsError::BadRequest("recipient is not active".into()),
            rid(&headers),
        ));
    }
    if recipient.id == user.id() {
        return Err(ApiError::new(
            PfsError::BadRequest("cannot share with yourself".into()),
            rid(&headers),
        ));
    }

    let token = random_token().map_err(|e| ApiError::new(e, rid(&headers)))?;
    let token_hash = hash_token(&token);
    let expires_at = now + chrono::Duration::seconds(req.expires_in_seconds);
    let share = st
        .repo
        .create_share(NewShare {
            token_hash,
            owner_id: user.id(),
            target_path: path.clone(),
            target_kind: meta.kind,
            recipient_id: recipient.id,
            expires_at,
            now,
        })
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;

    let _ = st
        .repo
        .append_audit(&AuditEvent {
            id: 0,
            actor_id: Some(user.id()),
            action: pfs_core::audit_actions::SHARE_CREATE.into(),
            target: Some(path.as_str().to_string()),
            result: AuditResult::Ok,
            ip: client.ip.clone(),
            user_agent: client.user_agent.clone(),
            detail: None,
            created_at: now,
        })
        .await;

    Ok((
        StatusCode::CREATED,
        Json(CreateShareResp {
            id: share.id,
            token: token.clone(),
            url: format!("/s/{token}"),
            target_path: share.target_path.as_str().to_string(),
            target_kind: share.target_kind.as_str().to_string(),
            recipient: ShareRecipient {
                id: recipient.id,
                username: recipient.username,
            },
            permission: "read".into(),
            expires_at: share.expires_at.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        }),
    ))
}

#[derive(Debug, Deserialize)]
pub struct ListSharesQuery {
    pub direction: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<i64>,
}

/// GET /api/v1/shares?direction=outgoing|incoming
pub async fn list_shares(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
    Query(q): Query<ListSharesQuery>,
) -> Result<Json<ListResp<ShareItem>>, ApiError> {
    let now = st.now();
    let outgoing = match q.direction.as_deref() {
        None | Some("outgoing") => true,
        Some("incoming") => false,
        Some(_) => {
            return Err(ApiError::new(
                PfsError::BadRequest("invalid direction".into()),
                rid(&headers),
            ))
        }
    };
    let (shares, next) = st
        .repo
        .list_shares(ShareQuery {
            user_id: user.id(),
            outgoing,
            cursor: parse_cursor(q.cursor).map_err(|e| ApiError::new(e, rid(&headers)))?,
            limit: q.limit.unwrap_or(50),
        })
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;

    let mut items = Vec::with_capacity(shares.len());
    for s in &shares {
        // 列表展示对方用户名
        let other_id = if outgoing { s.recipient_id } else { s.owner_id };
        let other = st
            .repo
            .get_user(other_id)
            .await
            .map_err(|e| ApiError::new(e, rid(&headers)))?;
        items.push(ShareItem {
            id: s.id,
            target_path: s.target_path.as_str().to_string(),
            target_kind: s.target_kind.as_str().to_string(),
            recipient: other.map(|u| u.username).unwrap_or_default(),
            permission: "read".into(),
            expires_at: s.expires_at.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            revoked_at: s
                .revoked_at
                .map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string()),
            status: policy::share_status(s, now).to_string(),
            created_at: s.created_at.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        });
    }
    Ok(Json(ListResp {
        items,
        next_cursor: next.map(|n| n.to_string()),
    }))
}

/// DELETE /api/v1/shares/{id} → 204；仅分享者可撤销
pub async fn revoke_share(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    client: ClientMeta,
    user: AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let now = st.now();
    let share = st
        .repo
        .get_share(id)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("share not found".into()), rid(&headers)))?;
    if share.owner_id != user.id() {
        // 越权统一 404，避免存在性泄露
        return Err(ApiError::new(
            PfsError::NotFound("share not found".into()),
            rid(&headers),
        ));
    }
    let changed = st
        .repo
        .revoke_share(id, user.id(), "manual", now)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    if changed {
        let _ = st
            .repo
            .append_audit(&AuditEvent {
                id: 0,
                actor_id: Some(user.id()),
                action: pfs_core::audit_actions::SHARE_REVOKE.into(),
                target: Some(share.target_path.as_str().to_string()),
                result: AuditResult::Ok,
                ip: client.ip.clone(),
                user_agent: client.user_agent.clone(),
                detail: None,
                created_at: now,
            })
            .await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// 解析 token → 分享记录（不存在 → 404）。
async fn resolve_share(
    st: &AppState,
    token: &str,
    headers: &HeaderMap,
) -> Result<pfs_core::Share, ApiError> {
    let hash = hash_token(token);
    st.repo
        .get_share_by_token_hash(&hash)
        .await
        .map_err(|e| ApiError::new(e, rid(headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("share not found".into()), rid(headers)))
}

/// GET /api/v1/share/{token}
pub async fn share_info(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
    Path(token): Path<String>,
) -> Result<Json<ShareInfoResp>, ApiError> {
    let now = st.now();
    let share = resolve_share(&st, &token, &headers).await?;
    policy::check_share_access(&share, user.id(), now, None)
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    let owner = st
        .repo
        .get_user(share.owner_id)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("owner not found".into()), rid(&headers)))?;
    Ok(Json(ShareInfoResp {
        target_path: share.target_path.as_str().to_string(),
        target_kind: share.target_kind.as_str().to_string(),
        permission: "read".into(),
        expires_at: share.expires_at.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        owner: ShareRecipient {
            id: owner.id,
            username: owner.username,
        },
    }))
}

#[derive(Debug, Deserialize)]
pub struct SharePathQuery {
    pub path: Option<String>,
}

/// GET /api/v1/share/{token}/content?path=
pub async fn share_content(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    client: ClientMeta,
    user: AuthUser,
    Path(token): Path<String>,
    Query(q): Query<SharePathQuery>,
) -> Result<axum::response::Response, ApiError> {
    let now = st.now();
    let share = resolve_share(&st, &token, &headers).await?;
    let requested: Option<NormalizedPath> = match q.path.as_deref() {
        None | Some("") => None,
        Some(p) => Some(normalize_user_path(p).map_err(|e| ApiError::new(e, rid(&headers)))?),
    };
    policy::check_share_access(&share, user.id(), now, requested.as_ref())
        .map_err(|e| ApiError::new(e, rid(&headers)))?;

    let path = match (&requested, share.target_kind) {
        (Some(p), _) => p.clone(),
        (None, FileKind::File) => share.target_path.clone(),
        (None, FileKind::Dir) => {
            return Err(ApiError::new(
                PfsError::BadRequest("path required for directory share".into()),
                rid(&headers),
            ))
        }
    };
    let meta = st
        .repo
        .get_file(share.owner_id, &path)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("file not found".into()), rid(&headers)))?;
    if meta.kind == FileKind::Dir {
        return Err(ApiError::new(
            PfsError::Unprocessable("path is a directory".into()),
            rid(&headers),
        ));
    }
    // 以分享者 uid 降权读取（4.4）
    let owner = st
        .repo
        .get_user(share.owner_id)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("owner not found".into()), rid(&headers)))?;
    let root = st.cfg.user_root(owner.uid);
    let rel = path.relative().to_string();
    let (mut stream, pid, payload_len) = pfs_fs::read_stream_begin(
        owner.uid,
        owner.gid,
        &root,
        &rel,
        0,
        0,
    )
    .await
    .map_err(|e| ApiError::new(e, rid(&headers)))?;

    let _ = st.repo.touch_share_access(share.id, now).await;
    let _ = st
        .repo
        .append_audit(&AuditEvent {
            id: 0,
            actor_id: Some(user.id()),
            action: pfs_core::audit_actions::FILE_DOWNLOAD.into(),
            target: Some(path.as_str().to_string()),
            result: AuditResult::Ok,
            ip: client.ip.clone(),
            user_agent: client.user_agent.clone(),
            detail: None,
            created_at: now,
        })
        .await;

    let body_stream = futures::stream::unfold(
        (stream, pid, payload_len as usize, false),
        |(mut stream, pid, left, done)| async move {
            use tokio::io::AsyncReadExt;
            if done || left == 0 {
                if !done {
                    let _ = pfs_fs::reap_async(pid).await;
                }
                return None;
            }
            let mut buf = vec![0u8; left.min(64 * 1024)];
            match stream.read(&mut buf).await {
                Ok(0) => {
                    let _ = pfs_fs::reap_async(pid).await;
                    None
                }
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok(bytes::Bytes::from(buf)), (stream, pid, left - n, false)))
                }
                Err(e) => {
                    let _ = pfs_fs::reap_async(pid).await;
                    Some((Err(e), (stream, pid, 0, true)))
                }
            }
        },
    );
    let resp = axum::response::Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_LENGTH, payload_len.to_string())
        .header(
            axum::http::header::CONTENT_TYPE,
            meta.mime.clone().unwrap_or_else(|| "application/octet-stream".into()),
        )
        .body(axum::body::Body::from_stream(body_stream))
        .map_err(|e| ApiError::new(PfsError::Internal(format!("build response: {e}")), rid(&headers)))?;
    Ok(resp)
}

/// GET /api/v1/share/{token}/list?path=（仅目录分享）
pub async fn share_list(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
    Path(token): Path<String>,
    Query(q): Query<SharePathQuery>,
) -> Result<Json<ShareListResp>, ApiError> {
    let now = st.now();
    let share = resolve_share(&st, &token, &headers).await?;
    // F-03：先判撤销/过期/接收者（410/403），再判分享类型（422），
    // 保证撤销后所有分享入口统一返回 410（PFS-0410）。
    policy::check_share_access(&share, user.id(), now, None)
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    if share.target_kind != FileKind::Dir {
        return Err(ApiError::new(
            PfsError::Unprocessable("not a directory share".into()),
            rid(&headers),
        ));
    }
    let path = match q.path.as_deref() {
        None | Some("") => share.target_path.clone(),
        Some(p) => normalize_user_path(p).map_err(|e| ApiError::new(e, rid(&headers)))?,
    };
    policy::check_share_access(&share, user.id(), now, Some(&path))
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    let (items, _) = st
        .repo
        .list_dir(pfs_store::FileQuery {
            owner_id: share.owner_id,
            parent: path.clone(),
            cursor: None,
            limit: 200,
        })
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    Ok(Json(ShareListResp {
        path: path.as_str().to_string(),
        items: items.iter().map(FileItem::from).collect(),
    }))
}
