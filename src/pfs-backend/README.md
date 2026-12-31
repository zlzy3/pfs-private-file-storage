# PFS 服务端实现（pfs workspace）

依据《私有文件存储系统 · 架构设计文档 v1.0》（PFS-ARCH-001）第 5—7 章实现。
Rust 2021，6 个 crate，单一二进制 `pfs`。

## 目录结构

```
pfs/
├── Cargo.toml                     # workspace（6 crate）
├── crates/
│   ├── pfs-core/                  # 领域模型、错误、路径规范化、策略（无 IO）
│   │   ├── src/error.rs           # PfsError → PFS-xxxx / HTTP 状态码；ErrorBody
│   │   ├── src/model.rs           # User/FileMeta/Share/QuotaReservation/AuditEvent
│   │   ├── src/path.rs            # normalize_user_path（8.3 八步）
│   │   └── src/policy.rs          # 配额、分享有效性、角色矩阵
│   ├── pfs-store/                 # SQLite Repository、迁移、事务
│   │   ├── migrations/0001_init.sql   # 5 表 + 索引（6.2 DDL）
│   │   ├── src/repo.rs            # Repository trait
│   │   └── src/sqlite.rs          # SqliteRepo（WAL、写串行化）
│   ├── pfs-auth/                  # Argon2id、JWT(HS256)、分享令牌
│   ├── pfs-fs/                    # ForkWorker、降权、openat2、流式 I/O、GC
│   │   ├── src/protocol.rs        # 8.2 帧协议
│   │   ├── src/worker.rs          # 子进程：setgroups→setgid→setuid→自检→openat2
│   │   └── src/lib.rs             # 父进程：fork/socketpair、异步流、GC
│   ├── pfs-api/                   # Axum 路由、DTO、中间件、错误映射
│   │   ├── src/router.rs          # 路由表 + X-Request-ID/日志中间件
│   │   ├── src/state.rs           # AppState、AuthUser/AdminUser 提取器
│   │   ├── src/handlers_auth.rs   # 7.4
│   │   ├── src/handlers_admin.rs  # 7.5
│   │   ├── src/handlers_files.rs  # 7.6
│   │   ├── src/handlers_shares.rs # 7.7
│   │   └── tests/api_tests.rs     # 端到端接口测试
│   └── pfs-bin/                   # main、配置、CLI（serve/db/user/gc/check）
```

## 关键实现点

| 契约 | 实现 |
|---|---|
| 7.2 错误结构 | `pfs_core::ErrorBody`，`ApiError` 统一映射，含 `code/message/request_id` |
| 7.3 错误码 | `pfs_core::codes`，13 个状态码一一对应 |
| 8.3 路径规范化 | `normalize_user_path`：控制字符→长度/深度→绝对路径→逐段→反斜杠/盘符→百分号解码一次→残留 `%` 拒绝 |
| 6.4 配额事务 | `reserve_quota`（条件 UPDATE，changes=0 → 413）、`commit_upload`（覆盖写按差额冲减）、`release_quota`、`release_expired_reservations` |
| INV-1 | `reconcile_inv1()` 对账；覆盖写/删除同步冲减 committed 预占，保持 `used_bytes == Σ(reserved+committed)` |
| ADR-02 | JWT 仅 `sub/jti/iat/exp/tv`，无 `role`；每次请求查库比对 `token_version` |
| ADR-03/04 | fork 子进程 → `setgroups(0)` → `setgid` → `setuid` → 自检 → `openat2(RESOLVE_BENEATH\|RESOLVE_NO_SYMLINKS)`，ENOSYS 回退逐段 `openat(O_NOFOLLOW)` |
| ADR-06 | 移动/删除时 `revoke_shares_under_path`（按路径段前缀），访问返回 410 |
| 7.6 上传 | Content-Length 必填（411）→ 单文件上限（413）→ 磁盘阈值（507）→ 同名冲突（409）→ 并发信号量（429）→ 预占 → 流式写入 → 提交 |
| 7.6 下载 | 单区间 Range → 206 + Content-Range；`Content-Disposition: filename*=UTF-8''…`；ETag=sha256 |
| 7.7 分享 | 43 字符 token，库中仅存 sha256；创建响应后不可再取；撤销/过期/移动 → 410；非接收者 403；范围外 404 |
| 时间注入 | 领域层不调用 `now()`；`AppState.clock` 可注入；JWT 校验用 `verify_at(now)` |

## 运行

```bash
cargo build --release
./target/release/pfs db migrate --config /etc/pfs/config.toml
./target/release/pfs user create --config /etc/pfs/config.toml --username admin --role admin --password '...'
./target/release/pfs serve --config /etc/pfs/config.toml
./target/release/pfs check --config /etc/pfs/config.toml   # INV-1 对账
```

## 测试

```bash
cargo test
```

- pfs-core：19（路径穿越向量、错误码、策略）
- pfs-auth：6（Argon2id、JWT 无 role、过期、43 字符令牌）
- pfs-fs：11（真实 fork 降权、跨用户隔离、符号链接拒绝、Range、GC）
- pfs-store：9（迁移幂等、配额事务、并发不超卖、崩溃恢复、INV-1）
- pfs-api：14（端到端：401/403/409/410/411/413、Range、分享生命周期、越权；R4 新增：注册默认关闭、邀请码、登录锁定、审计 IP/UA）
- 合计 60 个测试全部通过（需 root 运行以执行真实降权用例）

## 部署产物（R4 / R5 整改）

`deploy/` 目录提供可直接安装的部署产物，安装与验证步骤见 `deploy/DEPLOY.md`：

| 文件 | 用途 |
|---|---|
| `deploy/pfs.service` | systemd unit（沙箱、LimitNOFILE=65535、TimeoutStopSec=40） |
| `deploy/config.toml` | 生产配置样例（`allow_register=false`、登录锁定 5 次/900s、仅监听 127.0.0.1） |
| `deploy/pfs.env` | JWT 密钥环境变量（600） |
| `deploy/nginx-pfs.conf` | TLS 终止、登录限速、注册 403、安全响应头 |
| `deploy/pfs-backup.sh` / `deploy/pfs-restore.sh` | 备份与恢复（含 INV-1 校验） |
| `deploy/pfs-backup.cron` / `deploy/pfs-gc.cron` | 每日备份、对账与 GC |
| `deploy/00-00-pfs-hardening.conf` | sshd 加固（H-01） |
| `deploy/nftables-pfs.conf` | nftables 默认拒绝（H-02） |

## 安全整改（R4）

- **PFS-S01**：`users` 表新增 `failed_attempts` / `locked_until`（迁移 `0002_login_lockout.sql`）；连续 5 次失败锁定 15 分钟，锁定期间返回 429；登录成功清零。审计写入真实来源 IP 与 User-Agent（中间件 `ClientMeta`）。
- **PFS-S02**：`auth.allow_register` 默认 `false`，注册返回 403；开启时校验 `auth.register_invite_code`。
- **PFS-S03**：PFS 仅监听 127.0.0.1，由 Nginx 终止 TLS（HTTP 301 → HTTPS，HSTS）。
