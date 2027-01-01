//! DTO（7.4 ~ 7.8 请求/响应结构）。

use chrono::{DateTime, Utc};
use pfs_core::{FileKind, FileMeta, Role, Share, User, UserStatus};
use serde::{Deserialize, Serialize};

fn ts(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

// ---------- auth ----------

#[derive(Debug, Deserialize)]
pub struct LoginReq {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Serialize)]
pub struct UserBrief {
    pub id: i64,
    pub username: String,
    pub role: String,
    pub quota_bytes: i64,
    pub used_bytes: i64,
}

impl From<&User> for UserBrief {
    fn from(u: &User) -> Self {
        UserBrief {
            id: u.id,
            username: u.username.clone(),
            role: u.role.as_str().to_string(),
            quota_bytes: u.quota_bytes,
            used_bytes: u.used_bytes,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct LoginResp {
    pub token: String,
    pub expires_at: String,
    pub user: UserBrief,
}

#[derive(Debug, Deserialize)]
pub struct RegisterReq {
    pub username: String,
    pub password: String,
    /// 邀请码（PFS-S02）：仅当 auth.register_invite_code 非空时校验。
    #[serde(default)]
    pub invite_code: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RegisterResp {
    pub id: i64,
    pub username: String,
    pub role: String,
}

#[derive(Debug, Serialize)]
pub struct MeResp {
    pub id: i64,
    pub uid: u32,
    pub username: String,
    pub role: String,
    pub status: String,
    pub quota_bytes: i64,
    pub used_bytes: i64,
    pub created_at: String,
}

impl From<&User> for MeResp {
    fn from(u: &User) -> Self {
        MeResp {
            id: u.id,
            uid: u.uid,
            username: u.username.clone(),
            role: u.role.as_str().to_string(),
            status: u.status.as_str().to_string(),
            quota_bytes: u.quota_bytes,
            used_bytes: u.used_bytes,
            created_at: ts(u.created_at),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ChangePasswordReq {
    pub old_password: String,
    pub new_password: String,
}

// ---------- admin users ----------

#[derive(Debug, Serialize)]
pub struct AdminUserItem {
    pub id: i64,
    pub uid: u32,
    pub username: String,
    pub role: String,
    pub status: String,
    pub quota_bytes: i64,
    pub used_bytes: i64,
    pub created_at: String,
}

impl From<&User> for AdminUserItem {
    fn from(u: &User) -> Self {
        AdminUserItem {
            id: u.id,
            uid: u.uid,
            username: u.username.clone(),
            role: u.role.as_str().to_string(),
            status: u.status.as_str().to_string(),
            quota_bytes: u.quota_bytes,
            used_bytes: u.used_bytes,
            created_at: ts(u.created_at),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ListResp<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateUserReq {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub quota_bytes: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct PatchUserReq {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub quota_bytes: Option<i64>,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AdminPasswordReq {
    pub new_password: String,
}

#[derive(Debug, Serialize)]
pub struct StatsResp {
    pub users: i64,
    pub files: i64,
    pub total_bytes: i64,
    pub disk_free_bytes: u64,
    pub pool_bytes: u64,
    pub allocated_quota_bytes: i64,
    pub allocatable_bytes: i64,
}

#[derive(Debug, Serialize)]
pub struct AuditItem {
    pub id: i64,
    pub actor_id: Option<i64>,
    pub action: String,
    pub target: Option<String>,
    pub result: String,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    pub detail: Option<String>,
    pub created_at: String,
}

impl From<&pfs_core::AuditEvent> for AuditItem {
    fn from(e: &pfs_core::AuditEvent) -> Self {
        AuditItem {
            id: e.id,
            actor_id: e.actor_id,
            action: e.action.clone(),
            target: e.target.clone(),
            result: e.result.as_str().to_string(),
            ip: e.ip.clone(),
            user_agent: e.user_agent.clone(),
            detail: e.detail.clone(),
            created_at: ts(e.created_at),
        }
    }
}

// ---------- files ----------

#[derive(Debug, Serialize)]
pub struct FileItem {
    pub name: String,
    pub path: String,
    pub kind: String,
    pub size_bytes: i64,
    pub mime: Option<String>,
    pub updated_at: String,
}

impl From<&FileMeta> for FileItem {
    fn from(f: &FileMeta) -> Self {
        FileItem {
            name: f.path.file_name().unwrap_or("").to_string(),
            path: f.path.as_str().to_string(),
            kind: f.kind.as_str().to_string(),
            size_bytes: f.size_bytes,
            mime: f.mime.clone(),
            updated_at: ts(f.updated_at),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ListDirResp {
    pub path: String,
    pub items: Vec<FileItem>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct StatResp {
    pub path: String,
    pub kind: String,
    pub size_bytes: i64,
    pub mime: Option<String>,
    pub sha256: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl From<&FileMeta> for StatResp {
    fn from(f: &FileMeta) -> Self {
        StatResp {
            path: f.path.as_str().to_string(),
            kind: f.kind.as_str().to_string(),
            size_bytes: f.size_bytes,
            mime: f.mime.clone(),
            sha256: f.sha256.clone(),
            created_at: ts(f.created_at),
            updated_at: ts(f.updated_at),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct UploadResp {
    pub path: String,
    pub size_bytes: i64,
    pub sha256: String,
}

#[derive(Debug, Deserialize)]
pub struct MkdirReq {
    pub path: String,
}

#[derive(Debug, Deserialize)]
pub struct MoveReq {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Serialize)]
pub struct MoveResp {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Serialize)]
pub struct UsageResp {
    pub quota_bytes: i64,
    pub used_bytes: i64,
    pub file_count: i64,
}

// ---------- shares ----------

#[derive(Debug, Deserialize)]
pub struct CreateShareReq {
    pub path: String,
    pub recipient_username: String,
    pub expires_in_seconds: i64,
}

#[derive(Debug, Serialize)]
pub struct ShareRecipient {
    pub id: i64,
    pub username: String,
}

#[derive(Debug, Serialize)]
pub struct CreateShareResp {
    pub id: i64,
    pub token: String,
    pub url: String,
    pub target_path: String,
    pub target_kind: String,
    pub recipient: ShareRecipient,
    pub permission: String,
    pub expires_at: String,
}

#[derive(Debug, Serialize)]
pub struct ShareItem {
    pub id: i64,
    pub target_path: String,
    pub target_kind: String,
    pub recipient: String,
    pub permission: String,
    pub expires_at: String,
    pub revoked_at: Option<String>,
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Serialize)]
pub struct ShareInfoResp {
    pub target_path: String,
    pub target_kind: String,
    pub permission: String,
    pub expires_at: String,
    pub owner: ShareRecipient,
}

#[derive(Debug, Serialize)]
pub struct ShareListResp {
    pub path: String,
    pub items: Vec<FileItem>,
}

// ---------- helpers ----------

pub fn role_from_str(s: &str) -> Option<Role> {
    Role::parse(s)
}

pub fn status_from_str(s: &str) -> Option<UserStatus> {
    UserStatus::parse(s)
}

pub fn kind_str(k: FileKind) -> &'static str {
    k.as_str()
}

pub fn share_status_str(s: &Share, now: DateTime<Utc>) -> &'static str {
    pfs_core::policy::share_status(s, now)
}
