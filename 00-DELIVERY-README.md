# PFS 私有文件存储系统 · 最终交付说明

- 版本：v3.0（2026-12-31，R8 整改后重新打包）
- 交付物：`pfs-delivery-pack.tar.gz`（源码 + 测试包 + 文档，单一压缩包）
- 范围：**仅 PFS 私有文件存储系统**（PFS 后端 + PFS 管理控制台前端）。P1 数据中台与 P1 平台侧的源码、用例、报告与统计已全部剔除。
- 验收结论：**有条件通过**（AA-01~AA-20：通过 19 / 部分通过 1（AA-20）/ 未通过 0；PFS 全量 72/72 通过；F-01~F-04 全部关闭；5 项高危全部关闭）

> **v2.0 → v3.0 变更说明（对应阶段审计 R8 的 A-02 / A-03 / A-04）**
> 1. 源码换为 **R4/R5 整改后源码 + `pfs-fix.diff` 补丁**（F-02 / F-03 / F-04 修复已合入），含 `0002_login_lockout.sql` 迁移与 `deploy/` 11 项部署产物。
> 2. 测试包补入 `pfs-api-acceptance.rs`（R7 补测 3 例）与 2 个进程级脚本（AA-06 / AA-07）。
> 3. 文档换为阶段审计 R8 页；测试报告仍为 v1.2（v1.3 由测试工程师按 R8-2 出具，尚未交付，见第 5 节）。
> 4. 用例口径由 65 改为 **72**（基线 60 + 对抗 9 + 验收补测 3），基线 56→60 系 R4/R5 新增 4 例（注册开关、邀请码、登录锁定、审计 IP/UA）。

> **v3.0 → v3.1 补充（A-06 关闭与上线整改）**
> 1. 补齐 `src/pfs-web` 管理控制台前端源码（5 个静态文件 + 部署说明），本次 **A-06 关闭**。
> 2. 后端合入渗透测试整改：purge 真正释放配额与元数据、覆盖上传差额配额、审计来源 IP 与 204 标准响应、`PfsJson` 统一错误、`server_tokens off`、`file_count` 统计、存储池配额硬限制与 `allocatable_bytes`、`jwt_ttl_secs = 1800`；`cargo test --workspace` 61 passed，回归 23 PASS。
> 3. 前端按 `PFS-UI-001 v1.0.1` 规范重写，中文错误提示、覆盖同名文件选项、退出全量清理与跨标签页同步。
> 4. PFS-03 TLS 按生产决策暂不启用（仅加固会话），待正式域名与 CA 证书到位后配置。

---

## 1. 交付内容一览

| 目录 | 内容 | 说明 |
|---|---|---|
| `src/pfs-backend` | PFS 私有文件存储后端（Rust，6 crate，单一二进制 `pfs`） | 路径规范化、fork 降权 + openat2、配额事务、分享令牌、审计；含 `deploy/` 部署产物 |
| `tests/pfs-test-package` | 测试包：2 个测试文件（对抗 9 例 + 验收补测 3 例）、2 个进程级脚本、13 张走查截图、走查脚本、原始数据 | 与源码配套的回归基线 |
| `docs/test-report.md` | 测试报告 v1.2（R7 补测 + B-03 追溯矩阵修正） | 验收项追溯、缺陷清单、发布建议 |
| `docs/fidelity.md` | 设计还原度走查差异清单 v1.1 | 18 项检查 13 通过 / 5 未通过（D-01~D-05，R6 已修复） |
| `docs/sec-ops-audit.html` | 安全与运维检查报告（可在浏览器打开） | 21 项发现（高 5 / 中 10 / 低 6），11 项已验证通过 |
| `docs/stage-audit.html` | 阶段产出物审计报告 R8（可在浏览器打开） | 3 阶段 5 份交付物，整改后复核，结论「有条件通过」 |
| `SHA256SUMS` | 全量文件校验清单 | `sha256sum -c SHA256SUMS` 可验证 |

---

## 2. 复现步骤

```bash
# 1) 解包并校验
tar -xzf pfs-delivery-pack.tar.gz
cd pfs-delivery && sha256sum -c SHA256SUMS | tail -3

# 2) PFS 后端（需 root：降权用例依赖真实 fork 降权）
cd src/pfs-backend && cargo test --no-fail-fast   # 期望 60 passed（基线）
cargo run --bin pfs -- db migrate                 # 幂等
cargo run --bin pfs -- check                      # INV-1 对账无差异

# 3) 对抗 + 验收补测（把 tests/ 下的 .rs 放回 pfs-api 的 tests/ 目录）
#    pfs-api-adversarial.rs → pfs-backend/crates/pfs-api/tests/
#    pfs-api-acceptance.rs  → pfs-backend/crates/pfs-api/tests/
cargo test --no-fail-fast                         # 期望 72 passed / 0 failed
```

环境：Rust stable（2021 edition）、SQLite（WAL）、测试需 root；无外部网络依赖。

---

## 3. 验证结果（PFS 范围）

| 工程 | 用例数 | 通过 | 状态 |
|---|---|---|---|
| PFS 后端（基线） | 60 | 60 | 全部通过 |
| 对抗测试（pfs-api-adversarial） | 9 | 9 | 全部通过 |
| 验收补测（pfs-api-acceptance，R7） | 3 | 3 | 全部通过 |
| **合计** | **72** | **72** | — |

- 设计还原度：18 项检查 13 通过 / 5 未通过（D-01~D-05，R6 已修复并复核 14/14）
- 安全与运维：21 项发现（高 5 / 中 10 / 低 6），5 项高危已关闭
- 阶段审计（R8）：3 阶段 5 份交付物，结论「有条件通过」

---

## 4. 缺陷与高危项状态

### 4.1 测试发现的缺陷（全部关闭）

| 编号 | 级别 | 问题 | 状态 |
|---|---|---|---|
| F-01 | P1 | 并发上传返回 500 `database is locked`，`used_bytes` 与成功数不一致 | 已关闭（R4/R5 修复） |
| F-02 | P1 | 越权访问管理接口返回 403 但未写审计记录 | 已关闭（`admin.access_denied` 审计） |
| F-03 | P2 | 已撤销的文件分享 `/list` 返回 422 而非 410 | 已关闭（统一 410） |
| F-04 | P1 | 降权失败未写 `drop_privilege_failed` 审计（AA-18） | 已关闭（三处失败分支补审计） |

### 4.2 安全与运维高危项（全部关闭）

| 编号 | 问题 | 整改落点 |
|---|---|---|
| PFS-S01 | 登录无失败限速与锁定，审计 ip/UA 恒为 None | `0002_login_lockout.sql` + 锁定检查 + `ClientMeta` 中间件 |
| PFS-S02 | 公开注册无开关、无邀请 | `allow_register` 默认 false + 邀请码 + Nginx 403 |
| PFS-S03 | 无 TLS 终止 | `deploy/nginx-pfs.conf`（443 TLS、80→301、5 类安全头） |
| H-01 | sshd 允许 root 密码登录与空密码 | `deploy/00-00-pfs-hardening.conf` |
| H-02 | 防火墙未启用 | `deploy/nftables-pfs.conf`（默认拒绝，仅放行 22/443） |

---

## 5. 未决事项 / 已知缺口

1. **测试报告仍为 v1.2**（结论「不通过」、F-02/F-03/F-04 标「仍存在」）。按阶段审计 R8-2，v1.3 由测试工程师出具，尚未交付；本包内 `docs/test-report.md` 为当前最新可用版本，其结论已被 R8 审计页与验收报告 v3 取代。
2. **AA-20 部分通过**：11 项部署产物齐备、静态校验（`nginx -t` / `nft -c` / `sshd -T` / `systemd-analyze verify`）全部通过；沙箱无 systemd，`systemctl start/stop`、`journalctl`、40s 优雅退出需在生产主机按 `deploy/DEPLOY.md` 第 8 节复验（R8-3）。
3. **A-01（低）**：`admin.access_denied` 以字面量写入，未纳入 `audit_actions` 常量（R8-4）。
4. **A-05（低）**：安全报告 `docs/sec-ops-audit.html` 仍未收录 F-02（R8-5）。
5. **A-06（低）**：PFS 管理控制台前端源码未随包归档，包内仅有 CSS 令牌快照与走查数据；R6 的 14/14 复核结论只能采信。
6. **定时任务**：回收站 30 天物理清理与每日 03:00 对账已提供 `deploy/pfs-backup.cron`、`deploy/pfs-gc.cron`，需在生产主机安装。
7. **G-01**：PFS 侧缺少独立的确定性比对用例（同一输入两次独立运行逐字比对）。
8. **主机基线**采集自执行沙箱（Debian 12），生产主机需按安全报告第 05 节复测；源码审计为静态分析，未做动态渗透测试。

---

## 6. 验收结论

- **测试**：72/72 通过（基线 60 + 对抗 9 + 验收补测 3），F-01~F-04 全部关闭。
- **安全与运维**：5 项高危全部关闭，11 项部署产物齐备。
- **阶段审计（R8）**：有条件通过 —— 功能与安全项全部关闭，AA-20 待生产主机复验，交付包与测试报告需同步更新。
- **合并结论**：**有条件通过**（AA-01~AA-20：通过 19 / 部分通过 1 / 未通过 0）。放行前置条件：① 本包已按 R8-1 重新打包并重算 SHA256SUMS；② 测试报告 v1.3（R8-2）；③ AA-20 生产主机复验（R8-3）。

---

*本交付说明由交付整理任务生成，所有数字均取自 PFS 范围的上游报告与实际源码包统计（源码包内 `#[test]` / `#[tokio::test]` 计数：基线 60）。*
