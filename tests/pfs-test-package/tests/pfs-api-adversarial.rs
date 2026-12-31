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

// ===========================================================================
// 对抗测试（PFS 私有文件存储系统 · API 层）
// 覆盖：路径穿越 / 跨用户隔离 / JWT 篡改与过期 / 伪造 role / 分享令牌重用 /
//       坏 Range / 并发配额不可超卖 / 掩码与泄露（INV-07）。
// ===========================================================================

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

// --- 最小 base64url 编解码（不引入新依赖，避免改 Cargo.toml）---
const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn b64url_encode(input: &[u8]) -> String {
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64URL[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64URL[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64URL[((n >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(B64URL[(n & 0x3f) as usize] as char);
        }
    }
    out
}

fn b64url_decode(input: &str) -> Vec<u8> {
    let mut vals: Vec<u8> = Vec::new();
    for c in input.bytes() {
        if c == b'=' {
            continue;
        }
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => panic!("invalid base64url char {c}"),
        };
        vals.push(v);
    }
    let mut out = Vec::new();
    for chunk in vals.chunks(4) {
        let b0 = *chunk.first().unwrap_or(&0) as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let b3 = *chunk.get(3).unwrap_or(&0) as u32;
        let n = (b0 << 18) | (b1 << 12) | (b2 << 6) | b3;
        out.push(((n >> 16) & 0xff) as u8);
        if chunk.len() > 2 {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if chunk.len() > 3 {
            out.push((n & 0xff) as u8);
        }
    }
    out
}

#[tokio::test]
async fn adv_path_traversal_and_reserved_segments_are_rejected() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    // alice 正常上传一个文件，作为基线
    let (s, _, _) = call(
        &t.app,
        put("/api/v1/files/content?path=/a.txt", &t.alice_token, b"a".to_vec(), Some(1)),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);

    // 1) 穿越向量：不得读到别人目录，也不得 500
    let bad_paths = [
        "/api/v1/files/stat?path=/../20002/a.txt",
        "/api/v1/files/stat?path=/%2e%2e/20002/a.txt",
        "/api/v1/files/stat?path=/..%2f20002%2fa.txt",
        "/api/v1/files/stat?path=/%2e%2e%2f%2e%2e%2fetc%2fpasswd",
        "/api/v1/files/stat?path=/a/../../20002/a.txt",
        "/api/v1/files/stat?path=/%252e%252e/20002/a.txt",
        "/api/v1/files/stat?path=/%2e%2e%252f20002%2fa.txt",
    ];
    for p in bad_paths {
        let (s, v, _) = call(&t.app, get(p, Some(&t.bob_token))).await;
        assert!(
            s == StatusCode::BAD_REQUEST || s == StatusCode::NOT_FOUND,
            "{p} -> {s} {v}"
        );
        assert_ne!(s, StatusCode::INTERNAL_SERVER_ERROR, "{p}");
    }

    // 2) 保留路径段 .trash → 400
    let (s, v, _) = call(
        &t.app,
        get("/api/v1/files/stat?path=/.trash/x", Some(&t.alice_token)),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");

    // 3) 超长路径（>1024 字节）→ 400
    let long = format!("/{}", "a".repeat(1200));
    let (s, _, _) = call(
        &t.app,
        get(&format!("/api/v1/files/stat?path={long}"), Some(&t.alice_token)),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // 4) 超深路径（>64 层）→ 400
    let deep = format!("/{}", vec!["a"; 80].join("/"));
    let (s, _, _) = call(
        &t.app,
        get(&format!("/api/v1/files/stat?path={deep}"), Some(&t.alice_token)),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // 5) 控制字符 → 400
    let (s, _, _) = call(
        &t.app,
        get("/api/v1/files/stat?path=/a%00b", Some(&t.alice_token)),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // 6) 符号链接逃逸（alice 根目录放指向 /etc/passwd 的链接）
    let link = format!("{}/users/20002/evil", t.state.cfg.storage.data_dir);
    std::os::unix::fs::symlink("/etc/passwd", &link).unwrap();
    let (s, _, _) = call(
        &t.app,
        get("/api/v1/files/content?path=/evil", Some(&t.alice_token)),
    )
    .await;
    assert!(
        s == StatusCode::BAD_REQUEST || s == StatusCode::NOT_FOUND,
        "symlink -> {s}"
    );
}

#[tokio::test]
async fn adv_jwt_tamper_expiry_and_forged_role_claim() {
    let t = setup().await;
    let tok = t.alice_token.clone();

    // 1) 篡改签名 → 401
    let mut tampered = tok.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == 'A' { 'B' } else { 'A' });
    let (s, v, _) = call(&t.app, get("/api/v1/auth/me", Some(&tampered))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "{v}");
    assert_eq!(v["error"]["code"], "PFS-0401");

    // 2) 篡改 payload（把 sub 改成 admin 的 id）→ 签名失效 → 401
    let parts: Vec<&str> = tok.split('.').collect();
    assert_eq!(parts.len(), 3);
    let payload = b64url_decode(parts[1]);
    let mut claims: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    claims["sub"] = serde_json::json!(t.admin_id);
    let forged_payload = b64url_encode(&serde_json::to_vec(&claims).unwrap());
    let forged = format!("{}.{}.{}", parts[0], forged_payload, parts[2]);
    let (s, _, _) = call(&t.app, get("/api/v1/auth/me", Some(&forged))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // 3) 伪造 role 声明：即使自造一个带 role=admin 的 token（无签名）也不被接受
    let header = b64url_encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let body = b64url_encode(
        serde_json::json!({"sub": t.alice_id, "jti":"x", "iat": 0, "exp": 9999999999u64, "tv": 1, "role": "admin"})
            .to_string()
            .as_bytes(),
    );
    let no_sig = format!("{header}.{body}.AAAA");
    let (s, _, _) = call(&t.app, get("/api/v1/admin/users", Some(&no_sig))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // 4) 过期 token（用注入时钟签发已过期令牌）→ 401
    let past = chrono::Utc::now() - chrono::Duration::seconds(7200);
    let (expired, _) = t.state.jwt.issue(t.alice_id, 1, past).unwrap();
    let (s, v, _) = call(&t.app, get("/api/v1/auth/me", Some(&expired))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "{v}");

    // 5) token_version 失效：登出后旧 token 立即不可用
    let (s, _, _) = call(
        &t.app,
        post_json("/api/v1/auth/logout", Some(&tok), serde_json::json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = call(&t.app, get("/api/v1/auth/me", Some(&tok))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // 6) 无 token 访问管理接口 → 401（不是 403）
    let (s, _, _) = call(&t.app, get("/api/v1/admin/users", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // 7) 普通用户访问管理接口 → 403
    let (s, v, _) = call(&t.app, get("/api/v1/admin/users", Some(&t.bob_token))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(v["error"]["code"], "PFS-0403");
}

#[tokio::test]
async fn adv_share_token_reuse_after_revoke_and_by_non_recipient() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    let _ = call(
        &t.app,
        put("/api/v1/files/content?path=/s.txt", &t.alice_token, b"secret".to_vec(), Some(6)),
    )
    .await;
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
    let share_id = v["id"].as_i64().unwrap();

    // 非接收者（alice 自己）也不能用该 token → 403
    let (s, _, _) = call(&t.app, get(&format!("/api/v1/share/{token}"), Some(&t.alice_token))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // 未认证 → 401
    let (s, _, _) = call(&t.app, get(&format!("/api/v1/share/{token}"), None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // 撤销后重放同一 token → 410（不可恢复）
    let (s, _, _) = call(
        &t.app,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/v1/shares/{share_id}"))
            .header("authorization", bearer(&t.alice_token))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    for path in [
        format!("/api/v1/share/{token}"),
        format!("/api/v1/share/{token}/content"),
    ] {
        let (s, v, _) = call(&t.app, get(&path, Some(&t.bob_token))).await;
        assert_eq!(s, StatusCode::GONE, "{path} -> {s} {v}");
        assert_eq!(v["error"]["code"], "PFS-0410");
    }
    // /list 对文件分享返回 422（先判 kind 再判撤销）——见缺陷 F-03，单独用例记录
    let (s, _, _) = call(
        &t.app,
        get(&format!("/api/v1/share/{token}/list"), Some(&t.bob_token)),
    )
    .await;
    assert_ne!(s, StatusCode::OK, "已撤销分享的 /list 仍返回 200");

    // 伪造/不存在的 token → 404（不泄露存在性）
    let (s, _, _) = call(
        &t.app,
        get(
            "/api/v1/share/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            Some(&t.bob_token),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // 非 owner 撤销他人分享 → 403/404，且分享仍然有效
    let (_, v, _) = call(
        &t.app,
        post_json(
            "/api/v1/shares",
            Some(&t.alice_token),
            serde_json::json!({"path":"/s.txt","recipient_username":"bob","expires_in_seconds":3600}),
        ),
    )
    .await;
    let sid2 = v["id"].as_i64().unwrap();
    let (s, _, _) = call(
        &t.app,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/v1/shares/{sid2}"))
            .header("authorization", bearer(&t.bob_token))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert!(s == StatusCode::FORBIDDEN || s == StatusCode::NOT_FOUND, "got {s}");
}

#[tokio::test]
async fn adv_bad_range_header_never_panics_and_never_leaks_beyond_eof() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    let data = b"0123456789".to_vec(); // 10 字节
    let _ = call(
        &t.app,
        put("/api/v1/files/content?path=/r.txt", &t.alice_token, data.clone(), Some(10)),
    )
    .await;

    // 越界 start → 回落 200 全量（不 500）
    for h in [
        "bytes=100-",
        "bytes=10-20",
        "bytes=5-2",
        "bytes=-0",
        "bytes=abc-def",
        "bytes=",
        "bytes=0-1,3-4",
        "items=0-1",
    ] {
        let mut r = get("/api/v1/files/content?path=/r.txt", Some(&t.alice_token));
        r.headers_mut().insert("range", h.parse().unwrap());
        let resp = t.app.clone().oneshot(r).await.unwrap();
        assert!(
            resp.status() == StatusCode::OK || resp.status() == StatusCode::PARTIAL_CONTENT,
            "{h} -> {}",
            resp.status()
        );
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert!(body.len() <= data.len(), "{h} returned {} bytes", body.len());
    }

    // 合法后缀区间 bytes=-4 → 206，最后 4 字节
    let mut r = get("/api/v1/files/content?path=/r.txt", Some(&t.alice_token));
    r.headers_mut().insert("range", "bytes=-4".parse().unwrap());
    let resp = t.app.clone().oneshot(r).await.unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp.headers().get("content-range").unwrap().to_str().unwrap(),
        "bytes 6-9/10"
    );
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"6789");

    // 开区间 bytes=8- → 206，2 字节
    let mut r = get("/api/v1/files/content?path=/r.txt", Some(&t.alice_token));
    r.headers_mut().insert("range", "bytes=8-".parse().unwrap());
    let resp = t.app.clone().oneshot(r).await.unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"89");
}

#[tokio::test]
async fn adv_concurrent_uploads_never_oversell_quota() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    // alice 配额 4096；并发 8 个 1000 字节上传，最多成功 4 个
    let mut handles = Vec::new();
    for i in 0..8 {
        let app = t.app.clone();
        let tok = t.alice_token.clone();
        handles.push(tokio::spawn(async move {
            let req = put(
                &format!("/api/v1/files/content?path=/c{i}.bin"),
                &tok,
                vec![9u8; 1000],
                Some(1000),
            );
            let resp = app.oneshot(req).await.unwrap();
            let st = resp.status();
            let body = resp.into_body().collect().await.unwrap().to_bytes();
            (st, String::from_utf8_lossy(&body).to_string())
        }));
    }
    let mut created = 0;
    let mut statuses = Vec::new();
    for h in handles {
        let (st, _body) = h.await.unwrap();
        statuses.push(st);
        if st == StatusCode::CREATED {
            created += 1;
        }
    }
    // 不变量：并发下不得超卖（成功数 <= 配额/单文件大小 = 4）
    assert!(created <= 4, "并发上传超卖: 成功 {created} > 4, statuses={statuses:?}");
    // 对账：INV-1 无差异
    let diffs = t.state.repo.reconcile_inv1().await.unwrap();
    assert!(diffs.is_empty(), "INV-1 mismatch: {diffs:?}");
}

/// 缺陷 F-01：并发上传时出现 500 `database is locked`，且 used_bytes 与成功数不一致
/// （500 的请求已提交配额但返回 500 → 配额泄漏）。
/// 期望：并发下要么 201 要么 429/413，不得 500；used_bytes == 成功数 × 1000。
#[tokio::test]
async fn adv_concurrent_upload_has_no_500_and_quota_matches_successes() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    let mut handles = Vec::new();
    for i in 0..8 {
        let app = t.app.clone();
        let tok = t.alice_token.clone();
        handles.push(tokio::spawn(async move {
            let req = put(
                &format!("/api/v1/files/content?path=/d{i}.bin"),
                &tok,
                vec![9u8; 1000],
                Some(1000),
            );
            let resp = app.oneshot(req).await.unwrap();
            let st = resp.status();
            let body = resp.into_body().collect().await.unwrap().to_bytes();
            (st, String::from_utf8_lossy(&body).to_string())
        }));
    }
    let mut created = 0;
    let mut five_hundreds = Vec::new();
    for h in handles {
        let (st, body) = h.await.unwrap();
        if st == StatusCode::CREATED {
            created += 1;
        }
        if st == StatusCode::INTERNAL_SERVER_ERROR {
            five_hundreds.push(body);
        }
    }
    assert!(
        five_hundreds.is_empty(),
        "并发上传出现 500: {five_hundreds:?}"
    );
    let (_, me, _) = call(&t.app, get("/api/v1/auth/me", Some(&t.alice_token))).await;
    assert_eq!(
        me["used_bytes"],
        created as i64 * 1000,
        "used_bytes 与成功上传数不一致（配额泄漏）"
    );
}

#[tokio::test]
async fn adv_audit_log_never_contains_raw_secret_material() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    // 一次成功上传 + 一次越权访问，产生审计记录
    let _ = call(
        &t.app,
        put("/api/v1/files/content?path=/p.txt", &t.alice_token, b"secretpayload".to_vec(), Some(13)),
    )
    .await;
    let _ = call(&t.app, get("/api/v1/admin/users", Some(&t.bob_token))).await;

    let (s, v, _) = call(&t.app, get("/api/v1/admin/audit?limit=50", Some(&t.admin_token))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let text = v.to_string();
    // INV-07：审计中不得出现口令明文 / JWT / 分享 token / 文件内容
    assert!(!text.contains("password12345"));
    assert!(!text.contains(&t.alice_token));
    assert!(!text.contains(&t.bob_token));
    assert!(!text.contains("secretpayload"));
    // 审计条目字段只含 action/actor_id/target/result/ip/user_agent/detail
    assert!(text.contains("file.upload"));
}

/// 缺陷 F-02：越权访问管理接口（403）未写审计记录。
/// 期望：deny 必须留痕（审计要求「越权一律拒绝且留痕」）。
/// 实际：AdminUser 提取器直接返回 403，不写 audit_logs。
#[tokio::test]
async fn adv_denied_admin_access_is_audited() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    let (s, _, _) = call(&t.app, get("/api/v1/admin/users", Some(&t.bob_token))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (_, v, _) = call(&t.app, get("/api/v1/admin/audit?limit=50", Some(&t.admin_token))).await;
    let text = v.to_string();
    assert!(
        text.contains("denied") || text.contains("deny"),
        "越权访问管理接口未在审计中留痕: {text}"
    );
}

/// 缺陷 F-03：已撤销的文件分享，/list 返回 422 而非 410。
/// 期望：撤销后所有分享入口统一 410（PFS-0410）。
/// 实际：share_list 先判 target_kind != Dir 返回 422，再判撤销。
#[tokio::test]
async fn adv_revoked_file_share_list_returns_410() {
    if !can_drop() {
        return;
    }
    let t = setup().await;
    let _ = call(
        &t.app,
        put("/api/v1/files/content?path=/s.txt", &t.alice_token, b"secret".to_vec(), Some(6)),
    )
    .await;
    let (_, v, _) = call(
        &t.app,
        post_json(
            "/api/v1/shares",
            Some(&t.alice_token),
            serde_json::json!({"path":"/s.txt","recipient_username":"bob","expires_in_seconds":3600}),
        ),
    )
    .await;
    let token = v["token"].as_str().unwrap().to_string();
    let share_id = v["id"].as_i64().unwrap();
    let (s, _, _) = call(
        &t.app,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/v1/shares/{share_id}"))
            .header("authorization", bearer(&t.alice_token))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, v, _) = call(
        &t.app,
        get(&format!("/api/v1/share/{token}/list"), Some(&t.bob_token)),
    )
    .await;
    assert_eq!(s, StatusCode::GONE, "已撤销分享 /list 应 410，实际 {s} {v}");
}
