//! pfs-api：Axum 路由、DTO、中间件、错误映射（架构文档 5.2 / 第 7 章）。
//! 禁止：直接调用 std::fs（必须经 pfs-fs）——用户根目录初始化与 purge 的目录删除除外。

pub mod config;
pub mod dto;
pub mod error;
pub mod handlers_admin;
pub mod handlers_auth;
pub mod handlers_files;
pub mod handlers_shares;
pub mod router;
pub mod state;

pub use config::Config;
pub use router::build_router;
pub use state::AppState;
