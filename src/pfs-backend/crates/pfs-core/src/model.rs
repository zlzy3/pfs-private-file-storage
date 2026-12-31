//! 领域实体与值对象（架构文档 5.2 / 6.2）。
//! 纯数据结构，无 IO；时间一律由调用方注入（chrono::DateTime<Utc>）。

use crate::path::NormalizedPath;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Admin,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Admin => "admin",
        }
    }
    pub fn parse(s: &str) -> Option<Role> {
        match s {
            "user" => Some(Role::User),
            "admin" => Some(Role::Admin),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserStatus {
    Active,
    Disabled,
}

impl UserStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            UserStatus::Active => "active",
            UserStatus::Disabled => "disabled",
        }
    }
    pub fn parse(s: &str) -> Option<UserStatus> {
        match s {
            "active" => Some(UserStatus::Active),
            "disabled" => Some(UserStatus::Disabled),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: i64,
    pub username: String,
    #[serde(skip_serializing)]
    pub password_hash: String,
    pub role: Role,
    pub status: UserStatus,
    pub quota_bytes: i64,
    pub used_bytes: i64,
    pub uid: u32,
    pub gid: u32,
    pub token_version: i64,
    /// 连续登录失败次数（PFS-S01）。
    pub failed_attempts: i64,
    /// 锁定截止时间；None 表示未锁定（PFS-S01）。
    pub locked_until: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl User {
    pub fn is_active(&self) -> bool {
        self.status == UserStatus::Active
    }
    pub fn is_admin(&self) -> bool {
        self.role == Role::Admin
    }
    /// 剩余可用配额（可能为负：管理员下调配额后 used > quota）。
    pub fn remaining_bytes(&self) -> i64 {
        self.quota_bytes - self.used_bytes
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileKind {
    File,
    Dir,
}

impl FileKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            FileKind::File => "file",
            FileKind::Dir => "dir",
        }
    }
    pub fn parse(s: &str) -> Option<FileKind> {
        match s {
            "file" => Some(FileKind::File),
            "dir" => Some(FileKind::Dir),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMeta {
    pub id: i64,
    pub owner_id: i64,
    pub path: NormalizedPath,
    pub kind: FileKind,
    pub size_bytes: i64,
    pub mime: Option<String>,
    pub sha256: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SharePermission {
    Read,
}

impl SharePermission {
    pub fn as_str(&self) -> &'static str {
        "read"
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Share {
    pub id: i64,
    pub token_hash: String,
    pub owner_id: i64,
    pub target_path: NormalizedPath,
    pub target_kind: FileKind,
    pub recipient_id: i64,
    pub permission: SharePermission,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub revoke_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub last_accessed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReservationState {
    Reserved,
    Committed,
    Released,
}

impl ReservationState {
    pub fn as_str(&self) -> &'static str {
        match self {
            ReservationState::Reserved => "reserved",
            ReservationState::Committed => "committed",
            ReservationState::Released => "released",
        }
    }
    pub fn parse(s: &str) -> Option<ReservationState> {
        match s {
            "reserved" => Some(ReservationState::Reserved),
            "committed" => Some(ReservationState::Committed),
            "released" => Some(ReservationState::Released),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaReservation {
    pub id: String,
    pub user_id: i64,
    pub bytes: i64,
    pub state: ReservationState,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditResult {
    Ok,
    Denied,
    Error,
}

impl AuditResult {
    pub fn as_str(&self) -> &'static str {
        match self {
            AuditResult::Ok => "ok",
            AuditResult::Denied => "denied",
            AuditResult::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    /// 数据库自增 ID；写入前为 0。
    pub id: i64,
    pub actor_id: Option<i64>,
    pub action: String,
    pub target: Option<String>,
    pub result: AuditResult,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    pub detail: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// 审计动作常量（9.6）。
pub mod audit_actions {
    pub const AUTH_LOGIN: &str = "auth.login";
    pub const USER_CREATE: &str = "user.create";
    pub const USER_PASSWORD_RESET: &str = "user.password_reset";
    pub const QUOTA_UPDATE: &str = "quota.update";
    pub const ROLE_UPDATE: &str = "role.update";
    pub const USER_DISABLE: &str = "user.disable";
    pub const USER_DELETE: &str = "user.delete";
    pub const USER_PURGE: &str = "user.purge";
    pub const SHARE_CREATE: &str = "share.create";
    pub const SHARE_REVOKE: &str = "share.revoke";
    pub const FILE_UPLOAD: &str = "file.upload";
    pub const FILE_DOWNLOAD: &str = "file.download";
    pub const FILE_DELETE: &str = "file.delete";
    pub const DROP_PRIVILEGE_FAILED: &str = "drop_privilege_failed";
}
