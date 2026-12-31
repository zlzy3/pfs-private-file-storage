//! 领域策略：配额判定、分享有效性判定、角色权限矩阵（架构文档 5.2）。
//! 纯函数，时间由调用方注入。

use crate::error::PfsError;
use crate::model::{FileKind, Role, Share, User, UserStatus};
use crate::path::NormalizedPath;
use chrono::{DateTime, Utc};

/// 配额判定：上传 n 字节是否允许。
/// 规则：quota_bytes == 0 表示"未设置配额"（DDL 中 CHECK 允许 used<=quota OR quota=0），
/// 此时按 0 配额处理（禁止上传），避免 0 被误读为无限。
pub fn check_quota(user: &User, requested: i64) -> Result<(), PfsError> {
    if requested < 0 {
        return Err(PfsError::BadRequest("negative size".into()));
    }
    if user.quota_bytes <= 0 {
        return Err(PfsError::PayloadTooLarge("quota exceeded".into()));
    }
    if user.used_bytes.saturating_add(requested) > user.quota_bytes {
        return Err(PfsError::PayloadTooLarge("quota exceeded".into()));
    }
    Ok(())
}

/// 单文件上限判定。
pub fn check_file_size(size: i64, max_file_bytes: i64) -> Result<(), PfsError> {
    if size < 0 {
        return Err(PfsError::BadRequest("negative size".into()));
    }
    if size > max_file_bytes {
        return Err(PfsError::PayloadTooLarge("file too large".into()));
    }
    Ok(())
}

/// 角色权限矩阵：管理接口必须 role == admin（SEC-2）。
pub fn require_admin(user: &User) -> Result<(), PfsError> {
    if user.role != Role::Admin {
        return Err(PfsError::Forbidden("admin required".into()));
    }
    Ok(())
}

/// 账号状态：非 active 一律 403。
pub fn require_active(user: &User) -> Result<(), PfsError> {
    if user.status != UserStatus::Active {
        return Err(PfsError::Forbidden("account disabled".into()));
    }
    Ok(())
}

/// 分享有效性判定（7.7 / SEC-12）。每次请求实时判定，不缓存。
/// 返回 Ok(()) 表示可访问；否则返回对应错误（410/403/404）。
pub fn check_share_access(
    share: &Share,
    caller_id: i64,
    now: DateTime<Utc>,
    requested_path: Option<&NormalizedPath>,
) -> Result<(), PfsError> {
    if share.revoked_at.is_some() {
        return Err(PfsError::Gone("share revoked".into()));
    }
    if share.expires_at <= now {
        return Err(PfsError::Gone("share expired".into()));
    }
    if share.recipient_id != caller_id {
        return Err(PfsError::Forbidden("not the recipient".into()));
    }
    if let Some(p) = requested_path {
        match share.target_kind {
            FileKind::File => {
                if p != &share.target_path {
                    return Err(PfsError::NotFound("path not in share".into()));
                }
            }
            FileKind::Dir => {
                if !p.is_within(&share.target_path) {
                    return Err(PfsError::NotFound("path not in share".into()));
                }
            }
        }
    }
    Ok(())
}

/// 分享状态（列表展示用）：active | expired | revoked。
pub fn share_status(share: &Share, now: DateTime<Utc>) -> &'static str {
    if share.revoked_at.is_some() {
        "revoked"
    } else if share.expires_at <= now {
        "expired"
    } else {
        "active"
    }
}

/// 分享有效期范围（7.7）：60 ~ 2592000 秒。
pub const SHARE_MIN_TTL_SECS: i64 = 60;
pub const SHARE_MAX_TTL_SECS: i64 = 2_592_000;

pub fn check_share_ttl(secs: i64) -> Result<(), PfsError> {
    if !(SHARE_MIN_TTL_SECS..=SHARE_MAX_TTL_SECS).contains(&secs) {
        return Err(PfsError::BadRequest(
            "expires_in_seconds out of range".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SharePermission, UserStatus};
    use chrono::TimeZone;

    fn user(quota: i64, used: i64) -> User {
        let t = Utc.with_ymd_and_hms(2026, 12, 31, 0, 0, 0).unwrap();
        User {
            id: 1,
            username: "alice".into(),
            password_hash: "x".into(),
            role: Role::User,
            status: UserStatus::Active,
            quota_bytes: quota,
            used_bytes: used,
            uid: 20001,
            gid: 20001,
            token_version: 1,
            failed_attempts: 0,
            locked_until: None,
            created_at: t,
            updated_at: t,
        }
    }

    fn share(kind: FileKind, target: &str, recipient: i64) -> Share {
        let t = Utc.with_ymd_and_hms(2026, 12, 31, 0, 0, 0).unwrap();
        Share {
            id: 1,
            token_hash: "h".into(),
            owner_id: 1,
            target_path: NormalizedPath::from_str_unchecked(target),
            target_kind: kind,
            recipient_id: recipient,
            permission: SharePermission::Read,
            expires_at: t + chrono::Duration::hours(1),
            revoked_at: None,
            revoke_reason: None,
            created_at: t,
            last_accessed_at: None,
        }
    }

    #[test]
    fn quota_boundaries() {
        assert!(check_quota(&user(100, 0), 100).is_ok());
        assert!(check_quota(&user(100, 0), 101).is_err());
        assert!(check_quota(&user(100, 90), 10).is_ok());
        assert!(check_quota(&user(100, 90), 11).is_err());
        // 管理员下调配额后 used > quota：任何上传都拒绝
        assert!(check_quota(&user(100, 150), 0).is_err());
        // quota=0 视为无配额
        assert!(check_quota(&user(0, 0), 1).is_err());
        assert!(check_quota(&user(100, 0), -1).is_err());
    }

    #[test]
    fn file_size_limit() {
        assert!(check_file_size(0, 10).is_ok());
        assert!(check_file_size(10, 10).is_ok());
        assert!(check_file_size(11, 10).is_err());
    }

    #[test]
    fn admin_matrix() {
        let mut u = user(100, 0);
        assert!(require_admin(&u).is_err());
        u.role = Role::Admin;
        assert!(require_admin(&u).is_ok());
        u.status = UserStatus::Disabled;
        assert!(require_active(&u).is_err());
    }

    #[test]
    fn share_access_rules() {
        let now = Utc.with_ymd_and_hms(2026, 12, 31, 0, 30, 0).unwrap();
        let s = share(FileKind::File, "/docs/a.pdf", 2);
        let p = NormalizedPath::from_str_unchecked("/docs/a.pdf");
        assert!(check_share_access(&s, 2, now, Some(&p)).is_ok());
        // 非接收者 → 403
        assert_eq!(check_share_access(&s, 3, now, Some(&p)).unwrap_err().status(), 403);
        // 路径不符 → 404
        let other = NormalizedPath::from_str_unchecked("/docs/b.pdf");
        assert_eq!(check_share_access(&s, 2, now, Some(&other)).unwrap_err().status(), 404);
        // 过期 → 410
        let later = now + chrono::Duration::hours(2);
        assert_eq!(check_share_access(&s, 2, later, Some(&p)).unwrap_err().status(), 410);
        // 撤销 → 410
        let mut revoked = s.clone();
        revoked.revoked_at = Some(now);
        assert_eq!(check_share_access(&revoked, 2, now, Some(&p)).unwrap_err().status(), 410);
    }

    #[test]
    fn dir_share_scope_is_segment_based() {
        let now = Utc.with_ymd_and_hms(2026, 12, 31, 0, 30, 0).unwrap();
        let s = share(FileKind::Dir, "/docs", 2);
        let inside = NormalizedPath::from_str_unchecked("/docs/sub/a.pdf");
        let sibling = NormalizedPath::from_str_unchecked("/docs2/a.pdf");
        assert!(check_share_access(&s, 2, now, Some(&inside)).is_ok());
        assert_eq!(check_share_access(&s, 2, now, Some(&sibling)).unwrap_err().status(), 404);
    }

    #[test]
    fn share_ttl_range() {
        assert!(check_share_ttl(60).is_ok());
        assert!(check_share_ttl(2_592_000).is_ok());
        assert!(check_share_ttl(59).is_err());
        assert!(check_share_ttl(2_592_001).is_err());
    }

    #[test]
    fn share_status_values() {
        let now = Utc.with_ymd_and_hms(2026, 12, 31, 0, 30, 0).unwrap();
        let s = share(FileKind::File, "/a", 2);
        assert_eq!(share_status(&s, now), "active");
        assert_eq!(share_status(&s, now + chrono::Duration::hours(2)), "expired");
        let mut r = s.clone();
        r.revoked_at = Some(now);
        assert_eq!(share_status(&r, now), "revoked");
    }
}
