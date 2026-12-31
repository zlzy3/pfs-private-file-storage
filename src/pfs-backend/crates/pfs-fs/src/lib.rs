//! pfs-fs：ForkWorker、降权、openat2、流式读写、GC（架构文档 5.2 / 8.2）。
//! 禁止：访问数据库、解析 HTTP、读取配置中的密钥。

pub mod protocol;
pub mod worker;

use pfs_core::PfsError;
use protocol::*;
use std::io::Read;
use std::os::fd::FromRawFd;
use std::os::unix::io::RawFd;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// 异步写入会话：把字节流写入降权子进程。
pub struct AsyncWriteSession {
    pub stream: tokio::net::UnixStream,
    pub pid: i32,
}

impl AsyncWriteSession {
    pub async fn write_chunk(&mut self, buf: &[u8]) -> Result<(), PfsError> {
        self.stream
            .write_all(buf)
            .await
            .map_err(|e| PfsError::Internal(format!("write to worker: {e}")))
    }
    pub async fn shutdown(&mut self) -> Result<(), PfsError> {
        let _ = self.stream.shutdown().await;
        Ok(())
    }
    /// 读响应帧并回收子进程。
    pub async fn finish(mut self) -> Result<(), PfsError> {
        let mut hdr = [0u8; 9];
        let r = self.stream.read_exact(&mut hdr).await;
        let code = reap_async(self.pid).await;
        if r.is_err() {
            if code == 126 {
                return Err(PfsError::Internal("privilege drop failed".into()));
            }
            return Err(PfsError::Internal("worker closed without response".into()));
        }
        let status = hdr[0];
        if status == ST_EDROPFAIL || code == 126 {
            return Err(PfsError::Internal("privilege drop failed".into()));
        }
        if status != ST_OK {
            return Err(status_to_error(status));
        }
        Ok(())
    }
}

/// 启动流式写入（OP_WRITE）。调用方写完后调用 finish。
pub async fn write_stream_begin(
    uid: u32,
    gid: u32,
    root: &str,
    rel: &str,
    size: u64,
    overwrite: bool,
) -> Result<AsyncWriteSession, PfsError> {
    let mut req = Request::new(OP_WRITE, rel);
    req.size = size;
    if overwrite {
        req.flags |= FLAG_OVERWRITE;
    }
    let h = WorkerHandle::spawn(uid, gid, root, &req)?;
    let (stream, pid) = h.into_async()?;
    Ok(AsyncWriteSession { stream, pid })
}

/// 启动流式读取（OP_READ），返回 (stream, pid, payload_len)。
pub async fn read_stream_begin(
    uid: u32,
    gid: u32,
    root: &str,
    rel: &str,
    offset: u64,
    len: u64,
) -> Result<(tokio::net::UnixStream, i32, u64), PfsError> {
    let mut req = Request::new(OP_READ, rel);
    req.offset = offset;
    req.size = len;
    let h = WorkerHandle::spawn(uid, gid, root, &req)?;
    let (mut stream, pid) = h.into_async()?;
    let mut hdr = [0u8; 9];
    if stream.read_exact(&mut hdr).await.is_err() {
        let code = reap_async(pid).await;
        if code == 126 {
            return Err(PfsError::Internal("privilege drop failed".into()));
        }
        return Err(PfsError::Internal("worker closed without response".into()));
    }
    let status = hdr[0];
    let payload_len = u64::from_le_bytes(hdr[1..9].try_into().unwrap());
    if status != ST_OK {
        reap_async(pid).await;
        return Err(status_to_error(status));
    }
    Ok((stream, pid, payload_len))
}

/// 单次文件操作超时（8.2：默认 30s，大文件按 size/10MB/s 放宽，上限 30 分钟）。
pub fn op_timeout(size: u64) -> Duration {
    let base = Duration::from_secs(30);
    let by_size = Duration::from_secs(size / (10 * 1024 * 1024) + 1);
    let cap = Duration::from_secs(30 * 60);
    base.max(by_size).min(cap)
}

/// 父进程侧 worker 句柄。
pub struct WorkerHandle {
    pid: libc::pid_t,
    sock: RawFd,
    finished: bool,
}

impl WorkerHandle {
    /// fork 子进程并发送请求帧。子进程立即降权。
    pub fn spawn(
        uid: u32,
        gid: u32,
        user_root: &str,
        req: &Request,
    ) -> Result<WorkerHandle, PfsError> {
        let mut fds = [0i32; 2];
        let r = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) };
        if r != 0 {
            return Err(PfsError::Internal("socketpair failed".into()));
        }
        let (parent_fd, child_fd) = (fds[0], fds[1]);

        let pid = unsafe { libc::fork() };
        if pid < 0 {
            unsafe {
                libc::close(parent_fd);
                libc::close(child_fd);
            }
            return Err(PfsError::Internal("fork failed".into()));
        }
        if pid == 0 {
            // 子进程
            unsafe {
                libc::close(parent_fd);
                worker::child_main(child_fd, uid, gid, user_root);
            }
        }
        // 父进程
        unsafe { libc::close(child_fd) };
        let handle = WorkerHandle {
            pid,
            sock: parent_fd,
            finished: false,
        };
        // 发送请求帧
        let bytes = req.encode();
        let mut off = 0;
        while off < bytes.len() {
            let n = unsafe {
                libc::write(
                    handle.sock,
                    bytes[off..].as_ptr() as *const libc::c_void,
                    bytes.len() - off,
                )
            };
            if n <= 0 {
                return Err(PfsError::Internal("write request failed".into()));
            }
            off += n as usize;
        }
        Ok(handle)
    }

    /// 读取响应帧（非流式）。
    pub fn read_response(&mut self) -> Result<Response, PfsError> {
        let mut r = FdRead::new(self.sock);
        Response::decode(&mut r).map_err(|e| PfsError::Internal(format!("read response: {e}")))
    }

    /// 读取响应头（流式 READ 用）。
    pub fn read_header(&mut self) -> Result<(u8, usize), PfsError> {
        let mut r = FdRead::new(self.sock);
        read_status_header(&mut r).map_err(|e| PfsError::Internal(format!("read header: {e}")))
    }

    /// 从 socket 读取 payload 字节（流式）。
    pub fn read_chunk(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = unsafe { libc::read(self.sock, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }

    /// 向 socket 写入字节（流式 WRITE 用）。
    pub fn write_chunk(&mut self, buf: &[u8]) -> std::io::Result<()> {
        let mut off = 0;
        while off < buf.len() {
            let n = unsafe {
                libc::write(
                    self.sock,
                    buf[off..].as_ptr() as *const libc::c_void,
                    buf.len() - off,
                )
            };
            if n <= 0 {
                return Err(std::io::Error::last_os_error());
            }
            off += n as usize;
        }
        Ok(())
    }

    /// 等待子进程退出并回收（防僵尸）。返回退出码。
    pub fn wait(&mut self) -> i32 {
        if self.finished {
            return 0;
        }
        self.finished = true;
        let mut status: libc::c_int = 0;
        loop {
            let r = unsafe { libc::waitpid(self.pid, &mut status, 0) };
            if r < 0 {
                let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                if e == libc::EINTR {
                    continue;
                }
                return -1;
            }
            break;
        }
        if libc::WIFEXITED(status) {
            libc::WEXITSTATUS(status)
        } else {
            -1
        }
    }

    /// 超时强杀。
    pub fn kill(&mut self) {
        unsafe { libc::kill(self.pid, libc::SIGKILL) };
        self.wait();
    }
}

impl WorkerHandle {
    /// 转为异步流（供 pfs-api 流式上传/下载使用）。返回 (UnixStream, pid)。
    /// 调用后句柄不再关闭 fd、不再 waitpid（由调用方负责）。
    pub fn into_async(mut self) -> Result<(tokio::net::UnixStream, i32), PfsError> {
        let fd = self.sock;
        self.sock = -1;
        self.finished = true;
        let owned = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
        let std_stream = std::os::unix::net::UnixStream::from(owned);
        std_stream
            .set_nonblocking(true)
            .map_err(|e| PfsError::Internal(format!("set_nonblocking: {e}")))?;
        let stream = tokio::net::UnixStream::from_std(std_stream)
            .map_err(|e| PfsError::Internal(format!("from_std: {e}")))?;
        Ok((stream, self.pid))
    }
}

/// 异步子进程回收：等待 pid 退出（不阻塞运行时）。
pub async fn reap_async(pid: i32) -> i32 {
    tokio::task::spawn_blocking(move || {
        let mut status: libc::c_int = 0;
        loop {
            let r = unsafe { libc::waitpid(pid, &mut status, 0) };
            if r < 0 {
                let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                if e == libc::EINTR {
                    continue;
                }
                return -1;
            }
            break;
        }
        if libc::WIFEXITED(status) {
            libc::WEXITSTATUS(status)
        } else {
            -1
        }
    })
    .await
    .unwrap_or(-1)
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        if self.sock >= 0 {
            unsafe { libc::close(self.sock) };
        }
        if !self.finished {
            self.wait();
        }
    }
}

struct FdRead {
    fd: RawFd,
}
impl FdRead {
    fn new(fd: RawFd) -> Self {
        FdRead { fd }
    }
}
impl Read for FdRead {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }
}

/// 文件后端抽象（8.2 / 11.3 演进路径）。
pub trait FileBackend: Send + Sync {
    fn stat(&self, uid: u32, gid: u32, root: &str, rel: &str) -> Result<StatPayload, PfsError>;
    fn mkdir(&self, uid: u32, gid: u32, root: &str, rel: &str) -> Result<(), PfsError>;
    fn rename(&self, uid: u32, gid: u32, root: &str, from: &str, to: &str) -> Result<(), PfsError>;
    fn unlink(
        &self,
        uid: u32,
        gid: u32,
        root: &str,
        rel: &str,
        recursive: bool,
    ) -> Result<(), PfsError>;
    fn list(&self, uid: u32, gid: u32, root: &str, rel: &str) -> Result<Vec<DirEntry>, PfsError>;
    /// 写入：从 reader 读取 size 字节写入目标文件。
    fn write_from(
        &self,
        uid: u32,
        gid: u32,
        root: &str,
        rel: &str,
        size: u64,
        overwrite: bool,
        reader: &mut dyn Read,
    ) -> Result<(), PfsError>;
    /// 读取：返回 (总长度, 读取器)。调用方负责读完。
    fn read_stream(
        &self,
        uid: u32,
        gid: u32,
        root: &str,
        rel: &str,
        offset: u64,
        len: u64,
    ) -> Result<(u64, Box<dyn Read + Send>), PfsError>;
}

/// ForkWorker：每次操作 fork 一个降权子进程（ADR-03）。
pub struct ForkWorker;

impl ForkWorker {
    pub fn new() -> Self {
        ForkWorker
    }

    fn simple(
        &self,
        uid: u32,
        gid: u32,
        root: &str,
        req: &Request,
    ) -> Result<Response, PfsError> {
        let mut h = WorkerHandle::spawn(uid, gid, root, req)?;
        let resp = h.read_response()?;
        let code = h.wait();
        if resp.status == ST_EDROPFAIL || code == 126 {
            return Err(PfsError::Internal("privilege drop failed".into()));
        }
        if resp.status != ST_OK {
            return Err(status_to_error(resp.status));
        }
        Ok(resp)
    }
}

impl Default for ForkWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl FileBackend for ForkWorker {
    fn stat(&self, uid: u32, gid: u32, root: &str, rel: &str) -> Result<StatPayload, PfsError> {
        let req = Request::new(OP_STAT, rel);
        let resp = self.simple(uid, gid, root, &req)?;
        StatPayload::decode(&resp.payload)
            .ok_or_else(|| PfsError::Internal("bad stat payload".into()))
    }

    fn mkdir(&self, uid: u32, gid: u32, root: &str, rel: &str) -> Result<(), PfsError> {
        let req = Request::new(OP_MKDIR, rel);
        self.simple(uid, gid, root, &req).map(|_| ())
    }

    fn rename(&self, uid: u32, gid: u32, root: &str, from: &str, to: &str) -> Result<(), PfsError> {
        let mut req = Request::new(OP_RENAME, format!("{from}\0{to}"));
        req.flags = 0;
        self.simple(uid, gid, root, &req).map(|_| ())
    }

    fn unlink(
        &self,
        uid: u32,
        gid: u32,
        root: &str,
        rel: &str,
        recursive: bool,
    ) -> Result<(), PfsError> {
        let mut req = Request::new(OP_UNLINK, rel);
        if recursive {
            req.flags |= FLAG_RECURSIVE;
        }
        self.simple(uid, gid, root, &req).map(|_| ())
    }

    fn list(&self, uid: u32, gid: u32, root: &str, rel: &str) -> Result<Vec<DirEntry>, PfsError> {
        let req = Request::new(OP_LIST, rel);
        let resp = self.simple(uid, gid, root, &req)?;
        Ok(decode_dir_entries(&resp.payload))
    }

    fn write_from(
        &self,
        uid: u32,
        gid: u32,
        root: &str,
        rel: &str,
        size: u64,
        overwrite: bool,
        reader: &mut dyn Read,
    ) -> Result<(), PfsError> {
        let mut req = Request::new(OP_WRITE, rel);
        req.size = size;
        if overwrite {
            req.flags |= FLAG_OVERWRITE;
        }
        let mut h = WorkerHandle::spawn(uid, gid, root, &req)?;
        let deadline = Instant::now() + op_timeout(size);
        let mut buf = vec![0u8; 64 * 1024];
        let mut left = size;
        while left > 0 {
            if Instant::now() > deadline {
                h.kill();
                return Err(PfsError::Internal("write timeout".into()));
            }
            let want = left.min(buf.len() as u64) as usize;
            let n = reader
                .read(&mut buf[..want])
                .map_err(|e| PfsError::Internal(format!("read body: {e}")))?;
            if n == 0 {
                h.kill();
                return Err(PfsError::BadRequest("body shorter than content-length".into()));
            }
            h.write_chunk(&buf[..n])
                .map_err(|e| PfsError::Internal(format!("write to worker: {e}")))?;
            left -= n as u64;
        }
        let resp = h.read_response()?;
        let code = h.wait();
        if resp.status == ST_EDROPFAIL || code == 126 {
            return Err(PfsError::Internal("privilege drop failed".into()));
        }
        if resp.status != ST_OK {
            return Err(status_to_error(resp.status));
        }
        Ok(())
    }

    fn read_stream(
        &self,
        uid: u32,
        gid: u32,
        root: &str,
        rel: &str,
        offset: u64,
        len: u64,
    ) -> Result<(u64, Box<dyn Read + Send>), PfsError> {
        let mut req = Request::new(OP_READ, rel);
        req.offset = offset;
        req.size = len;
        let mut h = WorkerHandle::spawn(uid, gid, root, &req)?;
        let (status, payload_len) = h.read_header()?;
        if status != ST_OK {
            let _ = h.wait();
            return Err(status_to_error(status));
        }
        Ok((payload_len as u64, Box::new(WorkerReader { handle: h, left: payload_len })))
    }
}

/// 流式读取器：从 worker socket 读取 payload。
struct WorkerReader {
    handle: WorkerHandle,
    left: usize,
}

impl Read for WorkerReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        let want = buf.len().min(self.left);
        let n = self.handle.read_chunk(&mut buf[..want])?;
        if n == 0 {
            return Ok(0);
        }
        self.left -= n;
        Ok(n)
    }
}

impl Drop for WorkerReader {
    fn drop(&mut self) {
        // 未读完时关闭 socket，子进程写失败后退出
        self.handle.wait();
    }
}

/// 临时文件 GC：清理 tmp 目录中 mtime 超过 max_age 且无活跃 reservation 的文件（8.4）。
pub fn gc_tmp_dir(tmp_dir: &str, max_age: Duration, active_ids: &[String]) -> std::io::Result<usize> {
    let mut removed = 0;
    let now = std::time::SystemTime::now();
    for entry in std::fs::read_dir(tmp_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if active_ids.iter().any(|id| id == &name) {
            continue;
        }
        let meta = entry.metadata()?;
        let age = now
            .duration_since(meta.modified()?)
            .unwrap_or(Duration::ZERO);
        if age > max_age {
            if meta.is_dir() {
                std::fs::remove_dir_all(entry.path())?;
            } else {
                std::fs::remove_file(entry.path())?;
            }
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn tmp_root() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    /// 测试以 root 运行时可真实降权；非 root 时跳过（CI 环境为 root）。
    fn can_drop() -> bool {
        unsafe { libc::geteuid() == 0 }
    }

    #[test]
    fn op_timeout_bounds() {
        assert_eq!(op_timeout(0), Duration::from_secs(30));
        assert_eq!(op_timeout(1024), Duration::from_secs(30));
        assert!(op_timeout(1024 * 1024 * 1024) > Duration::from_secs(30));
        assert_eq!(op_timeout(u64::MAX), Duration::from_secs(30 * 60));
    }

    #[test]
    fn write_stat_read_roundtrip_with_drop_privilege() {
        if !can_drop() {
            return;
        }
        let dir = tmp_root();
        let root = dir.path().to_str().unwrap().to_string();
        // 用户根目录属主设为 20001:20001，权限 0700
        std::fs::create_dir_all(&root).unwrap();
        unsafe {
            libc::chown(
                std::ffi::CString::new(root.as_str()).unwrap().as_ptr(),
                20001,
                20001,
            );
            libc::chmod(std::ffi::CString::new(root.as_str()).unwrap().as_ptr(), 0o700);
        }
        let w = ForkWorker::new();
        let data = b"hello pfs";
        w.write_from(20001, 20001, &root, "docs/a.txt", data.len() as u64, false, &mut Cursor::new(data))
            .unwrap();
        let st = w.stat(20001, 20001, &root, "docs/a.txt").unwrap();
        assert_eq!(st.size, data.len() as u64);
        assert_eq!(st.kind, 0);
        let (len, mut r) = w.read_stream(20001, 20001, &root, "docs/a.txt", 0, 0).unwrap();
        assert_eq!(len, data.len() as u64);
        let mut out = Vec::new();
        r.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
        // Range 读取
        let (len2, mut r2) = w.read_stream(20001, 20001, &root, "docs/a.txt", 6, 3).unwrap();
        assert_eq!(len2, 3);
        let mut out2 = Vec::new();
        r2.read_to_end(&mut out2).unwrap();
        assert_eq!(out2, b"pfs");
        // 列表
        let entries = w.list(20001, 20001, &root, "docs").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "a.txt");
    }

    #[test]
    fn overwrite_false_conflicts_and_symlink_is_rejected() {
        if !can_drop() {
            return;
        }
        let dir = tmp_root();
        let root = dir.path().to_str().unwrap().to_string();
        std::fs::create_dir_all(&root).unwrap();
        unsafe {
            libc::chown(std::ffi::CString::new(root.as_str()).unwrap().as_ptr(), 20001, 20001);
            libc::chmod(std::ffi::CString::new(root.as_str()).unwrap().as_ptr(), 0o700);
        }
        let w = ForkWorker::new();
        w.write_from(20001, 20001, &root, "a.txt", 1, false, &mut Cursor::new(b"x"))
            .unwrap();
        let err = w
            .write_from(20001, 20001, &root, "a.txt", 1, false, &mut Cursor::new(b"y"))
            .unwrap_err();
        assert_eq!(err.status(), 409);
        // 覆盖成功
        w.write_from(20001, 20001, &root, "a.txt", 1, true, &mut Cursor::new(b"z"))
            .unwrap();
        // 符号链接逃逸：在用户根目录放指向 /etc/passwd 的链接
        let link = format!("{root}/evil");
        std::os::unix::fs::symlink("/etc/passwd", &link).unwrap();
        let err = w.stat(20001, 20001, &root, "evil").unwrap_err();
        assert!(err.status() == 400 || err.status() == 404, "got {}", err.status());
    }

    #[test]
    fn cross_user_isolation_by_kernel() {
        if !can_drop() {
            return;
        }
        let dir = tmp_root();
        let root = dir.path().to_str().unwrap().to_string();
        std::fs::create_dir_all(&root).unwrap();
        unsafe {
            libc::chown(std::ffi::CString::new(root.as_str()).unwrap().as_ptr(), 20001, 20001);
            libc::chmod(std::ffi::CString::new(root.as_str()).unwrap().as_ptr(), 0o700);
        }
        let w = ForkWorker::new();
        w.write_from(20001, 20001, &root, "secret.txt", 3, false, &mut Cursor::new(b"abc"))
            .unwrap();
        // 以另一个 uid 访问同一根目录 → 内核拒绝
        let err = w.stat(20002, 20002, &root, "secret.txt").unwrap_err();
        assert_eq!(err.status(), 403);
    }

    #[test]
    fn mkdir_rename_unlink() {
        if !can_drop() {
            return;
        }
        let dir = tmp_root();
        let root = dir.path().to_str().unwrap().to_string();
        std::fs::create_dir_all(&root).unwrap();
        unsafe {
            libc::chown(std::ffi::CString::new(root.as_str()).unwrap().as_ptr(), 20001, 20001);
            libc::chmod(std::ffi::CString::new(root.as_str()).unwrap().as_ptr(), 0o700);
        }
        let w = ForkWorker::new();
        w.mkdir(20001, 20001, &root, "docs/2026").unwrap();
        w.write_from(20001, 20001, &root, "docs/2026/a.txt", 1, false, &mut Cursor::new(b"a"))
            .unwrap();
        w.rename(20001, 20001, &root, "docs/2026/a.txt", "docs/b.txt").unwrap();
        assert!(w.stat(20001, 20001, &root, "docs/b.txt").is_ok());
        // 非空目录非递归删除 → 409
        let err = w.unlink(20001, 20001, &root, "docs", false).unwrap_err();
        assert_eq!(err.status(), 409);
        w.unlink(20001, 20001, &root, "docs", true).unwrap();
        assert!(w.stat(20001, 20001, &root, "docs").is_err());
    }

    #[test]
    fn gc_removes_old_files_only() {
        let dir = tmp_root();
        let p = dir.path();
        std::fs::write(p.join("old.tmp"), b"x").unwrap();
        std::fs::write(p.join("active.tmp"), b"x").unwrap();
        // 把 old.tmp 的 mtime 设为 2 小时前
        let old = std::time::SystemTime::now() - Duration::from_secs(7200);
        let f = std::fs::File::options().write(true).open(p.join("old.tmp")).unwrap();
        f.set_modified(old).unwrap();
        let removed = gc_tmp_dir(p.to_str().unwrap(), Duration::from_secs(3600), &["active.tmp".to_string()]).unwrap();
        assert_eq!(removed, 1);
        assert!(!p.join("old.tmp").exists());
        assert!(p.join("active.tmp").exists());
    }
}
