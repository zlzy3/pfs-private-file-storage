//! pfs-core：领域模型、错误类型、路径规范化、策略（无 IO、无 async 运行时依赖）。
//! 架构文档 5.2。

pub mod error;
pub mod model;
pub mod path;
pub mod policy;

pub use error::{codes, ErrorBody, PfsError};
pub use model::*;
pub use path::{normalize_user_path, NormalizedPath};
