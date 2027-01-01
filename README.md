# PFS · 私有文件存储系统

PFS（Private File Storage）是一个自托管的私有文件存储系统：Rust 后端（6 个 crate，单一二进制 `pfs`）+ 管理控制台前端 + 测试包与交付文档。

> 本仓库内容来自 PFS 最终交付包 v3.0（2026-12-31，R8 整改后重新打包），v3.1 补齐管理控制台前端源码并合入上线整改，**仅包含 PFS 范围**的内容。

## 目录结构

| 路径 | 内容 |
|---|---|
| `src/pfs-backend` | PFS 后端（Rust workspace，6 crate：`pfs-core` / `pfs-store` / `pfs-auth` / `pfs-fs` / `pfs-api` / `pfs-bin`），含 `deploy/` 部署产物 |
| `src/pfs-web` | PFS 管理控制台前端（纯静态：HTML / CSS / JS，按 `PFS-UI-001 v1.0.1` 规范），v3.1 起随仓库归档 |
| `tests/pfs-test-package` | 测试包：对抗测试 9 例 + 验收补测 3 例、2 个进程级脚本、13 张走查截图、走查脚本与原始数据 |
| `docs/` | 测试报告、设计还原度差异清单、安全与运维检查报告、阶段审计报告 R8 |
| `00-DELIVERY-README.md` | 交付说明（交付内容、复现步骤、验证结果、缺陷与高危项状态） |
| `SHA256SUMS` | 全量文件校验清单，`sha256sum -c SHA256SUMS` 可验证 |

## 快速开始

```bash
# 1) 校验文件完整性
sha256sum -c SHA256SUMS | tail -3

# 2) 后端构建与测试（需 root：降权用例依赖真实 fork 降权）
cd src/pfs-backend
cargo test --no-fail-fast          # 基线 60 例
cargo run --bin pfs -- db migrate  # 幂等
cargo run --bin pfs -- check       # INV-1 对账无差异

# 3) 对抗 + 验收补测：把 tests/pfs-test-package/tests/*.rs 放入 crates/pfs-api/tests/ 后
cargo test --no-fail-fast          # 期望 72 passed / 0 failed

# 4) 前端部署：将 src/pfs-web/ 下静态文件复制到 Nginx 站点根目录
cp src/pfs-web/* /var/www/pfs/
```

环境：Rust stable（2021 edition）、SQLite（WAL）、测试需 root；无外部网络依赖。

## 验证状态（PFS 范围）

- 用例口径 **72**：基线 60 + 对抗 9 + 验收补测 3，全部通过
- 缺陷 F-01~F-04 全部关闭；安全与运维 5 项高危全部关闭
- 阶段审计 R8 结论：**有条件通过**（AA-01~AA-20：通过 19 / 部分通过 1（AA-20）/ 未通过 0）
- AA-20 为部分通过：沙箱缺少 systemd，需在生产主机按 `deploy/DEPLOY.md` 第 8 节复验

## 文档

- 交付说明：[`00-DELIVERY-README.md`](00-DELIVERY-README.md)
- 后端说明：[`src/pfs-backend/README.md`](src/pfs-backend/README.md)
- 前端说明：[`src/pfs-web/README.md`](src/pfs-web/README.md)
- 部署指南：[`src/pfs-backend/deploy/DEPLOY.md`](src/pfs-backend/deploy/DEPLOY.md)
- 运维手册：[`docs/ops-runbook.md`](docs/ops-runbook.md)
- 测试包说明：[`tests/pfs-test-package/README.md`](tests/pfs-test-package/README.md)
- 测试报告：[`docs/test-report.md`](docs/test-report.md)
- 设计还原度：[`docs/fidelity.md`](docs/fidelity.md)
- 安全与运维检查：[`docs/sec-ops-audit.html`](docs/sec-ops-audit.html)
- 阶段审计 R8：[`docs/stage-audit.html`](docs/stage-audit.html)
