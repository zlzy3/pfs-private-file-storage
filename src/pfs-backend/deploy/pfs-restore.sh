#!/usr/bin/env bash
# /usr/local/bin/pfs-restore.sh
# PFS 恢复脚本（用于恢复演练与真实故障恢复）
# 用法：pfs-restore.sh --backup /backup/pfs/<stamp> --target /srv/pfs-restore [--config /etc/pfs/config.toml]
# 说明：默认恢复到隔离目录，不覆盖生产；确认无误后再按 DEPLOY.md 切换。
set -euo pipefail

BACKUP=""
TARGET=""
CONFIG=/etc/pfs/config.toml
PFS_BIN=${PFS_BIN:-/usr/local/bin/pfs}

while [ $# -gt 0 ]; do
  case "$1" in
    --backup) BACKUP="$2"; shift 2 ;;
    --target) TARGET="$2"; shift 2 ;;
    --config) CONFIG="$2"; shift 2 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

[ -n "$BACKUP" ] && [ -n "$TARGET" ] || { echo "usage: $0 --backup <dir> --target <dir>" >&2; exit 2; }
[ -f "$BACKUP/pfs.db" ] || { echo "backup db not found: $BACKUP/pfs.db" >&2; exit 1; }

echo "[$(date -Is)] restore start: $BACKUP -> $TARGET"
mkdir -p "$TARGET/db" "$TARGET/data" "$TARGET/tmp"

# 1) 校验备份完整性
( cd "$BACKUP" && sha256sum -c pfs.db.sha256 )
if command -v sqlite3 >/dev/null 2>&1; then
  sqlite3 "$BACKUP/pfs.db" "PRAGMA integrity_check" | grep -qx ok
else
  python3 - "$BACKUP/pfs.db" <<'PY'
import sqlite3, sys
c = sqlite3.connect(sys.argv[1])
r = c.execute("PRAGMA integrity_check").fetchone()[0]
sys.exit(0 if r == "ok" else 1)
PY
fi

# 2) 复制数据库与数据目录
cp -a "$BACKUP/pfs.db" "$TARGET/db/pfs.db"
rsync -a "$BACKUP/data/" "$TARGET/data/"

# 3) 生成临时配置指向恢复目录，做 INV-1 对账
TMPCFG=$(mktemp)
sed -E "s#^(\s*root\s*=\s*).*#\1\"$TARGET\"#; s#^(\s*data_dir\s*=\s*).*#\1\"$TARGET/data\"#; s#^(\s*tmp_dir\s*=\s*).*#\1\"$TARGET/tmp\"#" "$CONFIG" > "$TMPCFG"

echo "--- INV-1 check on restored copy ---"
"$PFS_BIN" check --config "$TMPCFG"
rm -f "$TMPCFG"

echo "[$(date -Is)] restore done: $TARGET"
echo "下一步：抽查 3 个文件可下载且 sha256 一致；确认后按 DEPLOY.md 切换生产。"
