# PFS 私有文件存储系统 · 运维手册

> 适用版本：PFS v3.2（前端 `?v=16`）｜环境：阿里云 ECS（47.93.186.61，Alibaba Cloud Linux 3）｜最后核对：2027-01-01

## 1. 系统概况

### 1.1 架构与访问路径

| 层 | 实现 | 说明 |
|---|---|---|
| 入口 | Nginx（0.0.0.0:80） | 托管静态前端 `/var/www/pfs`，反代 `/api/v1/` 与 `/healthz`、`/readyz` 到 `127.0.0.1:8080` |
| 后端 | 单一二进制 `/usr/local/bin/pfs` | Rust workspace 6 crate，systemd `pfs.service` 以 root 启动，每次文件操作 fork 子进程降权到用户 UID |
| 数据 | SQLite `/srv/pfs/db/pfs.db`（WAL） | 用户、文件元数据、分享、预占、审计日志 |
| 隔离 | `/srv/pfs/data/users/<uid>` | 每用户独立 `0700 uid:uid` 目录，`openat2(RESOLVE_BENEATH\|RESOLVE_NO_SYMLINKS)` 约束 |
| 前端 | 纯静态 HTML/CSS/JS | `PFS-UI-001 v1.0.1` 规范，无构建依赖 |

### 1.2 关键路径与权限

| 路径 | 权限 / 属主 | 用途 |
|---|---|---|
| `/etc/pfs/config.toml` | `600 root:root` | 后端主配置 |
| `/etc/pfs/pfs.env` | `600 root:root` | `PFS_JWT_SECRET`（`openssl rand -hex 32` 生成） |
| `/etc/systemd/system/pfs.service` | `644 root:root` | systemd 单元 |
| `/etc/nginx/conf.d/pfs.conf` | `644 root:root` | Nginx 站点配置 |
| `/var/www/pfs/` | `644 root:root` | 前端静态文件（5 个） |
| `/srv/pfs` `/srv/pfs/data` | `0751 root:root` | 允许降权用户穿越，**不能设为 0750** |
| `/srv/pfs/data/users` | `0755 root:root` | 用户根目录父目录 |
| `/srv/pfs/data/users/<uid>` | `0700 uid:uid` | 用户独立存储根目录 |
| `/srv/pfs/db` `/srv/pfs/tmp` | `0750 root:root` | 数据库与临时上传目录 |
| `/backup/pfs/` | `0750 root:root` | 每日备份快照与 `latest` 软链 |
| `/var/log/pfs/` | `0750 root:root` | 备份、对账、GC 运维日志 |
| `/var/log/nginx/pfs-*.log` | Nginx | 访问与错误日志 |

### 1.3 关键配置值（`/etc/pfs/config.toml`）

- `server.listen = "127.0.0.1:8080"`、`max_body_bytes = 2147483648`（2 GiB）
- `auth.jwt_ttl_secs = 1800`（30 分钟）、`allow_register = false`、`login_max_failures = 5`、`login_lock_secs = 900`
- `storage.max_file_bytes = 2147483648`、`min_free_bytes = 1073741824`（低于 1 GiB 拒绝上传）、`trash_retention_days = 30`
- `quota.default_quota_bytes = 10737418240`（10 GiB）、`uid.base = 20000`
- `limits.max_concurrent_uploads_global = 64`、`max_concurrent_uploads_per_user = 3`、`max_path_depth/bytes = 64 / 1024`

### 1.4 初始管理员

部署时创建的管理员为 `admin`（UID `20001`），初始密码 `PfsbzbkSJEyl2YlDbSP4a49xn60`。**建议首次登录后立即修改**：

```bash
/usr/local/bin/pfs user passwd --config /etc/pfs/config.toml --username admin --password '<新强密码>'
```

前端登录地址：`http://47.93.186.61/`；普通用户由管理员在「用户管理」页创建，不开放自助注册。

---

## 2. 部署与升级

### 2.1 首次部署顺序

1. **清理端口冲突**：停掉并禁用占用 80/81 的旧服务（历史上为 `sale-app.service`、`fangbushengfang.service`），删除 `/etc/nginx/nginx.conf` 中默认的 80 `server` 块，仅保留 `/etc/nginx/conf.d/pfs.conf`。
2. **安装工具链**：系统自带 Rust 1.75 无法编译 `time-core`（需要 edition2024），用 rustup 安装 stable（当前 1.101.0），编译前执行 `source /root/.cargo/env`。
3. **编译与安装**：
   ```bash
   cd /opt/pfs-src/src/pfs-backend
   cargo test --workspace
   cargo build --release
   install -m 755 target/release/pfs /usr/local/bin/pfs
   ```
4. **配置与密钥**：
   ```bash
   mkdir -p /etc/pfs /srv/pfs/db /srv/pfs/data/users /srv/pfs/tmp /var/log/pfs /backup/pfs
   cp deploy/config.toml /etc/pfs/config.toml && chmod 600 /etc/pfs/config.toml
   openssl rand -hex 32 > /etc/pfs/pfs.env   # 内容为 PFS_JWT_SECRET=<hex>
   chmod 600 /etc/pfs/pfs.env
   ```
5. **数据库迁移与权限**：
   ```bash
   /usr/local/bin/pfs db migrate --config /etc/pfs/config.toml
   chmod 0751 /srv/pfs /srv/pfs/data
   chmod 0750 /srv/pfs/db /srv/pfs/tmp
   ```
6. **启动服务与前端**：
   ```bash
   systemctl daemon-reload
   systemctl enable --now pfs nginx crond
   cp /opt/pfs-src/src/pfs-web/* /var/www/pfs/
   nginx -t && systemctl reload nginx
   ```
7. **安装定时任务**（`/etc/cron.d/pfs-backup`、`/etc/cron.d/pfs-gc`），执行 `pfs check` 与一次手动备份验证。

### 2.2 版本升级与回滚

```bash
# 1) 备份当前二进制与数据库
cp -a /usr/local/bin/pfs /usr/local/bin/pfs.prev
/usr/local/bin/pfs-backup.sh

# 2) 编译新版本（在 /opt/pfs-src 同步源码后）
source /root/.cargo/env && cd /opt/pfs-src/src/pfs-backend
cargo test --workspace && cargo build --release

# 3) 替换二进制必须先停服务，否则报 Text file busy
systemctl stop pfs
cp target/release/pfs /usr/local/bin/pfs
systemctl start pfs

# 4) 部署前端（版本号同步递增，如 ?v=16）
cp /opt/pfs-src/src/pfs-web/* /var/www/pfs/

# 5) 验证
curl -sS http://127.0.0.1/readyz
/usr/local/bin/pfs check --config /etc/pfs/config.toml
```

回滚：停 `pfs`，`cp /usr/local/bin/pfs.prev /usr/local/bin/pfs`，恢复 `/var/www/pfs/` 对应版本前端，`systemctl start pfs`；若数据库结构变更需先用 `pfs-restore.sh` 恢复到隔离目录评估。

---

## 3. 日常巡检

### 3.1 一键巡检命令

```bash
systemctl is-active pfs nginx crond
curl -sS http://127.0.0.1/readyz
curl -sS -o /dev/null -w 'HTTP %{http_code}\n' http://127.0.0.1/
/usr/local/bin/pfs check --config /etc/pfs/config.toml
df -h / /srv/pfs
journalctl -u pfs -n 20 --no-pager
tail -5 /var/log/pfs/backup.log /var/log/pfs/check.log /var/log/pfs/gc.log
```

### 3.2 巡检清单

| 周期 | 检查项 | 期望结果 |
|---|---|---|
| 每日 | `pfs` / `nginx` / `crond` 状态 | 全部 `active` |
| 每日 | `/readyz`、首页 HTTP 状态 | `{"status":"ready"}`、`200` |
| 每日 | `pfs check` / `check.log` | `INV-1 ok: no discrepancy` |
| 每日 | `backup.log` 与 `/backup/pfs/latest` | 每日 02:30 成功，含 `integrity_check ok` 与 `pfs.db.sha256` |
| 每日 | `df -h /srv/pfs` | 剩余空间 > 1 GiB 阈值，建议 > 20% |
| 每周 | `journalctl -u pfs --disk-usage` | 当前约 72M，建议不超过 500M |
| 每周 | `audit_logs` 增长与异常动作 | 关注 `drop_privilege_failed`、`admin.access_denied`、`result='err'` |
| 每周 | 用户目录权限抽查 | `/srv/pfs`、`/srv/pfs/data` 为 `0751`；用户目录 `0700 uid:uid` |
| 每月 | 恢复演练 | 用 `pfs-restore.sh` 恢复到隔离目录并做 INV-1 对账与文件下载抽查 |

### 3.3 业务指标查询

```bash
# 用户与 UID 对照（含配额、已用、状态）
python3 -c "import sqlite3;c=sqlite3.connect('/srv/pfs/db/pfs.db');[print(r) for r in c.execute('select id,username,uid,role,status,quota_bytes,used_bytes from users order by id')]"

# 审计统计与最近异常
python3 -c "import sqlite3;c=sqlite3.connect('/srv/pfs/db/pfs.db');print(c.execute('select count(*),min(created_at),max(created_at) from audit_logs').fetchone());[print(r) for r in c.execute(\"select created_at,actor_id,action,result,ip from audit_logs where result!='ok' order by id desc limit 10\")]"
```

---

## 4. 日志与审计

| 类别 | 位置 | 内容与留存 |
|---|---|---|
| 业务审计 | `/srv/pfs/db/pfs.db` 的 `audit_logs` 表 | 登录、上传下载、配额变更、用户创建/禁用/清除、分享创建/撤销，含 `actor_id / action / result / ip / user_agent / created_at`；随数据库永久留存并每日备份；管理台「审计日志」页可查 |
| 服务运行 | systemd journald（`journalctl -u pfs`） | JSON 行，含 `request_id / method / path / status / latency_ms`；当前 1768 行，journal 总占用 72M |
| Nginx | `/var/log/nginx/pfs-access.log`、`pfs-error.log` | 访问与错误日志；`/etc/logrotate.d/nginx` 每日轮转、压缩、保留 10 份 |
| 运维任务 | `/var/log/pfs/backup.log`、`check.log`、`gc.log` | 每日备份、INV-1 对账、GC 结果；当前约 20K |

常用命令：

```bash
journalctl -u pfs --since "1 hour ago" --no-pager
journalctl -u pfs | grep -E '"status":(4|5)[0-9][0-9]'
tail -50 /var/log/nginx/pfs-error.log
grep -n "access_denied\|drop_privilege_failed\|purge" /var/log/nginx/pfs-access.log
```

---

## 5. 备份与恢复

### 5.1 定时策略

- `30 2 * * *`：`/usr/local/bin/pfs-backup.sh >> /var/log/pfs/backup.log 2>&1`
  - 用 SQLite `.backup` 在线备份（WAL 模式不能直接 `cp`），做 `PRAGMA integrity_check`；
  - 用 `rsync --link-dest` 对 `/srv/pfs/data` 做硬链接增量快照，节省空间；
  - 生成 `pfs.db.sha256`，原子更新 `latest` 软链，保留最近 14 天。
- `0 3 * * *`：`pfs check` 对账 INV-1 → `check.log`
- `5 3 * * *`：`pfs gc` 清理 tmp 与过期回收站 → `gc.log`

### 5.2 手动备份与隔离恢复演练

```bash
# 手动备份
/usr/local/bin/pfs-backup.sh --dest /backup/pfs --keep 14

# 恢复到隔离目录（不覆盖生产）
/usr/local/bin/pfs-restore.sh --backup /backup/pfs/latest --target /srv/pfs-restore
```

恢复脚本会校验 `pfs.db.sha256` 与 `integrity_check`，复制数据库与数据目录，并生成临时配置对恢复副本执行 `pfs check`（INV-1）。确认无误后需抽查 3 个文件可下载且 `sha256` 一致，再按切库流程切换生产。

**注意**：切换生产前先 `systemctl stop pfs`，备份现有 `/srv/pfs`，确认 `-wal/-shm` 一并处理，避免 WAL 未 checkpoint 导致数据不一致。

---

## 6. 用户与配额运维

```bash
# 离线创建用户（uid 从 20001 起自动分配，目录 /srv/pfs/data/users/<uid>）
/usr/local/bin/pfs user create --config /etc/pfs/config.toml --username alice --role user --password '<强密码>' --quota-bytes 1048576000

# 修改密码
/usr/local/bin/pfs user passwd --config /etc/pfs/config.toml --username alice --password '<新密码>'

# 手动 GC / 对账
/usr/local/bin/pfs gc --config /etc/pfs/config.toml
/usr/local/bin/pfs check --config /etc/pfs/config.toml
```

- **UID 与目录**：管理台「用户管理」页的「UID / 服务器目录」列直接给出 `/srv/pfs/data/users/<uid>`，可一键复制；PFS 用户不是 Linux 系统账号，`/etc/passwd` 中不存在，`id alice` 会报 `no such user`，这是正常现象。
- **配额口径**：前端与后端统一二进制单位 `MiB` / `GiB`（1024 进制）；**可分配空间 = 存储池容量 − 已分配配额**，服务端 `QUOTA_GUARD` 硬限制分配总和不得超过存储池，可分配空间不为负。
- **覆盖上传**：按 `used_bytes − 原文件大小 + 新文件大小` 校验，允许用大文件覆盖同名文件而不重复扣减旧占用。
- **删除用户**：默认仅禁用（`status=disabled`）、令牌失效、撤销分享、文件保留 30 天；勾选「物理删除」走 `?purge=true`，同步删除用户目录、元数据与预占，释放配额且用户名可复用。

---

## 7. 常见问题处理

| 现象 | 原因 | 处理 |
|---|---|---|
| 全部文件操作 403，审计无权限记录 | `/srv/pfs` 或 `/srv/pfs/data` 为 `0750`，降权用户无法穿越父目录到自己的 `0700` 根目录 | `chmod 0751 /srv/pfs /srv/pfs/data` |
| 访问首页白屏 / 404 | 前端未部署、资源版本缓存或 Nginx 站点未生效 | 检查 `/var/www/pfs/` 五个文件、`?v=16`、`nginx -t`，确认 `Cache-Control: no-store` |
| 调整配额“没生效” | 旧版按 MiB 保存却显示 GiB、浏览器缓存旧脚本、小配额显示 `0.00` | 确认已部署 v3.1.1+ 统一 `MiB/GiB` 选择器；强刷页面；检查 `audit_logs` 的 `quota.update` 记录与 `/files/usage` |
| 审计日志不更新 | 旧版按 id 升序列出且无自动刷新；来源 IP 缺失 | 确认前端倒序展示 + 5 秒自动刷新；Nginx 传递 `X-Real-IP` / `X-Forwarded-For` |
| 磁盘剩余 / 可分配空间不刷新 | 进入用户管理页只拉一次 `/admin/stats` | 确认统计卡每 5 秒 `refreshStats()`；核对口径 `pool_bytes − allocated_quota_bytes` |
| 上传报 413 配额不足 | 剩余配额不足或单文件 > 2 GiB；覆盖同名文件未勾选时按全额计算 | 勾选「覆盖同名文件」按差额预检；删除多余文件或由管理员调高配额；检查 `min_free_bytes` 1 GiB 保留阈值 |
| 上传报 409 同名冲突 | 未勾选覆盖且目标已存在 | 勾选「覆盖同名文件」或先删除原文件 |
| 401 登录已过期 | JWT 30 分钟有效期，或退出/禁用/改密使 `token_version+1` | 重新登录；前端退出会调用 `/auth/logout` 并清空本地存储与跨标签页会话 |
| 429 操作过于频繁 | 登录 5r/m（burst 3）、API 30r/s（burst 60）、并发上传 64 | 降低请求频率，等待 1 分钟后再试；检查 `audit_logs` 是否有异常登录爆破 |
| 审计出现 `drop_privilege_failed` | 子进程 `setgroups/setgid/setuid` 失败 | 确认服务由 root 启动、`pfs.service` 中 `NoNewPrivileges=false` 与 `CapabilityBoundingSet` 含 `CAP_SETUID/CAP_SETGID`、用户目录属主为 `uid:uid` |
| `pfs check` 报 INV-1 差异 | `quota_reservations` 与 `used_bytes` 不一致（多为异常中断残留） | 先 `pfs gc` 清理过期预占，再 `pfs check`；仍有差异时用备份恢复到隔离目录排查，勿直接改库 |
| `nginx -t` 报 `conflicting server name "_"` | `/etc/nginx/nginx.conf` 默认 80 server 与 `conf.d/pfs.conf` 冲突 | 注释/删除默认 server 块（备份 `/etc/nginx/nginx.conf.bak`）后 `nginx -t && systemctl reload nginx` |
| 编译报 `time-core` 需要 edition2024 | 系统自带 Rust 1.75 过旧 | `source /root/.cargo/env` 使用 rustup stable 1.101.0 |
| 替换二进制报 `Text file busy` | 服务运行中占用可执行文件 | `systemctl stop pfs` → 替换 → `systemctl start pfs` |
| 控制台看不到其他系统用户 | PFS 用户仅存 SQLite，不创建 `/etc/passwd` 账号 | 在管理台「用户管理」查看 UID 与目录，或查 `users` 表 |

---

## 8. 安全边界与待办

- **已落实**：root 主进程 + fork 降权 + `openat2(RESOLVE_BENEATH|RESOLVE_NO_SYMLINKS)`；路径规范化 8 步；目录 `0700 uid:uid`；JWT 不承载 role（每次请求查库）、30 分钟有效期；登录失败锁定与限速；公开注册 403；`PfsJson<T>` 统一错误；Nginx 安全头与 `server_tokens off`；systemd 沙箱与 capability 收敛。
- **PFS-03 TLS 待办**：当前按决策暂不启用 HTTPS，仅加固会话。待正式域名与 CA 证书到位后，配置 443 TLS、80→443 跳转与 `Strict-Transport-Security`，并把 `/etc/pfs/config.toml` 顶部注释「由本机 Nginx 终止 TLS」落实。
- **建议增强**：为 journald 设置 `SystemMaxUse=500M`，给 `/var/log/pfs/*.log` 增加 logrotate 配置；定期更换 `PFS_JWT_SECRET` 并同步重启服务（会导致所有会话失效）。

---

## 9. 命令速查

```bash
# 服务
systemctl status pfs nginx crond --no-pager
systemctl restart pfs / nginx

# 健康检查与对账
curl -sS http://127.0.0.1/readyz
/usr/local/bin/pfs check --config /etc/pfs/config.toml

# 日志
journalctl -u pfs -n 50 --no-pager
tail -50 /var/log/nginx/pfs-access.log /var/log/pfs/*.log

# 备份与恢复
/usr/local/bin/pfs-backup.sh
/usr/local/bin/pfs-restore.sh --backup /backup/pfs/latest --target /srv/pfs-restore

# 用户
/usr/local/bin/pfs user create --username <name> --password '<pwd>'
/usr/local/bin/pfs user passwd --username <name> --password '<pwd>'
```
