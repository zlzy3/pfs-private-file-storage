//! 父进程 ↔ 子进程协议帧（架构文档 8.2）。
//!
//! 请求帧（父 → 子）：
//!   u8 op, u8 flags, u32 path_len, u8[path_len] rel_path, u64 size, u64 offset
//!   - RENAME 时 rel_path 编码为 "from\0to"（两段都以用户根目录为基准的规范化相对路径）
//!   - READ 时 size = 读取长度（0 表示读到文件末尾），offset = 起始偏移（支持 Range，8.2）
//! 响应帧（子 → 父）：
//!   u8 status, u64 payload_len, u8[payload_len] payload

use std::io::{self, Read, Write};

pub const OP_READ: u8 = 1;
pub const OP_WRITE: u8 = 2;
pub const OP_STAT: u8 = 3;
pub const OP_MKDIR: u8 = 4;
pub const OP_RENAME: u8 = 5;
pub const OP_UNLINK: u8 = 6;
pub const OP_LIST: u8 = 7;

pub const FLAG_OVERWRITE: u8 = 0b0000_0001;
pub const FLAG_RECURSIVE: u8 = 0b0000_0010;

pub const ST_OK: u8 = 0;
pub const ST_ENOENT: u8 = 1;
pub const ST_EACCES: u8 = 2;
pub const ST_EEXIST: u8 = 3;
pub const ST_ENOTDIR: u8 = 4;
pub const ST_EISDIR: u8 = 5;
pub const ST_EINVAL: u8 = 6;
pub const ST_EIO: u8 = 7;
pub const ST_EDROPFAIL: u8 = 8;

#[derive(Debug, Clone)]
pub struct Request {
    pub op: u8,
    pub flags: u8,
    pub rel_path: String,
    pub size: u64,
    pub offset: u64,
}

impl Request {
    pub fn new(op: u8, rel_path: impl Into<String>) -> Self {
        Request {
            op,
            flags: 0,
            rel_path: rel_path.into(),
            size: 0,
            offset: 0,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let p = self.rel_path.as_bytes();
        let mut out = Vec::with_capacity(1 + 1 + 4 + p.len() + 8 + 8);
        out.push(self.op);
        out.push(self.flags);
        out.extend_from_slice(&(p.len() as u32).to_le_bytes());
        out.extend_from_slice(p);
        out.extend_from_slice(&self.size.to_le_bytes());
        out.extend_from_slice(&self.offset.to_le_bytes());
        out
    }

    pub fn decode<R: Read>(r: &mut R) -> io::Result<Request> {
        let mut hdr = [0u8; 6];
        r.read_exact(&mut hdr)?;
        let op = hdr[0];
        let flags = hdr[1];
        let path_len = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
        if path_len > 4096 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "path too long"));
        }
        let mut p = vec![0u8; path_len];
        r.read_exact(&mut p)?;
        let mut sz = [0u8; 8];
        r.read_exact(&mut sz)?;
        let mut off = [0u8; 8];
        r.read_exact(&mut off)?;
        Ok(Request {
            op,
            flags,
            rel_path: String::from_utf8(p)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad utf8"))?,
            size: u64::from_le_bytes(sz),
            offset: u64::from_le_bytes(off),
        })
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u8,
    pub payload: Vec<u8>,
}

impl Response {
    pub fn ok(payload: Vec<u8>) -> Self {
        Response { status: ST_OK, payload }
    }
    pub fn err(status: u8) -> Self {
        Response { status, payload: Vec::new() }
    }
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(9 + self.payload.len());
        out.push(self.status);
        out.extend_from_slice(&(self.payload.len() as u64).to_le_bytes());
        out.extend_from_slice(&self.payload);
        out
    }
    pub fn decode<R: Read>(r: &mut R) -> io::Result<Response> {
        let (status, len) = read_status_header(r)?;
        let mut payload = vec![0u8; len];
        r.read_exact(&mut payload)?;
        Ok(Response { status, payload })
    }
}

/// 读取响应帧头：u8 status, u64 payload_len。
pub fn read_status_header<R: Read>(r: &mut R) -> io::Result<(u8, usize)> {
    let mut hdr = [0u8; 9];
    r.read_exact(&mut hdr)?;
    let status = hdr[0];
    let len = u64::from_le_bytes([
        hdr[1], hdr[2], hdr[3], hdr[4], hdr[5], hdr[6], hdr[7], hdr[8],
    ]) as usize;
    if len > 64 * 1024 * 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "payload too large"));
    }
    Ok((status, len))
}

/// 写响应帧头。
pub fn write_status_header<W: Write>(w: &mut W, status: u8, len: u64) -> io::Result<()> {
    let mut out = [0u8; 9];
    out[0] = status;
    out[1..].copy_from_slice(&len.to_le_bytes());
    w.write_all(&out)
}

/// STAT 响应载荷（32 字节）。
#[derive(Debug, Clone, Copy)]
pub struct StatPayload {
    pub size: u64,
    pub mtime: i64,
    pub kind: u8, // 0=file 1=dir
    pub mode: u16,
}

impl StatPayload {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(32);
        out.extend_from_slice(&self.size.to_le_bytes());
        out.extend_from_slice(&self.mtime.to_le_bytes());
        out.push(self.kind);
        out.extend_from_slice(&self.mode.to_le_bytes());
        out.resize(32, 0);
        out
    }
    pub fn decode(b: &[u8]) -> Option<StatPayload> {
        if b.len() < 32 {
            return None;
        }
        Some(StatPayload {
            size: u64::from_le_bytes(b[0..8].try_into().ok()?),
            mtime: i64::from_le_bytes(b[8..16].try_into().ok()?),
            kind: b[16],
            mode: u16::from_le_bytes(b[17..19].try_into().ok()?),
        })
    }
}

/// LIST 单条记录：u16 name_len, name, u64 size, u8 kind。
#[derive(Debug, Clone)]
pub struct DirEntry {
    pub name: String,
    pub size: u64,
    pub kind: u8, // 0=file 1=dir
}

pub fn encode_dir_entries(entries: &[DirEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    for e in entries {
        let n = e.name.as_bytes();
        out.extend_from_slice(&(n.len() as u16).to_le_bytes());
        out.extend_from_slice(n);
        out.extend_from_slice(&e.size.to_le_bytes());
        out.push(e.kind);
    }
    out
}

pub fn decode_dir_entries(mut b: &[u8]) -> Vec<DirEntry> {
    let mut out = Vec::new();
    while b.len() >= 11 {
        let nl = u16::from_le_bytes([b[0], b[1]]) as usize;
        if b.len() < 2 + nl + 9 {
            break;
        }
        let name = String::from_utf8_lossy(&b[2..2 + nl]).to_string();
        let size = u64::from_le_bytes(b[2 + nl..10 + nl].try_into().unwrap());
        let kind = b[10 + nl];
        out.push(DirEntry { name, size, kind });
        b = &b[11 + nl..];
    }
    out
}

/// 状态码 → PfsError 映射（8.2）。
pub fn status_to_error(status: u8) -> pfs_core::PfsError {
    use pfs_core::PfsError;
    match status {
        ST_ENOENT => PfsError::NotFound("not found".into()),
        ST_EACCES => PfsError::Forbidden("permission denied".into()),
        ST_EEXIST => PfsError::Conflict("already exists".into()),
        ST_ENOTDIR => PfsError::Unprocessable("not a directory".into()),
        ST_EISDIR => PfsError::Unprocessable("is a directory".into()),
        ST_EINVAL => PfsError::BadRequest("invalid path".into()),
        ST_EDROPFAIL => PfsError::Internal("privilege drop failed".into()),
        _ => PfsError::Internal("file operation failed".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip() {
        let req = Request {
            op: OP_WRITE,
            flags: FLAG_OVERWRITE,
            rel_path: "docs/a.pdf".into(),
            size: 1024,
            offset: 8,
        };
        let bytes = req.encode();
        let mut cur = std::io::Cursor::new(bytes);
        let back = Request::decode(&mut cur).unwrap();
        assert_eq!(back.op, OP_WRITE);
        assert_eq!(back.flags, FLAG_OVERWRITE);
        assert_eq!(back.rel_path, "docs/a.pdf");
        assert_eq!(back.size, 1024);
        assert_eq!(back.offset, 8);
    }

    #[test]
    fn response_roundtrip() {
        let resp = Response::ok(b"hello".to_vec());
        let mut cur = std::io::Cursor::new(resp.encode());
        let back = Response::decode(&mut cur).unwrap();
        assert_eq!(back.status, ST_OK);
        assert_eq!(back.payload, b"hello");
    }

    #[test]
    fn stat_payload_roundtrip() {
        let s = StatPayload { size: 42, mtime: 1700000000, kind: 0, mode: 0o600 };
        let b = s.encode();
        let back = StatPayload::decode(&b).unwrap();
        assert_eq!(back.size, 42);
        assert_eq!(back.mtime, 1700000000);
        assert_eq!(back.kind, 0);
        assert_eq!(back.mode, 0o600);
    }

    #[test]
    fn dir_entries_roundtrip() {
        let es = vec![
            DirEntry { name: "a.pdf".into(), size: 3, kind: 0 },
            DirEntry { name: "docs".into(), size: 0, kind: 1 },
        ];
        let b = encode_dir_entries(&es);
        let back = decode_dir_entries(&b);
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].name, "a.pdf");
        assert_eq!(back[1].kind, 1);
    }

    #[test]
    fn status_mapping() {
        assert_eq!(status_to_error(ST_ENOENT).status(), 404);
        assert_eq!(status_to_error(ST_EACCES).status(), 403);
        assert_eq!(status_to_error(ST_EEXIST).status(), 409);
        assert_eq!(status_to_error(ST_EDROPFAIL).status(), 500);
    }
}
