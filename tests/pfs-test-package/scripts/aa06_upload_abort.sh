#!/bin/bash
# AA-06 进程级验证：上传中途 kill 客户端 → reservation released、used_bytes 恢复、tmp 无残留
set -u
BIN=/workspace/work/build/target/release/pfs
W=$(mktemp -d /tmp/aa06.XXXXXX)
mkdir -p $W/db $W/data $W/tmp
cat > $W/config.toml <<CFG
[server]
listen = "127.0.0.1:18098"
[storage]
root = "$W"
data_dir = "$W/data"
tmp_dir = "$W/tmp"
max_file_bytes = 1048576
min_free_bytes = 0
[quota]
default_quota_bytes = 4096
[auth]
jwt_secret = "0123456789abcdef0123456789abcdef"
CFG
$BIN db migrate --config $W/config.toml >/dev/null
$BIN user create --config $W/config.toml --username alice --role user --password 'password12345' --quota-bytes 4096 >/dev/null
$BIN serve --config $W/config.toml > $W/serve.log 2>&1 &
PID=$!
for i in $(seq 1 50); do curl -sf http://127.0.0.1:18098/healthz >/dev/null && break; sleep 0.2; done
TOK=$(curl -s -X POST http://127.0.0.1:18098/api/v1/auth/login -H 'content-type: application/json' -d '{"username":"alice","password":"password12345"}' | python3 -c 'import sys,json;print(json.load(sys.stdin)["token"])')
echo "== 1. client starts upload (declares 1000, sends 100) then is killed =="
python3 - "$TOK" <<'PY' &
import socket,sys,time
tok=sys.argv[1]
s=socket.create_connection(("127.0.0.1",18098))
s.sendall((f"PUT /api/v1/files/content?path=/abort.bin HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {tok}\r\nContent-Length: 1000\r\n\r\n").encode())
s.sendall(b"x"*100)
time.sleep(0.8)
PY
UP=$!
sleep 1.2
echo "== 2. used_bytes while in flight =="
curl -s http://127.0.0.1:18098/api/v1/auth/me -H "authorization: Bearer $TOK"; echo
echo "== 3. kill client =="
kill -9 $UP 2>/dev/null; wait $UP 2>/dev/null
sleep 1.5
echo "== 4. used_bytes after client abort =="
curl -s http://127.0.0.1:18098/api/v1/auth/me -H "authorization: Bearer $TOK"; echo
echo "== 5. reservation state =="
python3 - "$W/db/pfs.db" <<'PY'
import sqlite3,sys
c=sqlite3.connect(sys.argv[1])
print("reservations:", c.execute("select state,bytes from quota_reservations").fetchall())
print("users:", c.execute("select username,used_bytes from users").fetchall())
PY
echo "== 6. file stat (expect 404) =="
curl -s -o /dev/null -w "%{http_code}\n" "http://127.0.0.1:18098/api/v1/files/stat?path=/abort.bin" -H "authorization: Bearer $TOK"
echo "== 7. tmp residue =="
ls -A $W/tmp | wc -l
echo "== 8. pfs check =="
$BIN check --config $W/config.toml; echo "check_exit=$?"
kill $PID 2>/dev/null
