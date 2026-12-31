//! 子进程侧：降权 + openat2 安全打开 + 文件操作（架构文档 8.2 / ADR-03 / ADR-04）。
//!
//! 执行序列（顺序不可变）：
//!   1. close(父端 fd)
//!   2. setgroups(0, NULL)
//!   3. setgid(gid)
//!   4. setuid(uid)
//!   5. 自检 geteuid()==uid && getegid()==gid && getgroups()==0，失败 → EDROPFAIL → _exit(126)
//!   6. 打开用户根目录 dirfd
//!   7. 按 op 执行，openat2(RESOLVE_BENEATH|RESOLVE_NO_SYMLINKS)
//!   8. 写响应帧，_exit(0)

use crate::protocol::*;
use std::ffi::CString;
use std::io::{Read, Write};
use std::os::unix::io::RawFd;

const SYS_OPENAT2: libc::c_long = 437;
const RESOLVE_NO_SYMLINKS: u64 = 0x04;
const RESOLVE_BENEATH: u64 = 0x08;

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

/// 子进程入口。永不返回。
///
/// # Safety
/// 只能在 fork 后的子进程中调用；调用后进程以 _exit 结束。
pub unsafe fn child_main(sock_fd: RawFd, uid: u32, gid: u32, user_root: &str) -> ! {
    // 1. 关闭父端（由调用方保证 sock_fd 是子端）
    // 2. setgroups(0, NULL)
    if libc::setgroups(0, std::ptr::null()) != 0 {
        drop_fail(sock_fd);
    }
    // 3. setgid
    if libc::setgid(gid) != 0 {
        drop_fail(sock_fd);
    }
    // 4. setuid
    if libc::setuid(uid) != 0 {
        drop_fail(sock_fd);
    }
    // 5. 自检
    let euid = libc::geteuid();
    let egid = libc::getegid();
    let ngroups = libc::getgroups(0, std::ptr::null_mut());
    if euid != uid || egid != gid || ngroups != 0 {
        drop_fail(sock_fd);
    }

    // 6. 打开用户根目录
    let root_c = match CString::new(user_root) {
        Ok(c) => c,
        Err(_) => {
            write_resp(sock_fd, &Response::err(ST_EINVAL));
            libc::_exit(0);
        }
    };
    let rootfd = libc::open(
        root_c.as_ptr(),
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
    );
    if rootfd < 0 {
        write_resp(sock_fd, &Response::err(errno_to_status()));
        libc::_exit(0);
    }

    // 7. 读请求并执行
    let mut reader = FdReader::new(sock_fd);
    let req = match Request::decode(&mut reader) {
        Ok(r) => r,
        Err(_) => {
            write_resp(sock_fd, &Response::err(ST_EINVAL));
            libc::_exit(0);
        }
    };

    let resp = execute(rootfd, &req, sock_fd);
    if let Some(r) = resp {
        write_resp(sock_fd, &r);
    }
    libc::_exit(0);
}

fn drop_fail(sock_fd: RawFd) -> ! {
    write_resp(sock_fd, &Response::err(ST_EDROPFAIL));
    unsafe { libc::_exit(126) }
}

fn write_resp(fd: RawFd, resp: &Response) {
    let bytes = resp.encode();
    let mut off = 0;
    while off < bytes.len() {
        let n = unsafe {
            libc::write(
                fd,
                bytes[off..].as_ptr() as *const libc::c_void,
                bytes.len() - off,
            )
        };
        if n <= 0 {
            break;
        }
        off += n as usize;
    }
}

fn errno_to_status() -> u8 {
    let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
    match e {
        libc::ENOENT => ST_ENOENT,
        libc::EACCES | libc::EPERM => ST_EACCES,
        libc::EEXIST => ST_EEXIST,
        libc::ENOTDIR => ST_ENOTDIR,
        libc::EISDIR => ST_EISDIR,
        libc::EINVAL | libc::ELOOP | libc::EXDEV | libc::ENAMETOOLONG => ST_EINVAL,
        _ => ST_EIO,
    }
}

/// 用 openat2 打开相对路径（RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS）。
/// 返回 fd 或负 errno。
fn openat2_beneath(dirfd: RawFd, rel: &str, flags: i32, mode: u32) -> Result<RawFd, i32> {
    let c = CString::new(rel).map_err(|_| libc::EINVAL)?;
    let how = OpenHow {
        flags: (flags | libc::O_CLOEXEC) as u64,
        mode: mode as u64,
        resolve: RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS,
    };
    let fd = unsafe {
        libc::syscall(
            SYS_OPENAT2,
            dirfd,
            c.as_ptr(),
            &how as *const OpenHow,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd >= 0 {
        return Ok(fd as RawFd);
    }
    let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
    if e == libc::ENOSYS {
        // 兜底：逐段 openat(O_NOFOLLOW)
        return openat_walk(dirfd, rel, flags, mode);
    }
    Err(e)
}

/// 逐段 openat(O_NOFOLLOW) 兜底（ADR-04）。
fn openat_walk(dirfd: RawFd, rel: &str, flags: i32, mode: u32) -> Result<RawFd, i32> {
    if rel.is_empty() {
        // 根目录本身
        let fd = unsafe { libc::openat(dirfd, b".\0".as_ptr() as *const libc::c_char, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
        return if fd >= 0 { Ok(fd) } else { Err(errno()) };
    }
    let segs: Vec<&str> = rel.split('/').collect();
    let mut cur = unsafe { libc::dup(dirfd) };
    if cur < 0 {
        return Err(errno());
    }
    for (i, seg) in segs.iter().enumerate() {
        let last = i + 1 == segs.len();
        let c = match CString::new(*seg) {
            Ok(c) => c,
            Err(_) => {
                unsafe { libc::close(cur) };
                return Err(libc::EINVAL);
            }
        };
        let f = if last {
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC
        } else {
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC
        };
        let next = unsafe { libc::openat(cur, c.as_ptr(), f, mode) };
        unsafe { libc::close(cur) };
        if next < 0 {
            return Err(errno());
        }
        cur = next;
    }
    Ok(cur)
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

/// 逐段创建父目录（mkdir -p 语义，逐段 O_NOFOLLOW 校验）。
fn ensure_parent_dirs(rootfd: RawFd, rel: &str) -> Result<(), i32> {
    let segs: Vec<&str> = rel.split('/').collect();
    if segs.len() <= 1 {
        return Ok(());
    }
    let mut cur = unsafe { libc::dup(rootfd) };
    if cur < 0 {
        return Err(errno());
    }
    for seg in &segs[..segs.len() - 1] {
        let c = match CString::new(*seg) {
            Ok(c) => c,
            Err(_) => {
                unsafe { libc::close(cur) };
                return Err(libc::EINVAL);
            }
        };
        let next = unsafe {
            libc::openat(
                cur,
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if next >= 0 {
            unsafe { libc::close(cur) };
            cur = next;
            continue;
        }
        let e = errno();
        if e != libc::ENOENT {
            unsafe { libc::close(cur) };
            return Err(e);
        }
        // 创建目录（0700）
        let r = unsafe { libc::mkdirat(cur, c.as_ptr(), 0o700) };
        if r != 0 && errno() != libc::EEXIST {
            let e = errno();
            unsafe { libc::close(cur) };
            return Err(e);
        }
        let next = unsafe {
            libc::openat(
                cur,
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        unsafe { libc::close(cur) };
        if next < 0 {
            return Err(errno());
        }
        cur = next;
    }
    unsafe { libc::close(cur) };
    Ok(())
}

/// 执行请求。返回 Some(resp) 表示需要写响应；None 表示已流式写出（READ）。
fn execute(rootfd: RawFd, req: &Request, sock_fd: RawFd) -> Option<Response> {
    match req.op {
        OP_STAT => {
            let fd = match openat2_beneath(rootfd, &req.rel_path, libc::O_RDONLY, 0) {
                Ok(f) => f,
                Err(e) => return Some(Response::err(errno_status(e))),
            };
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            let r = unsafe { libc::fstat(fd, &mut st) };
            unsafe { libc::close(fd) };
            if r != 0 {
                return Some(Response::err(errno_to_status()));
            }
            let kind = if (st.st_mode & libc::S_IFMT) == libc::S_IFDIR { 1 } else { 0 };
            let p = StatPayload {
                size: st.st_size as u64,
                mtime: st.st_mtime,
                kind,
                mode: (st.st_mode & 0o777) as u16,
            };
            Some(Response::ok(p.encode()))
        }
        OP_MKDIR => {
            if let Err(e) = ensure_parent_dirs(rootfd, &req.rel_path) {
                return Some(Response::err(errno_status(e)));
            }
            let c = match CString::new(req.rel_path.as_str()) {
                Ok(c) => c,
                Err(_) => return Some(Response::err(ST_EINVAL)),
            };
            let r = unsafe { libc::mkdirat(rootfd, c.as_ptr(), 0o700) };
            if r != 0 {
                let e = errno();
                if e == libc::EEXIST {
                    return Some(Response::err(ST_EEXIST));
                }
                return Some(Response::err(errno_status(e)));
            }
            Some(Response::ok(Vec::new()))
        }
        OP_WRITE => {
            if let Err(e) = ensure_parent_dirs(rootfd, &req.rel_path) {
                return Some(Response::err(errno_status(e)));
            }
            let overwrite = req.flags & FLAG_OVERWRITE != 0;
            let mut flags = libc::O_WRONLY | libc::O_CREAT;
            if overwrite {
                flags |= libc::O_TRUNC;
            } else {
                flags |= libc::O_EXCL;
            }
            let fd = match openat2_beneath(rootfd, &req.rel_path, flags, 0o600) {
                Ok(f) => f,
                Err(e) => return Some(Response::err(errno_status(e))),
            };
            // 从 socket 读 size 字节写入文件
            let mut remaining = req.size;
            let mut buf = vec![0u8; 64 * 1024];
            let mut ok = true;
            while remaining > 0 {
                let want = remaining.min(buf.len() as u64) as usize;
                let n = unsafe { libc::read(sock_fd, buf.as_mut_ptr() as *mut libc::c_void, want) };
                if n <= 0 {
                    ok = false;
                    break;
                }
                let mut off = 0usize;
                while off < n as usize {
                    let w = unsafe {
                        libc::write(
                            fd,
                            buf[off..n as usize].as_ptr() as *const libc::c_void,
                            n as usize - off,
                        )
                    };
                    if w <= 0 {
                        ok = false;
                        break;
                    }
                    off += w as usize;
                }
                if !ok {
                    break;
                }
                remaining -= n as u64;
            }
            if ok {
                unsafe { libc::fsync(fd) };
            }
            unsafe { libc::close(fd) };
            if !ok {
                // 失败：删除半成品
                let c = CString::new(req.rel_path.as_str()).ok();
                if let Some(c) = c {
                    unsafe { libc::unlinkat(rootfd, c.as_ptr(), 0) };
                }
                return Some(Response::err(ST_EIO));
            }
            Some(Response::ok(Vec::new()))
        }
        OP_READ => {
            let fd = match openat2_beneath(rootfd, &req.rel_path, libc::O_RDONLY, 0) {
                Ok(f) => f,
                Err(e) => return Some(Response::err(errno_status(e))),
            };
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstat(fd, &mut st) } != 0 {
                unsafe { libc::close(fd) };
                return Some(Response::err(ST_EIO));
            }
            if (st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
                unsafe { libc::close(fd) };
                return Some(Response::err(ST_EISDIR));
            }
            let total = st.st_size as u64;
            let start = req.offset.min(total);
            let avail = total - start;
            let len = if req.size == 0 { avail } else { req.size.min(avail) };
            if unsafe { libc::lseek(fd, start as libc::off_t, libc::SEEK_SET) } < 0 {
                unsafe { libc::close(fd) };
                return Some(Response::err(ST_EIO));
            }
            // 流式：先写响应头（status + len），再分块写 payload
            if write_status_header(&mut FdWriter::new(sock_fd), ST_OK, len).is_err() {
                unsafe { libc::close(fd) };
                return None;
            }
            let mut buf = vec![0u8; 64 * 1024];
            let mut left = len;
            while left > 0 {
                let want = left.min(buf.len() as u64) as usize;
                let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, want) };
                if n <= 0 {
                    break;
                }
                let mut off = 0usize;
                while off < n as usize {
                    let w = unsafe {
                        libc::write(
                            sock_fd,
                            buf[off..n as usize].as_ptr() as *const libc::c_void,
                            n as usize - off,
                        )
                    };
                    if w <= 0 {
                        break;
                    }
                    off += w as usize;
                }
                if off < n as usize {
                    break;
                }
                left -= n as u64;
            }
            unsafe { libc::close(fd) };
            None
        }
        OP_RENAME => {
            let mut parts = req.rel_path.splitn(2, '\0');
            let from = parts.next().unwrap_or("");
            let to = parts.next().unwrap_or("");
            if from.is_empty() || to.is_empty() {
                return Some(Response::err(ST_EINVAL));
            }
            if let Err(e) = ensure_parent_dirs(rootfd, to) {
                return Some(Response::err(errno_status(e)));
            }
            let cf = match CString::new(from) {
                Ok(c) => c,
                Err(_) => return Some(Response::err(ST_EINVAL)),
            };
            let ct = match CString::new(to) {
                Ok(c) => c,
                Err(_) => return Some(Response::err(ST_EINVAL)),
            };
            // 目标存在且未声明覆盖 → EEXIST；声明覆盖时 renameat 原子替换
            let overwrite = req.flags & FLAG_OVERWRITE != 0;
            if !overwrite {
                let exists = unsafe {
                    libc::faccessat(rootfd, ct.as_ptr(), libc::F_OK, libc::AT_SYMLINK_NOFOLLOW)
                };
                if exists == 0 {
                    return Some(Response::err(ST_EEXIST));
                }
            }
            let r = unsafe { libc::renameat(rootfd, cf.as_ptr(), rootfd, ct.as_ptr()) };
            if r != 0 {
                return Some(Response::err(errno_to_status()));
            }
            Some(Response::ok(Vec::new()))
        }
        OP_UNLINK => {
            let c = match CString::new(req.rel_path.as_str()) {
                Ok(c) => c,
                Err(_) => return Some(Response::err(ST_EINVAL)),
            };
            let recursive = req.flags & FLAG_RECURSIVE != 0;
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            let r = unsafe { libc::fstatat(rootfd, c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) };
            if r != 0 {
                return Some(Response::err(errno_to_status()));
            }
            let is_dir = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
            if is_dir {
                if !recursive {
                    // 非空目录 → 409 由上层判定；这里尝试 rmdir，非空返回 ENOTEMPTY
                    let r = unsafe { libc::unlinkat(rootfd, c.as_ptr(), libc::AT_REMOVEDIR) };
                    if r != 0 {
                        let e = errno();
                        if e == libc::ENOTEMPTY || e == libc::EEXIST {
                            return Some(Response::err(ST_EEXIST));
                        }
                        return Some(Response::err(errno_status(e)));
                    }
                    return Some(Response::ok(Vec::new()));
                }
                // 递归删除：逐段打开后递归 unlinkat
                let fd = match openat2_beneath(rootfd, &req.rel_path, libc::O_RDONLY | libc::O_DIRECTORY, 0) {
                    Ok(f) => f,
                    Err(e) => return Some(Response::err(errno_status(e))),
                };
                let ok = remove_dir_recursive(fd);
                unsafe { libc::close(fd) };
                if !ok {
                    return Some(Response::err(ST_EIO));
                }
                let r = unsafe { libc::unlinkat(rootfd, c.as_ptr(), libc::AT_REMOVEDIR) };
                if r != 0 {
                    return Some(Response::err(errno_to_status()));
                }
                return Some(Response::ok(Vec::new()));
            }
            let r = unsafe { libc::unlinkat(rootfd, c.as_ptr(), 0) };
            if r != 0 {
                return Some(Response::err(errno_to_status()));
            }
            Some(Response::ok(Vec::new()))
        }
        OP_LIST => {
            let fd = match openat2_beneath(rootfd, &req.rel_path, libc::O_RDONLY | libc::O_DIRECTORY, 0) {
                Ok(f) => f,
                Err(e) => return Some(Response::err(errno_status(e))),
            };
            let dup = unsafe { libc::dup(fd) };
            if dup < 0 {
                unsafe { libc::close(fd) };
                return Some(Response::err(ST_EIO));
            }
            let dir = unsafe { libc::fdopendir(dup) };
            if dir.is_null() {
                unsafe { libc::close(dup) };
                unsafe { libc::close(fd) };
                return Some(Response::err(ST_EIO));
            }
            let mut entries = Vec::new();
            loop {
                let ent = unsafe { libc::readdir(dir) };
                if ent.is_null() {
                    break;
                }
                let name = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) }
                    .to_string_lossy()
                    .to_string();
                if name == "." || name == ".." {
                    continue;
                }
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                let cn = CString::new(name.clone()).unwrap_or_default();
                let r = unsafe { libc::fstatat(fd, cn.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) };
                if r != 0 {
                    continue;
                }
                let kind = if (st.st_mode & libc::S_IFMT) == libc::S_IFDIR { 1 } else { 0 };
                entries.push(DirEntry {
                    name,
                    size: if kind == 0 { st.st_size as u64 } else { 0 },
                    kind,
                });
            }
            unsafe { libc::closedir(dir) };
            unsafe { libc::close(fd) };
            entries.sort_by(|a, b| a.name.cmp(&b.name));
            Some(Response::ok(encode_dir_entries(&entries)))
        }
        _ => Some(Response::err(ST_EINVAL)),
    }
}

fn errno_status(e: i32) -> u8 {
    match e {
        libc::ENOENT => ST_ENOENT,
        libc::EACCES | libc::EPERM => ST_EACCES,
        libc::EEXIST => ST_EEXIST,
        libc::ENOTDIR => ST_ENOTDIR,
        libc::EISDIR => ST_EISDIR,
        libc::EINVAL | libc::ELOOP | libc::EXDEV | libc::ENAMETOOLONG => ST_EINVAL,
        _ => ST_EIO,
    }
}

/// 递归删除目录内容（不删除 dirfd 本身）。
fn remove_dir_recursive(dirfd: RawFd) -> bool {
    let dup = unsafe { libc::dup(dirfd) };
    if dup < 0 {
        return false;
    }
    let dir = unsafe { libc::fdopendir(dup) };
    if dir.is_null() {
        unsafe { libc::close(dup) };
        return false;
    }
    let mut names = Vec::new();
    loop {
        let ent = unsafe { libc::readdir(dir) };
        if ent.is_null() {
            break;
        }
        let name = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) }
            .to_string_lossy()
            .to_string();
        if name == "." || name == ".." {
            continue;
        }
        names.push(name);
    }
    unsafe { libc::closedir(dir) };
    let mut ok = true;
    for name in names {
        let c = match CString::new(name) {
            Ok(c) => c,
            Err(_) => {
                ok = false;
                continue;
            }
        };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::fstatat(dirfd, c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) };
        if r != 0 {
            ok = false;
            continue;
        }
        if (st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
            let sub = unsafe {
                libc::openat(
                    dirfd,
                    c.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if sub < 0 {
                ok = false;
                continue;
            }
            let sub_ok = remove_dir_recursive(sub);
            unsafe { libc::close(sub) };
            if !sub_ok {
                ok = false;
                continue;
            }
            if unsafe { libc::unlinkat(dirfd, c.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
                ok = false;
            }
        } else if unsafe { libc::unlinkat(dirfd, c.as_ptr(), 0) } != 0 {
            ok = false;
        }
    }
    ok
}

struct FdReader {
    fd: RawFd,
}
impl FdReader {
    fn new(fd: RawFd) -> Self {
        FdReader { fd }
    }
}
impl Read for FdReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }
}

struct FdWriter {
    fd: RawFd,
}
impl FdWriter {
    fn new(fd: RawFd) -> Self {
        FdWriter { fd }
    }
}
impl Write for FdWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = unsafe { libc::write(self.fd, buf.as_ptr() as *const libc::c_void, buf.len()) };
        if n < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
