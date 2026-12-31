//! 配置（架构文档 9.2）。

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: ServerConfig,
    pub auth: AuthConfig,
    pub storage: StorageConfig,
    pub quota: QuotaConfig,
    pub limits: LimitsConfig,
    pub uid: UidConfig,
    pub gc: GcConfig,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            server: ServerConfig::default(),
            auth: AuthConfig::default(),
            storage: StorageConfig::default(),
            quota: QuotaConfig::default(),
            limits: LimitsConfig::default(),
            uid: UidConfig::default(),
            gc: GcConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub listen: String,
    pub request_timeout_secs: u64,
    pub max_body_bytes: i64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            listen: "127.0.0.1:8080".into(),
            request_timeout_secs: 30,
            max_body_bytes: 2 * 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct AuthConfig {
    pub jwt_secret: String,
    pub jwt_ttl_secs: i64,
    pub password_min_len: usize,
    /// 是否允许公开自助注册（PFS-S02）。默认 false：生产环境关闭，由管理员在 /admin/users 创建。
    pub allow_register: bool,
    /// 开启注册时的邀请码；为空表示不校验邀请码（仅限内网测试）。
    pub register_invite_code: String,
    /// 连续登录失败多少次后锁定账号（PFS-S01）。
    pub login_max_failures: u32,
    /// 锁定时长（秒，PFS-S01）。
    pub login_lock_secs: i64,
}

impl Default for AuthConfig {
    fn default() -> Self {
        AuthConfig {
            jwt_secret: String::new(),
            jwt_ttl_secs: 43200,
            password_min_len: 10,
            allow_register: false,
            register_invite_code: String::new(),
            login_max_failures: 5,
            login_lock_secs: 900,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    pub root: String,
    pub data_dir: String,
    pub tmp_dir: String,
    pub trash_retention_days: i64,
    pub max_file_bytes: i64,
    pub min_free_bytes: i64,
}

impl Default for StorageConfig {
    fn default() -> Self {
        StorageConfig {
            root: "/srv/pfs".into(),
            data_dir: "/srv/pfs/data".into(),
            tmp_dir: "/srv/pfs/tmp".into(),
            trash_retention_days: 30,
            max_file_bytes: 2 * 1024 * 1024 * 1024,
            min_free_bytes: 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct QuotaConfig {
    pub default_quota_bytes: i64,
}

impl Default for QuotaConfig {
    fn default() -> Self {
        QuotaConfig {
            default_quota_bytes: 10 * 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct LimitsConfig {
    pub max_concurrent_uploads_global: usize,
    pub max_concurrent_uploads_per_user: usize,
    pub max_path_depth: usize,
    pub max_path_bytes: usize,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        LimitsConfig {
            max_concurrent_uploads_global: 64,
            max_concurrent_uploads_per_user: 3,
            max_path_depth: 64,
            max_path_bytes: 1024,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct UidConfig {
    pub base: u32,
}

impl Default for UidConfig {
    fn default() -> Self {
        UidConfig { base: 20000 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GcConfig {
    pub tmp_max_age_secs: u64,
    pub interval_secs: u64,
}

impl Default for GcConfig {
    fn default() -> Self {
        GcConfig {
            tmp_max_age_secs: 3600,
            interval_secs: 600,
        }
    }
}

impl Config {
    /// 用户根目录：data_dir/users/<uid>（8.1：由 uid 决定，不由用户名决定）。
    pub fn user_root(&self, uid: u32) -> String {
        format!("{}/users/{}", self.storage.data_dir.trim_end_matches('/'), uid)
    }
}
