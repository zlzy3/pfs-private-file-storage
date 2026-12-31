//! 文件接口（7.6）：上传（预占→流式写入→提交）、下载（Range）、列表、stat、mkdir、move、delete、usage。

use crate::dto::*;
use crate::error::{ApiError, PfsJson};
use crate::state::{request_id_of, AppState, AuthUser, ClientMeta};
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::Utc;
use pfs_core::{normalize_user_path, FileKind, FileMeta, NormalizedPath, PfsError};
use pfs_fs::{read_stream_begin, reap_async, write_stream_begin};
use pfs_store::FileQuery;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::io::AsyncReadExt;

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

fn norm(p: &str) -> Result<NormalizedPath, PfsError> {
    normalize_user_path(p)
}

// ---------- GET /api/v1/files ----------

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub path: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<i64>,
}

pub async fn list_dir(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
    Query(q): Query<ListQuery>,
) -> Result<Json<ListDirResp>, ApiError> {
    let path = norm(q.path.as_deref().unwrap_or("/")).map_err(|e| ApiError::new(e, rid(&headers)))?;
    // 目录必须存在且为 dir
    let meta = st
        .repo
        .get_file(user.id(), &path)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    match meta {
        Some(m) if m.kind == FileKind::File => {
            return Err(ApiError::new(
                PfsError::Unprocessable("path is a file".into()),
                rid(&headers),
            ))
        }
        None if !path.is_root() => {
            return Err(ApiError::new(
                PfsError::NotFound("directory not found".into()),
                rid(&headers),
            ))
        }
        _ => {}
    }
    let (items, next) = st
        .repo
        .list_dir(FileQuery {
            owner_id: user.id(),
            parent: path.clone(),
            cursor: parse_cursor(q.cursor).map_err(|e| ApiError::new(e, rid(&headers)))?,
            limit: q.limit.unwrap_or(100),
        })
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    Ok(Json(ListDirResp {
        path: path.as_str().to_string(),
        items: items.iter().map(FileItem::from).collect(),
        next_cursor: next.map(|n| n.to_string()),
    }))
}

// ---------- GET /api/v1/files/stat ----------

#[derive(Debug, Deserialize)]
pub struct PathQuery {
    pub path: Option<String>,
}

pub async fn stat_file(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
    Query(q): Query<PathQuery>,
) -> Result<Json<StatResp>, ApiError> {
    let path = norm(q.path.as_deref().unwrap_or("")).map_err(|e| ApiError::new(e, rid(&headers)))?;
    let meta = st
        .repo
        .get_file(user.id(), &path)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("file not found".into()), rid(&headers)))?;
    Ok(Json(StatResp::from(&meta)))
}

// ---------- PUT /api/v1/files/content ----------

#[derive(Debug, Deserialize)]
pub struct UploadQuery {
    pub path: Option<String>,
    #[serde(default)]
    pub overwrite: bool,
}

/// F-04 / AA-18：降权失败（setuid 失败）写审计 `drop_privilege_failed`。
/// 覆盖 write_stream_begin / write_chunk / finish 三个失败分支。
async fn audit_drop_privilege_failure(
    st: &AppState,
    user: &AuthUser,
    client: &ClientMeta,
    path: &NormalizedPath,
    e: &PfsError,
    now: chrono::DateTime<Utc>,
) {
    if !crate::state::is_drop_privilege_failure(e) {
        return;
    }
    let _ = st
        .repo
        .append_audit(&pfs_core::AuditEvent {
            id: 0,
            actor_id: Some(user.id()),
            action: pfs_core::audit_actions::DROP_PRIVILEGE_FAILED.into(),
            target: Some(path.as_str().to_string()),
            result: pfs_core::AuditResult::Error,
            ip: client.ip.clone(),
            user_agent: client.user_agent.clone(),
            detail: Some("setuid failed in worker".into()),
            created_at: now,
        })
        .await;
}

pub async fn upload(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    client: ClientMeta,
    user: AuthUser,
    Query(q): Query<UploadQuery>,
    body: Body,
) -> Result<(StatusCode, Json<UploadResp>), ApiError> {
    let now = st.now();
    let path = norm(q.path.as_deref().unwrap_or("")).map_err(|e| ApiError::new(e, rid(&headers)))?;
    if path.is_root() {
        return Err(ApiError::new(
            PfsError::BadRequest("cannot upload to root".into()),
            rid(&headers),
        ));
    }
    // Content-Length 必填（7.6）
    let content_length: i64 = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or_else(|| ApiError::new(PfsError::LengthRequired, rid(&headers)))?;
    if content_length < 0 {
        return Err(ApiError::new(
            PfsError::BadRequest("invalid content-length".into()),
            rid(&headers),
        ));
    }
    // 单文件上限
    pfs_core::policy::check_file_size(content_length, st.cfg.storage.max_file_bytes)
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    // 磁盘剩余阈值（507）
    if let Some(free) = disk_free(&st.cfg.storage.data_dir) {
        if (free as i64) < st.cfg.storage.min_free_bytes {
            return Err(ApiError::new(
                PfsError::InsufficientStorage("disk space low".into()),
                rid(&headers),
            ));
        }
    }
    // 同名存在性检查 + 覆盖写时记录原文件字节，用于扣除旧占用
    let existing = st
        .repo
        .get_file(user.id(), &path)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    let credit_bytes: i64 = match existing {
        Some(ref f) if f.kind == FileKind::Dir => {
            return Err(ApiError::new(
                PfsError::Unprocessable("path is a directory".into()),
                rid(&headers),
            ));
        }
        Some(ref f) if !q.overwrite => {
            return Err(ApiError::new(
                PfsError::Conflict("file exists".into()),
                rid(&headers),
            ));
        }
        Some(ref f) => f.size_bytes.max(0),
        None => 0,
    };
    // 配额预检（快速失败）：覆盖写按 used_bytes - old_size + new_size 判定
    let mut quick_user = user.0.clone();
    quick_user.used_bytes = (quick_user.used_bytes - credit_bytes).max(0);
    pfs_core::policy::check_quota(&quick_user, content_length)
        .map_err(|e| ApiError::new(e, rid(&headers)))?;

    // 并发控制：全局 + 单用户（429）
    let global = st
        .upload_global
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::new(PfsError::TooManyRequests("too many uploads".into()), rid(&headers)))?;
    let user_sem = st.user_semaphore(user.id());
    let _user_permit = user_sem
        .try_acquire_owned()
        .map_err(|_| ApiError::new(PfsError::TooManyRequests("too many uploads".into()), rid(&headers)))?;

    // 配额预占（6.4）
    let upload_id = uuid::Uuid::now_v7().to_string();
    let expires_at = now + chrono::Duration::hours(1);
    st.repo
        .reserve_quota(&upload_id, user.id(), content_length, credit_bytes, now, expires_at)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;

    // 流式写入降权子进程
    let root = st.cfg.user_root(user.0.uid);
    let rel = path.relative().to_string();
    let mut session = match write_stream_begin(
        user.0.uid,
        user.0.gid,
        &root,
        &rel,
        content_length as u64,
        q.overwrite,
    )
    .await
    {
        Ok(s) => s,
        Err(e) => {
            let _ = st
                .repo
                .release_quota(&upload_id, user.id(), content_length)
                .await;
            // F-04 / AA-18：降权失败属安全事件，必须写审计。
            audit_drop_privilege_failure(&st, &user, &client, &path, &e, now).await;
            return Err(ApiError::new(e, rid(&headers)));
        }
    };

    let mut hasher = Sha256::new();
    let mut received: i64 = 0;
    let mut stream = body.into_data_stream();
    use futures::StreamExt;
    let mut write_err: Option<PfsError> = None;
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(_) => {
                write_err = Some(PfsError::BadRequest("body stream error".into()));
                break;
            }
        };
        received += chunk.len() as i64;
        if received > content_length {
            write_err = Some(PfsError::BadRequest("body exceeds content-length".into()));
            break;
        }
        hasher.update(&chunk);
        if let Err(e) = session.write_chunk(&chunk).await {
            write_err = Some(e);
            break;
        }
    }
    if write_err.is_none() && received != content_length {
        write_err = Some(PfsError::BadRequest("body shorter than content-length".into()));
    }
    if let Some(e) = write_err {
        // 中止：关闭 socket，子进程退出并删除半成品；释放预占
        drop(session);
        let _ = st
            .repo
            .release_quota(&upload_id, user.id(), content_length)
            .await;
        audit_drop_privilege_failure(&st, &user, &client, &path, &e, now).await;
        return Err(ApiError::new(e, rid(&headers)));
    }
    if let Err(e) = session.finish().await {
        let _ = st
            .repo
            .release_quota(&upload_id, user.id(), content_length)
            .await;
        audit_drop_privilege_failure(&st, &user, &client, &path, &e, now).await;
        return Err(ApiError::new(e, rid(&headers)));
    }

    let sha = hex(&hasher.finalize());
    let meta = st
        .repo
        .commit_upload(
            &upload_id,
            user.id(),
            &path,
            content_length,
            credit_bytes,
            None,
            Some(&sha),
            now,
        )
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    drop(global);
    let _ = st
        .repo
        .append_audit(&pfs_core::AuditEvent {
            id: 0,
            actor_id: Some(user.id()),
            action: pfs_core::audit_actions::FILE_UPLOAD.into(),
            target: Some(meta.path.as_str().to_string()),
            result: pfs_core::AuditResult::Ok,
            ip: client.ip.clone(),
            user_agent: client.user_agent.clone(),
            detail: None,
            created_at: now,
        })
        .await;
    Ok((
        StatusCode::CREATED,
        Json(UploadResp {
            path: meta.path.as_str().to_string(),
            size_bytes: meta.size_bytes,
            sha256: sha,
        }),
    ))
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn disk_free(path: &str) -> Option<u64> {
    let c = std::ffi::CString::new(path).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

// ---------- GET /api/v1/files/content ----------

pub async fn download(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
    Query(q): Query<PathQuery>,
) -> Result<Response, ApiError> {
    let path = norm(q.path.as_deref().unwrap_or("")).map_err(|e| ApiError::new(e, rid(&headers)))?;
    let meta = st
        .repo
        .get_file(user.id(), &path)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("file not found".into()), rid(&headers)))?;
    if meta.kind == FileKind::Dir {
        return Err(ApiError::new(
            PfsError::Unprocessable("path is a directory".into()),
            rid(&headers),
        ));
    }
    let root = st.cfg.user_root(user.0.uid);
    let rel = path.relative().to_string();
    let total = meta.size_bytes as u64;

    // Range 解析（单区间；多区间不支持 → 200 全量）
    let range = parse_range(headers.get(header::RANGE).and_then(|v| v.to_str().ok()), total);
    let (offset, len, status) = match range {
        Some((s, e)) => (s, e - s + 1, StatusCode::PARTIAL_CONTENT),
        None => (0, total, StatusCode::OK),
    };

    let (mut stream, pid, payload_len) = read_stream_begin(
        user.0.uid,
        user.0.gid,
        &root,
        &rel,
        offset,
        if range.is_some() { len } else { 0 },
    )
    .await
    .map_err(|e| ApiError::new(e, rid(&headers)))?;

    let body_stream = async_stream_from(stream, pid, payload_len as usize);
    let mut resp = Response::builder()
        .status(status)
        .header(header::CONTENT_LENGTH, payload_len.to_string())
        .header(
            header::CONTENT_TYPE,
            meta.mime.clone().unwrap_or_else(|| "application/octet-stream".into()),
        )
        .header(
            header::CONTENT_DISPOSITION,
            content_disposition(meta.path.file_name().unwrap_or("download")),
        )
        .header(header::ACCEPT_RANGES, "bytes")
        .body(Body::from_stream(body_stream))
        .map_err(|e| ApiError::new(PfsError::Internal(format!("build response: {e}")), rid(&headers)))?;
    if let Some(sha) = &meta.sha256 {
        if let Ok(v) = HeaderValue::from_str(&format!("\"{sha}\"")) {
            resp.headers_mut().insert(header::ETAG, v);
        }
    }
    if status == StatusCode::PARTIAL_CONTENT {
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {}-{}/{}", offset, offset + len - 1, total)) {
            resp.headers_mut().insert(header::CONTENT_RANGE, v);
        }
    }
    Ok(resp)
}

/// 解析单区间 Range: bytes=start-end / bytes=start- / bytes=-suffix。
fn parse_range(h: Option<&str>, total: u64) -> Option<(u64, u64)> {
    let h = h?;
    let rest = h.strip_prefix("bytes=")?;
    if rest.contains(',') {
        return None; // 多区间不支持
    }
    let (a, b) = rest.split_once('-')?;
    if a.is_empty() {
        // 后缀区间
        let n: u64 = b.parse().ok()?;
        if n == 0 || total == 0 {
            return None;
        }
        let start = total.saturating_sub(n);
        return Some((start, total - 1));
    }
    let start: u64 = a.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if b.is_empty() {
        total - 1
    } else {
        b.parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

fn content_disposition(name: &str) -> String {
    // filename*=UTF-8''<percent-encoded>
    let mut enc = String::new();
    for b in name.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                enc.push(*b as char)
            }
            _ => enc.push_str(&format!("%{:02X}", b)),
        }
    }
    format!("attachment; filename*=UTF-8''{enc}")
}

/// 把 worker 的 UnixStream 转成 Body 流。
fn async_stream_from(
    stream: tokio::net::UnixStream,
    pid: i32,
    len: usize,
) -> impl futures::Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send {
    futures::stream::unfold(
        (stream, pid, len, false),
        |(mut stream, pid, left, done)| async move {
            if done || left == 0 {
                if !done {
                    let _ = reap_async(pid).await;
                }
                return None;
            }
            let mut buf = vec![0u8; left.min(64 * 1024)];
            match stream.read(&mut buf).await {
                Ok(0) => {
                    let _ = reap_async(pid).await;
                    None
                }
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok(bytes::Bytes::from(buf)), (stream, pid, left - n, false)))
                }
                Err(e) => {
                    let _ = reap_async(pid).await;
                    Some((Err(e), (stream, pid, 0, true)))
                }
            }
        },
    )
}

// ---------- POST /api/v1/files/mkdir ----------

pub async fn mkdir(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
    PfsJson(req): PfsJson<MkdirReq>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let now = st.now();
    let path = norm(&req.path).map_err(|e| ApiError::new(e, rid(&headers)))?;
    if path.is_root() {
        return Err(ApiError::new(
            PfsError::BadRequest("cannot mkdir root".into()),
            rid(&headers),
        ));
    }
    if let Some(existing) = st
        .repo
        .get_file(user.id(), &path)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
    {
        if existing.kind == FileKind::File {
            return Err(ApiError::new(
                PfsError::Unprocessable("path is a file".into()),
                rid(&headers),
            ));
        }
        return Err(ApiError::new(
            PfsError::Conflict("directory exists".into()),
            rid(&headers),
        ));
    }
    let root = st.cfg.user_root(user.0.uid);
    let rel = path.relative().to_string();
    let uid = user.0.uid;
    let gid = user.0.gid;
    let root2 = root.clone();
    let rel2 = rel.clone();
    tokio::task::spawn_blocking(move || {
        use pfs_fs::FileBackend;
        pfs_fs::ForkWorker::new().mkdir(uid, gid, &root2, &rel2)
    })
    .await
    .map_err(|e| ApiError::new(PfsError::Internal(format!("mkdir task: {e}")), rid(&headers)))?
    .map_err(|e| ApiError::new(e, rid(&headers)))?;

    // 记录目录元数据（含父目录链）
    let mut cur = NormalizedPath::root();
    for seg in path.segments() {
        cur = cur.join(seg).map_err(|e| ApiError::new(e, rid(&headers)))?;
        if st
            .repo
            .get_file(user.id(), &cur)
            .await
            .map_err(|e| ApiError::new(e, rid(&headers)))?
            .is_none()
        {
            st.repo
                .upsert_file(&FileMeta {
                    id: 0,
                    owner_id: user.id(),
                    path: cur.clone(),
                    kind: FileKind::Dir,
                    size_bytes: 0,
                    mime: None,
                    sha256: None,
                    created_at: now,
                    updated_at: now,
                    deleted_at: None,
                })
                .await
                .map_err(|e| ApiError::new(e, rid(&headers)))?;
        }
    }
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "path": path.as_str() })),
    ))
}

// ---------- POST /api/v1/files/move ----------

pub async fn move_file(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
    PfsJson(req): PfsJson<MoveReq>,
) -> Result<Json<MoveResp>, ApiError> {
    let now = st.now();
    let from = norm(&req.from).map_err(|e| ApiError::new(e, rid(&headers)))?;
    let to = norm(&req.to).map_err(|e| ApiError::new(e, rid(&headers)))?;
    if from.is_root() || to.is_root() {
        return Err(ApiError::new(
            PfsError::BadRequest("cannot move root".into()),
            rid(&headers),
        ));
    }
    if from == to {
        return Err(ApiError::new(
            PfsError::BadRequest("source equals target".into()),
            rid(&headers),
        ));
    }
    // 目录不能移动到自身子路径
    if to.is_within(&from) {
        return Err(ApiError::new(
            PfsError::BadRequest("cannot move into itself".into()),
            rid(&headers),
        ));
    }
    let src = st
        .repo
        .get_file(user.id(), &from)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("source not found".into()), rid(&headers)))?;
    if st
        .repo
        .get_file(user.id(), &to)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .is_some()
    {
        return Err(ApiError::new(
            PfsError::Conflict("target exists".into()),
            rid(&headers),
        ));
    }
    let root = st.cfg.user_root(user.0.uid);
    let uid = user.0.uid;
    let gid = user.0.gid;
    let (r1, r2) = (root.clone(), root.clone());
    let (f1, t1) = (from.relative().to_string(), to.relative().to_string());
    tokio::task::spawn_blocking(move || {
        use pfs_fs::FileBackend;
        pfs_fs::ForkWorker::new().rename(uid, gid, &r1, &f1, &t1)
    })
    .await
    .map_err(|e| ApiError::new(PfsError::Internal(format!("rename task: {e}")), rid(&headers)))?
    .map_err(|e| ApiError::new(e, rid(&headers)))?;
    let _ = r2;

    st.repo
        .move_file(user.id(), &from, &to, now)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    // 移动后撤销 from 及其子路径下的分享（ADR-06）
    let _ = st
        .repo
        .revoke_shares_under_path(user.id(), &from, "moved", now)
        .await;
    let _ = src;
    Ok(Json(MoveResp {
        from: from.as_str().to_string(),
        to: to.as_str().to_string(),
    }))
}

// ---------- DELETE /api/v1/files ----------

#[derive(Debug, Deserialize)]
pub struct DeleteQuery {
    pub path: Option<String>,
    #[serde(default)]
    pub recursive: bool,
}

pub async fn delete_file(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    client: ClientMeta,
    user: AuthUser,
    Query(q): Query<DeleteQuery>,
) -> Result<StatusCode, ApiError> {
    let now = st.now();
    let path = norm(q.path.as_deref().unwrap_or("")).map_err(|e| ApiError::new(e, rid(&headers)))?;
    if path.is_root() {
        return Err(ApiError::new(
            PfsError::BadRequest("cannot delete root".into()),
            rid(&headers),
        ));
    }
    let meta = st
        .repo
        .get_file(user.id(), &path)
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("file not found".into()), rid(&headers)))?;

    let root = st.cfg.user_root(user.0.uid);
    let uid = user.0.uid;
    let gid = user.0.gid;
    let rel = path.relative().to_string();
    let recursive = q.recursive;

    if meta.kind == FileKind::Dir && !recursive {
        // 非空目录 → 409
        let (children, _) = st
            .repo
            .list_dir(FileQuery {
                owner_id: user.id(),
                parent: path.clone(),
                cursor: None,
                limit: 1,
            })
            .await
            .map_err(|e| ApiError::new(e, rid(&headers)))?;
        if !children.is_empty() {
            return Err(ApiError::new(
                PfsError::Conflict("directory not empty".into()),
                rid(&headers),
            ));
        }
    }

    let root2 = root.clone();
    let rel2 = rel.clone();
    tokio::task::spawn_blocking(move || {
        use pfs_fs::FileBackend;
        pfs_fs::ForkWorker::new().unlink(uid, gid, &root2, &rel2, recursive)
    })
    .await
    .map_err(|e| ApiError::new(PfsError::Internal(format!("unlink task: {e}")), rid(&headers)))?
    .map_err(|e| ApiError::new(e, rid(&headers)))?;

    // 软删除 + 撤销分享 + 扣减 used_bytes
    let removed = if meta.kind == FileKind::Dir {
        st.repo
            .soft_delete_subtree(user.id(), &path, now)
            .await
            .map_err(|e| ApiError::new(e, rid(&headers)))?
    } else {
        st.repo
            .soft_delete_file(user.id(), &path, now)
            .await
            .map_err(|e| ApiError::new(e, rid(&headers)))?;
        vec![meta.clone()]
    };
    let freed: i64 = removed
        .iter()
        .filter(|m| m.kind == FileKind::File)
        .map(|m| m.size_bytes)
        .sum();
    if freed > 0 {
        // 通过释放一条已提交的预占来扣减 used_bytes：直接更新 users
        let _ = st.repo.adjust_used_bytes(user.id(), -freed).await;
    }
    let _ = st
        .repo
        .revoke_shares_under_path(user.id(), &path, "deleted", now)
        .await;
    let _ = st
        .repo
        .append_audit(&pfs_core::AuditEvent {
            id: 0,
            actor_id: Some(user.id()),
            action: pfs_core::audit_actions::FILE_DELETE.into(),
            target: Some(path.as_str().to_string()),
            result: pfs_core::AuditResult::Ok,
            ip: client.ip.clone(),
            user_agent: client.user_agent.clone(),
            detail: None,
            created_at: now,
        })
        .await;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- GET /api/v1/files/usage ----------

pub async fn usage(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
) -> Result<Json<UsageResp>, ApiError> {
    let u = st
        .repo
        .get_user(user.id())
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?
        .ok_or_else(|| ApiError::new(PfsError::NotFound("user not found".into()), rid(&headers)))?;
    // 当前用户未删除的文件数（不再误用全局 stats().files）
    let count = st
        .repo
        .count_user_files(user.id())
        .await
        .map_err(|e| ApiError::new(e, rid(&headers)))?;
    Ok(Json(UsageResp {
        quota_bytes: u.quota_bytes,
        used_bytes: u.used_bytes,
        file_count: count,
    }))
}

/// 让 IntoResponse 可用（避免未使用告警）。
#[allow(dead_code)]
fn _assert_into_response(r: Response) -> Response {
    r.into_response()
}

#[allow(dead_code)]
fn _now() -> chrono::DateTime<Utc> {
    Utc::now()
}
