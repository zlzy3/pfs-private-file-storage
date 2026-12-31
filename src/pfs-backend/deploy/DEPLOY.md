# PFS 部署手册（DEPLOY.md）

适用：Debian 12 (bookworm)，PFS 0.1.0（Rust 2021，6 crate，单一二进制 `pfs`），Nginx 1.22+。
本手册覆盖 R4（安全加固）与 R5（部署产物）整改后的标准部署流程，并给出 AA-20 的验证步骤。

## 0. 产物清单

| 文件 | 部署位置 | 用途 |
|---|---|---|
| `pfs`（release 二进制） | `/usr/local/bin/pfs` | 服务主程序 |
| `deploy/pfs.service` | `/etc/systemd/system/pfs.service` | systemd unit（沙箱、LimitNOFILE、优雅退出） |
| `deploy/config.toml` | `/etc/pfs/config.toml` | 服务配置（注册关闭、登录锁定、仅监听回环） |
| `deploy/pfs.env` | `/etc/pfs/pfs.env` | JWT 密钥等环境变量（600） |
| `deploy/nginx-pfs.conf` | `/etc/nginx/conf.d/pfs.conf` | TLS 终止、登录限速、注册 403、安全响应头 |
| `deploy/pfs-backup.sh` | `/usr/local/bin/pfs-backup.sh` | 每日备份（SQLite .backup + rsync 硬链接快照） |
| `deploy/pfs-restore.sh` | `/usr/local/bin/pfs-restore.sh` | 恢复与恢复演练 |
| `deploy/00-00-pfs-hardening.conf` | `/etc/ssh/sshd_config.d/00-00-pfs-hardening.conf` | H-01：禁止 root 密码登录与空密码 |
| `deploy/nftables-pfs.conf` | `/etc/nftables.conf` | H-02：默认拒绝，仅放行 22/443 |
| `deploy/pfs-backup.cron` | `/etc/cron.d/pfs-backup` | 每日 02:30 备份 |
| `deploy/pfs-gc.cron` | `/etc/cron.d/pfs-gc` | 每日 03:00 对账 + 回收站清理 |

## 1. 变更窗口与前置检查

- 变更窗口：工作日 22:00–24:00（低峰），提前 1 天通知；SSH/防火墙变更必须确保云控制台 VNC 可用。
- 前置检查：
  1. `cargo test --release` 全绿；`pfs check` 无差异。
  2. 已有一份可用备份：`/usr/local/bin/pfs-backup.sh` 成功且 `sqlite3 /backup/pfs/latest/pfs.db "PRAGMA integrity_check"` 返回 `ok`。
  3. 确认密钥登录可用：`ssh -o PreferredAuthentications=publickey deploy@host true` 成功。
  4. 保留一个已登录的 SSH 会话不关闭，直到新会话验证通过。
  5. 记录当前状态：`sshd -T > /root/sshd-T.before`、`nft list ruleset > /root/nft.before`、`ss -lntup > /root/ss.before`。

## 2. 安装（首次部署）

```bash
# 2.1 二进制与目录
install -m 0755 target/release/pfs /usr/local/bin/pfs
install -d -m 0750 /etc/pfs /srv/pfs /srv/pfs/db /srv/pfs/data /srv/pfs/tmp /var/log/pfs /backup/pfs

# 2.2 配置与密钥
install -m 0600 deploy/config.toml /etc/pfs/config.toml
install -m 0600 deploy/pfs.env /etc/pfs/pfs.env
sed -i "s/^PFS_JWT_SECRET=.*/PFS_JWT_SECRET=$(openssl rand -hex 32)/" /etc/pfs/pfs.env

# 2.3 数据库迁移与首个管理员
/usr/local/bin/pfs db migrate --config /etc/pfs/config.toml
/usr/local/bin/pfs user create --config /etc/pfs/config.toml \
  --username admin --role admin --password '<强密码>'

# 2.4 systemd
install -m 0644 deploy/pfs.service /etc/systemd/system/pfs.service
systemctl daemon-reload
systemctl enable --now pfs
systemctl status pfs --no-pager
```

## 3. Nginx 与 TLS（PFS-S03 / S01 / S02 / S08）

```bash
# 3.1 证书（二选一）
#  A. 公网域名：Let's Encrypt
apt-get install -y certbot python3-certbot-nginx
certbot certonly --nginx -d pfs.example.com
#  B. 内网自签
install -d -m 0750 /etc/ssl/pfs
openssl req -x509 -newkey rsa:4096 -nodes -days 365 \
  -keyout /etc/ssl/pfs/privkey.pem -out /etc/ssl/pfs/fullchain.pem \
  -subj "/CN=pfs.example.com"
chmod 600 /etc/ssl/pfs/privkey.pem

# 3.2 配置
cp /etc/nginx/conf.d/pfs.conf /etc/nginx/conf.d/pfs.conf.bak 2>/dev/null || true
install -m 0644 deploy/nginx-pfs.conf /etc/nginx/conf.d/pfs.conf
# 按实际域名替换 server_name
sed -i 's/pfs\.example\.com/<你的域名>/g' /etc/nginx/conf.d/pfs.conf
nginx -t && systemctl reload nginx
```

## 4. 主机加固（H-01 / H-02）

### 4.1 H-01 sshd

```bash
cp /etc/ssh/sshd_config.d/00-e2b.conf /etc/ssh/sshd_config.d/00-e2b.conf.bak 2>/dev/null || true
install -m 0600 deploy/00-00-pfs-hardening.conf /etc/ssh/sshd_config.d/00-00-pfs-hardening.conf
# 若原 00-e2b.conf 显式写了 PermitRootLogin yes，需移除或改为 no（sshd 取首个匹配值）
sshd -t && systemctl reload ssh
sshd -T | grep -Ei 'permitrootlogin|passwordauthentication|permitemptypasswords|maxauthtries'
```

预期：`permitrootlogin no`、`passwordauthentication no`、`permitemptypasswords no`、`maxauthtries 3`。

### 4.2 H-02 nftables

```bash
systemctl disable --now rpcbind avahi-daemon 2>/dev/null || true
systemctl disable --now x11vnc 2>/dev/null || true
nft -c -f deploy/nftables-pfs.conf          # 仅语法检查
install -m 0644 deploy/nftables-pfs.conf /etc/nftables.conf
systemctl enable --now nftables
nft list ruleset | head -30
ss -lntup | grep -v 127.0.0.1
```

## 5. 备份与恢复（OPS-01）

```bash
install -m 0755 deploy/pfs-backup.sh /usr/local/bin/pfs-backup.sh
install -m 0755 deploy/pfs-restore.sh /usr/local/bin/pfs-restore.sh
install -m 0644 deploy/pfs-backup.cron /etc/cron.d/pfs-backup
install -m 0644 deploy/pfs-gc.cron /etc/cron.d/pfs-gc
/usr/local/bin/pfs-backup.sh
```

恢复演练（每季度一次，必须做）：

```bash
/usr/local/bin/pfs-restore.sh --backup /backup/pfs/latest --target /srv/pfs-restore
# 抽查 3 个文件可下载且 sha256 一致；记录 RTO（目标 ≤30 分钟）与 RPO（目标 ≤24 小时）
```

## 6. AA-20 验证步骤

```bash
# 6.1 服务生命周期
systemctl start pfs && sleep 2
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/healthz   # 200
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/readyz    # 200
systemctl show pfs -p LimitNOFILE                                        # 65535
journalctl -u pfs -n 20 --no-pager | grep '"request"'                    # 结构化 JSON 日志

# 6.2 优雅退出（40s 内）
systemctl stop pfs; time systemctl is-active pfs                          # inactive，耗时 < 40s

# 6.3 经 Nginx 的端到端
curl -sI https://pfs.example.com/healthz | head -1                        # 200
curl -sI http://pfs.example.com | head -1                                 # 301
curl -sI https://pfs.example.com/healthz | grep -Ei 'strict-transport|x-content-type|referrer-policy'
curl -s -o /dev/null -w '%{http_code}\n' -X POST https://pfs.example.com/api/v1/auth/register \
  -H 'Content-Type: application/json' -d '{"username":"probe","password":"ProbePass12345"}'   # 403

# 6.4 登录限速与锁定（PFS-S01）
for i in $(seq 1 8); do curl -s -o /dev/null -w '%{http_code}\n' -X POST \
  https://pfs.example.com/api/v1/auth/login -H 'Content-Type: application/json' \
  -d '{"username":"admin","password":"wrong"}'; done
# 预期：前 5 次 401，之后 429（应用层锁定）；Nginx 层 burst 用尽后也会 429
sqlite3 /srv/pfs/db/pfs.db "select action,ip,user_agent,detail from audit_logs order by id desc limit 5"
# 预期：ip 为真实来源 IP，user_agent 非空

# 6.5 主机基线
sshd -T | grep -Ei 'permitrootlogin|passwordauthentication|permitemptypasswords'
nft list ruleset | head -30
ss -lntup | grep -v 127.0.0.1
```

## 7. 回滚

| 变更 | 回滚命令 |
|---|---|
| systemd unit | `systemctl disable --now pfs && rm /etc/systemd/system/pfs.service && systemctl daemon-reload` |
| Nginx | `cp /etc/nginx/conf.d/pfs.conf.bak /etc/nginx/conf.d/pfs.conf && nginx -t && systemctl reload nginx` |
| sshd | `cp /etc/ssh/sshd_config.d/00-e2b.conf.bak /etc/ssh/sshd_config.d/00-e2b.conf && systemctl reload ssh`（若已断连，用云控制台 VNC） |
| nftables | `nft flush ruleset`（立即全通）或 `systemctl stop nftables` |
| 二进制 | `systemctl stop pfs && cp /usr/local/bin/pfs.prev /usr/local/bin/pfs && systemctl start pfs` |
| 数据库 | 用发布前备份：`systemctl stop pfs && cp /backup/pfs/<stamp>/pfs.db /srv/pfs/db/pfs.db && systemctl start pfs` |

## 8. 发布流程

1. 变更窗口：工作日 22:00–24:00，提前 1 天通知。
2. 发布前：`cargo test --release` 全绿；`pfs check` 无差异；备份完成。
3. 灰度：先 1 台 → 观察 15 分钟（错误率、P99、磁盘）→ 再全量。
4. 回滚：保留上一版二进制 `/usr/local/bin/pfs.prev`；数据库迁移不可逆时用发布前备份恢复。
5. 记录：变更单号、操作人、开始/结束时间、验证结果。
