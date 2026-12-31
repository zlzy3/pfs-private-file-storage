# PFS 测试交付包（PFS 范围）

- `tests/pfs-api-adversarial.rs` 对抗/集成测试文件（9 例，可直接放回 `pfs-api` 的 `tests/` 目录）
- `tests/pfs-api-acceptance.rs` R7 验收补测文件（3 例：AA-06 / AA-07 / AA-18，可直接放回 `pfs-api` 的 `tests/` 目录）
- `scripts/aa06_upload_abort.sh` AA-06 上传中断释放（进程级）
- `scripts/aa07_crash_recovery.sh` AA-07 kill -9 崩溃恢复（进程级）
- `fixtures/` 令牌规范与前端令牌快照
- `scripts/fidelity_walkthrough.py` 设计还原度走查脚本
- `reports/test-report.md` 测试报告 v1.2（R7 补测 + B-03 追溯矩阵修正）
- `reports/fidelity.md` 还原度差异清单 v1.1
- `reports/fidelity.json` 走查原始数据
- `reports/shots/` 13 张截图

> 本包已剔除 P1 数据中台与 P1 平台侧的测试文件（`p1-data-adversarial.rs`、`p1-platform-adversarial.rs`）及其报告与统计。
>
> 用例口径：基线 60 + 对抗 9 + 验收补测 3 = **72**（R4/R5 新增 4 例基线用例：注册开关、邀请码、登录锁定、审计 IP/UA）。
