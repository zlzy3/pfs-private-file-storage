#!/bin/bash
# AA-07 进程级验证：kill -9 主进程后重启，超时预占被释放，pfs check 输出 INV-1 差异为 0
set -u
BIN=/workspace/work/build/target/release/pfs
W=$(mktemp -d /tmp/aa07.XXXXXX)
mkdir -p $W/db $W/data $W/tmp
cat > $W/config.toml <<CFG
[server]
listen = "127.0.0.1:18099"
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
echo "== 1. migrate =="
$BIN db migrate --config $W/config.toml
echo "== 2. create user =="
$BIN user create --config $W/config.toml --username alice --role user --password 'password12345' --quota-bytes 4096
echo "== 3. start serve =="
$BIN serve --config $W/config.toml > $W/serve.log 2>&1 &
PID=$!
for i in $(seq 1 50); do curl -sf http://127.0.0.1:18099/healthz >/dev/null && break; sleep 0.2; done
curl -s http://127.0.0.1:18099/healthz; echo
echo "== 4. login =="
TOK=$(curl -s -X POST http://127.0.0.1:18099/api/v1/auth/login -H 'content-type: application/json' -d '{"username":"alice","password":"password12345"}' | python3 -c 'import sys,json;print(json.load(sys.stdin)["token"])')
echo "token_len=${#TOK}"
echo "== 5. start a slow upload (declares 1000 bytes, sends 100 then stalls) =="
python3 - "$TOK" <<'PY' &
import socket,sys,time
tok=sys.argv[1]
s=socket.create_connection(("127.0.0.1",18099))
hdr=(f"PUT /api/v1/files/content?path=/crash.bin HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {tok}\r\nContent-Length: 1000\r\n\r\n").encode()
s.sendall(hdr); s.sendall(b"x"*100)
time.sleep(30)
PY
UP=$!
sleep 1.5
echo "== 6. used_bytes while upload in flight =="
curl -s http://127.0.0.1:18099/api/v1/auth/me -H "authorization: Bearer $TOK"; echo
echo "== 7. kill -9 main process =="
kill -9 $PID; wait $PID 2>/dev/null; kill $UP 2>/dev/null
sleep 0.5
echo "== 8. reservation state in DB after crash =="
python3 - "$W/db/pfs.db" <<'PY'
import sqlite3,sys
c=sqlite3.connect(sys.argv[1])
print("reservations:", c.execute("select id,state,bytes,expires_at from quota_reservations").fetchall())
print("users:", c.execute("select username,used_bytes from users").fetchall())
PY
echo "== 8b. simulate time passing: set expires_at to the past =="
python3 - "$W/db/pfs.db" <<'PY'
import sqlite3,sys
c=sqlite3.connect(sys.argv[1])
c.execute("update quota_reservations set expires_at='2020-01-01T00:00:00Z' where state='reserved'")
c.commit()
print("expires_at set to past")
PY
echo "== 9. pfs check BEFORE restart (expect mismatch) =="
$BIN check --config $W/config.toml; echo "check_exit=$?"
echo "== 10. restart serve (startup releases expired reservations) =="
$BIN serve --config $W/config.toml > $W/serve2.log 2>&1 &
PID2=$!
for i in $(seq 1 50); do curl -sf http://127.0.0.1:18099/healthz >/dev/null && break; sleep 0.2; done
sleep 0.5
echo "== 11. pfs check AFTER restart =="
$BIN check --config $W/config.toml; echo "check_exit=$?"
echo "== 12. reservation state after restart =="
python3 - "$W/db/pfs.db" <<'PY'
import sqlite3,sys
c=sqlite3.connect(sys.argv[1])
print("reservations:", c.execute("select id,state,bytes from quota_reservations").fetchall())
print("users:", c.execute("select username,used_bytes from users").fetchall())
PY
echo "== 13. tmp dir residue =="
ls -la $W/tmp
kill $PID2 2>/dev/null
echo "WORKDIR=$W"
