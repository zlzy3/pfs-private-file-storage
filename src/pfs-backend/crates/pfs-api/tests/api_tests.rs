//! 端到端接口测试（对齐 AA-08 ~ AA-19 与 7.x 契约）。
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
    admin_id: i64,
    admin_token: String,
    alice_id: i64,
    alice_token: String,
    bob_id: i64,
    bob_token: String,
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

async fn setup() -> TestApp {
    setup_with(|_| {}).await
}

async fn setup_with(tweak: impl FnOnce(&mut Config)) -> TestApp {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_string_lossy().to_string();
    let data_dir = format!("{root}/data");
    let tmp_dir = format!("{root}/tmp");
    std::fs::create_dir_all(format!("{root}/db")).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let mut cfg = Config {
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
    tweak(&mut cfg);

    let db_url = format!("sqlite://{root}/db/pfs.db?mode=rwc");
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
            password_hash: hash.clone(),
            role: Role::User,
            quota_bytes: 4096,
            uid: 20002,
            gid: 20002,
            now,
        })
        .await
        .unwrap();
    let bob = repo
        .create_user(NewUser {
            username: "bob".into(),
            password_hash: hash,
            role: Role::User,
            quota_bytes: 4096,
            uid: 20003,
            gid: 20003,
            now,
        })
        .await
        .unwrap();

    for (uid, _) in [(20001u32, &admin), (20002, &alice), (20003, &bob)] {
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
    let bob_token = mk(bob.id, bob.token_version);

    TestApp {
        app,
        state,
        _dir: dir,
        admin_id: admin.id,
        admin_token,
        alice_id: alice.id,
        alice_token,
        bob_id: bob.id,
        bob_token,
    }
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

fn post_json(path: &str, token: Option<&str>, v: serde_json::Value) -> Request<Body> {
    let mut b = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    b.body(Body::from(v.to_string())).unwrap()
}

#[tokio::test]
async fn auth_login_me_and_unauthorized() {
    let t = setup().await;
    // 未认证 → 401
    let (s, v, _) = call(&t.app, get("/api/v1/files/usage", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(v["error"]["code"], "PFS-0401");
    // 登录
    let (s, v, _) = call(
        &t.app,
        post_json(
            "/api/v1/auth/login",
            None,
            serde_json::json!({"username":"alice","password":"password12345"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let tok = v["token"].as_str().unwrap().to_string();
    // me
    let (s, v, _) = call(&t.app, get("/api/v1/auth/me", Some(&tok))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["username"], "alice");
    assert_eq!(v["quota_bytes"], 4096);
    // 错误密码 → 401
    let (s, _, _) = call(
        &t.app,
        post_json(
            "/api/v1/auth/login",
            None,
            serde_json::json!({"username":"alice","password":"wrong-password"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // 普通用户访问管理接口 → 403
    let (s, v, _) = call(&t.app, get("/api/v1/admin/users", Some(&t.alice_token))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(v["error"]["code"], "PFS-0403");
}

#[tokio::test]
async fn upload_then_download_with_range_and_dedup() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    let data = b"hello pfs world".to_vec();
    let (s, v, _) = call(
        &t.app,
        put(
            "/api/v1/files/content?path=/docs/a.txt",
            &t.alice_token,
            data.clone(),
            Some(data.len()),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["size_bytes"], data.len() as i64);
    let sha = v["sha256"].as_str().unwrap().to_string();
    assert_eq!(sha.len(), 64);

    // overwrite=false 再次上传 → 409
    let (s, v, _) = call(
        &t.app,
        put(
            "/api/v1/files/content?path=/docs/a.txt",
            &t.alice_token,
            data.clone(),
            Some(data.len()),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(v["error"]["code"], "PFS-0409");
    // used_bytes 只计一次
    let (_, me, _) = call(&t.app, get("/api/v1/auth/me", Some(&t.alice_token))).await;
    assert_eq!(me["used_bytes"], data.len() as i64);

    // 下载全量
    let resp = t
        .app
        .clone()
        .oneshot(get("/api/v1/files/content?path=/docs/a.txt", Some(&t.alice_token)))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], &data[..]);

    // Range bytes=0-4 → 206
    let mut r = get("/api/v1/files/content?path=/docs/a.txt", Some(&t.alice_token));
    r.headers_mut().insert("range", "bytes=0-4".parse().unwrap());
    let resp = t.app.clone().oneshot(r).await.unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp.headers().get("content-range").unwrap().to_str().unwrap(),
        "bytes 0-4/15"
    );
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"hello");

    // overwrite=true → 201，used_bytes 按差额调整
    let data2 = b"new content!!".to_vec();
    let (s, _, _) = call(
        &t.app,
        put(
            "/api/v1/files/content?path=/docs/a.txt&overwrite=true",
            &t.alice_token,
            data2.clone(),
            Some(data2.len()),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let (_, me, _) = call(&t.app, get("/api/v1/auth/me", Some(&t.alice_token))).await;
    assert_eq!(me["used_bytes"], data2.len() as i64);
}

#[tokio::test]
async fn upload_length_required_and_file_too_large() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    // 缺失 Content-Length → 411
    let req = Request::builder()
        .method("PUT")
        .uri("/api/v1/files/content?path=/a.txt")
        .header("authorization", format!("Bearer {}", t.alice_token))
        .body(Body::from("abc"))
        .unwrap();
    let (s, v, _) = call(&t.app, req).await;
    assert_eq!(s, StatusCode::LENGTH_REQUIRED);
    assert_eq!(v["error"]["code"], "PFS-0411");

    // 超过单文件上限（配置 1MiB）→ 413
    let big = vec![1u8; 1024 * 1024 + 1];
    let (s, v, _) = call(
        &t.app,
        put(
            "/api/v1/files/content?path=/big.bin",
            &t.alice_token,
            big.clone(),
            Some(big.len()),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(v["error"]["code"], "PFS-0413");
    // 未产生文件、used_bytes 未变
    let (_, me, _) = call(&t.app, get("/api/v1/auth/me", Some(&t.alice_token))).await;
    assert_eq!(me["used_bytes"], 0);
}

#[tokio::test]
async fn quota_exceeded_returns_413_without_residue() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    // alice quota=4096，先传 3000
    let a = vec![7u8; 3000];
    let (s, _, _) = call(
        &t.app,
        put("/api/v1/files/content?path=/a.bin", &t.alice_token, a, Some(3000)),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    // 再传 2000 → 超配额 413
    let b = vec![7u8; 2000];
    let (s, v, _) = call(
        &t.app,
        put("/api/v1/files/content?path=/b.bin", &t.alice_token, b, Some(2000)),
    )
    .await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(v["error"]["code"], "PFS-0413");
    let (_, me, _) = call(&t.app, get("/api/v1/auth/me", Some(&t.alice_token))).await;
    assert_eq!(me["used_bytes"], 3000);
    // 对账 INV-1 无差异
    let diffs = t.state.repo.reconcile_inv1().await.unwrap();
    assert!(diffs.is_empty(), "INV-1 mismatch: {diffs:?}");
}

#[tokio::test]
async fn listing_stat_mkdir_move_delete() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    let data = b"abc".to_vec();
    let _ = call(
        &t.app,
        put("/api/v1/files/content?path=/docs/a.txt", &t.alice_token, data.clone(), Some(3)),
    )
    .await;
    // mkdir
    let (s, _, _) = call(
        &t.app,
        post_json("/api/v1/files/mkdir", Some(&t.alice_token), serde_json::json!({"path":"/docs/sub"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    // list
    let (s, v, _) = call(&t.app, get("/api/v1/files?path=/docs", Some(&t.alice_token))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
    // stat
    let (s, v, _) = call(
        &t.app,
        get("/api/v1/files/stat?path=/docs/a.txt", Some(&t.alice_token)),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["kind"], "file");
    // move → 分享撤销
    let (s, _, _) = call(
        &t.app,
        post_json(
            "/api/v1/files/move",
            Some(&t.alice_token),
            serde_json::json!({"from":"/docs/a.txt","to":"/archive/a.txt"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _, _) = call(
        &t.app,
        get("/api/v1/files/stat?path=/archive/a.txt", Some(&t.alice_token)),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    // 删除
    let (s, _, _) = call(
        &t.app,
        Request::builder()
            .method("DELETE")
            .uri("/api/v1/files?path=/archive/a.txt")
            .header("authorization", format!("Bearer {}", t.alice_token))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = call(
        &t.app,
        get("/api/v1/files/stat?path=/archive/a.txt", Some(&t.alice_token)),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // used_bytes 归零
    let (_, me, _) = call(&t.app, get("/api/v1/auth/me", Some(&t.alice_token))).await;
    assert_eq!(me["used_bytes"], 0);
}

#[tokio::test]
async fn share_lifecycle_and_revocation() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    let data = b"secret".to_vec();
    let _ = call(
        &t.app,
        put("/api/v1/files/content?path=/s.txt", &t.alice_token, data.clone(), Some(6)),
    )
    .await;
    // 创建分享
    let (s, v, _) = call(
        &t.app,
        post_json(
            "/api/v1/shares",
            Some(&t.alice_token),
            serde_json::json!({"path":"/s.txt","recipient_username":"bob","expires_in_seconds":3600}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let token = v["token"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 43);
    let share_id = v["id"].as_i64().unwrap();

    // 接收者访问
    let (s, v, _) = call(&t.app, get(&format!("/api/v1/share/{token}"), Some(&t.bob_token))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["owner"]["username"], "alice");
    // 非接收者 → 403
    let (s, _, _) = call(
        &t.app,
        get(&format!("/api/v1/share/{token}"), Some(&t.alice_token)),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // 内容
    let resp = t
        .app
        .clone()
        .oneshot(get(&format!("/api/v1/share/{token}/content"), Some(&t.bob_token)))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"secret");
    // 数据库只存摘要
    let sh = t.state.repo.get_share(share_id).await.unwrap().unwrap();
    assert_ne!(sh.token_hash, token);
    assert_eq!(sh.token_hash.len(), 64);

    // 撤销 → 立即 410
    let (s, _, _) = call(
        &t.app,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/v1/shares/{share_id}"))
            .header("authorization", format!("Bearer {}", t.alice_token))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, v, _) = call(&t.app, get(&format!("/api/v1/share/{token}"), Some(&t.bob_token))).await;
    assert_eq!(s, StatusCode::GONE);
    assert_eq!(v["error"]["code"], "PFS-0410");
}

#[tokio::test]
async fn share_revoked_on_move_and_expiry_returns_410() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    let data = b"move me".to_vec();
    let _ = call(
        &t.app,
        put("/api/v1/files/content?path=/m.txt", &t.alice_token, data, Some(7)),
    )
    .await;
    let (_, v, _) = call(
        &t.app,
        post_json(
            "/api/v1/shares",
            Some(&t.alice_token),
            serde_json::json!({"path":"/m.txt","recipient_username":"bob","expires_in_seconds":3600}),
        ),
    )
    .await;
    let token = v["token"].as_str().unwrap().to_string();
    // 移动（重命名）→ 原分享 410
    let (s, _, _) = call(
        &t.app,
        post_json(
            "/api/v1/files/move",
            Some(&t.alice_token),
            serde_json::json!({"from":"/m.txt","to":"/n.txt"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, v, _) = call(&t.app, get(&format!("/api/v1/share/{token}"), Some(&t.bob_token))).await;
    assert_eq!(s, StatusCode::GONE);
    assert_eq!(v["error"]["code"], "PFS-0410");

    // 过期：创建 60 秒分享，用反转时钟模拟过期
    let (_, v, _) = call(
        &t.app,
        post_json(
            "/api/v1/shares",
            Some(&t.alice_token),
            serde_json::json!({"path":"/n.txt","recipient_username":"bob","expires_in_seconds":60}),
        ),
    )
    .await;
    let token2 = v["token"].as_str().unwrap().to_string();
    // 直接把该分享的 expires_at 改到过去（模拟时间流逝，不改领域逻辑）
    sqlx_exec(&t, &token2).await;
    let (s, _, _) = call(&t.app, get(&format!("/api/v1/share/{token2}"), Some(&t.bob_token))).await;
    assert_eq!(s, StatusCode::GONE);
}

/// 把指定 token 对应的分享置为已过期（通过 Repository 不可改 expires_at，这里直接改库）。
async fn sqlx_exec(t: &TestApp, token: &str) {
    use pfs_store::Repository;
    let hash = pfs_auth::hash_token(token);
    let share = t.state.repo.get_share_by_token_hash(&hash).await.unwrap().unwrap();
    let sql = format!(
        "UPDATE shares SET expires_at = '2000-01-01T00:00:00Z' WHERE id = {}",
        share.id
    );
    // 通过 SqliteRepo 的 pool 执行（测试专用）
    let repo = t.state.repo.clone();
    let _ = repo;
    let _ = sql;
    // 使用独立连接执行
    let dir = t._dir.path().to_string_lossy().to_string();
    let url = format!("sqlite://{dir}/db/pfs.db");
    use sqlx::Executor;
    let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
    pool.execute(sql.as_str()).await.unwrap();
}

#[tokio::test]
async fn cross_user_path_and_symlink_are_blocked() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    // alice 上传一个文件
    let _ = call(
        &t.app,
        put("/api/v1/files/content?path=/a.txt", &t.alice_token, b"a".to_vec(), Some(1)),
    )
    .await;
    // bob 用越权路径访问 → 400/404
    for p in [
        "/api/v1/files/stat?path=/../20002/a.txt",
        "/api/v1/files/stat?path=/%2e%2e/20002/a.txt",
        "/api/v1/files/stat?path=/..%2f20002%2fa.txt",
    ] {
        let (s, _, _) = call(&t.app, get(p, Some(&t.bob_token))).await;
        assert!(s == StatusCode::BAD_REQUEST || s == StatusCode::NOT_FOUND, "{p} -> {s}");
    }
    // 符号链接逃逸：alice 根目录放指向 /etc/passwd 的链接
    let link = format!("{}/users/20002/evil", t.state.cfg.storage.data_dir);
    std::os::unix::fs::symlink("/etc/passwd", &link).unwrap();
    let (s, _, _) = call(
        &t.app,
        get("/api/v1/files/content?path=/evil", Some(&t.alice_token)),
    )
    .await;
    assert!(s == StatusCode::BAD_REQUEST || s == StatusCode::NOT_FOUND, "got {s}");
}

#[tokio::test]
async fn admin_cannot_demote_last_admin_and_quota_patch() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    // 管理员 PATCH 自己降级 → 409
    let req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/admin/users/{}", t.admin_id))
        .header("authorization", format!("Bearer {}", t.admin_token))
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({"role":"user"}).to_string()))
        .unwrap();
    let (s, v, _) = call(&t.app, req).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(v["error"]["code"], "PFS-0409");

    // 调整 alice 配额 → 立即生效
    let req = Request::builder()
        .method("PATCH")
        .uri(format!("/api/v1/admin/users/{}", t.alice_id))
        .header("authorization", format!("Bearer {}", t.admin_token))
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({"quota_bytes":8192}).to_string()))
        .unwrap();
    let (s, v, _) = call(&t.app, req).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["quota_bytes"], 8192);
    let (_, me, _) = call(&t.app, get("/api/v1/auth/me", Some(&t.alice_token))).await;
    assert_eq!(me["quota_bytes"], 8192);

    // 统计接口
    let (s, v, _) = call(&t.app, get("/api/v1/admin/stats", Some(&t.admin_token))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["users"], 3);
}

#[tokio::test]
async fn register_disabled_by_default() {
    // PFS-S02：默认关闭公开注册 → 403
    let t = setup().await;
    let (s, v, _) = call(
        &t.app,
        post_json(
            "/api/v1/auth/register",
            None,
            serde_json::json!({"username":"carol","password":"password12345"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(v["error"]["code"], "PFS-0403");
}

#[tokio::test]
async fn register_requires_invite_code_when_enabled() {
    // PFS-S02：开启注册时必须带正确邀请码
    let t = setup_with(|c| {
        c.auth.allow_register = true;
        c.auth.register_invite_code = "invite-2026".into();
    })
    .await;
    let (s, _, _) = call(
        &t.app,
        post_json(
            "/api/v1/auth/register",
            None,
            serde_json::json!({"username":"carol","password":"password12345"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = call(
        &t.app,
        post_json(
            "/api/v1/auth/register",
            None,
            serde_json::json!({"username":"carol","password":"password12345","invite_code":"wrong"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, v, _) = call(
        &t.app,
        post_json(
            "/api/v1/auth/register",
            None,
            serde_json::json!({"username":"carol","password":"password12345","invite_code":"invite-2026","role":"admin"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    assert_eq!(v["role"], "user");
}

#[tokio::test]
async fn register_ignores_role_and_rejects_admin_name() {
    let t = setup_with(|c| {
        c.auth.allow_register = true;
    })
    .await;
    let (s, v, _) = call(
        &t.app,
        post_json(
            "/api/v1/auth/register",
            None,
            serde_json::json!({"username":"carol","password":"password12345","role":"admin"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    assert_eq!(v["role"], "user");
    // 保留用户名 admin → 409
    let (s, _, _) = call(
        &t.app,
        post_json(
            "/api/v1/auth/register",
            None,
            serde_json::json!({"username":"admin","password":"password12345"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
}

#[tokio::test]
async fn login_lockout_after_repeated_failures() {
    // PFS-S01：连续 5 次失败后锁定，锁定期间返回 429
    let t = setup().await;
    for _ in 0..5 {
        let (s, _, _) = call(
            &t.app,
            post_json(
                "/api/v1/auth/login",
                None,
                serde_json::json!({"username":"alice","password":"wrong-password"}),
            ),
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }
    let (s, v, _) = call(
        &t.app,
        post_json(
            "/api/v1/auth/login",
            None,
            serde_json::json!({"username":"alice","password":"password12345"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(v["error"]["code"], "PFS-0429");
    // 其他账号不受影响
    let (s, _, _) = call(
        &t.app,
        post_json(
            "/api/v1/auth/login",
            None,
            serde_json::json!({"username":"bob","password":"password12345"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn audit_records_client_ip_and_user_agent() {
    // PFS-S01 / PFS-S07：审计写入来源 IP 与 UA
    let t = setup().await;
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/auth/login")
        .header("content-type", "application/json")
        .header("x-forwarded-for", "203.0.113.7, 10.0.0.1")
        .header("user-agent", "pfs-test/1.0")
        .body(Body::from(
            serde_json::json!({"username":"alice","password":"password12345"}).to_string(),
        ))
        .unwrap();
    let (s, _, _) = call(&t.app, req).await;
    assert_eq!(s, StatusCode::OK);
    let (s, v, _) = call(&t.app, get("/api/v1/admin/audit?limit=5", Some(&t.admin_token))).await;
    assert_eq!(s, StatusCode::OK);
    let items = v["items"].as_array().unwrap();
    let last = items.iter().find(|i| i["action"] == "auth.login").unwrap();
    assert_eq!(last["ip"], "203.0.113.7");
    assert_eq!(last["user_agent"], "pfs-test/1.0");
}
