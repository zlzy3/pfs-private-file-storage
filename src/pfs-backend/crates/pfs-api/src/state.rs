//! 应用状态与认证提取器（4.2 强制顺序：认证 → 取角色 → 授权）。

use crate::config::Config;
use crate::error::ApiError;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use pfs_auth::JwtIssuer;
use pfs_core::{PfsError, User};
use pfs_store::Repository;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, Semaphore};

/// 可注入时钟：领域层不调用 now()，由外部注入。
pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub struct AppState {
    pub repo: Arc<dyn Repository>,
    pub jwt: JwtIssuer,
    pub cfg: Config,
    pub clock: Clock,
    /// 全局上传并发（默认 64）。
    pub upload_global: Arc<Semaphore>,
    /// 单用户上传并发（默认 3）。
    pub upload_per_user: Mutex<HashMap<i64, Arc<Semaphore>>>,
}

impl AppState {
    pub fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    pub fn user_semaphore(&self, user_id: i64) -> Arc<Semaphore> {
        // 同步获取：用 try_lock 失败时退化为新建（并发上限仍由全局信号量兜底）
        let mut guard = match self.upload_per_user.try_lock() {
            Ok(g) => g,
            Err(_) => return Arc::new(Semaphore::new(self.cfg.limits.max_concurrent_uploads_per_user)),
        };
        guard
            .entry(user_id)
            .or_insert_with(|| {
                Arc::new(Semaphore::new(
                    self.cfg.limits.max_concurrent_uploads_per_user,
                ))
            })
            .clone()
    }
}

/// 已认证用户（每次请求查库取 role/status，SEC-1 / SEC-2）。
#[derive(Debug, Clone)]
pub struct AuthUser(pub User);

impl AuthUser {
    pub fn id(&self) -> i64 {
        self.0.id
    }
}

/// 从 Authorization: Bearer <jwt> 提取并校验。
pub fn extract_bearer(headers: &HeaderMap) -> Option<String> {
    let v = headers.get(axum::http::header::AUTHORIZATION)?.to_str().ok()?;
    let rest = v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer "))?;
    let t = rest.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

/// 认证：验签 → 验 exp → 查库 → 比对 token_version → 校验 status。
pub async fn authenticate(state: &AppState, headers: &HeaderMap) -> Result<User, PfsError> {
    let token = extract_bearer(headers)
        .ok_or_else(|| PfsError::Unauthorized("missing bearer token".into()))?;
    let claims = state.jwt.verify_at(&token, state.now())?;
    let user = state
        .repo
        .get_user(claims.sub)
        .await?
        .ok_or_else(|| PfsError::Unauthorized("user not found".into()))?;
    if user.token_version != claims.tv {
        return Err(PfsError::Unauthorized("token revoked".into()));
    }
    if !user.is_active() {
        return Err(PfsError::Forbidden("account disabled".into()));
    }
    Ok(user)
}

#[axum::async_trait]
impl FromRequestParts<Arc<AppState>> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let user = authenticate(state, &parts.headers)
            .await
            .map_err(|e| ApiError::new(e, request_id_of(&parts.headers)))?;
        Ok(AuthUser(user))
    }
}

/// 管理员提取器：在 AuthUser 基础上要求 role == admin（SEC-2）。
pub struct AdminUser(pub User);

#[axum::async_trait]
impl FromRequestParts<Arc<AppState>> for AdminUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let user = authenticate(state, &parts.headers)
            .await
            .map_err(|e| ApiError::new(e, request_id_of(&parts.headers)))?;
        if let Err(e) = pfs_core::policy::require_admin(&user) {
            // F-02 / INV-10：越权访问管理接口必须留痕（拒绝结果 + 请求路径）。
            let meta = parts
                .extensions
                .get::<ClientMeta>()
                .cloned()
                .unwrap_or_else(|| ClientMeta::from_headers(&parts.headers));
            let _ = state
                .repo
                .append_audit(&pfs_core::AuditEvent {
                    id: 0,
                    actor_id: Some(user.id),
                    action: "admin.access_denied".into(),
                    target: Some(parts.uri.path().to_string()),
                    result: pfs_core::AuditResult::Denied,
                    ip: meta.ip.clone(),
                    user_agent: meta.user_agent.clone(),
                    detail: Some(format!("{} {}", parts.method, parts.uri.path())),
                    created_at: state.now(),
                })
                .await;
            return Err(ApiError::new(e, request_id_of(&parts.headers)));
        }
        Ok(AdminUser(user))
    }
}

/// 客户端元信息（PFS-S01 / PFS-S07）：来源 IP 与 User-Agent，供审计写入。
/// 由 `request_id_and_log` 中间件写入请求扩展；handler 通过提取器读取。
#[derive(Debug, Clone, Default)]
pub struct ClientMeta {
    pub ip: Option<String>,
    pub user_agent: Option<String>,
}

impl ClientMeta {
    /// 从请求头提取（仅当中间件未写入扩展时的兜底，例如单元测试直接调用 handler）。
    pub fn from_headers(headers: &HeaderMap) -> Self {
        let ip = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let user_agent = headers
            .get(axum::http::header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.chars().take(512).collect::<String>());
        ClientMeta { ip, user_agent }
    }
}

#[axum::async_trait]
impl FromRequestParts<Arc<AppState>> for ClientMeta {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        Ok(parts
            .extensions
            .get::<ClientMeta>()
            .cloned()
            .unwrap_or_else(|| ClientMeta::from_headers(&parts.headers)))
    }
}

pub fn request_id_of(headers: &HeaderMap) -> String {
    headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

/// 降权失败判定（F-04 / AA-18）：pfs-fs 在 setuid 失败时统一返回该消息。
pub fn is_drop_privilege_failure(e: &PfsError) -> bool {
    matches!(e, PfsError::Internal(m) if m == "privilege drop failed")
}
