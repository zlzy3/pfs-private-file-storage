//! Repository trait（架构文档 5.2 / ADR-01 演进路径）。
//! 所有时间参数由调用方注入，存储层不调用 now()。

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use pfs_core::{
    AuditEvent, FileKind, FileMeta, NormalizedPath, PfsError, QuotaReservation, Role, Share,
    User, UserStatus,
};

#[derive(Debug, Clone)]
pub struct NewUser {
    pub username: String,
    pub password_hash: String,
    pub role: Role,
    pub quota_bytes: i64,
    pub uid: u32,
    pub gid: u32,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone, Default)]
pub struct UserPatch {
    pub role: Option<Role>,
    pub status: Option<UserStatus>,
    pub quota_bytes: Option<i64>,
    pub password_hash: Option<String>,
    pub bump_token_version: bool,
    pub now: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct NewShare {
    pub token_hash: String,
    pub owner_id: i64,
    pub target_path: NormalizedPath,
    pub target_kind: FileKind,
    pub recipient_id: i64,
    pub expires_at: DateTime<Utc>,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct AuditQuery {
    pub actor_id: Option<i64>,
    pub action: Option<String>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub cursor: Option<i64>,
    pub limit: i64,
}

#[derive(Debug, Clone)]
pub struct UserQuery {
    pub q: Option<String>,
    pub cursor: Option<i64>,
    pub limit: i64,
}

#[derive(Debug, Clone)]
pub struct ShareQuery {
    pub user_id: i64,
    pub outgoing: bool,
    pub cursor: Option<i64>,
    pub limit: i64,
}

#[derive(Debug, Clone)]
pub struct FileQuery {
    pub owner_id: i64,
    pub parent: NormalizedPath,
    pub cursor: Option<i64>,
    pub limit: i64,
}

#[derive(Debug, Clone)]
pub struct Stats {
    pub users: i64,
    pub files: i64,
    pub total_bytes: i64,
    pub allocated_quota_bytes: i64,
}

#[async_trait]
pub trait Repository: Send + Sync {
    // ---------- users ----------
    async fn create_user(&self, new: NewUser) -> Result<User, PfsError>;
    async fn get_user(&self, id: i64) -> Result<Option<User>, PfsError>;
    async fn get_user_by_username(&self, username: &str) -> Result<Option<User>, PfsError>;
    async fn list_users(&self, q: UserQuery) -> Result<(Vec<User>, Option<i64>), PfsError>;
    async fn update_user(&self, id: i64, patch: UserPatch) -> Result<User, PfsError>;
    /// 物理删除用户及其关联记录（级联释放配额、文件、分享与预占）。
    async fn delete_user_purge(&self, id: i64) -> Result<(), PfsError>;
    async fn count_admins(&self) -> Result<i64, PfsError>;
    async fn max_uid(&self) -> Result<Option<u32>, PfsError>;

    // ---------- login lockout（PFS-S01） ----------
    /// 记录一次登录失败：计数 +1；达到 max_failures 时写入 locked_until 并清零计数。
    /// 返回 (当前失败次数, 锁定截止时间)。
    async fn record_login_failure(
        &self,
        user_id: i64,
        now: DateTime<Utc>,
        max_failures: u32,
        lock_secs: i64,
    ) -> Result<(i64, Option<DateTime<Utc>>), PfsError>;
    /// 登录成功后清零失败计数与锁定。
    async fn clear_login_failures(&self, user_id: i64) -> Result<(), PfsError>;

    // ---------- files ----------
    async fn get_file(
        &self,
        owner_id: i64,
        path: &NormalizedPath,
    ) -> Result<Option<FileMeta>, PfsError>;
    async fn list_dir(&self, q: FileQuery) -> Result<(Vec<FileMeta>, Option<i64>), PfsError>;
    async fn upsert_file(&self, meta: &FileMeta) -> Result<FileMeta, PfsError>;
    async fn soft_delete_file(
        &self,
        owner_id: i64,
        path: &NormalizedPath,
        now: DateTime<Utc>,
    ) -> Result<(), PfsError>;
    async fn soft_delete_subtree(
        &self,
        owner_id: i64,
        path: &NormalizedPath,
        now: DateTime<Utc>,
    ) -> Result<Vec<FileMeta>, PfsError>;
    async fn move_file(
        &self,
        owner_id: i64,
        from: &NormalizedPath,
        to: &NormalizedPath,
        now: DateTime<Utc>,
    ) -> Result<(), PfsError>;
    async fn stats(&self) -> Result<Stats, PfsError>;

    // ---------- quota（6.4 事务） ----------
    /// 预占：BEGIN IMMEDIATE; INSERT reservation; UPDATE users SET used_bytes += n WHERE used+n <= quota。
    /// credit_bytes 为覆盖上传时原文件占用的字节，仅用于放宽校验；
    /// 实际扣减旧字节在 commit_upload 中完成，以保证 INV-1 恒等。
    /// 配额不足返回 413，且不产生任何变更。
    async fn reserve_quota(
        &self,
        upload_id: &str,
        user_id: i64,
        bytes: i64,
        credit_bytes: i64,
        now: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Result<(), PfsError>;
    /// 提交：写 files 元数据 + reservation → committed；overwrite 时按差额调整 used_bytes。
    /// credit_bytes 为预占阶段已冲减的旧文件字节，避免提交时重复扣减。
    async fn commit_upload(
        &self,
        upload_id: &str,
        user_id: i64,
        path: &NormalizedPath,
        size_bytes: i64,
        credit_bytes: i64,
        mime: Option<&str>,
        sha256: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<FileMeta, PfsError>;
    /// 释放：used_bytes -= bytes; reservation → released。
    async fn release_quota(
        &self,
        upload_id: &str,
        user_id: i64,
        bytes: i64,
    ) -> Result<(), PfsError>;
    async fn get_reservation(&self, upload_id: &str) -> Result<Option<QuotaReservation>, PfsError>;
    /// 崩溃恢复：释放超时未提交的预占（6.4）。
    async fn release_expired_reservations(&self, now: DateTime<Utc>) -> Result<i64, PfsError>;
    /// 对账 INV-1：返回 (used_bytes, sum(reserved+committed)) 的差异列表。
    async fn reconcile_inv1(&self) -> Result<Vec<(i64, i64, i64)>, PfsError>;
    /// 直接调整 used_bytes（删除文件时扣减；delta 可为负）。结果下限为 0。
    async fn adjust_used_bytes(&self, user_id: i64, delta: i64) -> Result<(), PfsError>;
    /// 某用户未删除文件数。
    async fn count_user_files(&self, user_id: i64) -> Result<i64, PfsError>;

    // ---------- shares ----------
    async fn create_share(&self, new: NewShare) -> Result<Share, PfsError>;
    async fn get_share(&self, id: i64) -> Result<Option<Share>, PfsError>;
    async fn get_share_by_token_hash(&self, hash: &str) -> Result<Option<Share>, PfsError>;
    async fn list_shares(&self, q: ShareQuery) -> Result<(Vec<Share>, Option<i64>), PfsError>;
    async fn revoke_share(
        &self,
        id: i64,
        owner_id: i64,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<bool, PfsError>;
    /// 撤销某路径及其子路径下的有效分享（ADR-06）。
    async fn revoke_shares_under_path(
        &self,
        owner_id: i64,
        path: &NormalizedPath,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<u64, PfsError>;
    async fn revoke_all_shares_of_user(
        &self,
        owner_id: i64,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<u64, PfsError>;
    async fn touch_share_access(&self, id: i64, now: DateTime<Utc>) -> Result<(), PfsError>;

    // ---------- audit ----------
    async fn append_audit(&self, ev: &AuditEvent) -> Result<(), PfsError>;
    async fn list_audit(
        &self,
        q: AuditQuery,
    ) -> Result<(Vec<AuditEvent>, Option<i64>), PfsError>;
}
