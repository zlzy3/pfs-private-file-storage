//! pfs-store 仓储与配额事务测试（对齐 6.3 不变量与 6.4 事务）。

use chrono::{TimeZone, Utc};
use pfs_core::{FileKind, FileMeta, NormalizedPath, ReservationState, Role};
use pfs_store::{AuditQuery, NewShare, NewUser, Repository, SqliteRepo, UserPatch, UserQuery};


fn ts(secs: i64) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 31, 0, 0, 0).unwrap() + chrono::Duration::seconds(secs)
}

async fn new_repo() -> (SqliteRepo, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/pfs.db?mode=rwc", dir.path().to_string_lossy());
    let repo = SqliteRepo::connect(&url).await.unwrap();
    (repo, dir)
}

async fn seed_user(repo: &SqliteRepo, name: &str, uid: u32, quota: i64) -> i64 {
    let u = repo
        .create_user(NewUser {
            username: name.into(),
            password_hash: "hash".into(),
            role: Role::User,
            quota_bytes: quota,
            uid,
            gid: uid,
            now: ts(0),
        })
        .await
        .unwrap();
    u.id
}

#[tokio::test]
async fn migration_is_idempotent_and_schema_has_five_tables() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/pfs.db?mode=rwc", dir.path().to_string_lossy());
    let r1 = SqliteRepo::connect(&url).await.unwrap();
    drop(r1);
    // 二次打开：迁移应幂等
    let r2 = SqliteRepo::connect(&url).await.unwrap();
    let pool = r2.pool();
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '_sqlx%' ORDER BY name",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let names: Vec<String> = rows.into_iter().map(|r| r.0).collect();
    assert_eq!(names, vec!["audit_logs", "files", "quota_reservations", "shares", "users"]);
    // 索引存在（ux_files_owner_path 部分唯一索引）
    let idx: Option<(String,)> = sqlx::query_as(
        "SELECT name FROM sqlite_master WHERE type='index' AND name='ux_files_owner_path'",
    )
    .fetch_optional(pool)
    .await
    .unwrap();
    assert!(idx.is_some());
}

#[tokio::test]
async fn quota_reserve_commit_release_and_inv1() {
    let (repo, _d) = new_repo().await;
    let uid = seed_user(&repo, "alice", 20001, 100).await;

    // 预占 60 成功
    repo.reserve_quota("u1", uid, 60, 0, ts(0), ts(3600)).await.unwrap();
    let u = repo.get_user(uid).await.unwrap().unwrap();
    assert_eq!(u.used_bytes, 60);

    // 预占 50 → 超配额 413
    let err = repo.reserve_quota("u2", uid, 50, 0, ts(0), ts(3600)).await.unwrap_err();
    assert_eq!(err.status(), 413);
    assert_eq!(repo.get_user(uid).await.unwrap().unwrap().used_bytes, 60);

    // 提交：写文件
    let path = NormalizedPath::from_str_unchecked("/a.bin");
    let f = repo
        .commit_upload("u1", uid, &path, 60, 0, None, Some("deadbeef"), ts(1))
        .await
        .unwrap();
    assert_eq!(f.size_bytes, 60);
    assert_eq!(
        repo.get_reservation("u1").await.unwrap().unwrap().state,
        ReservationState::Committed
    );
    // INV-1 一致
    assert!(repo.reconcile_inv1().await.unwrap().is_empty());

    // 覆盖写 80：预占 80 一次性校验不通过（60+80>100），先释放旧的再预占是业务层做法；
    // 这里验证 commit_upload 的差额调整：预占 20 后覆盖为 20 字节 → used 应为 20
    repo.reserve_quota("u3", uid, 20, 0, ts(2), ts(3600)).await.unwrap();
    assert_eq!(repo.get_user(uid).await.unwrap().unwrap().used_bytes, 80);
    repo.commit_upload("u3", uid, &path, 20, 0, None, None, ts(3)).await.unwrap();
    assert_eq!(repo.get_user(uid).await.unwrap().unwrap().used_bytes, 20);
    assert!(repo.reconcile_inv1().await.unwrap().is_empty());

    // 释放
    repo.reserve_quota("u4", uid, 30, 0, ts(4), ts(3600)).await.unwrap();
    assert_eq!(repo.get_user(uid).await.unwrap().unwrap().used_bytes, 50);
    repo.release_quota("u4", uid, 30).await.unwrap();
    assert_eq!(repo.get_user(uid).await.unwrap().unwrap().used_bytes, 20);
    let r = repo.get_reservation("u4").await.unwrap().unwrap();
    assert_eq!(r.state, ReservationState::Released);
    // 重复释放不重复扣减
    repo.release_quota("u4", uid, 30).await.unwrap();
    assert_eq!(repo.get_user(uid).await.unwrap().unwrap().used_bytes, 20);
    assert!(repo.reconcile_inv1().await.unwrap().is_empty());
}

#[tokio::test]
async fn concurrent_reservations_do_not_oversell() {
    let (repo, _d) = new_repo().await;
    let uid = seed_user(&repo, "alice", 20001, 100).await;
    let repo = std::sync::Arc::new(repo);
    let mut handles = Vec::new();
    for i in 0..20 {
        let r = repo.clone();
        handles.push(tokio::spawn(async move {
            r.reserve_quota(&format!("c{i}"), uid, 10, 0, ts(0), ts(3600))
                .await
                .is_ok()
        }));
    }
    let mut ok = 0;
    for h in handles {
        if h.await.unwrap() {
            ok += 1;
        }
    }
    assert_eq!(ok, 10, "恰好 10 个成功（100/10）");
    let u = repo.get_user(uid).await.unwrap().unwrap();
    assert_eq!(u.used_bytes, 100);
    assert!(u.used_bytes <= u.quota_bytes);
    assert!(repo.reconcile_inv1().await.unwrap().is_empty());
}

#[tokio::test]
async fn expired_reservations_are_released_on_recovery() {
    let (repo, _d) = new_repo().await;
    let uid = seed_user(&repo, "alice", 20001, 100).await;
    repo.reserve_quota("old", uid, 30, 0, ts(0), ts(10)).await.unwrap();
    repo.reserve_quota("fresh", uid, 20, 0, ts(0), ts(7200)).await.unwrap();
    assert_eq!(repo.get_user(uid).await.unwrap().unwrap().used_bytes, 50);

    let n = repo.release_expired_reservations(ts(100)).await.unwrap();
    assert_eq!(n, 1);
    assert_eq!(repo.get_user(uid).await.unwrap().unwrap().used_bytes, 20);
    assert_eq!(
        repo.get_reservation("old").await.unwrap().unwrap().state,
        ReservationState::Released
    );
    assert_eq!(
        repo.get_reservation("fresh").await.unwrap().unwrap().state,
        ReservationState::Reserved
    );
    assert!(repo.reconcile_inv1().await.unwrap().is_empty());
}

#[tokio::test]
async fn file_uniqueness_and_soft_delete_reuse_path() {
    let (repo, _d) = new_repo().await;
    let uid = seed_user(&repo, "alice", 20001, 1000).await;
    let path = NormalizedPath::from_str_unchecked("/docs/a.txt");
    let f = repo
        .upsert_file(&FileMeta {
            id: 0,
            owner_id: uid,
            path: path.clone(),
            kind: FileKind::File,
            size_bytes: 5,
            mime: None,
            sha256: None,
            created_at: ts(0),
            updated_at: ts(0),
            deleted_at: None,
        })
        .await
        .unwrap();
    // 再次 upsert 同一路径 → 更新而非新增（唯一索引 + 同路径）
    let f2 = repo
        .upsert_file(&FileMeta {
            id: 0,
            owner_id: uid,
            path: path.clone(),
            kind: FileKind::File,
            size_bytes: 9,
            mime: None,
            sha256: None,
            created_at: ts(0),
            updated_at: ts(1),
            deleted_at: None,
        })
        .await
        .unwrap();
    assert_eq!(f.id, f2.id);
    assert_eq!(f2.size_bytes, 9);

    // 软删除后可重新创建同路径（部分唯一索引只约束未删除记录）
    repo.soft_delete_file(uid, &path, ts(2)).await.unwrap();
    assert!(repo.get_file(uid, &path).await.unwrap().is_none());
    let f3 = repo
        .upsert_file(&FileMeta {
            id: 0,
            owner_id: uid,
            path: path.clone(),
            kind: FileKind::File,
            size_bytes: 3,
            mime: None,
            sha256: None,
            created_at: ts(3),
            updated_at: ts(3),
            deleted_at: None,
        })
        .await
        .unwrap();
    assert_ne!(f3.id, f.id);
}

#[tokio::test]
async fn share_revocation_under_path_uses_segment_boundary() {
    let (repo, _d) = new_repo().await;
    let owner = seed_user(&repo, "alice", 20001, 1000).await;
    let recip = seed_user(&repo, "bob", 20002, 1000).await;

    let mk = |p: &str, hash: &str| NewShare {
        token_hash: hash.into(),
        owner_id: owner,
        target_path: NormalizedPath::from_str_unchecked(p),
        target_kind: FileKind::File,
        recipient_id: recip,
        expires_at: ts(3600),
        now: ts(0),
    };
    repo.create_share(mk("/docs/a.txt", "h1")).await.unwrap();
    repo.create_share(mk("/docs2/b.txt", "h2")).await.unwrap();
    let n = repo
        .revoke_shares_under_path(owner, &NormalizedPath::from_str_unchecked("/docs"), "moved", ts(10))
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert!(repo.get_share_by_token_hash("h1").await.unwrap().unwrap().revoked_at.is_some());
    // /docs2 不在 /docs 范围内（按段前缀）
    assert!(repo.get_share_by_token_hash("h2").await.unwrap().unwrap().revoked_at.is_none());
}

#[tokio::test]
async fn move_updates_subtree_paths() {
    let (repo, _d) = new_repo().await;
    let uid = seed_user(&repo, "alice", 20001, 1000).await;
    for (p, k) in [("/docs", FileKind::Dir), ("/docs/a.txt", FileKind::File), ("/docs/sub/b.txt", FileKind::File)] {
        repo.upsert_file(&FileMeta {
            id: 0,
            owner_id: uid,
            path: NormalizedPath::from_str_unchecked(p),
            kind: k,
            size_bytes: 0,
            mime: None,
            sha256: None,
            created_at: ts(0),
            updated_at: ts(0),
            deleted_at: None,
        })
        .await
        .unwrap();
    }
    repo.move_file(
        uid,
        &NormalizedPath::from_str_unchecked("/docs"),
        &NormalizedPath::from_str_unchecked("/archive"),
        ts(1),
    )
    .await
    .unwrap();
    assert!(repo.get_file(uid, &NormalizedPath::from_str_unchecked("/archive/a.txt")).await.unwrap().is_some());
    assert!(repo.get_file(uid, &NormalizedPath::from_str_unchecked("/archive/sub/b.txt")).await.unwrap().is_some());
    assert!(repo.get_file(uid, &NormalizedPath::from_str_unchecked("/docs/a.txt")).await.unwrap().is_none());
    // 移动到已存在目标 → 409
    repo.upsert_file(&FileMeta {
        id: 0,
        owner_id: uid,
        path: NormalizedPath::from_str_unchecked("/x"),
        kind: FileKind::Dir,
        size_bytes: 0,
        mime: None,
        sha256: None,
        created_at: ts(0),
        updated_at: ts(0),
        deleted_at: None,
    })
    .await
    .unwrap();
    let err = repo
        .move_file(uid, &NormalizedPath::from_str_unchecked("/x"), &NormalizedPath::from_str_unchecked("/archive"), ts(2))
        .await
        .unwrap_err();
    assert_eq!(err.status(), 409);
}

#[tokio::test]
async fn list_dir_is_flat_and_paginated() {
    let (repo, _d) = new_repo().await;
    let uid = seed_user(&repo, "alice", 20001, 1000).await;
    for p in ["/docs/a", "/docs/b", "/docs/sub", "/docs/sub/c", "/docs2/x"] {
        repo.upsert_file(&FileMeta {
            id: 0,
            owner_id: uid,
            path: NormalizedPath::from_str_unchecked(p),
            kind: FileKind::File,
            size_bytes: 1,
            mime: None,
            sha256: None,
            created_at: ts(0),
            updated_at: ts(0),
            deleted_at: None,
        })
        .await
        .unwrap();
    }
    let (items, _) = repo
        .list_dir(pfs_store::FileQuery {
            owner_id: uid,
            parent: NormalizedPath::from_str_unchecked("/docs"),
            cursor: None,
            limit: 10,
        })
        .await
        .unwrap();
    let names: Vec<String> = items.iter().map(|f| f.path.as_str().to_string()).collect();
    assert_eq!(names, vec!["/docs/a", "/docs/b", "/docs/sub"]); // 不含子目录下的 c
    // 分页
    let (p1, next) = repo
        .list_dir(pfs_store::FileQuery {
            owner_id: uid,
            parent: NormalizedPath::from_str_unchecked("/docs"),
            cursor: None,
            limit: 2,
        })
        .await
        .unwrap();
    assert_eq!(p1.len(), 2);
    assert!(next.is_some());
    let (p2, next2) = repo
        .list_dir(pfs_store::FileQuery {
            owner_id: uid,
            parent: NormalizedPath::from_str_unchecked("/docs"),
            cursor: next,
            limit: 2,
        })
        .await
        .unwrap();
    assert_eq!(p2.len(), 1);
    assert!(next2.is_none());
}

#[tokio::test]
async fn user_patch_and_admin_count_and_audit_pagination() {
    let (repo, _d) = new_repo().await;
    let a = seed_user(&repo, "admin1", 20001, 100).await;
    let b = seed_user(&repo, "alice", 20002, 100).await;
    assert_eq!(repo.count_admins().await.unwrap(), 0);
    // 升为 admin
    let u = repo
        .update_user(
            a,
            UserPatch {
                role: Some(Role::Admin),
                now: Some(ts(1)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(u.role, Role::Admin);
    assert_eq!(repo.count_admins().await.unwrap(), 1);
    // 改密 + token_version 自增
    let u = repo
        .update_user(
            b,
            UserPatch {
                password_hash: Some("new".into()),
                bump_token_version: true,
                now: Some(ts(2)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(u.token_version, 2);
    // 用户名大小写不敏感唯一（COLLATE NOCASE）
    let dup = repo
        .create_user(NewUser {
            username: "ALICE".into(),
            password_hash: "x".into(),
            role: Role::User,
            quota_bytes: 100,
            uid: 20003,
            gid: 20003,
            now: ts(0),
        })
        .await
        .unwrap_err();
    assert_eq!(dup.status(), 409);
    // 用户名搜索（LIKE 转义）
    let (items, _) = repo
        .list_users(UserQuery {
            q: Some("ali".into()),
            cursor: None,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    // 审计分页
    for i in 0..5 {
        repo.append_audit(&pfs_core::AuditEvent {
            id: 0,
            actor_id: Some(a),
            action: "user.create".into(),
            target: Some(format!("t{i}")),
            result: pfs_core::AuditResult::Ok,
            ip: None,
            user_agent: None,
            detail: None,
            created_at: ts(i),
        })
        .await
        .unwrap();
    }
    let (p1, next) = repo
        .list_audit(AuditQuery {
            actor_id: Some(a),
            action: None,
            from: None,
            to: None,
            cursor: None,
            limit: 3,
        })
        .await
        .unwrap();
    assert_eq!(p1.len(), 3);
    assert!(next.is_some());
    let (p2, next2) = repo
        .list_audit(AuditQuery {
            actor_id: Some(a),
            action: None,
            from: None,
            to: None,
            cursor: next,
            limit: 3,
        })
        .await
        .unwrap();
    assert_eq!(p2.len(), 2);
    assert!(next2.is_none());
}

#[tokio::test]
async fn overwrite_credit_allows_full_replacement() {
    let (repo, _d) = new_repo().await;
    let uid = seed_user(&repo, "bob", 20002, 100).await;
    let path = NormalizedPath::from_str_unchecked("/a.bin");
    repo.reserve_quota("o1", uid, 60, 0, ts(0), ts(3600)).await.unwrap();
    repo.commit_upload("o1", uid, &path, 60, 0, None, None, ts(1)).await.unwrap();
    assert_eq!(repo.get_user(uid).await.unwrap().unwrap().used_bytes, 60);
    // 覆盖 60 -> 80：按差值+20 判定，最终 80 <= 100
    repo.reserve_quota("o2", uid, 80, 60, ts(2), ts(3600)).await.unwrap();
    assert_eq!(repo.get_user(uid).await.unwrap().unwrap().used_bytes, 80);
    repo.commit_upload("o2", uid, &path, 80, 60, None, None, ts(3)).await.unwrap();
    assert_eq!(repo.get_user(uid).await.unwrap().unwrap().used_bytes, 80);
    assert!(repo.reconcile_inv1().await.unwrap().is_empty());
    // 覆盖 80 -> 100 成功，且不重复扣减
    repo.reserve_quota("o3", uid, 100, 80, ts(4), ts(3600)).await.unwrap();
    repo.commit_upload("o3", uid, &path, 100, 80, None, None, ts(5)).await.unwrap();
    assert_eq!(repo.get_user(uid).await.unwrap().unwrap().used_bytes, 100);
    assert!(repo.reconcile_inv1().await.unwrap().is_empty());
}
