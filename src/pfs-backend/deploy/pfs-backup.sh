#!/usr/bin/env bash
# /usr/local/bin/pfs-backup.sh
# PFS 每日备份：SQLite 在线备份 + 数据目录硬链接快照 + 校验和 + 保留 14 天
# 用法：pfs-backup.sh [--config /etc/pfs/config.toml] [--dest /backup/pfs] [--keep 14]
set -euo pipefail

CONFIG=/etc/pfs/config.toml
DEST_ROOT=/backup/pfs
KEEP_DAYS=14

while [ $# -gt 0 ]; do
  case "$1" in
    --config) CONFIG="$2"; shift 2 ;;
    --dest)   DEST_ROOT="$2"; shift 2 ;;
    --keep)   KEEP_DAYS="$2"; shift 2 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

# 从 config.toml 读取 storage.root（无 toml 解析器时用 grep 兜底）
ROOT=$(grep -E '^\s*root\s*=' "$CONFIG" | head -1 | sed -E 's/.*=\s*"([^"]+)".*/\1/')
ROOT=${ROOT:-/srv/pfs}
DB="$ROOT/db/pfs.db"
DATA="$ROOT/data"

STAMP=$(date +%F_%H%M%S)
DEST="$DEST_ROOT/$STAMP"
mkdir -p "$DEST"

echo "[$(date -Is)] backup start: $DB -> $DEST"

# 1) SQLite 在线备份（WAL 模式下必须用 .backup，不能直接 cp）
if command -v sqlite3 >/dev/null 2>&1; then
  sqlite3 "$DB" ".backup '$DEST/pfs.db'"
else
  # 无 sqlite3 CLI 时用 Python 标准库 sqlite3 的 backup API
  python3 - "$DB" "$DEST/pfs.db" <<'PY'
import sqlite3, sys
src = sqlite3.connect(sys.argv[1])
dst = sqlite3.connect(sys.argv[2])
with dst:
    src.backup(dst)
dst.close(); src.close()
PY
fi
if command -v sqlite3 >/dev/null 2>&1; then
  sqlite3 "$DEST/pfs.db" "PRAGMA integrity_check" | grep -qx ok
else
  python3 - "$DEST/pfs.db" <<'PY'
import sqlite3, sys
c = sqlite3.connect(sys.argv[1])
r = c.execute("PRAGMA integrity_check").fetchone()[0]
sys.exit(0 if r == "ok" else 1)
PY
fi

# 2) 数据目录快照（硬链接，节省空间；--link-dest 指向最近一次成功备份）
LATEST="$DEST_ROOT/latest"
if [ -d "$LATEST/data" ]; then
  rsync -a --delete --link-dest="$LATEST/data" "$DATA/" "$DEST/data/"
else
  rsync -a "$DATA/" "$DEST/data/"
fi

# 3) 校验和
( cd "$DEST" && sha256sum pfs.db > pfs.db.sha256 )

# 4) 更新 latest 指针（原子替换）
ln -sfn "$DEST" "$DEST_ROOT/latest.tmp" && mv -Tf "$DEST_ROOT/latest.tmp" "$LATEST"

# 5) 清理过期备份（保留最近 KEEP_DAYS 天）
find "$DEST_ROOT" -maxdepth 1 -mindepth 1 -type d -name '20*' -mtime +"$KEEP_DAYS" -exec rm -rf {} +

echo "[$(date -Is)] backup done: $DEST ($(du -sh "$DEST" | cut -f1))"
