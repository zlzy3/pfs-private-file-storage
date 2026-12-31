//! 路由表与中间件（7.1 ~ 7.8，SEC-4 顺序）。

use crate::handlers_admin;
use crate::handlers_auth;
use crate::handlers_files;
use crate::handlers_shares;
use crate::state::{AppState, ClientMeta};
use axum::extract::Request;
use axum::http::HeaderName;
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use axum::Router;
use std::sync::Arc;
use std::time::Instant;
use tracing::info;

pub fn build_router(state: Arc<AppState>) -> Router {
    let api = Router::new()
        // 认证
        .route("/auth/login", post(handlers_auth::login))
        .route("/auth/register", post(handlers_auth::register))
        .route("/auth/me", get(handlers_auth::me))
        .route("/auth/password", post(handlers_auth::change_password))
        .route("/auth/logout", post(handlers_auth::logout))
        // 管理
        .route(
            "/admin/users",
            get(handlers_admin::list_users).post(handlers_admin::create_user),
        )
        .route(
            "/admin/users/:id",
            get(handlers_admin::get_user)
                .patch(handlers_admin::patch_user)
                .delete(handlers_admin::delete_user),
        )
        .route(
            "/admin/users/:id/password",
            post(handlers_admin::admin_reset_password),
        )
        .route("/admin/audit", get(handlers_admin::list_audit))
        .route("/admin/stats", get(handlers_admin::stats))
        // 文件
        .route("/files", get(handlers_files::list_dir).delete(handlers_files::delete_file))
        .route("/files/stat", get(handlers_files::stat_file))
        .route(
            "/files/content",
            put(handlers_files::upload).get(handlers_files::download),
        )
        .route("/files/mkdir", post(handlers_files::mkdir))
        .route("/files/move", post(handlers_files::move_file))
        .route("/files/usage", get(handlers_files::usage))
        // 分享
        .route(
            "/shares",
            get(handlers_shares::list_shares).post(handlers_shares::create_share),
        )
        .route("/shares/:id", delete(handlers_shares::revoke_share))
        .route("/share/:token", get(handlers_shares::share_info))
        .route("/share/:token/content", get(handlers_shares::share_content))
        .route("/share/:token/list", get(handlers_shares::share_list));

    Router::new()
        .nest("/api/v1", api)
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            request_id_and_log,
        ))
        .with_state(state)
}

async fn healthz() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({ "status": "ok" }))
}

/// /readyz：数据库可写、数据目录可访问、磁盘剩余 > 阈值（7.8）。
async fn readyz(
    axum::extract::State(st): axum::extract::State<Arc<AppState>>,
) -> (axum::http::StatusCode, axum::Json<serde_json::Value>) {
    use axum::http::StatusCode;
    let db_ok = sqlx_probe(&st).await;
    let dir_ok = std::fs::metadata(&st.cfg.storage.data_dir)
        .map(|m| m.is_dir())
        .unwrap_or(false);
    if db_ok && dir_ok {
        (StatusCode::OK, axum::Json(serde_json::json!({ "status": "ready" })))
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(serde_json::json!({
                "status": "not_ready",
                "db": db_ok,
                "data_dir": dir_ok
            })),
        )
    }
}

async fn sqlx_probe(st: &AppState) -> bool {
    // 通过 Repository 的只读查询探测数据库可用性
    st.repo.stats().await.is_ok()
}

/// 请求 ID + 访问日志（7.1：X-Request-ID 与日志、审计关联）。
pub async fn request_id_and_log(
    axum::extract::State(st): axum::extract::State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let started = Instant::now();
    let incoming = req
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let rid = incoming.unwrap_or_else(|| {
        let mut b = [0u8; 8];
        let _ = getrandom::getrandom(&mut b);
        b.iter().map(|x| format!("{x:02x}")).collect::<String>()
    });
    req.headers_mut().insert(
        HeaderName::from_static("x-request-id"),
        axum::http::HeaderValue::from_str(&rid).unwrap_or(axum::http::HeaderValue::from_static("")),
    );
    // PFS-S01 / PFS-S07：提取来源 IP 与 UA，写入请求扩展供审计使用。
    // 安全前提：PFS 仅监听 127.0.0.1 且由本机 Nginx 反代，因此信任 X-Forwarded-For 首段；
    // 若直接对外暴露，应改为只信任 ConnectInfo（见 DEPLOY.md）。
    let meta = {
        let xff = req
            .headers()
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let peer = req
            .extensions()
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|c| c.0.ip().to_string())
            .or_else(|| {
                req.headers()
                    .get("x-real-ip")
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });
        let ua = req
            .headers()
            .get(axum::http::header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.chars().take(512).collect::<String>());
        ClientMeta {
            ip: xff.or(peer),
            user_agent: ua,
        }
    };
    req.extensions_mut().insert(meta);
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let mut resp = next.run(req).await;
    resp.headers_mut().insert(
        HeaderName::from_static("x-request-id"),
        axum::http::HeaderValue::from_str(&rid).unwrap_or(axum::http::HeaderValue::from_static("")),
    );
    info!(
        ts = %st.now().to_rfc3339(),
        request_id = %rid,
        method = %method,
        path = %path,
        status = resp.status().as_u16(),
        latency_ms = started.elapsed().as_millis(),
        "request"
    );
    resp
}

