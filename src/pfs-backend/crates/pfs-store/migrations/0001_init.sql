-- PFS 初始迁移：5 张表 + 索引（架构文档 6.2）
-- 迁移幂等由 sqlx::migrate! 的 _sqlx_migrations 表保证。

PRAGMA foreign_keys = ON;

CREATE TABLE users (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  username      TEXT    NOT NULL UNIQUE COLLATE NOCASE,
  password_hash TEXT    NOT NULL,
  role          TEXT    NOT NULL CHECK (role IN ('user','admin')),
  status        TEXT    NOT NULL DEFAULT 'active' CHECK (status IN ('active','disabled')),
  quota_bytes   INTEGER NOT NULL CHECK (quota_bytes >= 0),
  used_bytes    INTEGER NOT NULL DEFAULT 0 CHECK (used_bytes >= 0),
  uid           INTEGER NOT NULL UNIQUE,
  gid           INTEGER NOT NULL,
  token_version INTEGER NOT NULL DEFAULT 1,
  created_at    TEXT    NOT NULL,
  updated_at    TEXT    NOT NULL,
  CHECK (used_bytes <= quota_bytes OR quota_bytes = 0)
);

CREATE TABLE files (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  owner_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  path        TEXT    NOT NULL,
  kind        TEXT    NOT NULL CHECK (kind IN ('file','dir')),
  size_bytes  INTEGER NOT NULL DEFAULT 0 CHECK (size_bytes >= 0),
  mime        TEXT,
  sha256      TEXT,
  created_at  TEXT    NOT NULL,
  updated_at  TEXT    NOT NULL,
  deleted_at  TEXT
);
CREATE UNIQUE INDEX ux_files_owner_path ON files(owner_id, path) WHERE deleted_at IS NULL;
CREATE INDEX ix_files_owner_parent ON files(owner_id, path);

CREATE TABLE shares (
  id               INTEGER PRIMARY KEY AUTOINCREMENT,
  token_hash       TEXT    NOT NULL UNIQUE,
  owner_id         INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  target_path      TEXT    NOT NULL,
  target_kind      TEXT    NOT NULL CHECK (target_kind IN ('file','dir')),
  recipient_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  permission       TEXT    NOT NULL DEFAULT 'read' CHECK (permission = 'read'),
  expires_at       TEXT    NOT NULL,
  revoked_at       TEXT,
  revoke_reason    TEXT,
  created_at       TEXT    NOT NULL,
  last_accessed_at TEXT
);
CREATE INDEX ix_shares_owner ON shares(owner_id, created_at DESC);
CREATE INDEX ix_shares_recipient ON shares(recipient_id, created_at DESC);
CREATE INDEX ix_shares_target ON shares(owner_id, target_path);

CREATE TABLE quota_reservations (
  id         TEXT    PRIMARY KEY,
  user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  bytes      INTEGER NOT NULL CHECK (bytes > 0),
  state      TEXT    NOT NULL CHECK (state IN ('reserved','committed','released')),
  created_at TEXT    NOT NULL,
  expires_at TEXT    NOT NULL
);
CREATE INDEX ix_resv_state_expiry ON quota_reservations(state, expires_at);

CREATE TABLE audit_logs (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  actor_id   INTEGER,
  action     TEXT    NOT NULL,
  target     TEXT,
  result     TEXT    NOT NULL CHECK (result IN ('ok','denied','error')),
  ip         TEXT,
  user_agent TEXT,
  detail     TEXT,
  created_at TEXT    NOT NULL
);
CREATE INDEX ix_audit_actor_time ON audit_logs(actor_id, created_at DESC);
CREATE INDEX ix_audit_action_time ON audit_logs(action, created_at DESC);
