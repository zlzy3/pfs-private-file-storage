//! R7 补测：AA-06 / AA-07 / AA-18（PFS 私有文件存储系统）。
//!
//! - AA-06 上传中途客户端中断 → quota_reservations 记录为 released、used_bytes 恢复、tmp/ 无残留
//! - AA-07 崩溃（kill -9）后重启 → 超时预占被释放、pfs check 输出 INV-1 差异为 0
//! - AA-18 子进程降权后 geteuid()==目标 uid；人为使 setuid 失败 → 接口 500 且审计记录
//!         drop_privilege_failed，无文件被写入
//!
//! 需要以 root 运行（真实 fork 降权）；非 root 时相关用例自动跳过。

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use pfs_api::config::Config;
use pfs_api::router::build_router;
use pfs_api::state::{AppState, Clock};
use pfs_auth::{hash_password, JwtIssuer};
use pfs_core::Role;
use pfs_store::{NewUser, Repository, SqliteRepo};
use std::sync::Arc;
use tokio::sync::{Mutex, Semaphore};
use tower::ServiceExt;

struct TestApp {
    app: axum::Router,
    state: Arc<AppState>,
    _dir: tempfile::TempDir,
    db_path: String,
    alice_id: i64,
    alice_token: String,
    admin_token: String,
}

fn can_drop() -> bool {
    unsafe { libc::geteuid() == 0 }
}

async fn call(app: &axum::Router, req: Request<Body>) -> (StatusCode, serde_json::Value, String) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let rid = resp
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v = if ct.contains("json") {
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    } else {
        serde_json::Value::Null
    };
    (status, v, rid)
}

/// 建一个测试应用。`alice_uid` 可指定（AA-18 用非法 uid 注入 setuid 失败）。
async fn setup_with_uid(alice_uid: u32) -> TestApp {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_string_lossy().to_string();
    let data_dir = format!("{root}/data");
    let tmp_dir = format!("{root}/tmp");
    std::fs::create_dir_all(format!("{root}/db")).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let cfg = Config {
        storage: pfs_api::config::StorageConfig {
            root: root.clone(),
            data_dir: data_dir.clone(),
            tmp_dir: tmp_dir.clone(),
            max_file_bytes: 1024 * 1024,
            min_free_bytes: 0,
            ..Default::default()
        },
        quota: pfs_api::config::QuotaConfig {
            default_quota_bytes: 4096,
        },
        limits: pfs_api::config::LimitsConfig::default(),
        ..Default::default()
    };

    let db_path = format!("{root}/db/pfs.db");
    let db_url = format!("sqlite://{db_path}?mode=rwc");
    let repo = Arc::new(SqliteRepo::connect(&db_url).await.unwrap());
    let jwt = JwtIssuer::new(vec![42u8; 32], 3600).unwrap();

    let now = chrono::Utc::now();
    let hash = hash_password("password12345").unwrap();
    let admin = repo
        .create_user(NewUser {
            username: "admin".into(),
            password_hash: hash.clone(),
            role: Role::Admin,
            quota_bytes: 4096,
            uid: 20001,
            gid: 20001,
            now,
        })
        .await
        .unwrap();
    let alice = repo
        .create_user(NewUser {
            username: "alice".into(),
            password_hash: hash,
            role: Role::User,
            quota_bytes: 4096,
            uid: alice_uid,
            gid: alice_uid,
            now,
        })
        .await
        .unwrap();

    for uid in [20001u32, alice_uid] {
        if uid == u32::MAX {
            continue; // 非法 uid，不建目录
        }
        let r = cfg.user_root(uid);
        std::fs::create_dir_all(&r).unwrap();
        let c = std::ffi::CString::new(r.as_str()).unwrap();
        unsafe {
            libc::chown(c.as_ptr(), uid, uid);
            libc::chmod(c.as_ptr(), 0o700);
        }
    }

    let state = Arc::new(AppState {
        repo: repo.clone() as Arc<dyn Repository>,
        jwt: jwt.clone(),
        cfg: cfg.clone(),
        clock: Arc::new(chrono::Utc::now) as Clock,
        upload_global: Arc::new(Semaphore::new(4)),
        upload_per_user: Mutex::new(std::collections::HashMap::new()),
    });
    let app = build_router(state.clone());

    let mk = |id: i64, tv: i64| jwt.issue(id, tv, now).unwrap().0;
    let admin_token = mk(admin.id, admin.token_version);
    let alice_token = mk(alice.id, alice.token_version);

    TestApp {
        app,
        state,
        _dir: dir,
        db_path,
        alice_id: alice.id,
        alice_token,
        admin_token,
    }
}

async fn setup() -> TestApp {
    setup_with_uid(20002).await
}

fn get(path: &str, token: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().method("GET").uri(path);
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    b.body(Body::empty()).unwrap()
}

fn put(path: &str, token: &str, body: Vec<u8>, content_length: Option<usize>) -> Request<Body> {
    let mut b = Request::builder()
        .method("PUT")
        .uri(path)
        .header("authorization", format!("Bearer {token}"));
    if let Some(l) = content_length {
        b = b.header("content-length", l.to_string());
    }
    b.body(Body::from(body)).unwrap()
}

// ===========================================================================
// AA-06：上传中途客户端中断 → reservation released、used_bytes 恢复、tmp 无残留
// ===========================================================================
#[tokio::test]
async fn aa06_upload_abort_releases_reservation_and_leaves_no_residue() {
    if !can_drop() {
        return;
    }
    let t = setup().await;

    // 构造一个「中途断开」的请求体：先给 100 字节，再抛连接重置错误。
    // Content-Length 声明 1000，实际只到 100 字节即中断。
    let stream = futures::stream::iter(vec![
        Ok::<bytes::Bytes, std::io::Error>(bytes::Bytes::from(vec![7u8; 100])),
        Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "client aborted mid-upload",
        )),
    ]);
    let req = Request::builder()
        .method("PUT")
        .uri("/api/v1/files/content?path=/aborted.bin")
        .header("authorization", format!("Bearer {}", t.alice_token))
        .header("content-length", "1000")
        .body(Body::from_stream(stream))
        .unwrap();

    let (status, body, _) = call(&t.app, req).await;
    assert!(
        status == StatusCode::BAD_REQUEST || status == StatusCode::INTERNAL_SERVER_ERROR,
        "中断上传应返回 4xx/5xx 错误，实际 {status} {body}"
    );

    // 1) used_bytes 恢复为 0
    let (_, me, _) = call(&t.app, get("/api/v1/auth/me", Some(&t.alice_token))).await;
    assert_eq!(
        me["used_bytes"], 0,
        "上传中断后 used_bytes 未恢复: {me}"
    );

    // 2) quota_reservations 中该记录为 released
    let pool = sqlx::SqlitePool::connect(&format!("sqlite://{}?mode=ro", t.db_path))
        .await
        .unwrap();
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT id, state, bytes FROM quota_reservations WHERE user_id = ? ORDER BY created_at",
    )
    .bind(t.alice_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 1, "应只有 1 条预占记录: {rows:?}");
    assert_eq!(rows[0].1, "released", "预占记录应为 released: {rows:?}");
    assert_eq!(rows[0].2, 1000);

    // 3) 目标文件不存在（无半成品落盘）
    let (s, _, _) = call(
        &t.app,
        get("/api/v1/files/stat?path=/aborted.bin", Some(&t.alice_token)),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "中断上传不应留下文件元数据");

    // 4) tmp/ 无残留
    let tmp_dir = format!("{}/tmp", t._dir.path().to_string_lossy());
    let leftovers: Vec<String> = std::fs::read_dir(&tmp_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert!(leftovers.is_empty(), "tmp/ 有残留: {leftovers:?}");

    // 5) INV-1 对账无差异
    let diffs = t.state.repo.reconcile_inv1().await.unwrap();
    assert!(diffs.is_empty(), "INV-1 mismatch: {diffs:?}");
}

// ===========================================================================
// AA-07：崩溃（kill -9）后重启 → 超时预占被释放、pfs check 输出 INV-1 差异为 0
// ===========================================================================
/// 进程内模拟「崩溃后重启」的恢复路径：崩溃遗留的 reserved 预占在超时后由
/// 启动时的 release_expired_reservations 释放，随后 reconcile_inv1 无差异。
/// 真实 kill -9 + 重启 + `pfs check` 的进程级验证见 tests/aa07_crash_recovery.sh。
#[tokio::test]
async fn aa07_crash_leftover_reservation_is_released_on_restart() {
    if !can_drop() {
        return;
    }
    let t = setup().await;

    // 模拟崩溃前已预占但未提交：直接写一条 reserved 预占（等价于上传中途进程被杀）
    let now = chrono::Utc::now();
    let expired = now - chrono::Duration::seconds(60);
    t.state
        .repo
        .reserve_quota("crashed-upload", t.alice_id, 1000, expired, expired)
        .await
        .unwrap();
    let (_, me, _) = call(&t.app, get("/api/v1/auth/me", Some(&t.alice_token))).await;
    assert_eq!(me["used_bytes"], 1000, "崩溃遗留预占应占用 used_bytes");

    // 重启路径：serve 启动时调用 release_expired_reservations(now)
    let n = t
        .state
        .repo
        .release_expired_reservations(now)
        .await
        .unwrap();
    assert_eq!(n, 1, "应释放 1 条超时预占");

    let (_, me, _) = call(&t.app, get("/api/v1/auth/me", Some(&t.alice_token))).await;
    assert_eq!(me["used_bytes"], 0, "重启后 used_bytes 应恢复为 0");

    let resv = t
        .state
        .repo
        .get_reservation("crashed-upload")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        resv.state,
        pfs_core::ReservationState::Released,
        "超时预占应为 released"
    );

    // pfs check 的判定依据：reconcile_inv1 返回空
    let diffs = t.state.repo.reconcile_inv1().await.unwrap();
    assert!(diffs.is_empty(), "INV-1 差异应为 0: {diffs:?}");
}

// ===========================================================================
// AA-18：setuid 失败注入 → 接口 500 且审计记录 drop_privilege_failed，无文件写入
// ===========================================================================
#[tokio::test]
async fn aa18_setuid_failure_returns_500_audits_drop_privilege_failed_and_writes_nothing() {
    if !can_drop() {
        return;
    }
    // 注入：用户 uid 设为 u32::MAX，setuid(4294967295) 返回 EINVAL → 子进程降权失败
    let t = setup_with_uid(u32::MAX).await;

    let (status, body, _) = call(
        &t.app,
        put(
            "/api/v1/files/content?path=/should_not_exist.bin",
            &t.alice_token,
            vec![1u8; 16],
            Some(16),
        ),
    )
    .await;
    println!("AA18_500_BODY={body}");
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "setuid 失败应返回 500，实际 {status} {body}"
    );

    // 无文件被写入（元数据与磁盘均无）
    let (s, _, _) = call(
        &t.app,
        get(
            "/api/v1/files/stat?path=/should_not_exist.bin",
            Some(&t.alice_token),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND, "降权失败时不得写入文件");

    // 审计中应有 drop_privilege_failed 记录
    let (s, v, _) = call(
        &t.app,
        get("/api/v1/admin/audit?limit=100", Some(&t.admin_token)),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let text = v.to_string();
    assert!(
        text.contains("drop_privilege_failed"),
        "审计未记录 drop_privilege_failed: {text}"
    );
}
