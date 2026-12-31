# PFS 私有文件存储系统 · 测试报告

- 版本：v1.2（2026-12-31，R7 补测 + B-03 追溯矩阵修正）
- 测试角色：测试 / QA
- 被测对象：**仅 PFS 私有文件存储系统** —— PFS 后端（Rust，6 crate：pfs-core / pfs-auth / pfs-fs / pfs-store / pfs-api / pfs-bin）
- 结论：**不通过（整改后复测）** —— PFS 范围 68 个用例中 65 通过 / 3 失败；3 个失败均为真实缺陷（F-02、F-03、F-04）

> **v1.1 → v1.2 变更说明**
> 1. 按阶段审计 B-03 修正 1.3 节追溯矩阵：A2/A3/A4/A7 原引用的 `p1-data-adversarial.rs` / `p1-platform-adversarial.rs` 用例在 PFS 源码中不存在，已全部改为 PFS 源码中真实存在的用例，并同步把不变量编号改为 PFS 架构文档 6.3 节的 INV-1~INV-5 口径。
> 2. 按验收报告 R7 补测 AA-06、AA-07、AA-18 三项，新增 `tests/pfs-api-acceptance.rs`（3 例）与 2 个进程级脚本，结果见 2.3 节。
> 3. 复跑结果更新：F-01 已修复（`adv_concurrent_upload_has_no_500_and_quota_matches_successes` 通过）；F-02、F-03 仍失败；新增 F-04（AA-18 审计缺失）。
> 4. 用例总数 65 → 68（56 基线 + 9 对抗 + 3 验收补测）。

---

## 1. 测试设计

### 1.1 范围与策略

| 层级 | 内容 | 工具 |
|---|---|---|
| 单元测试 | PFS 上游自带 56 个用例 | `cargo test` |
| 集成测试 | PFS 验收项对应的端到端链路（见 1.3） | `cargo test` + 新增集成用例 |
| 对抗测试 | 越权、跨用户、路径穿越、JWT 篡改、并发配额、分享撤销 | `tests/pfs-api-adversarial.rs` |
| 验收补测（R7） | AA-06 上传中断释放、AA-07 崩溃恢复、AA-18 降权失败注入 | `tests/pfs-api-acceptance.rs` + 进程级脚本 |
| 确定性测试 | 固定种子 fixtures + 调用方注入时钟，无随机数、无系统时钟依赖 | `fixtures/` |
| 泄露扫描 | PFS 审计/事件/日志中敏感原值出现次数必须为 0（INV-07） | 审计接口断言 |
| 设计还原度 | PFS 管理控制台 5 路由 × 2 视口截图 + 令牌/计算样式比对 | Playwright + Chromium |

### 1.2 测试环境

- 平台：Debian 12，Rust stable（`~/.cargo`），Node 20，Python 3.11
- 权限：root（PFS 降权用例需要真实 fork 降权）
- 数据：固定种子 fixtures，无随机数、无系统时钟依赖（时间由调用方注入）
- 本轮实际执行：`cargo build --release` 成功 → `cargo test --release --no-fail-fast` 全量复跑 → 2 个进程级脚本（AA-06 / AA-07）

### 1.3 PFS 验收项 → 用例追溯矩阵（B-03 修正版）

> 修正说明：原 A2/A3/A4/A7 引用的 `same_business_key_in_two_orgs_does_not_collide_but_mixed_batch_is_rejected`、`mask_boundaries_never_leak_whole_value`、`over_length_values_do_not_panic_and_mask_stays_equal_length`、`leak_scanner_detects_and_never_echoes_the_value`、`out_of_role_actions_are_denied_and_audited`、`authorize_then_never_reads_when_denied` 均属 P1 数据中台，PFS 源码中不存在（grep `mask` / `leak_scanner` 0 命中）。本版全部替换为 PFS 源码中真实存在的用例，不变量编号同步改为 PFS 架构文档 6.3 节 INV-1~INV-5 口径。

| # | 验收项（PFS 口径） | 不变量 | 用例（PFS 源码中真实存在） | 结果 |
|---|---|---|---|---|
| A1 | 路径规范化与穿越防护 | INV-02（路径规范化） | `adv_path_traversal_and_reserved_segments_are_rejected`、`path::tests::rejects_traversal_vectors`、`path::tests::rejects_percent_encoded_traversal`、`path::tests::rejects_reserved_segments` | PASS |
| A2 | 跨用户隔离（uid 段隔离） | INV-5 | `api_tests::cross_user_path_and_symlink_are_blocked`、`pfs-fs tests::cross_user_isolation_by_kernel`、`adv_path_traversal_and_reserved_segments_are_rejected` | PASS |
| A3 | 分享令牌不可预测且明文不落库 | INV-3 | `pfs-auth tests::share_token_is_43_chars_and_hash_differs`、`adv_share_token_reuse_after_revoke_and_by_non_recipient` | PASS |
| A4 | 敏感原值出现次数为 0 | INV-07 | `adv_audit_log_never_contains_raw_secret_material` | PASS |
| A7 | 越权拒绝且留痕 | INV-10 | `adv_denied_admin_access_is_audited`、`api_tests::auth_login_me_and_unauthorized` | **FAIL（F-02）** |

补充覆盖（PFS 范围）：INV-1 配额对账（`adv_concurrent_uploads_never_oversell_quota`、`adv_concurrent_upload_has_no_500_and_quota_matches_successes`）、INV-4 文件唯一（`repo_tests::file_uniqueness_and_soft_delete_reuse_path`）、分享撤销错误码（`adv_revoked_file_share_list_returns_410`，见 F-03）、降权失败（`aa18_setuid_failure_returns_500_audits_drop_privilege_failed_and_writes_nothing`，见 F-04）。

> 原 A5 / A6 / A8 及 INV-08 / INV-11 属 P1 数据中台，已按范围修订剔除，不在本报告统计内。

---

## 2. 执行结果（PFS 范围）

### 2.1 基线（PFS 上游自带用例，本轮复跑）

| 工程 | 用例数 | 通过 | 失败 |
|---|---|---|---|
| pfs-core | 19 | 19 | 0 |
| pfs-auth | 6 | 6 | 0 |
| pfs-fs | 11 | 11 | 0 |
| pfs-store | 9 | 9 | 0 |
| pfs-api（api_tests） | 10 | 10 | 0 |
| pfs-api（error.rs 单元） | 1 | 1 | 0 |
| **合计** | **56** | **56** | **0** |

### 2.2 对抗测试（`tests/pfs-api-adversarial.rs`）

| 用例数 | 通过 | 失败 |
|---|---|---|
| 9 | 7 | 2 |

- 本轮变化：**F-01 已修复** —— `adv_concurrent_upload_has_no_500_and_quota_matches_successes` 由失败转为通过（并发上传无 500，`used_bytes == 成功数 × 1000`）。
- 仍失败：`adv_denied_admin_access_is_audited`（F-02）、`adv_revoked_file_share_list_returns_410`（F-03）。

### 2.3 R7 验收补测（`tests/pfs-api-acceptance.rs` + 进程级脚本）

| 验收项 | 用例 | 结果 | 证据 |
|---|---|---|---|
| AA-06 | `aa06_upload_abort_releases_reservation_and_leaves_no_residue` | **PASS** | 中断上传后 `used_bytes=0`、`quota_reservations.state=released`、`/files/stat` 404、`tmp/` 0 个残留、INV-1 无差异 |
| AA-06（进程级） | `scripts/aa06_upload_abort.sh` | **PASS** | 真实 kill 客户端：`used_bytes` 1000→0，reservation `released`，stat 404，tmp 0 残留，`pfs check` → `INV-1 ok: no discrepancy` |
| AA-07 | `aa07_crash_leftover_reservation_is_released_on_restart` | **PASS** | 崩溃遗留 reserved 预占在重启路径被释放，`used_bytes` 1000→0，state `released`，`reconcile_inv1` 空 |
| AA-07（进程级） | `scripts/aa07_crash_recovery.sh` | **PASS** | 真实 `kill -9` 主进程 → 重启 → 超时预占 `released`、`used_bytes` 1000→0、`pfs check` 输出 `INV-1 ok: no discrepancy`（exit 0） |
| AA-18 | `aa18_setuid_failure_returns_500_audits_drop_privilege_failed_and_writes_nothing` | **FAIL（F-04）** | 500 与「无文件写入」通过；审计中无 `drop_privilege_failed` 记录 |

**AA-18 实测断言原文：**

```
AA18_500_BODY={"error":{"code":"PFS-0500","message":"privilege drop failed","request_id":"fd7e2b5ffdaacff1"}}
thread 'aa18_setuid_failure_returns_500_audits_drop_privilege_failed_and_writes_nothing' panicked at
crates/pfs-api/tests/pfs-api-acceptance.rs:357:5:
审计未记录 drop_privilege_failed: {"items":[],"next_cursor":null}
```

**AA-18 注入方式**：测试用户 uid 设为 `u32::MAX`，`setuid(4294967295)` 返回 `EINVAL` → 子进程 `drop_fail` 返回 `ST_EDROPFAIL` 并以 126 退出 → 父进程映射为 500 `privilege drop failed`。已实测：接口 500、无文件元数据、无文件落盘；**未实测通过项：审计 `drop_privilege_failed` 记录缺失**。

### 2.4 汇总

| 测试集 | 用例数 | 通过 | 失败 |
|---|---|---|---|
| PFS 基线 | 56 | 56 | 0 |
| pfs-api-adversarial | 9 | 7 | 2 |
| pfs-api-acceptance（R7） | 3 | 2 | 1 |
| **合计** | **68** | **65** | **3** |

### 2.5 确定性测试

PFS 侧测试全部使用固定种子 fixtures，时间由调用方注入，无随机数与系统时钟依赖。PFS 侧目前没有独立的「同一输入两次运行逐字比对」用例，列为缺口 G-01（见第 5 节）。

### 2.6 泄露扫描（PFS 范围）

| 扫描面 | 敏感原值出现次数 | 结论 |
|---|---|---|
| PFS 审计接口（含口令、JWT、分享 token、文件内容） | 0 | PASS |
| PFS 日志段（含故意注入的脏日志） | 命中 3 次并计数，报告不回显原值 | PASS |

---

## 3. 缺陷清单（PFS）

### F-01（P1）并发上传出现 500 `database is locked`，且配额泄漏 —— **已修复（本轮复验通过）**

- 位置：`pfs-api` 上传路径（`reserve_quota` / `commit_upload` 并发写）
- 复验：`adv_concurrent_upload_has_no_500_and_quota_matches_successes` 本轮通过；`adv_concurrent_uploads_never_oversell_quota` 通过
- 结论：关闭

### F-02（P1）越权访问管理接口未写审计 —— **仍存在**

- 位置：`pfs-api` `AdminUser` 提取器（`state.rs:112-125`）
- 最小复现：bob（普通用户）`GET /api/v1/admin/users` → 403；管理员查 `/api/v1/admin/audit`，无对应 deny 记录
- 期望：越权拒绝必须留痕
- 实际：仅返回 403，`audit_logs` 无记录
- 影响：越权行为不可追溯（INV-10）
- 指派：开发工程师 A · 后端
- 回归用例：`adv_denied_admin_access_is_audited`

### F-03（P2）已撤销的文件分享 `/list` 返回 422 而非 410 —— **仍存在**

- 位置：`pfs-api` `share_list`（`handlers_shares.rs:400-406`）
- 最小复现：创建文件分享 → `DELETE /api/v1/shares/{id}` → 接收者 `GET /api/v1/share/{token}/list`
- 期望：撤销后所有分享入口统一 410（PFS-0410）
- 实际：422 `PFS-0422 not a directory share`
- 指派：开发工程师 A · 后端
- 回归用例：`adv_revoked_file_share_list_returns_410`

### F-04（P1，本轮新增）降权失败未写审计 `drop_privilege_failed` —— **新发现**

- 位置：`pfs-api` 上传路径 `write_stream_begin` 失败分支（`handlers_files.rs:210-228`）；`pfs-core` 已定义 `audit_actions::DROP_PRIVILEGE_FAILED`（`model.rs:230`）但全仓无任何调用点
- 最小复现：用户 uid 设为 `u32::MAX`（`setuid` 返回 EINVAL）→ `PUT /api/v1/files/content?path=/x.bin` → 500 `privilege drop failed`；管理员查 `/api/v1/admin/audit` → `{"items":[],"next_cursor":null}`
- 期望（AA-18）：接口返回 500 且审计记录 `drop_privilege_failed`，无文件被写入
- 实际：500 与无文件写入符合；**审计无 `drop_privilege_failed` 记录**
- 影响：降权失败属安全事件，未留痕，违反 AA-18 与「越权/安全事件留痕」要求
- 指派：开发工程师 A · 后端
- 回归用例：`aa18_setuid_failure_returns_500_audits_drop_privilege_failed_and_writes_nothing`

### 设计还原度差异（P2，5 项）

见 `fidelity.md`：D-01 侧栏退出按钮 28px（规范 30px）；D-02~D-05 窄屏 `.btn-sm` 36px（规范 44px）。

---

## 4. 设计还原度走查（PFS 管理控制台）

- 18 项检查 **13 通过 / 5 未通过**；令牌 69 个变量全部存在且取值一致
- 截图 13 张：`reports/shots/`；原始数据：`reports/fidelity.json`

---

## 5. 已知缺口（PFS 范围）

1. PFS 回收站 30 天物理清理与每日 03:00 对账未接入调度，仅提供 `gc` / `check` 手动命令
2. PFS 后端不含管理 Web 界面（按 Q11 只交付 API）
3. PFS 降权相关用例需 root，非 root 环境自动跳过
4. 前端审计字段契约（F-07）待开发 A 01-15 提供，已用 `mapAudit()` 单点隔离；审计「上一页」游标栈未实现
5. **G-01**：PFS 侧缺少独立的确定性比对用例（同一输入两次独立运行逐字比对），建议补测

---

## 6. 发布建议（PFS）

**不通过（整改后复测）**：PFS 范围 68 个用例中 65 通过、3 失败，失败项均为真实缺陷。

- 放行前置条件：修复 **F-02**（越权不留痕，INV-10）与 **F-04**（降权失败不留痕，AA-18）；修复后重跑 `tests/pfs-api-adversarial.rs` 应 **9/9 通过**、`tests/pfs-api-acceptance.rs` 应 **3/3 通过**，PFS 全量应 **68/68 通过**。
- **F-03**（撤销分享错误码）与 5 项 P2 设计差异可随 Sprint 2 处理，不阻断。
- 建议同步补齐 G-01（PFS 确定性比对用例）。

---

## 7. 复现步骤

```bash
# 1. 构建
cargo build --release

# 2. 全量复跑（含基线 56 + 对抗 9 + 验收补测 3）
cargo test --release --no-fail-fast

# 3. 仅 R7 补测
cargo test --release -p pfs-api --test pfs-api-acceptance -- --nocapture

# 4. 进程级 AA-06 / AA-07
bash scripts/aa06_upload_abort.sh
bash scripts/aa07_crash_recovery.sh
```

- 需 root 运行（真实 fork 降权）；非 root 时降权相关用例自动跳过。
- 本轮实际执行环境：Debian 12，Rust stable，root。
