-- PFS-S01：登录失败计数与账号锁定（应用层限速/锁定）
-- 仅新增列，不改动既有数据；SQLite 的 ADD COLUMN 为 O(1) 元数据操作。

ALTER TABLE users ADD COLUMN failed_attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN locked_until TEXT;

CREATE INDEX ix_users_locked_until ON users(locked_until);
